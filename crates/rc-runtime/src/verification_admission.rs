//! Resource-aware admission for explicit inference verification (Milestone 2B.1).
//!
//! Verification uses the same process-local [`ResourceCoordinator`] as the desktop Guide. The
//! route is decided from the resolved model binding (never from the URL shape alone): metadata
//! checks reserve nothing, cloud inference keeps cloud permission/quota rules and reserves no
//! local memory, and local inference admits a measured, attributable reservation before the
//! worker starts. Waiting is data only: it holds no reservation, inference slot, ledger lock or
//! generation timeout until a fresh admission succeeds.

use crate::resource_coordination::{
    BlockedReservation, ReservationRequest, ResourceCoordinator, ResourceSnapshot,
};
use rc_core::hardware::{NeedBasis, estimated_need_bytes};
use rc_core::model_catalog::{ModelCatalog, ModelProfile};
use rc_core::providers;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// How an explicit verification reaches the model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerificationRoute {
    Metadata,
    LocalInference,
    CloudInference,
}

impl VerificationRoute {
    pub fn code(self) -> &'static str {
        match self {
            Self::Metadata => "metadata",
            Self::LocalInference => "local_inference",
            Self::CloudInference => "cloud_inference",
        }
    }
}

/// Classify the route from the existing resolved binding. A loopback endpoint can be a proxy to a
/// cloud model, so URL shape alone is never treated as proof of local computation.
pub fn classify_route(
    catalogue: &ModelCatalog,
    model_id: Option<&str>,
    generation: bool,
) -> Result<VerificationRoute, String> {
    if !generation {
        return Ok(VerificationRoute::Metadata);
    }
    let Some(model_id) = model_id else {
        return Err("an inference verification needs an explicit model".into());
    };
    let resolved = providers::resolve(catalogue, model_id).map_err(|error| error.to_string())?;
    Ok(if resolved.local {
        VerificationRoute::LocalInference
    } else {
        VerificationRoute::CloudInference
    })
}

/// Estimated single-request memory demand with explicit provenance. Unknown values stay `None`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceDemand {
    pub ram_bytes: Option<u64>,
    /// `Some(0)` only when no dedicated GPU was observed and the CPU path uses system RAM.
    pub vram_bytes: Option<u64>,
    pub context_tokens: Option<u64>,
    pub basis: NeedBasis,
    pub may_use_cpu: bool,
    pub provenance: Vec<&'static str>,
}

impl ResourceDemand {
    pub fn quantified(&self) -> bool {
        self.ram_bytes.is_some() && self.vram_bytes.is_some()
    }
}

/// Estimate the incremental demand of one bounded verification request using the shared
/// `rc-core` estimate (reported weights + configured context + the stated runtime allowance).
/// Nothing is inferred when the provider never reported a model size.
pub fn estimate_local_demand(
    profile: &ModelProfile,
    snapshot: &ResourceSnapshot,
) -> ResourceDemand {
    let weights_bytes = profile
        .observed
        .as_ref()
        .and_then(|observed| observed.size_bytes);
    let context_tokens = profile.effective_context_tokens();
    let need = estimated_need_bytes(weights_bytes, context_tokens);
    let mut provenance = Vec::new();
    if weights_bytes.is_some() {
        provenance.push("demand.weights: provider-reported model size");
    } else {
        provenance.push("demand.weights_unknown: no model size reported");
    }
    if context_tokens.is_some() {
        provenance.push("demand.context: configured/reported context window");
    } else {
        provenance.push("demand.context_unknown: floor estimate only");
    }
    provenance.push("demand.allowance: rc-core runtime allowance and per-token estimate");
    let (vram_bytes, may_use_cpu) =
        if snapshot.vram_total_bytes.is_none() && snapshot.gpu_name.is_none() {
            provenance.push("demand.no_dedicated_gpu: CPU path via system RAM only");
            (Some(0), true)
        } else if snapshot.vram_available_bytes.is_some() {
            provenance.push("demand.vram: conservative single-request need if placed in VRAM");
            (need.estimated_need_bytes, true)
        } else {
            provenance.push("demand.gpu_telemetry_unknown: VRAM demand not guessed");
            (None, true)
        };
    ResourceDemand {
        ram_bytes: need.estimated_need_bytes,
        vram_bytes,
        context_tokens,
        basis: need.basis,
        may_use_cpu,
        provenance,
    }
}

/// Owner-facing choices for an unavailable or unconfirmed resource. Defer is an explicit later
/// retry, never an automatic dispatch when capacity returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerificationChoice {
    Wait,
    Defer,
    Cancel,
}

impl VerificationChoice {
    pub const ALL: [VerificationChoice; 3] = [
        VerificationChoice::Wait,
        VerificationChoice::Defer,
        VerificationChoice::Cancel,
    ];

    pub fn code(self) -> &'static str {
        match self {
            Self::Wait => "wait",
            Self::Defer => "defer",
            Self::Cancel => "cancel",
        }
    }

    pub fn label_key(self) -> &'static str {
        match self {
            Self::Wait => "setup.verify.choice.wait",
            Self::Defer => "setup.verify.choice.defer",
            Self::Cancel => "setup.verify.choice.cancel",
        }
    }
}

/// Why local verification could not be admitted or could not start on its existing claim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VerificationAdmissionBlock {
    Resource(BlockedReservation),
    UnknownDemand { provenance: Vec<&'static str> },
    UnknownGpuTelemetry { provenance: Vec<&'static str> },
    MissingClaim { reservation_id: u64 },
    BusyInference,
}

impl VerificationAdmissionBlock {
    pub fn message_key(&self) -> &'static str {
        match self {
            Self::Resource(blocked) => blocked.message_key(),
            Self::UnknownDemand { .. } => "setup.verify.block.unknown_demand",
            Self::UnknownGpuTelemetry { .. } => "setup.verify.block.unknown_vram",
            Self::MissingClaim { .. } => "resources.block.reservation",
            Self::BusyInference => "setup.verify.block.busy_inference",
        }
    }

    /// Every blocked verification offers these three explicit owner choices.
    pub fn choices(&self) -> [VerificationChoice; 3] {
        VerificationChoice::ALL
    }
}

/// A live local-memory reservation owned by one verification worker. Dropping it releases the
/// reservation; UI cancellation cannot advertise capacity as free while the worker still holds it.
#[derive(Debug)]
pub struct ReservationLease {
    coordinator: Arc<Mutex<ResourceCoordinator>>,
    reservation_id: u64,
    released: bool,
}

impl ReservationLease {
    pub fn id(&self) -> u64 {
        self.reservation_id
    }

    pub fn recheck(&self, snapshot: &ResourceSnapshot) -> Result<(), BlockedReservation> {
        let coordinator = self
            .coordinator
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        coordinator.recheck(self.reservation_id, snapshot)
    }

    /// Recheck immediately before dispatch; a missing, released or pressured claim cannot start.
    pub fn recheck_before_dispatch(
        self,
        snapshot: &ResourceSnapshot,
    ) -> Result<Self, (VerificationAdmissionBlock, Self)> {
        match self.recheck(snapshot) {
            Ok(()) => Ok(self),
            Err(blocked) => {
                let block = match blocked.block {
                    crate::resource_coordination::ResourceBlock::ReservationMissing {
                        reservation_id,
                    } => VerificationAdmissionBlock::MissingClaim { reservation_id },
                    _ => VerificationAdmissionBlock::Resource(blocked),
                };
                Err((block, self))
            }
        }
    }

    pub fn release(mut self, now_secs: u64) {
        self.finish(now_secs);
    }

    fn finish(&mut self, now_secs: u64) {
        if self.released {
            return;
        }
        let mut coordinator = self
            .coordinator
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = coordinator.release(self.reservation_id, now_secs);
        self.released = true;
    }
}

impl Drop for ReservationLease {
    fn drop(&mut self) {
        self.finish(unix_now());
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// The result of trying to reserve physical resources for a local verification.
pub enum LocalAdmission {
    Admitted(ReservationLease),
    Blocked {
        block: VerificationAdmissionBlock,
        demand: ResourceDemand,
    },
}

pub fn base_reservation_request(
    connection_id: &str,
    provider: &str,
    engine: &str,
    model: &str,
    attempt_id: u64,
    demand: &ResourceDemand,
) -> ReservationRequest {
    ReservationRequest {
        owner: "owner".into(),
        agent: None,
        workload_id: Some(format!("verification-attempt-{attempt_id}")),
        provider: provider.to_string(),
        engine: engine.to_string(),
        model: format!("{connection_id}:{model}"),
        gpu_device: None,
        estimated_ram_bytes: demand.ram_bytes.unwrap_or(0),
        estimated_vram_bytes: demand.vram_bytes.unwrap_or(0),
        context_tokens: demand.context_tokens,
        may_use_cpu: demand.may_use_cpu,
    }
}

/// Admit one local verification against the shared coordinator. Unknown demand or telemetry
/// never turns into a silent zero reservation.
pub fn admit_local(
    coordinator: &Arc<Mutex<ResourceCoordinator>>,
    snapshot: &ResourceSnapshot,
    demand: ResourceDemand,
    mut request: ReservationRequest,
    now_secs: u64,
) -> LocalAdmission {
    if demand.ram_bytes.is_none() {
        return LocalAdmission::Blocked {
            block: VerificationAdmissionBlock::UnknownDemand {
                provenance: demand.provenance.clone(),
            },
            demand,
        };
    }
    if demand.vram_bytes.is_none() {
        return LocalAdmission::Blocked {
            block: VerificationAdmissionBlock::UnknownGpuTelemetry {
                provenance: demand.provenance.clone(),
            },
            demand,
        };
    }
    request.estimated_ram_bytes = demand.ram_bytes.unwrap_or(0);
    request.estimated_vram_bytes = demand.vram_bytes.unwrap_or(0);
    request.context_tokens = demand.context_tokens;
    request.may_use_cpu = demand.may_use_cpu;
    let mut guard = coordinator
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match guard.admit(snapshot, request, now_secs) {
        Ok(reservation) => LocalAdmission::Admitted(ReservationLease {
            coordinator: Arc::clone(coordinator),
            reservation_id: reservation.id,
            released: false,
        }),
        Err(blocked) => LocalAdmission::Blocked {
            block: VerificationAdmissionBlock::Resource(blocked),
            demand,
        },
    }
}

/// Bounded wait policy. Waiting holds only this data; it never starts a generation timeout or
/// reserves memory/slot until wake admission succeeds.
pub const VERIFICATION_WAIT_DEADLINE_SECONDS: u64 = 120;
pub const VERIFICATION_WAIT_BACKOFF_SECONDS: [u64; 5] = [1, 2, 4, 5, 5];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerificationWait {
    pub attempt_id: u64,
    pub deadline_at: u64,
    pub next_check_at: u64,
    pub backoff_step: usize,
    pub demand: ResourceDemand,
}

impl VerificationWait {
    pub fn new(attempt_id: u64, now_secs: u64, demand: ResourceDemand) -> Self {
        Self {
            attempt_id,
            deadline_at: now_secs.saturating_add(VERIFICATION_WAIT_DEADLINE_SECONDS),
            next_check_at: now_secs,
            backoff_step: 0,
            demand,
        }
    }

    pub fn due(&self, now_secs: u64) -> bool {
        now_secs >= self.next_check_at
    }

    pub fn expired(&self, now_secs: u64) -> bool {
        now_secs >= self.deadline_at
    }

    /// Advance after a still-blocked deterministic recheck. Returns false when expired.
    pub fn reschedule(&mut self, now_secs: u64) -> bool {
        if self.expired(now_secs) {
            return false;
        }
        let step = VERIFICATION_WAIT_BACKOFF_SECONDS[self
            .backoff_step
            .min(VERIFICATION_WAIT_BACKOFF_SECONDS.len() - 1)];
        self.backoff_step = self.backoff_step.saturating_add(1);
        self.next_check_at = now_secs.saturating_add(step).min(self.deadline_at);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resource_coordination::{ResourceAction, ResourcePolicy};
    use rc_core::locality::OwnerLocality;
    use rc_core::model_catalog::{Capability, ModelProfile, ObservedMetadata};
    use rc_core::providers::{ProviderConnection, ProviderKind};
    use std::collections::BTreeSet;
    use std::num::NonZeroU64;

    const GB: u64 = 1_073_741_824;

    fn coordinator() -> Arc<Mutex<ResourceCoordinator>> {
        Arc::new(Mutex::new(ResourceCoordinator::new(ResourcePolicy::Wait)))
    }

    fn catalogue(model_id: &str, provider_model: &str) -> ModelCatalog {
        ModelCatalog {
            connections: vec![ProviderConnection {
                id: "local".into(),
                kind: ProviderKind::Ollama,
                base_url: "http://127.0.0.1:11434".into(),
                ..ProviderConnection::default()
            }],
            models: vec![ModelProfile {
                id: model_id.into(),
                connection_id: "local".into(),
                model_id: provider_model.into(),
                enabled: true,
                context_tokens: Some(8192),
                capabilities: [Capability::Text].into_iter().collect(),
                observed: Some(ObservedMetadata {
                    observed_at: 10,
                    capabilities: BTreeSet::new(),
                    unmapped: BTreeSet::new(),
                    parameters: Some("7B".into()),
                    size_bytes: Some(4 * GB),
                    context_tokens: NonZeroU64::new(8192),
                    digest: None,
                }),
                ..ModelProfile::default()
            }],
            ..ModelCatalog::default()
        }
    }

    #[test]
    fn route_comes_from_effective_binding_and_loopback_cloud_keeps_cloud_policy() {
        let model = catalogue("local:qwen", "qwen");
        assert_eq!(
            classify_route(&model, Some("local:qwen"), false).unwrap(),
            VerificationRoute::Metadata
        );
        assert_eq!(
            classify_route(&model, Some("local:qwen"), true).unwrap(),
            VerificationRoute::LocalInference
        );
        // Same loopback URL, provider-declared cloud model marker -> cloud route.
        assert!(classify_route(&model, Some("local:qwen:cloud"), true).is_err());
        let mut cloud_model = model.clone();
        cloud_model.models[0].id = "local:qwen:cloud".into();
        cloud_model.models[0].model_id = "qwen:cloud".into();
        assert_eq!(
            classify_route(&cloud_model, Some("local:qwen:cloud"), true).unwrap(),
            VerificationRoute::CloudInference
        );
        // The route stays cloud even when an owner tries to claim it is local.
        cloud_model.models[0].locality_override = Some(OwnerLocality::OnDevice);
        assert_eq!(
            classify_route(&cloud_model, Some("local:qwen:cloud"), true).unwrap(),
            VerificationRoute::CloudInference
        );
    }

    #[test]
    fn local_admission_reserves_once_and_rechecks_pressure_and_released_claims() {
        let model = catalogue("local:qwen", "qwen");
        let profile = &model.models[0];
        let snapshot = ResourceSnapshot::known(64 * GB, 32 * GB, Some(8 * GB), Some(6 * GB));
        let demand = estimate_local_demand(profile, &snapshot);
        assert!(demand.quantified());
        assert_eq!(demand.ram_bytes, demand.vram_bytes);
        let coordinator = coordinator();
        let request = base_reservation_request("local", "ollama", "ollama", "qwen", 7, &demand);
        let lease = match admit_local(&coordinator, &snapshot, demand, request, 100) {
            LocalAdmission::Admitted(lease) => lease,
            _ => panic!("fixture demand should fit"),
        };
        assert_eq!(coordinator.lock().unwrap().active().count(), 1);
        let pressure = ResourceSnapshot::known(64 * GB, 32 * GB, Some(8 * GB), Some(GB));
        let (block, lease) = lease.recheck_before_dispatch(&pressure).unwrap_err();
        assert_eq!(block.message_key(), "resources.block.pressure");
        lease.release(101);
        assert_eq!(coordinator.lock().unwrap().active().count(), 0);
        // A released claim cannot start later work.
        let snapshot = ResourceSnapshot::known(64 * GB, 32 * GB, Some(8 * GB), Some(6 * GB));
        let demand = estimate_local_demand(profile, &snapshot);
        let request = base_reservation_request("local", "ollama", "ollama", "qwen", 8, &demand);
        let lease = match admit_local(&coordinator, &snapshot, demand, request, 102) {
            LocalAdmission::Admitted(lease) => lease,
            _ => panic!("second fit"),
        };
        let id = lease.id();
        lease.release(103);
        let coordinator2 = Arc::clone(&coordinator);
        let released = coordinator2
            .lock()
            .unwrap()
            .recheck(id, &snapshot)
            .unwrap_err();
        assert_eq!(
            released.block,
            crate::resource_coordination::ResourceBlock::ReservationMissing { reservation_id: id }
        );
    }

    #[test]
    fn recheck_before_dispatch_rejects_an_externally_released_claim_as_missing() {
        let model = catalogue("local:qwen", "qwen");
        let snapshot = ResourceSnapshot::known(64 * GB, 32 * GB, Some(8 * GB), Some(6 * GB));
        let demand = estimate_local_demand(&model.models[0], &snapshot);
        let coordinator = coordinator();
        let request = base_reservation_request("local", "ollama", "ollama", "qwen", 21, &demand);
        let lease = match admit_local(&coordinator, &snapshot, demand, request, 200) {
            LocalAdmission::Admitted(lease) => lease,
            _ => panic!("fixture fits"),
        };
        let id = lease.id();
        {
            let mut guard = coordinator.lock().unwrap();
            assert!(guard.release(id, 201));
        }
        let (block, lease) = lease.recheck_before_dispatch(&snapshot).unwrap_err();
        assert_eq!(block.message_key(), "resources.block.reservation");
        assert!(matches!(
            block,
            VerificationAdmissionBlock::MissingClaim { reservation_id } if reservation_id == id
        ));
        drop(lease);
        assert_eq!(coordinator.lock().unwrap().active().count(), 0);
        assert!(!coordinator.lock().unwrap().release(id, 202));
    }

    #[test]
    fn competing_reservation_blocks_until_released_and_busy_actions_offer_wait_defer_cancel() {
        let model = catalogue("local:qwen", "qwen");
        let snapshot = ResourceSnapshot::known(64 * GB, 32 * GB, Some(8 * GB), Some(6 * GB));
        let demand = estimate_local_demand(&model.models[0], &snapshot);
        let coordinator = coordinator();
        let competitor = coordinator
            .lock()
            .unwrap()
            .admit(
                &snapshot,
                ReservationRequest {
                    owner: "owner".into(),
                    agent: None,
                    workload_id: Some("chat".into()),
                    provider: "ollama".into(),
                    engine: "ollama".into(),
                    model: "other".into(),
                    gpu_device: None,
                    estimated_ram_bytes: 4 * GB,
                    estimated_vram_bytes: 5 * GB,
                    context_tokens: Some(8192),
                    may_use_cpu: true,
                },
                100,
            )
            .unwrap();
        let request = base_reservation_request("local", "ollama", "ollama", "qwen", 9, &demand);
        let blocked = match admit_local(&coordinator, &snapshot, demand.clone(), request, 101) {
            LocalAdmission::Blocked { block, .. } => block,
            _ => panic!("competing reservation must block"),
        };
        assert_eq!(blocked.choices(), VerificationChoice::ALL);
        match &blocked {
            VerificationAdmissionBlock::Resource(blocked) => {
                assert!(blocked.actions.contains(&ResourceAction::Wait));
                assert!(matches!(
                    blocked.block,
                    crate::resource_coordination::ResourceBlock::InsufficientVram { .. }
                ));
            }
            other => panic!("expected resource block, got {other:?}"),
        }
        let mut coordinator_guard = coordinator.lock().unwrap();
        coordinator_guard.release(competitor.id, 102);
        drop(coordinator_guard);
        let request = base_reservation_request("local", "ollama", "ollama", "qwen", 9, &demand);
        let lease = match admit_local(&coordinator, &snapshot, demand, request, 103) {
            LocalAdmission::Admitted(lease) => lease,
            _ => panic!("capacity returned"),
        };
        lease.release(104);
    }

    #[test]
    fn unknown_demand_and_unknown_vram_telemetry_are_reported_separately_never_zeroed() {
        let snapshot = ResourceSnapshot::known(64 * GB, 32 * GB, Some(8 * GB), Some(6 * GB));
        let mut profile = catalogue("local:manual", "manual").models[0].clone();
        profile.observed = None;
        let unknown_demand = estimate_local_demand(&profile, &snapshot);
        assert!(unknown_demand.ram_bytes.is_none());
        assert!(unknown_demand.vram_bytes.is_none());
        let coordinator = coordinator();
        let request =
            base_reservation_request("local", "ollama", "ollama", "manual", 10, &unknown_demand);
        match admit_local(&coordinator, &snapshot, unknown_demand, request, 100) {
            LocalAdmission::Blocked { block, .. } => {
                assert_eq!(block.message_key(), "setup.verify.block.unknown_demand");
            }
            _ => panic!("unknown demand must not be admitted"),
        }

        let profile = catalogue("local:qwen", "qwen").models.remove(0);
        let no_telemetry = ResourceSnapshot::known(64 * GB, 32 * GB, Some(8 * GB), None);
        let demand = estimate_local_demand(&profile, &no_telemetry);
        assert!(demand.ram_bytes.is_some());
        assert!(demand.vram_bytes.is_none());
        assert!(
            demand
                .provenance
                .iter()
                .any(|line| line.contains("telemetry_unknown"))
        );
        let request = base_reservation_request("local", "ollama", "ollama", "qwen", 11, &demand);
        match admit_local(&coordinator, &no_telemetry, demand, request, 101) {
            LocalAdmission::Blocked { block, .. } => {
                assert_eq!(block.message_key(), "setup.verify.block.unknown_vram");
            }
            _ => panic!("unknown VRAM telemetry must not be silently zero"),
        }
        assert_eq!(coordinator.lock().unwrap().active().count(), 0);

        // No dedicated GPU keeps an explicit CPU/RAM-only demand.
        let cpu_only = ResourceSnapshot::without_gpu(64 * GB, 32 * GB);
        let demand = estimate_local_demand(&profile, &cpu_only);
        assert_eq!(demand.vram_bytes, Some(0));
        assert!(demand.may_use_cpu);
        assert!(
            demand
                .provenance
                .iter()
                .any(|line| line.contains("no_dedicated_gpu"))
        );
    }

    #[test]
    fn waiting_is_data_only_with_backoff_deadline_and_no_reservation() {
        let model = catalogue("local:qwen", "qwen");
        let snapshot = ResourceSnapshot::known(64 * GB, 32 * GB, Some(8 * GB), Some(6 * GB));
        let demand = estimate_local_demand(&model.models[0], &snapshot);
        let coordinator = coordinator();
        let mut wait = VerificationWait::new(12, 1_000, demand);
        assert!(wait.due(1_000));
        assert!(!wait.expired(1_000));
        assert_eq!(coordinator.lock().unwrap().active().count(), 0);
        assert!(wait.reschedule(1_000));
        assert_eq!(wait.next_check_at, 1_001);
        assert!(!wait.due(1_000));
        assert!(wait.due(1_001));
        assert!(wait.reschedule(1_001));
        assert_eq!(wait.next_check_at, 1_003);
        assert!(!wait.expired(wait.deadline_at - 1));
        assert!(wait.expired(wait.deadline_at));
        assert!(!wait.reschedule(wait.deadline_at));
        assert_eq!(coordinator.lock().unwrap().active().count(), 0);
    }
}
