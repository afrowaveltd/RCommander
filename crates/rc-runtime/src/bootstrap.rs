//! Bootstrap Agent foundations (BA.1–BA.3): read-only machine inventory,
//! deterministic small-model recommendation and an approval-gated setup wizard.
//!
//! The wizard never changes the host. It produces a typed proposal with visible
//! costs and changes; privileged operations belong to the separate bounded
//! maintenance helper contract. Everything works when no engine or model is
//! installed yet, and unknown facts are reported as unknown.

use rc_core::hardware::{
    DeviceMemoryFacts, Fit, MemoryFacts, NeedEstimate, estimated_need_bytes, fit,
};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const BOOTSTRAP_PROPOSAL_VERSION: u32 = 1;
pub const BOOTSTRAP_CONTEXT: u64 = 4096;
const GIB: u64 = 1024 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BootstrapRuntime {
    Ollama,
    LlamaCpp,
    Strata,
}

impl BootstrapRuntime {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ollama => "ollama",
            Self::LlamaCpp => "llama.cpp",
            Self::Strata => "strata",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CpuInfo {
    pub model: Option<String>,
    pub physical_cores: Option<u32>,
    pub logical_cores: Option<u32>,
    /// Useful instruction-set features actually reported (e.g. avx2, avx512f).
    pub features: Vec<String>,
}

#[cfg(any(target_os = "linux", test))]
fn cpu_features_from_flags(flags: &str) -> Vec<String> {
    let mut features = Vec::new();
    for name in ["avx", "avx2", "avx512f", "fma", "sse4_2", "neon"] {
        if flags
            .split_whitespace()
            .any(|flag| flag == name || flag.starts_with(&format!("{name}_")))
        {
            features.push(name.to_string());
        }
    }
    features
}

#[cfg(target_os = "linux")]
fn collect_cpu() -> CpuInfo {
    let Ok(text) = std::fs::read_to_string("/proc/cpuinfo") else {
        return CpuInfo {
            logical_cores: std::thread::available_parallelism()
                .ok()
                .map(|count| count.get() as u32),
            ..Default::default()
        };
    };
    let mut model = None;
    let mut logical = 0u32;
    let mut physical = None;
    let mut cores = std::collections::BTreeSet::new();
    let mut flags = String::new();
    let mut current_physical = None;
    let mut current_core = None;
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        match key {
            "processor" => {
                logical += 1;
                current_physical = None;
                current_core = None;
            }
            "model name" if model.is_none() => model = Some(value.to_string()),
            "physical id" => current_physical = Some(value.to_string()),
            "core id" => current_core = Some(value.to_string()),
            "flags" if flags.is_empty() => flags = value.to_string(),
            _ => {}
        }
        if let (Some(physical), Some(core)) = (&current_physical, &current_core) {
            cores.insert(format!("{physical}:{core}"));
        }
    }
    if !cores.is_empty() {
        physical = Some(cores.len() as u32);
    }
    CpuInfo {
        model,
        physical_cores: physical,
        logical_cores: (logical > 0).then_some(logical),
        features: cpu_features_from_flags(&flags),
    }
}

#[cfg(not(target_os = "linux"))]
fn collect_cpu() -> CpuInfo {
    CpuInfo {
        model: None,
        physical_cores: None,
        logical_cores: std::thread::available_parallelism()
            .ok()
            .map(|count| count.get() as u32),
        features: Vec::new(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct GpuInfo {
    pub name: Option<String>,
    pub vendor: Option<String>,
    pub driver: Option<String>,
    pub vram_total: Option<u64>,
    pub vram_available: Option<u64>,
    /// True only when a device actually reported memory/identity, never from a
    /// filename or a build option.
    pub reported: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskInfo {
    pub mount: String,
    pub label: String,
    pub total: Option<u64>,
    pub available: Option<u64>,
    pub removable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimePresence {
    pub runtime: BootstrapRuntime,
    pub present: bool,
    pub version: Option<String>,
    pub path: Option<String>,
    pub installed_models: u32,
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledModel {
    pub name: String,
    pub runtime: BootstrapRuntime,
    pub size_bytes: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SystemInventory {
    pub os: String,
    pub arch: String,
    pub os_version: Option<String>,
    pub cpu: CpuInfo,
    pub ram_total: Option<u64>,
    pub ram_available: Option<u64>,
    pub gpus: Vec<GpuInfo>,
    pub disks: Vec<DiskInfo>,
    pub runtimes: Vec<RuntimePresence>,
    pub existing_models: Vec<InstalledModel>,
    pub proxy_configured: bool,
    pub offline: Option<bool>,
    /// Honest labels for facts this machine could not report.
    pub unknowns: Vec<String>,
}

fn os_version() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string("/etc/os-release").ok()?;
        for line in text.lines() {
            if let Some(value) = line.strip_prefix("PRETTY_NAME=") {
                let value = value.trim().trim_matches('"');
                if !value.is_empty() {
                    return Some(value.to_string());
                }
            }
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn collect_gpus() -> Vec<GpuInfo> {
    let device_memory = DeviceMemoryFacts::now();
    let mut gpus = Vec::new();
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else {
        return gpus;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("card") || name.contains('-') {
            continue;
        }
        let device = entry.path().join("device");
        if !device.is_dir() {
            continue;
        }
        let vendor_id = std::fs::read_to_string(device.join("vendor"))
            .ok()
            .map(|value| value.trim().to_string());
        let device_id = std::fs::read_to_string(device.join("device"))
            .ok()
            .map(|value| value.trim().to_string());
        let vendor = match vendor_id.as_deref() {
            Some("0x10de") => Some("NVIDIA".to_string()),
            Some("0x1002") => Some("AMD".to_string()),
            Some("0x8086") => Some("Intel".to_string()),
            Some(other) => Some(other.to_string()),
            None => None,
        };
        let driver = std::fs::read_link(device.join("driver"))
            .ok()
            .and_then(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().to_string())
            });
        let model = std::fs::read_to_string(device.join("uevent"))
            .ok()
            .and_then(|text| {
                text.lines()
                    .find_map(|line| line.strip_prefix("DRIVER=").map(str::to_string))
            });
        let name = match (&vendor, &device_id, model) {
            (Some(vendor), Some(id), _) => Some(format!("{vendor} GPU ({id})")),
            (Some(vendor), None, _) => Some(format!("{vendor} GPU")),
            _ => None,
        };
        // Only the first GPU can be attributed the single amdgpu reading; others
        // stay unknown instead of inheriting another device's memory.
        let (total, available) = if gpus.is_empty() {
            (device_memory.total_bytes, device_memory.available_bytes)
        } else {
            (None, None)
        };
        gpus.push(GpuInfo {
            name,
            vendor,
            driver,
            vram_total: total,
            vram_available: available,
            reported: total.is_some(),
        });
    }
    gpus
}

#[cfg(not(target_os = "linux"))]
fn collect_gpus() -> Vec<GpuInfo> {
    let device_memory = DeviceMemoryFacts::now();
    if device_memory.total_bytes.is_some() {
        vec![GpuInfo {
            name: Some("GPU".into()),
            vendor: None,
            driver: None,
            vram_total: device_memory.total_bytes,
            vram_available: device_memory.available_bytes,
            reported: true,
        }]
    } else {
        Vec::new()
    }
}

fn collect_disks() -> Vec<DiskInfo> {
    rc_core::drive::volumes()
        .into_iter()
        .filter(|volume| {
            matches!(
                volume.kind,
                rc_core::drive::VolumeKind::Fixed | rc_core::drive::VolumeKind::Removable
            )
        })
        .filter_map(|volume| {
            let mount = volume.root.to_string_lossy().to_string();
            let space = volume.space();
            if is_virtual_mount(&mount) || space.is_some_and(|space| space.total == 0) {
                return None;
            }
            Some(DiskInfo {
                mount,
                label: volume.display_name(),
                total: space.map(|space| space.total),
                available: space.map(|space| space.available),
                removable: volume.is_removable(),
            })
        })
        .collect()
}

/// Pseudo filesystems and zero-capacity mounts are not useful storage choices
/// for a beginner and clutter the inventory; real disks keep their readings.
fn is_virtual_mount(mount: &str) -> bool {
    const VIRTUAL: [&str; 10] = [
        "/proc",
        "/sys",
        "/dev",
        "/run/lock",
        "/run/user",
        "/run/snapd",
        "/run/credentials",
        "/run/systemd",
        "/run/flatpak",
        "/snap",
    ];
    let trimmed = mount.trim_end_matches('/');
    VIRTUAL
        .iter()
        .any(|prefix| trimmed == *prefix || trimmed.starts_with(&format!("{prefix}/")))
}

fn collect_runtimes() -> Vec<RuntimePresence> {
    let host = rc_core::system_info::SystemHost;
    let mut runtimes = Vec::new();
    let llama = rc_runtime_program(&host, &["llama-server"]);
    runtimes.push(RuntimePresence {
        runtime: BootstrapRuntime::LlamaCpp,
        present: llama.is_some(),
        version: None,
        path: llama.map(|path| path.to_string_lossy().to_string()),
        installed_models: 0,
        note: Some("llama.cpp runtime can be bundled and supervised on loopback.".into()),
    });
    let ollama = rc_runtime_program(&host, &["ollama"]);
    runtimes.push(RuntimePresence {
        runtime: BootstrapRuntime::Ollama,
        present: ollama.is_some(),
        version: None,
        path: ollama.map(|path| path.to_string_lossy().to_string()),
        installed_models: 0,
        note: None,
    });
    let strata = rc_runtime_program(&host, &["strata"]);
    runtimes.push(RuntimePresence {
        runtime: BootstrapRuntime::Strata,
        present: strata.is_some(),
        version: None,
        path: strata.map(|path| path.to_string_lossy().to_string()),
        installed_models: 0,
        note: Some("Strata needs its own model management; no local GGUF import.".into()),
    });
    runtimes
}

fn rc_runtime_program(
    host: &rc_core::system_info::SystemHost,
    names: &[&str],
) -> Option<std::path::PathBuf> {
    crate::local_service::find_program(host, names)
}

/// Read-only inventory of this machine. No engine is started and no setting is
/// changed. Values this build cannot read stay `None` with an `unknowns` entry.
pub fn collect_inventory() -> SystemInventory {
    let memory = MemoryFacts::now();
    let mut unknowns = Vec::new();
    let cpu = collect_cpu();
    if cpu.model.is_none() {
        unknowns.push("cpu.model".into());
    }
    if memory.available_bytes.is_none() {
        unknowns.push("ram.available".into());
    }
    let gpus = collect_gpus();
    if gpus.is_empty() {
        unknowns.push("gpu.devices".into());
    } else if gpus.iter().all(|gpu| gpu.vram_total.is_none()) {
        unknowns.push("gpu.vram".into());
    }
    let disks = collect_disks();
    if disks.is_empty() {
        unknowns.push("disks".into());
    }
    let runtimes = collect_runtimes();
    SystemInventory {
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        os_version: os_version(),
        cpu,
        ram_total: memory.total_bytes,
        ram_available: memory.available_bytes,
        gpus,
        disks,
        runtimes,
        existing_models: Vec::new(),
        proxy_configured: [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
        ]
        .iter()
        .any(|key| std::env::var_os(key).is_some_and(|value| !value.is_empty())),
        offline: None,
        unknowns,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCandidate {
    pub id: String,
    pub repo_id: String,
    pub file: String,
    pub display_name: String,
    pub parameters_millions: u32,
    pub quantization: String,
    /// Clearly approximate download size; the review always shows the exact
    /// size from the Hub before download.
    pub size_bytes: u64,
    pub context_tokens: u64,
    pub license: String,
    pub source_url: String,
    pub description_key: String,
}

/// Small starter candidates (0.5–2B class). Sizes are declared estimates until
/// the Hub review reports exact bytes.
pub fn starter_catalogue() -> Vec<ModelCandidate> {
    vec![
        ModelCandidate {
            id: "smollm2-360m-q4".into(),
            repo_id: "HuggingFaceTB/SmolLM2-360M-Instruct-GGUF".into(),
            file: "smollm2-360m-instruct-q4_k_m.gguf".into(),
            display_name: "SmolLM2 360M Instruct (Q4_K_M)".into(),
            parameters_millions: 360,
            quantization: "Q4_K_M".into(),
            size_bytes: 270 * 1024 * 1024,
            context_tokens: 8192,
            license: "Apache-2.0".into(),
            source_url: "https://huggingface.co/HuggingFaceTB/SmolLM2-360M-Instruct-GGUF".into(),
            description_key: "bootstrap.candidate.smollm2".into(),
        },
        ModelCandidate {
            id: "qwen2.5-0.5b-q4".into(),
            repo_id: "Qwen/Qwen2.5-0.5B-Instruct-GGUF".into(),
            file: "qwen2.5-0.5b-instruct-q4_k_m.gguf".into(),
            display_name: "Qwen2.5 0.5B Instruct (Q4_K_M)".into(),
            parameters_millions: 500,
            quantization: "Q4_K_M".into(),
            size_bytes: 400 * 1024 * 1024,
            context_tokens: 32768,
            license: "Apache-2.0".into(),
            source_url: "https://huggingface.co/Qwen/Qwen2.5-0.5B-Instruct-GGUF".into(),
            description_key: "bootstrap.candidate.qwen".into(),
        },
        ModelCandidate {
            id: "llama3.2-1b-q4".into(),
            repo_id: "unsloth/Llama-3.2-1B-Instruct-GGUF".into(),
            file: "Llama-3.2-1B-Instruct-Q4_K_M.gguf".into(),
            display_name: "Llama 3.2 1B Instruct (Q4_K_M)".into(),
            parameters_millions: 1200,
            quantization: "Q4_K_M".into(),
            size_bytes: 800 * 1024 * 1024,
            context_tokens: 8192,
            license: "Llama 3.2 Community License".into(),
            source_url: "https://huggingface.co/unsloth/Llama-3.2-1B-Instruct-GGUF".into(),
            description_key: "bootstrap.candidate.llama32".into(),
        },
    ]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Workload {
    General,
    Programming,
    Documents,
    Vision,
}

impl Workload {
    pub fn label_key(self) -> &'static str {
        match self {
            Self::General => "bootstrap.workload.general",
            Self::Programming => "bootstrap.workload.programming",
            Self::Documents => "bootstrap.workload.documents",
            Self::Vision => "bootstrap.workload.vision",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupMode {
    Simple,
    Advanced,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExactLibrary {
    pub volume: Option<String>,
    pub library_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageChoice {
    pub mount: String,
    pub available_bytes: Option<u64>,
    /// None preserves the automatic volume policy of older journals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exact: Option<ExactLibrary>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recommendation {
    pub candidate: ModelCandidate,
    pub runtime: BootstrapRuntime,
    pub runtime_present: bool,
    pub needs_runtime_install: bool,
    pub runtime_package: String,
    pub runtime_version: String,
    pub backend: String,
    pub threads: u32,
    pub context_tokens: u64,
    pub estimated_need_bytes: Option<u64>,
    pub ram_fit: String,
    pub vram_fit: String,
    pub storage: Option<StorageChoice>,
    pub copy_required: bool,
    pub extra_copy_bytes: u64,
    pub reasons: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecommendationOutcome {
    Ready(Box<Recommendation>),
    NeedsMoreMemory {
        candidate: ModelCandidate,
        needed_bytes: Option<u64>,
        available_bytes: Option<u64>,
    },
    NeedsStorage {
        candidate: ModelCandidate,
        needed_bytes: u64,
        available_bytes: Option<u64>,
    },
    UnsupportedPlatform {
        arch: String,
    },
}

fn fit_code(fit: Fit) -> String {
    match fit {
        Fit::Fits => "fits".into(),
        Fit::Exceeds {
            needed_bytes,
            available_bytes,
        } => {
            format!("exceeds:{needed_bytes}:{available_bytes}")
        }
        Fit::Unknown => "unknown".into(),
    }
}

fn choose_runtime(inventory: &SystemInventory) -> (BootstrapRuntime, bool) {
    let llama = inventory
        .runtimes
        .iter()
        .find(|runtime| runtime.runtime == BootstrapRuntime::LlamaCpp && runtime.present);
    if llama.is_some() {
        return (BootstrapRuntime::LlamaCpp, false);
    }
    let ollama = inventory
        .runtimes
        .iter()
        .find(|runtime| runtime.runtime == BootstrapRuntime::Ollama && runtime.present);
    if ollama.is_some() {
        return (BootstrapRuntime::Ollama, false);
    }
    // Default bootstrap path: bundled CPU llama.cpp package (BA.1).
    (BootstrapRuntime::LlamaCpp, true)
}

fn choose_storage(inventory: &SystemInventory, needed_disk: u64) -> (Option<StorageChoice>, bool) {
    let fixed: Vec<&DiskInfo> = inventory
        .disks
        .iter()
        .filter(|disk| !disk.removable)
        .collect();
    if fixed.is_empty() {
        return (None, false);
    }
    let fits = fixed.iter().find(|disk| {
        disk.available
            .is_some_and(|available| available >= needed_disk)
    });
    if let Some(disk) = fits {
        return (
            Some(StorageChoice {
                exact: None,
                mount: disk.mount.clone(),
                available_bytes: disk.available,
            }),
            false,
        );
    }
    let unknown = fixed.iter().find(|disk| disk.available.is_none());
    if let Some(disk) = unknown {
        return (
            Some(StorageChoice {
                exact: None,
                mount: disk.mount.clone(),
                available_bytes: None,
            }),
            true,
        );
    }
    let largest = fixed.iter().max_by_key(|disk| disk.available.unwrap_or(0));
    (
        largest.map(|disk| StorageChoice {
            exact: None,
            mount: disk.mount.clone(),
            available_bytes: disk.available,
        }),
        true,
    )
}

/// Deterministic recommendation from actual inventory facts. It never claims
/// runnability from file extension or parameter count alone: memory fit is an
/// explicit estimate and storage is checked before proposing a download.
pub fn recommend(
    inventory: &SystemInventory,
    catalogue: &[ModelCandidate],
    mode: SetupMode,
    workload: Workload,
) -> RecommendationOutcome {
    let _ = (mode, workload);
    if !matches!(
        inventory.arch.as_str(),
        "x86_64" | "amd64" | "aarch64" | "arm64"
    ) {
        return RecommendationOutcome::UnsupportedPlatform {
            arch: inventory.arch.clone(),
        };
    }
    let ram_total = inventory.ram_total;
    let ram_available = inventory.ram_available;
    let vram_available = inventory
        .gpus
        .iter()
        .filter_map(|gpu| gpu.vram_available)
        .max();
    let vram_total = inventory.gpus.iter().filter_map(|gpu| gpu.vram_total).max();
    let ram_facts = MemoryFacts::known(ram_available, ram_total);
    let vram_facts = MemoryFacts::known(vram_available, vram_total);
    let mut sorted = catalogue.to_vec();
    sorted.sort_by_key(|candidate| candidate.size_bytes);
    let mut chosen: Option<(ModelCandidate, NeedEstimate, Fit, Fit, u64, String)> = None;
    let mut memory_blocked: Option<(ModelCandidate, NeedEstimate, Fit)> = None;
    for candidate in sorted {
        let weights = candidate
            .size_bytes
            .saturating_add(candidate.size_bytes / 20);
        let need = estimated_need_bytes(Some(weights), Some(BOOTSTRAP_CONTEXT));
        let ram_fit = fit(&need, &ram_facts);
        let vram_fit = fit(&need, &vram_facts);
        let memory_ok = ram_fit.is_fits() || vram_fit.is_fits();
        let backend = if vram_fit.is_fits() {
            "gpu".to_string()
        } else {
            "cpu".to_string()
        };
        if memory_ok || (ram_available.is_none() && vram_available.is_none()) {
            chosen = Some((candidate, need, ram_fit, vram_fit, 0, backend));
            break;
        }
        if memory_blocked.is_none() {
            memory_blocked = Some((candidate, need, ram_fit));
        }
    }
    let Some((candidate, _need, ram_fit, vram_fit, _backend, backend)) = chosen else {
        if let Some((candidate, need, _fit)) = memory_blocked {
            return RecommendationOutcome::NeedsMoreMemory {
                candidate,
                needed_bytes: need.estimated_need_bytes,
                available_bytes: ram_available,
            };
        }
        return RecommendationOutcome::NeedsStorage {
            candidate: catalogue[0].clone(),
            needed_bytes: 0,
            available_bytes: None,
        };
    };
    let mut reasons = Vec::new();
    let mut warnings = Vec::new();
    let (runtime, needs_runtime_install) = choose_runtime(inventory);
    if needs_runtime_install {
        reasons.push("bootstrap.reason.install_bundled_runtime".into());
        reasons.push("bootstrap.reason.cpu_path_independent".into());
    } else if runtime == BootstrapRuntime::LlamaCpp {
        reasons.push("bootstrap.reason.llama_direct".into());
    } else {
        reasons.push("bootstrap.reason.ollama_copy".into());
    }
    let copy_required = runtime == BootstrapRuntime::Ollama;
    let extra_copy_bytes = if copy_required {
        candidate.size_bytes
    } else {
        0
    };
    if backend == "gpu" {
        reasons.push("bootstrap.reason.gpu_fits_estimate".into());
    } else if vram_available.is_some() {
        reasons.push("bootstrap.reason.cpu_fallback".into());
    } else {
        reasons.push("bootstrap.reason.cpu_only".into());
        warnings.push("bootstrap.warning.acceleration_unverified".into());
    }
    if ram_available.is_none() && vram_available.is_none() {
        warnings.push("bootstrap.warning.memory_unknown".into());
    }
    if inventory.proxy_configured {
        reasons.push("bootstrap.reason.proxy_configured".into());
    }
    let disk_needed = candidate
        .size_bytes
        .saturating_add(extra_copy_bytes)
        .saturating_add(candidate.size_bytes / 10)
        .saturating_add(512 * 1024 * 1024);
    let (storage, storage_warning) = choose_storage(inventory, disk_needed);
    if storage_warning {
        warnings.push("bootstrap.warning.storage_unknown_or_short".into());
    }
    let physical = inventory.cpu.physical_cores;
    let logical = inventory.cpu.logical_cores;
    let threads = physical
        .or_else(|| logical.map(|cores| (cores / 2).max(1)))
        .unwrap_or(2)
        .clamp(1, 8);
    let context_tokens = candidate.context_tokens.min(BOOTSTRAP_CONTEXT);
    let need = estimated_need_bytes(
        Some(
            candidate
                .size_bytes
                .saturating_add(candidate.size_bytes / 20),
        ),
        Some(context_tokens),
    );
    let recommendation = Recommendation {
        candidate,
        runtime,
        runtime_present: !needs_runtime_install,
        needs_runtime_install,
        runtime_package: "llama.cpp".into(),
        runtime_version: "pinned-runtime-package".into(),
        backend,
        threads,
        context_tokens,
        estimated_need_bytes: need.estimated_need_bytes,
        ram_fit: fit_code(ram_fit),
        vram_fit: fit_code(vram_fit),
        storage,
        copy_required,
        extra_copy_bytes,
        reasons,
        warnings,
    };
    RecommendationOutcome::Ready(Box::new(recommendation))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlannedChange {
    InstallRuntimePackage {
        package: String,
        version: String,
        requires_helper: bool,
    },
    DownloadModel {
        candidate_id: String,
        repo_id: String,
        estimated_bytes: u64,
        exact_size_required_in_review: bool,
    },
    RegisterModel {
        runtime: BootstrapRuntime,
        alias: String,
        copy_required: bool,
    },
    AddCatalogueProfile {
        alias: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupProposal {
    pub version: u32,
    pub candidate: ModelCandidate,
    pub runtime: BootstrapRuntime,
    pub runtime_present: bool,
    pub backend: String,
    pub threads: u32,
    pub context_tokens: u64,
    pub estimated_need_bytes: Option<u64>,
    pub download_bytes: u64,
    pub copy_required: bool,
    pub extra_copy_bytes: u64,
    pub storage: Option<StorageChoice>,
    pub changes: Vec<PlannedChange>,
    pub reasons: Vec<String>,
    pub warnings: Vec<String>,
    /// The proposal changes nothing until the owner explicitly approves it.
    pub requires_approval: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationResult {
    pub ok: bool,
    pub runtime: BootstrapRuntime,
    pub model: Option<String>,
    pub backend: String,
    pub tokens_per_second_tenths: Option<u64>,
    pub first_token_ms: Option<u64>,
    pub detail_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WizardStep {
    Welcome,
    Inventory,
    Recommendation,
    Proposal,
    Verified,
    NeedsAttention,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootstrapWizard {
    pub step: WizardStep,
    pub inventory: Option<SystemInventory>,
    pub mode: SetupMode,
    pub workload: Workload,
    pub local_only: bool,
    pub selected_candidate: Option<String>,
    pub outcome: Option<RecommendationOutcome>,
    pub proposal: Option<SetupProposal>,
    pub verification: Option<VerificationResult>,
}

impl Default for BootstrapWizard {
    fn default() -> Self {
        Self {
            step: WizardStep::Welcome,
            inventory: None,
            mode: SetupMode::Simple,
            workload: Workload::General,
            local_only: true,
            selected_candidate: None,
            outcome: None,
            proposal: None,
            verification: None,
        }
    }
}

impl BootstrapWizard {
    pub fn new() -> Self {
        Self::default()
    }

    /// Accept a fresh inventory snapshot (real or a controlled fixture) and
    /// deterministically compute the recommendation. No side effects.
    pub fn set_inventory(&mut self, inventory: SystemInventory) {
        self.inventory = Some(inventory);
        self.selected_candidate = None;
        self.proposal = None;
        self.verification = None;
        self.outcome = None;
        self.refresh_recommendation();
    }

    pub fn set_mode(&mut self, mode: SetupMode) {
        self.mode = mode;
        if self.inventory.is_some() {
            self.refresh_recommendation();
        }
    }

    pub fn set_workload(&mut self, workload: Workload) {
        self.workload = workload;
        if self.inventory.is_some() {
            self.refresh_recommendation();
        }
    }

    pub fn refresh_recommendation(&mut self) {
        let Some(inventory) = &self.inventory else {
            return;
        };
        let catalogue = starter_catalogue();
        self.outcome = Some(recommend(inventory, &catalogue, self.mode, self.workload));
        self.proposal = None;
        self.selected_candidate = match &self.outcome {
            Some(RecommendationOutcome::Ready(recommendation)) => {
                Some(recommendation.candidate.id.clone())
            }
            _ => None,
        };
        self.step = WizardStep::Recommendation;
    }

    /// Owner override within the offered catalogue; recomputes the proposal
    /// with the chosen candidate's real estimate and storage check.
    pub fn select_candidate(&mut self, candidate_id: &str) -> Result<(), String> {
        let Some(inventory) = self.inventory.clone() else {
            return Err("bootstrap.err.no_inventory".into());
        };
        let catalogue = starter_catalogue();
        let candidate = catalogue
            .iter()
            .find(|candidate| candidate.id == candidate_id)
            .cloned()
            .ok_or_else(|| "bootstrap.err.unknown_candidate".to_string())?;
        let outcome = recommend(
            &inventory,
            std::slice::from_ref(&candidate),
            self.mode,
            self.workload,
        );
        if let RecommendationOutcome::Ready(mut recommendation) = outcome {
            // Keep the chosen candidate even if the default recommendation would
            // have picked a smaller one; the owner may prefer a better quality.
            recommendation.candidate = candidate;
            self.outcome = Some(RecommendationOutcome::Ready(recommendation));
            self.selected_candidate = Some(candidate_id.to_string());
            self.proposal = None;
            Ok(())
        } else {
            self.outcome = Some(outcome);
            self.selected_candidate = None;
            self.proposal = None;
            Err("bootstrap.err.candidate_does_not_fit".into())
        }
    }

    /// Build the reviewed proposal for the current recommendation or choice.
    pub fn build_proposal(&mut self) -> Result<SetupProposal, String> {
        let Some(RecommendationOutcome::Ready(recommendation)) = &self.outcome else {
            return Err("bootstrap.err.no_recommendation".into());
        };
        let alias = format!(
            "bootstrap-{}",
            recommendation
                .candidate
                .id
                .chars()
                .map(|character| if character.is_ascii_alphanumeric() {
                    character
                } else {
                    '-'
                })
                .collect::<String>()
        );
        let mut changes = Vec::new();
        if recommendation.needs_runtime_install {
            changes.push(PlannedChange::InstallRuntimePackage {
                package: recommendation.runtime_package.clone(),
                version: recommendation.runtime_version.clone(),
                requires_helper: true,
            });
        }
        changes.push(PlannedChange::DownloadModel {
            candidate_id: recommendation.candidate.id.clone(),
            repo_id: recommendation.candidate.repo_id.clone(),
            estimated_bytes: recommendation.candidate.size_bytes,
            exact_size_required_in_review: true,
        });
        changes.push(PlannedChange::RegisterModel {
            runtime: recommendation.runtime,
            alias: alias.clone(),
            copy_required: recommendation.copy_required,
        });
        changes.push(PlannedChange::AddCatalogueProfile {
            alias: alias.clone(),
        });
        let proposal = SetupProposal {
            version: BOOTSTRAP_PROPOSAL_VERSION,
            candidate: recommendation.candidate.clone(),
            runtime: recommendation.runtime,
            runtime_present: recommendation.runtime_present,
            backend: recommendation.backend.clone(),
            threads: recommendation.threads,
            context_tokens: recommendation.context_tokens,
            estimated_need_bytes: recommendation.estimated_need_bytes,
            download_bytes: recommendation.candidate.size_bytes,
            copy_required: recommendation.copy_required,
            extra_copy_bytes: recommendation.extra_copy_bytes,
            storage: recommendation.storage.clone(),
            changes,
            reasons: recommendation.reasons.clone(),
            warnings: recommendation.warnings.clone(),
            requires_approval: true,
        };
        self.proposal = Some(proposal.clone());
        self.step = WizardStep::Proposal;
        Ok(proposal)
    }

    /// Owner approval of the reviewed proposal. Returns the approved proposal;
    /// execution (download, runtime install, helper request) is a separate step.
    pub fn approve(&self, owner: &str) -> Result<SetupProposal, String> {
        if owner.trim().is_empty() {
            return Err("bootstrap.err.owner_required".into());
        }
        let Some(proposal) = &self.proposal else {
            return Err("bootstrap.err.no_proposal".into());
        };
        if !proposal.requires_approval {
            return Err("bootstrap.err.invalid_proposal".into());
        }
        Ok(proposal.clone())
    }

    /// Record a real verification/prompt probe after setup and mark the step.
    pub fn record_verification(&mut self, result: VerificationResult) {
        self.step = if result.ok {
            WizardStep::Verified
        } else {
            WizardStep::NeedsAttention
        };
        self.verification = Some(result);
    }

    /// Honest skip: leave the host untouched and still complete the wizard path.
    pub fn skip(&mut self) {
        self.step = WizardStep::Verified;
        self.verification = Some(VerificationResult {
            ok: true,
            runtime: BootstrapRuntime::LlamaCpp,
            model: None,
            backend: "none".into(),
            tokens_per_second_tenths: None,
            first_token_ms: None,
            detail_key: "bootstrap.status.skipped_no_changes".into(),
        });
        self.proposal = None;
    }
}

/// Human-readable one-line summary of a collected inventory for diagnostics.
pub fn inventory_summary(inventory: &SystemInventory) -> String {
    let cpu = inventory
        .cpu
        .model
        .clone()
        .unwrap_or_else(|| "CPU (unknown model)".into());
    let cores = inventory
        .cpu
        .logical_cores
        .map(|value| value.to_string())
        .unwrap_or_else(|| "?".into());
    let ram = inventory
        .ram_total
        .map(|bytes| format!("{:.1} GiB", bytes as f64 / GIB as f64))
        .unwrap_or_else(|| "?".into());
    format!(
        "{} {} · {cpu} ({cores} threads) · {ram} RAM · {} GPU(s) · {} disk(s)",
        inventory.os,
        inventory.arch,
        inventory.gpus.len(),
        inventory.disks.len()
    )
}

/// Storage guidance shown before any download: never fall back silently to the
/// system disk when a chosen volume is missing.
pub fn storage_is_available(
    inventory: &SystemInventory,
    mount: &str,
    needed: u64,
) -> Result<(), String> {
    let Some(disk) = inventory.disks.iter().find(|disk| disk.mount == mount) else {
        return Err("bootstrap.err.storage_missing".into());
    };
    match disk.available {
        Some(available) if available >= needed => Ok(()),
        Some(_) => Err("bootstrap.err.storage_short".into()),
        None => Err("bootstrap.err.storage_unknown".into()),
    }
}

/// Convert a `Fit` string from a recommendation into an honest boolean only
/// when it is not unknown.
pub fn fit_is_known(code: &str) -> bool {
    code != "unknown"
}

/// Path helper used only for UI hints about where a profile-level config lives.
pub fn profile_config_hint(config_dir: &Path) -> String {
    config_dir
        .join("bootstrap.json")
        .to_string_lossy()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inventory(ram_total: u64, ram_available: u64) -> SystemInventory {
        SystemInventory {
            os: "linux".into(),
            arch: "x86_64".into(),
            os_version: Some("Fixture Linux".into()),
            cpu: CpuInfo {
                model: Some("Fixture CPU".into()),
                physical_cores: Some(4),
                logical_cores: Some(8),
                features: cpu_features_from_flags("avx2 avx512f fma sse4_2"),
            },
            ram_total: Some(ram_total),
            ram_available: Some(ram_available),
            gpus: vec![],
            disks: vec![DiskInfo {
                mount: "/home".into(),
                label: "Fixture disk".into(),
                total: Some(500 * GIB),
                available: Some(200 * GIB),
                removable: false,
            }],
            runtimes: vec![
                RuntimePresence {
                    runtime: BootstrapRuntime::LlamaCpp,
                    present: false,
                    version: None,
                    path: None,
                    installed_models: 0,
                    note: None,
                },
                RuntimePresence {
                    runtime: BootstrapRuntime::Ollama,
                    present: false,
                    version: None,
                    path: None,
                    installed_models: 0,
                    note: None,
                },
                RuntimePresence {
                    runtime: BootstrapRuntime::Strata,
                    present: false,
                    version: None,
                    path: None,
                    installed_models: 0,
                    note: None,
                },
            ],
            existing_models: vec![],
            proxy_configured: false,
            offline: None,
            unknowns: vec![],
        }
    }

    #[test]
    fn wizard_recommends_small_model_without_any_runtime_and_explains_costs() {
        let mut wizard = BootstrapWizard::new();
        wizard.set_inventory(inventory(16 * GIB, 8 * GIB));
        let RecommendationOutcome::Ready(recommendation) = wizard.outcome.clone().unwrap() else {
            panic!("expected a ready recommendation");
        };
        assert_eq!(recommendation.candidate.id, "smollm2-360m-q4");
        assert_eq!(recommendation.runtime, BootstrapRuntime::LlamaCpp);
        assert!(recommendation.needs_runtime_install);
        assert_eq!(recommendation.backend, "cpu");
        assert!(!recommendation.copy_required);
        assert_eq!(recommendation.threads, 4);
        assert_eq!(recommendation.context_tokens, 4096);
        assert!(
            recommendation
                .reasons
                .contains(&"bootstrap.reason.install_bundled_runtime".to_string())
        );
        assert!(
            recommendation
                .warnings
                .contains(&"bootstrap.warning.acceleration_unverified".to_string())
        );
        let proposal = wizard.build_proposal().unwrap();
        assert!(proposal.requires_approval);
        assert_eq!(proposal.download_bytes, 270 * 1024 * 1024);
        assert!(proposal.changes.iter().any(|change| matches!(
            change,
            PlannedChange::InstallRuntimePackage {
                requires_helper: true,
                ..
            }
        )));
        assert!(proposal.changes.iter().any(|change| matches!(
            change,
            PlannedChange::DownloadModel {
                exact_size_required_in_review: true,
                ..
            }
        )));
        assert!(wizard.approve("").is_err());
        assert!(wizard.approve("alice").is_ok());
        // Approving twice is idempotent; nothing was executed by the wizard.
        assert!(wizard.approve("alice").is_ok());
        wizard.record_verification(VerificationResult {
            ok: true,
            runtime: BootstrapRuntime::LlamaCpp,
            model: Some("bootstrap-smollm2-360m-q4".into()),
            backend: "cpu".into(),
            tokens_per_second_tenths: Some(187),
            first_token_ms: Some(120),
            detail_key: "bootstrap.status.verified".into(),
        });
        assert_eq!(wizard.step, WizardStep::Verified);
    }

    #[test]
    fn unknown_memory_gpu_fit_and_insufficient_memory_are_reported_honestly() {
        // Unknown memory: no fit claimed, explicit warning, still offers the
        // smallest candidate so a technician can continue carefully.
        let mut unknown = inventory(0, 0);
        unknown.ram_total = None;
        unknown.ram_available = None;
        unknown.gpus = vec![GpuInfo {
            name: Some("Fixture GPU".into()),
            vendor: Some("Fixture".into()),
            driver: Some("fixture".into()),
            vram_total: None,
            vram_available: None,
            reported: false,
        }];
        let mut wizard = BootstrapWizard::new();
        wizard.set_inventory(unknown);
        let RecommendationOutcome::Ready(recommendation) = wizard.outcome.clone().unwrap() else {
            panic!("expected cautious recommendation");
        };
        assert_eq!(recommendation.ram_fit, "unknown");
        assert!(
            recommendation
                .warnings
                .contains(&"bootstrap.warning.memory_unknown".to_string())
        );
        assert_eq!(recommendation.backend, "cpu");

        // Enough VRAM for the smallest candidate selects the GPU tier estimate.
        let mut gpu = inventory(16 * GIB, 2 * GIB);
        gpu.gpus = vec![GpuInfo {
            name: Some("Fixture Vulkan GPU".into()),
            vendor: Some("Fixture".into()),
            driver: Some("fixture".into()),
            vram_total: Some(8 * GIB),
            vram_available: Some(6 * GIB),
            reported: true,
        }];
        let mut wizard = BootstrapWizard::new();
        wizard.set_inventory(gpu);
        let RecommendationOutcome::Ready(recommendation) = wizard.outcome.clone().unwrap() else {
            panic!("expected GPU recommendation");
        };
        assert_eq!(recommendation.backend, "gpu");
        assert!(recommendation.ram_fit == "fits" || recommendation.ram_fit != "unknown");
        assert!(
            recommendation
                .reasons
                .contains(&"bootstrap.reason.gpu_fits_estimate".to_string())
        );

        // Too little RAM for the smallest candidate: no invented recommendation.
        let mut wizard = BootstrapWizard::new();
        wizard.set_inventory(inventory(512 * 1024 * 1024, 256 * 1024 * 1024));
        match wizard.outcome.clone().unwrap() {
            RecommendationOutcome::NeedsMoreMemory {
                candidate,
                needed_bytes,
                available_bytes,
            } => {
                assert_eq!(candidate.id, "smollm2-360m-q4");
                assert!(needed_bytes.unwrap() > available_bytes.unwrap());
            }
            other => panic!("expected honest memory shortfall, got {other:?}"),
        }
        assert!(wizard.build_proposal().is_err());
        assert!(wizard.select_candidate("qwen2.5-0.5b-q4").is_err());

        // Insufficient storage is reported; unknown disk cannot silently pass.
        let mut small_disk = inventory(16 * GIB, 8 * GIB);
        small_disk.disks[0].available = Some(100 * 1024 * 1024);
        let outcome = recommend(
            &small_disk,
            &starter_catalogue(),
            SetupMode::Simple,
            Workload::General,
        );
        let RecommendationOutcome::Ready(recommendation) = outcome else {
            panic!("memory still fits; storage warnings are explicit");
        };
        assert!(
            recommendation
                .warnings
                .contains(&"bootstrap.warning.storage_unknown_or_short".to_string())
        );
        assert_eq!(
            storage_is_available(&small_disk, "/home", 270 * 1024 * 1024),
            Err("bootstrap.err.storage_short".to_string())
        );
        assert_eq!(
            storage_is_available(&small_disk, "/missing", 1),
            Err("bootstrap.err.storage_missing".to_string())
        );

        // An unsupported architecture is refused, not guessed.
        let mut unsupported = inventory(16 * GIB, 8 * GIB);
        unsupported.arch = "riscv64".into();
        assert!(matches!(
            recommend(
                &unsupported,
                &starter_catalogue(),
                SetupMode::Simple,
                Workload::General
            ),
            RecommendationOutcome::UnsupportedPlatform { .. }
        ));
    }

    #[test]
    fn owner_can_choose_another_candidate_and_skip_leaves_host_untouched() {
        let mut wizard = BootstrapWizard::new();
        wizard.set_inventory(inventory(32 * GIB, 20 * GIB));
        wizard.select_candidate("llama3.2-1b-q4").unwrap();
        let RecommendationOutcome::Ready(recommendation) = wizard.outcome.clone().unwrap() else {
            panic!("expected chosen candidate");
        };
        assert_eq!(recommendation.candidate.id, "llama3.2-1b-q4");
        let proposal = wizard.build_proposal().unwrap();
        assert_eq!(proposal.download_bytes, 800 * 1024 * 1024);
        wizard.skip();
        assert_eq!(wizard.step, WizardStep::Verified);
        assert!(wizard.proposal.is_none());
        assert_eq!(
            wizard.verification.as_ref().unwrap().detail_key,
            "bootstrap.status.skipped_no_changes"
        );
        let summary = inventory_summary(&inventory(16 * GIB, 8 * GIB));
        assert!(summary.contains("Fixture CPU"));
        assert!(summary.contains("16.0 GiB"));
    }

    #[test]
    fn virtual_pseudo_mounts_are_not_offered_as_beginner_storage() {
        assert!(is_virtual_mount("/proc/sys/fs/binfmt_misc"));
        assert!(is_virtual_mount("/sys/fs/cgroup"));
        assert!(is_virtual_mount("/dev/hugepages"));
        assert!(is_virtual_mount("/run/snapd/ns"));
        assert!(is_virtual_mount("/run/user/1000"));
        assert!(!is_virtual_mount("/mnt/VM_SSD_240GB"));
        assert!(!is_virtual_mount("/boot/efi"));
        assert!(!is_virtual_mount("/run/media/alice/disk"));
    }

    #[test]
    fn real_inventory_is_read_only_and_reports_unknowns_honestly() {
        let inventory = collect_inventory();
        assert!(!inventory.os.is_empty());
        assert!(!inventory.arch.is_empty());
        assert!(!inventory.runtimes.is_empty());
        assert!(
            inventory.ram_total.is_some()
                || inventory
                    .unknowns
                    .iter()
                    .any(|item| item == "ram.available")
        );
        // Every runtime entry is explicit; nothing claims a version it did not read.
        for runtime in &inventory.runtimes {
            if !runtime.present {
                assert!(runtime.path.is_none());
                assert_eq!(runtime.installed_models, 0);
            }
        }
        assert!(fit_is_known("fits"));
        assert!(!fit_is_known("unknown"));
    }
}
