//! Shared awareness of memory and GPU pressure for locally hosted inference.
//!
//! RCommander can run an engine itself, but the owner may also have started LocalMaxxer, Strata,
//! Ollama or a game outside the application. This module never inspects private process contents
//! and never terminates or reconfigures anything it does not own: it compares a request against
//! the machine's measured free memory, subtracts reservations already made by RCommander, and
//! returns a structured decision the UI or dispatcher can present.
//!
//! Unknown figures stay unknown. A missing GPU telemetry API is not zero free VRAM, so a request
//! that needs a GPU and cannot be measured is routed to the configured policy (usually asking the
//! owner or selecting an authorized CPU path) instead of being silently admitted.

use rc_core::hardware::{DeviceMemoryFacts, MemoryFacts, MemorySource};
use std::time::{SystemTime, UNIX_EPOCH};

/// A hardware/capacity observation. Values without a reliable source stay `None`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceSnapshot {
    pub logical_cpus: Option<u32>,
    pub ram_total_bytes: Option<u64>,
    pub ram_available_bytes: Option<u64>,
    pub ram_source: MemorySource,
    pub gpu_name: Option<String>,
    pub vram_total_bytes: Option<u64>,
    pub vram_available_bytes: Option<u64>,
    pub vram_source: MemorySource,
    /// External workloads are accounted for by the system's available figures when measured;
    /// this flag says whether the GPU figure is aggregate-only (typical on Windows).
    pub external_gpu_attribution_available: bool,
}

impl ResourceSnapshot {
    /// Read this machine once. No sampling, no process inspection and no external commands.
    pub fn measure() -> Self {
        let memory = MemoryFacts::now();
        let device = DeviceMemoryFacts::now();
        Self {
            logical_cpus: std::thread::available_parallelism()
                .ok()
                .map(|count| count.get() as u32),
            ram_total_bytes: memory.total_bytes,
            ram_available_bytes: memory.available_bytes,
            ram_source: memory.source,
            gpu_name: None,
            vram_total_bytes: device.total_bytes,
            vram_available_bytes: device.available_bytes,
            vram_source: device.source,
            external_gpu_attribution_available: false,
        }
    }

    /// A fixture or future platform adapter with explicit measured figures.
    pub fn known(
        ram_total_bytes: u64,
        ram_available_bytes: u64,
        vram_total_bytes: Option<u64>,
        vram_available_bytes: Option<u64>,
    ) -> Self {
        Self {
            logical_cpus: Some(8),
            ram_total_bytes: Some(ram_total_bytes),
            ram_available_bytes: Some(ram_available_bytes),
            ram_source: MemorySource::OperatingSystem,
            gpu_name: vram_total_bytes.map(|_| "Fixture GPU".into()),
            vram_total_bytes,
            vram_available_bytes,
            vram_source: if vram_available_bytes.is_some() {
                MemorySource::OperatingSystem
            } else {
                MemorySource::Unavailable("no GPU telemetry API on this fixture")
            },
            external_gpu_attribution_available: vram_available_bytes.is_some(),
        }
    }

    /// A machine without a dedicated GPU.
    pub fn without_gpu(ram_total_bytes: u64, ram_available_bytes: u64) -> Self {
        Self {
            logical_cpus: Some(4),
            ram_total_bytes: Some(ram_total_bytes),
            ram_available_bytes: Some(ram_available_bytes),
            ram_source: MemorySource::OperatingSystem,
            gpu_name: None,
            vram_total_bytes: None,
            vram_available_bytes: None,
            vram_source: MemorySource::Unavailable("no dedicated GPU detected"),
            external_gpu_attribution_available: false,
        }
    }
}

/// What an operation asks to reserve before a memory-heavy step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReservationRequest {
    pub owner: String,
    pub agent: Option<String>,
    pub workload_id: Option<String>,
    pub provider: String,
    pub engine: String,
    pub model: String,
    pub gpu_device: Option<String>,
    pub estimated_ram_bytes: u64,
    pub estimated_vram_bytes: u64,
    pub context_tokens: Option<u64>,
    pub may_use_cpu: bool,
}

/// Lifecycle of a reservation. Every admitted reservation reaches exactly one terminal state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReservationState {
    Active,
    Released,
    Cancelled,
    Recovered,
}

/// One recorded reservation with its full attribution and timestamps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reservation {
    pub id: u64,
    pub request: ReservationRequest,
    pub state: ReservationState,
    pub created_at: u64,
    pub ended_at: Option<u64>,
}

/// A configured response to insufficient or unknown resources.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourcePolicy {
    Wait,
    ReuseLoadedModel,
    ReduceContext,
    UseCpuWhenSupported,
    RequestOwner,
    Cancel,
}

/// Reversible actions the owner can choose when a load is blocked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceAction {
    Wait,
    ReuseLoadedModel,
    ReduceContext,
    UseCpu,
    ReviewUsage,
    Cancel,
}

/// Why a request could not be admitted. These are facts, not an approximation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResourceBlock {
    InsufficientRam {
        needed_bytes: u64,
        available_bytes: u64,
    },
    InsufficientVram {
        needed_bytes: u64,
        available_bytes: u64,
        external_gpu_attribution_available: bool,
    },
    GpuTelemetryUnavailable {
        needed_bytes: u64,
    },
    NoDedicatedGpu {
        needed_vram_bytes: u64,
        may_use_cpu: bool,
    },
    /// Available memory became insufficient before an admitted request started.
    PressureAppeared {
        reservation_id: u64,
    },
    /// The claim is unknown, released, cancelled or recovered; it may never start work.
    ReservationMissing {
        reservation_id: u64,
    },
}

/// A failed admission with the current policy's recommended actions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockedReservation {
    pub block: ResourceBlock,
    pub actions: Vec<ResourceAction>,
}

impl BlockedReservation {
    /// The owner-facing explanation requested by the assignment, localized by the UI.
    pub fn message_key(&self) -> &'static str {
        match self.block {
            ResourceBlock::InsufficientRam { .. } => "resources.block.ram",
            ResourceBlock::InsufficientVram { .. } => "resources.block.vram",
            ResourceBlock::GpuTelemetryUnavailable { .. } => "resources.block.gpu_unknown",
            ResourceBlock::NoDedicatedGpu { .. } => "resources.block.no_gpu",
            ResourceBlock::PressureAppeared { .. } => "resources.block.pressure",
            ResourceBlock::ReservationMissing { .. } => "resources.block.reservation",
        }
    }
}

/// Tracks RCommander's own reservations and checks new work against measured free memory.
///
/// This is a single-writer, headless service. Callers may share it behind a mutex; a dropped UI
/// receiver does not change reservation ownership because release is explicit by reservation id.
#[derive(Clone, Debug)]
pub struct ResourceCoordinator {
    reservations: Vec<Reservation>,
    next_id: u64,
    policy: ResourcePolicy,
    last_snapshot: Option<ResourceSnapshot>,
}

impl ResourceCoordinator {
    pub fn new(policy: ResourcePolicy) -> Self {
        Self {
            reservations: Vec::new(),
            next_id: 1,
            policy,
            last_snapshot: None,
        }
    }

    pub fn policy(&self) -> ResourcePolicy {
        self.policy
    }

    pub fn set_policy(&mut self, policy: ResourcePolicy) {
        self.policy = policy;
    }

    pub fn record_snapshot(&mut self, snapshot: ResourceSnapshot) {
        self.last_snapshot = Some(snapshot);
    }

    pub fn last_snapshot(&self) -> Option<&ResourceSnapshot> {
        self.last_snapshot.as_ref()
    }

    pub fn reservations(&self) -> &[Reservation] {
        &self.reservations
    }

    pub fn active(&self) -> impl Iterator<Item = &Reservation> {
        self.reservations
            .iter()
            .filter(|reservation| reservation.state == ReservationState::Active)
    }

    /// RAM and VRAM currently reserved by RCommander itself, excluding external applications.
    pub fn reserved_totals(&self) -> (u64, u64) {
        self.active()
            .fold((0u64, 0u64), |(ram, vram), reservation| {
                (
                    ram.saturating_add(reservation.request.estimated_ram_bytes),
                    vram.saturating_add(reservation.request.estimated_vram_bytes),
                )
            })
    }

    /// Attempt to reserve memory for a request.
    pub fn admit(
        &mut self,
        snapshot: &ResourceSnapshot,
        request: ReservationRequest,
        now_secs: u64,
    ) -> Result<Reservation, BlockedReservation> {
        self.last_snapshot = Some(snapshot.clone());
        if let Err(block) = self.check(snapshot, &request) {
            return Err(self.blocked(block));
        }
        let reservation = Reservation {
            id: self.next_id,
            request,
            state: ReservationState::Active,
            created_at: now_secs,
            ended_at: None,
        };
        self.next_id += 1;
        self.reservations.push(reservation.clone());
        Ok(reservation)
    }

    /// Recheck a snapshot immediately before starting an expensive operation.
    pub fn recheck(
        &self,
        reservation_id: u64,
        snapshot: &ResourceSnapshot,
    ) -> Result<(), BlockedReservation> {
        let Some(reservation) = self
            .reservations
            .iter()
            .find(|entry| entry.id == reservation_id && entry.state == ReservationState::Active)
        else {
            return Err(self.blocked(ResourceBlock::ReservationMissing { reservation_id }));
        };
        let mut others_ram = 0u64;
        let mut others_vram = 0u64;
        for entry in self.active().filter(|entry| entry.id != reservation_id) {
            others_ram = others_ram.saturating_add(entry.request.estimated_ram_bytes);
            others_vram = others_vram.saturating_add(entry.request.estimated_vram_bytes);
        }
        if let Some(available) = snapshot.ram_available_bytes
            && reservation
                .request
                .estimated_ram_bytes
                .saturating_add(others_ram)
                > available
        {
            return Err(self.blocked(ResourceBlock::PressureAppeared { reservation_id }));
        }
        if reservation.request.estimated_vram_bytes > 0 {
            match snapshot.vram_available_bytes {
                Some(available)
                    if reservation
                        .request
                        .estimated_vram_bytes
                        .saturating_add(others_vram)
                        > available =>
                {
                    return Err(self.blocked(ResourceBlock::PressureAppeared { reservation_id }));
                }
                None => {
                    return Err(self.blocked(ResourceBlock::GpuTelemetryUnavailable {
                        needed_bytes: reservation.request.estimated_vram_bytes,
                    }));
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Check a request without recording a reservation.
    pub fn check(
        &self,
        snapshot: &ResourceSnapshot,
        request: &ReservationRequest,
    ) -> Result<(), ResourceBlock> {
        let (reserved_ram, reserved_vram) = self.reserved_totals();
        if let Some(available) = snapshot.ram_available_bytes {
            let needed = request.estimated_ram_bytes.saturating_add(reserved_ram);
            if needed > available {
                return Err(ResourceBlock::InsufficientRam {
                    needed_bytes: needed,
                    available_bytes: available,
                });
            }
        }
        if request.estimated_vram_bytes > 0 {
            if snapshot.vram_total_bytes.is_none() && snapshot.gpu_name.is_none() {
                return Err(ResourceBlock::NoDedicatedGpu {
                    needed_vram_bytes: request.estimated_vram_bytes,
                    may_use_cpu: request.may_use_cpu,
                });
            }
            match snapshot.vram_available_bytes {
                Some(available) => {
                    let needed = request.estimated_vram_bytes.saturating_add(reserved_vram);
                    if needed > available {
                        return Err(ResourceBlock::InsufficientVram {
                            needed_bytes: needed,
                            available_bytes: available,
                            external_gpu_attribution_available: snapshot
                                .external_gpu_attribution_available,
                        });
                    }
                }
                None => {
                    return Err(ResourceBlock::GpuTelemetryUnavailable {
                        needed_bytes: request.estimated_vram_bytes,
                    });
                }
            }
        }
        Ok(())
    }

    /// Release a reservation after completion, cancellation or an engine crash.
    pub fn release(&mut self, reservation_id: u64, now_secs: u64) -> bool {
        self.finish(reservation_id, ReservationState::Released, now_secs)
    }

    /// Mark a pending/cancelled request terminal; its memory is immediately reusable.
    pub fn cancel(&mut self, reservation_id: u64, now_secs: u64) -> bool {
        self.finish(reservation_id, ReservationState::Cancelled, now_secs)
    }

    fn finish(&mut self, reservation_id: u64, state: ReservationState, now_secs: u64) -> bool {
        if let Some(entry) = self
            .reservations
            .iter_mut()
            .find(|entry| entry.id == reservation_id && entry.state == ReservationState::Active)
        {
            entry.state = state;
            entry.ended_at = Some(now_secs);
            true
        } else {
            false
        }
    }

    /// Recover after an application restart or a killed worker: nothing from the previous
    /// process is still holding memory, so every non-terminal record becomes terminal.
    pub fn recover_after_interruption(&mut self, now_secs: u64) -> usize {
        let mut recovered = 0;
        for entry in &mut self.reservations {
            if entry.state == ReservationState::Active {
                entry.state = ReservationState::Recovered;
                entry.ended_at = Some(now_secs);
                recovered += 1;
            }
        }
        recovered
    }

    fn blocked(&self, block: ResourceBlock) -> BlockedReservation {
        use ResourceAction::*;
        let actions = match self.policy {
            ResourcePolicy::Wait => vec![Wait, ReviewUsage, Cancel],
            ResourcePolicy::ReuseLoadedModel => vec![ReuseLoadedModel, Wait, Cancel],
            ResourcePolicy::ReduceContext => vec![ReduceContext, Wait, Cancel],
            ResourcePolicy::UseCpuWhenSupported => vec![UseCpu, Wait, Cancel],
            ResourcePolicy::RequestOwner => vec![ReviewUsage, Wait, Cancel],
            ResourcePolicy::Cancel => vec![Cancel],
        };
        BlockedReservation { block, actions }
    }

    /// A stable, machine-readable summary for diagnostics and the resource overview.
    pub fn overview(&self, snapshot: &ResourceSnapshot) -> ResourceOverview {
        let (reserved_ram, reserved_vram) = self.reserved_totals();
        ResourceOverview {
            logical_cpus: snapshot.logical_cpus,
            ram_total_bytes: snapshot.ram_total_bytes,
            ram_available_bytes: snapshot.ram_available_bytes,
            ram_reserved_by_rcommander_bytes: reserved_ram,
            vram_total_bytes: snapshot.vram_total_bytes,
            vram_available_bytes: snapshot.vram_available_bytes,
            vram_reserved_by_rcommander_bytes: reserved_vram,
            gpu_name: snapshot.gpu_name.clone(),
            external_gpu_attribution_available: snapshot.external_gpu_attribution_available,
            active_reservations: self.active().count(),
        }
    }
}

/// A flat, UI-friendly snapshot of measured and reserved figures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceOverview {
    pub logical_cpus: Option<u32>,
    pub ram_total_bytes: Option<u64>,
    pub ram_available_bytes: Option<u64>,
    pub ram_reserved_by_rcommander_bytes: u64,
    pub vram_total_bytes: Option<u64>,
    pub vram_available_bytes: Option<u64>,
    pub vram_reserved_by_rcommander_bytes: u64,
    pub gpu_name: Option<String>,
    pub external_gpu_attribution_available: bool,
    pub active_reservations: usize,
}

/// Wall-clock seconds for reservation timestamps, keeping them comparable across processes.
pub fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1_073_741_824;

    fn request(name: &str, ram_gb: u64, vram_gb: u64) -> ReservationRequest {
        ReservationRequest {
            owner: "owner".into(),
            agent: Some("agent".into()),
            workload_id: Some("chat-1".into()),
            provider: "localmaxxer".into(),
            engine: "lmx-engine".into(),
            model: name.into(),
            gpu_device: Some("GPU0".into()),
            estimated_ram_bytes: ram_gb * GB,
            estimated_vram_bytes: vram_gb * GB,
            context_tokens: Some(32_768),
            may_use_cpu: true,
        }
    }

    #[test]
    fn two_agents_requesting_the_same_model_share_the_measured_budget() {
        let mut coordinator = ResourceCoordinator::new(ResourcePolicy::Wait);
        let snapshot = ResourceSnapshot::known(64 * GB, 24 * GB, Some(8 * GB), Some(6 * GB));
        let first = coordinator
            .admit(&snapshot, request("qwen", 10, 4), 100)
            .unwrap();
        // The same free 6 GB VRAM cannot be promised twice.
        let blocked = coordinator
            .admit(&snapshot, request("qwen", 10, 4), 101)
            .unwrap_err();
        assert_eq!(
            blocked.block,
            ResourceBlock::InsufficientVram {
                needed_bytes: 8 * GB,
                available_bytes: 6 * GB,
                external_gpu_attribution_available: true,
            }
        );
        assert!(blocked.actions.contains(&ResourceAction::Wait));
        coordinator.release(first.id, 102);
        assert!(
            coordinator
                .admit(&snapshot, request("qwen", 10, 4), 103)
                .is_ok()
        );
    }

    #[test]
    fn two_incompatible_large_models_do_not_overcommit_ram() {
        let mut coordinator = ResourceCoordinator::new(ResourcePolicy::ReduceContext);
        let snapshot = ResourceSnapshot::known(64 * GB, 20 * GB, Some(8 * GB), Some(6 * GB));
        coordinator
            .admit(&snapshot, request("big-a", 14, 2), 1)
            .unwrap();
        let blocked = coordinator
            .admit(&snapshot, request("big-b", 10, 2), 2)
            .unwrap_err();
        assert!(matches!(
            blocked.block,
            ResourceBlock::InsufficientRam { .. }
        ));
        assert!(blocked.actions.contains(&ResourceAction::ReduceContext));
    }

    #[test]
    fn external_allocation_appearing_during_startup_blocks_the_recheck() {
        let mut coordinator = ResourceCoordinator::new(ResourcePolicy::Wait);
        let before = ResourceSnapshot::known(64 * GB, 30 * GB, Some(8 * GB), Some(7 * GB));
        let reservation = coordinator
            .admit(&before, request("qwen", 12, 6), 1)
            .unwrap();
        assert!(coordinator.recheck(reservation.id, &before).is_ok());
        // The owner starts another engine outside RCommander; measured free VRAM drops.
        let after = ResourceSnapshot::known(64 * GB, 28 * GB, Some(8 * GB), Some(GB));
        let blocked = coordinator.recheck(reservation.id, &after).unwrap_err();
        assert_eq!(
            blocked.block,
            ResourceBlock::PressureAppeared {
                reservation_id: reservation.id
            }
        );
        coordinator.cancel(reservation.id, 3);
        assert_eq!(coordinator.active().count(), 0);
        assert_eq!(coordinator.reserved_totals(), (0, 0));
    }

    #[test]
    fn a_cancelled_pending_reservation_frees_its_memory_and_is_terminal() {
        let mut coordinator = ResourceCoordinator::new(ResourcePolicy::Cancel);
        let snapshot = ResourceSnapshot::known(16 * GB, 8 * GB, Some(4 * GB), Some(4 * GB));
        let reservation = coordinator
            .admit(&snapshot, request("small", 4, 2), 1)
            .unwrap();
        assert!(coordinator.cancel(reservation.id, 2));
        assert!(
            !coordinator.release(reservation.id, 3),
            "terminal stays terminal"
        );
        let stored = coordinator
            .reservations()
            .iter()
            .find(|entry| entry.id == reservation.id)
            .unwrap();
        assert_eq!(stored.state, ReservationState::Cancelled);
        assert_eq!(stored.ended_at, Some(2));
        assert!(
            coordinator
                .admit(&snapshot, request("small", 4, 2), 4)
                .is_ok()
        );
    }

    #[test]
    fn missing_gpu_telemetry_is_unknown_not_zero_and_cpu_path_stays_available() {
        let coordinator = ResourceCoordinator::new(ResourcePolicy::UseCpuWhenSupported);
        let mut snapshot = ResourceSnapshot::known(64 * GB, 40 * GB, Some(8 * GB), Some(6 * GB));
        snapshot.vram_available_bytes = None;
        snapshot.vram_source = MemorySource::Unavailable("driver exposes no counters");
        let blocked = coordinator
            .check(&snapshot, &request("qwen", 12, 4))
            .unwrap_err();
        assert_eq!(
            blocked,
            ResourceBlock::GpuTelemetryUnavailable {
                needed_bytes: 4 * GB
            }
        );
        // A request that explicitly allows CPU (or a CPU-only request) is still planned against RAM.
        let cpu_request = ReservationRequest {
            estimated_vram_bytes: 0,
            ..request("qwen-cpu", 12, 0)
        };
        assert!(coordinator.check(&snapshot, &cpu_request).is_ok());
        let actions = coordinator.blocked(blocked).actions;
        assert!(actions.contains(&ResourceAction::UseCpu));
    }

    #[test]
    fn a_machine_without_a_dedicated_gpu_never_claims_vram_is_available() {
        let coordinator = ResourceCoordinator::new(ResourcePolicy::RequestOwner);
        let snapshot = ResourceSnapshot::without_gpu(32 * GB, 25 * GB);
        let blocked = coordinator
            .check(&snapshot, &request("qwen-gpu", 8, 4))
            .unwrap_err();
        assert_eq!(
            blocked,
            ResourceBlock::NoDedicatedGpu {
                needed_vram_bytes: 4 * GB,
                may_use_cpu: true,
            }
        );
    }

    #[test]
    fn an_engine_crash_or_interrupted_load_releases_reservations_on_recovery() {
        let mut coordinator = ResourceCoordinator::new(ResourcePolicy::Wait);
        let snapshot = ResourceSnapshot::known(32 * GB, 20 * GB, Some(8 * GB), Some(6 * GB));
        let crashed = coordinator
            .admit(&snapshot, request("crashed", 8, 4), 1)
            .unwrap();
        let interrupted = coordinator
            .admit(&snapshot, request("interrupted", 4, 1), 2)
            .unwrap();
        assert!(coordinator.release(crashed.id, 3));
        assert_eq!(coordinator.recover_after_interruption(4), 1);
        assert_eq!(coordinator.active().count(), 0);
        let interrupted = coordinator
            .reservations()
            .iter()
            .find(|entry| entry.id == interrupted.id)
            .unwrap();
        assert_eq!(interrupted.state, ReservationState::Recovered);
        assert_eq!(interrupted.ended_at, Some(4));
    }

    #[test]
    fn available_memory_becoming_sufficient_admits_the_waiting_request() {
        let coordinator = ResourceCoordinator::new(ResourcePolicy::Wait);
        let tight = ResourceSnapshot::known(16 * GB, 4 * GB, Some(4 * GB), Some(2 * GB));
        assert!(coordinator.check(&tight, &request("qwen", 8, 3)).is_err());
        let freed = ResourceSnapshot::known(16 * GB, 12 * GB, Some(4 * GB), Some(4 * GB));
        assert!(coordinator.check(&freed, &request("qwen", 8, 3)).is_ok());
    }

    #[test]
    fn rechecking_a_missing_or_terminal_reservation_never_reports_success() {
        let mut coordinator = ResourceCoordinator::new(ResourcePolicy::Wait);
        let snapshot = ResourceSnapshot::known(32 * GB, 16 * GB, Some(8 * GB), Some(6 * GB));
        let missing = coordinator.recheck(999, &snapshot).unwrap_err();
        assert_eq!(
            missing.block,
            ResourceBlock::ReservationMissing {
                reservation_id: 999
            }
        );
        let reservation = coordinator
            .admit(&snapshot, request("qwen", 4, 2), 1)
            .unwrap();
        assert!(coordinator.recheck(reservation.id, &snapshot).is_ok());
        assert!(coordinator.release(reservation.id, 2));
        let released = coordinator.recheck(reservation.id, &snapshot).unwrap_err();
        assert_eq!(
            released.block,
            ResourceBlock::ReservationMissing {
                reservation_id: reservation.id
            }
        );
    }

    #[test]
    fn system_available_memory_already_reflects_external_workloads() {
        let coordinator = ResourceCoordinator::new(ResourcePolicy::Wait);
        // 32 GB installed, but another application holds most of it.
        let pressure = ResourceSnapshot::known(32 * GB, 2 * GB, Some(8 * GB), Some(4 * GB));
        let blocked = coordinator
            .check(&pressure, &request("qwen", 8, 2))
            .unwrap_err();
        assert!(matches!(blocked, ResourceBlock::InsufficientRam { .. }));
    }
}
