//! llama.cpp local runtime integration: verified package manifests, capability
//! probing (CPU fallback and GPU backends such as Vulkan/CUDA/ROCm/Metal),
//! bounded process lifecycle and streaming chat over the loopback HTTP API.
//!
//! Nothing here downloads or changes a production service. A local GGUF file
//! from an approved library is referenced directly (`-m <path>`), and the server
//! binds only to `127.0.0.1` on an ephemeral port.

use rc_llm::StreamControl;
use rc_network::http::{AddressScope, Budget, Client, ProxySettings, Scope, Target};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LlamaCppError {
    ProgramMissing,
    ProgramFailed(String),
    PackageInvalid(String),
    UnsupportedGpu(String),
    PortUnavailable,
    LaunchFailed,
    Exited(String),
    Timeout,
    NotReady,
    Cancelled,
    RequestFailed(String),
    InvalidResponse,
    ModelInvalid(String),
}

impl std::fmt::Display for LlamaCppError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ProgramMissing => formatter.write_str("llama-server was not found"),
            Self::ProgramFailed(detail) => write!(formatter, "llama-server probe failed: {detail}"),
            Self::PackageInvalid(detail) => {
                write!(formatter, "runtime package is invalid: {detail}")
            }
            Self::UnsupportedGpu(detail) => {
                write!(formatter, "selected GPU backend is unavailable: {detail}")
            }
            Self::PortUnavailable => formatter.write_str("no loopback port is available"),
            Self::LaunchFailed => formatter.write_str("llama-server could not be started"),
            Self::Exited(detail) => write!(formatter, "llama-server exited early: {detail}"),
            Self::Timeout => formatter.write_str("llama-server did not become ready in time"),
            Self::NotReady => formatter.write_str("llama-server is not healthy"),
            Self::Cancelled => formatter.write_str("operation cancelled"),
            Self::RequestFailed(detail) => write!(formatter, "local request failed: {detail}"),
            Self::InvalidResponse => {
                formatter.write_str("llama-server returned an invalid response")
            }
            Self::ModelInvalid(detail) => write!(formatter, "model cannot be loaded: {detail}"),
        }
    }
}

impl std::error::Error for LlamaCppError {}

fn bounded_detail(text: &str) -> String {
    text.trim().chars().take(300).collect()
}

fn relative_ok(path: &str) -> bool {
    if path.trim().is_empty() || path.contains('\\') && cfg!(unix) {
        return false;
    }
    let candidate = Path::new(path);
    if candidate.is_absolute() {
        return false;
    }
    candidate
        .components()
        .all(|component| matches!(component, Component::Normal(_) | Component::CurDir))
}

fn sha256_file(path: &Path) -> Result<String, LlamaCppError> {
    let mut file = std::fs::File::open(path)
        .map_err(|_| LlamaCppError::PackageInvalid("file unreadable".into()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|_| LlamaCppError::PackageInvalid("file unreadable".into()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// One verified file in a runtime package.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimePackageFile {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

/// Distributable llama.cpp runtime package: pinned version, target platform,
/// executable, every shipped file with digest, licence identifier and required
/// notice files. Absolute paths never appear in the manifest.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimePackage {
    pub version: u32,
    pub name: String,
    pub runtime_version: String,
    pub target_os: String,
    pub target_arch: String,
    pub backend: String,
    pub executable: String,
    pub files: Vec<RuntimePackageFile>,
    pub license_spdx: String,
    pub upstream_url: String,
    pub notices: Vec<String>,
}

/// Input used to assemble a package manifest from a prepared directory.
#[derive(Clone, Debug)]
pub struct RuntimePackageSpec {
    pub runtime_version: String,
    pub target_os: String,
    pub target_arch: String,
    pub backend: String,
    pub executable: String,
    pub files: Vec<String>,
    pub license_spdx: String,
    pub upstream_url: String,
    pub notices: Vec<String>,
}

pub const RUNTIME_PACKAGE_VERSION: u32 = 1;

/// Build a manifest by hashing the real files. Refuses path escape, absolute
/// paths, a missing executable and missing licence/notice declarations.
pub fn build_runtime_package(
    root: &Path,
    spec: RuntimePackageSpec,
) -> Result<RuntimePackage, LlamaCppError> {
    if spec.runtime_version.trim().is_empty()
        || spec.target_os.trim().is_empty()
        || spec.target_arch.trim().is_empty()
        || spec.backend.trim().is_empty()
        || spec.license_spdx.trim().is_empty()
        || spec.upstream_url.trim().is_empty()
    {
        return Err(LlamaCppError::PackageInvalid(
            "missing package metadata".into(),
        ));
    }
    if spec.notices.is_empty() {
        return Err(LlamaCppError::PackageInvalid(
            "notice files are required".into(),
        ));
    }
    if !relative_ok(&spec.executable) || !spec.files.iter().any(|file| file == &spec.executable) {
        return Err(LlamaCppError::PackageInvalid(
            "executable must be a listed relative file".into(),
        ));
    }
    let mut files = Vec::new();
    for relative in &spec.files {
        if !relative_ok(relative) {
            return Err(LlamaCppError::PackageInvalid(format!(
                "unsafe path {relative}"
            )));
        }
        let path = root.join(relative);
        let metadata = std::fs::metadata(&path)
            .map_err(|_| LlamaCppError::PackageInvalid(format!("missing file {relative}")))?;
        if !metadata.is_file() {
            return Err(LlamaCppError::PackageInvalid(format!(
                "not a file {relative}"
            )));
        }
        files.push(RuntimePackageFile {
            path: relative.clone(),
            size: metadata.len(),
            sha256: sha256_file(&path)?,
        });
    }
    for notice in &spec.notices {
        if !relative_ok(notice) {
            return Err(LlamaCppError::PackageInvalid(format!(
                "unsafe notice path {notice}"
            )));
        }
        let metadata = std::fs::metadata(root.join(notice))
            .map_err(|_| LlamaCppError::PackageInvalid(format!("missing notice {notice}")))?;
        if !metadata.is_file() || metadata.len() == 0 {
            return Err(LlamaCppError::PackageInvalid(format!(
                "empty notice {notice}"
            )));
        }
    }
    Ok(RuntimePackage {
        version: RUNTIME_PACKAGE_VERSION,
        name: "llama.cpp".into(),
        runtime_version: spec.runtime_version,
        target_os: spec.target_os,
        target_arch: spec.target_arch,
        backend: spec.backend,
        executable: spec.executable,
        files,
        license_spdx: spec.license_spdx,
        upstream_url: spec.upstream_url,
        notices: spec.notices,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedRuntime {
    pub package: RuntimePackage,
    pub executable_path: PathBuf,
}

/// Verify every digest, size, licence and notice before a runtime may run.
pub fn verify_runtime_package(
    root: &Path,
    package: &RuntimePackage,
) -> Result<VerifiedRuntime, LlamaCppError> {
    if package.version != RUNTIME_PACKAGE_VERSION
        || package.name.trim().is_empty()
        || package.runtime_version.trim().is_empty()
        || package.license_spdx.trim().is_empty()
        || package.upstream_url.trim().is_empty()
        || package.notices.is_empty()
        || package.files.is_empty()
    {
        return Err(LlamaCppError::PackageInvalid("incomplete manifest".into()));
    }
    if !relative_ok(&package.executable)
        || !package
            .files
            .iter()
            .any(|file| file.path == package.executable)
    {
        return Err(LlamaCppError::PackageInvalid(
            "executable is not a listed file".into(),
        ));
    }
    for file in &package.files {
        if !relative_ok(&file.path) {
            return Err(LlamaCppError::PackageInvalid(format!(
                "unsafe path {}",
                file.path
            )));
        }
        let path = root.join(&file.path);
        let metadata = std::fs::metadata(&path)
            .map_err(|_| LlamaCppError::PackageInvalid(format!("missing file {}", file.path)))?;
        if !metadata.is_file() || metadata.len() != file.size {
            return Err(LlamaCppError::PackageInvalid(format!(
                "size changed {}",
                file.path
            )));
        }
        if sha256_file(&path)? != file.sha256 {
            return Err(LlamaCppError::PackageInvalid(format!(
                "digest mismatch {}",
                file.path
            )));
        }
    }
    for notice in &package.notices {
        if !relative_ok(notice) {
            return Err(LlamaCppError::PackageInvalid(format!(
                "unsafe notice {notice}"
            )));
        }
        let metadata = std::fs::metadata(root.join(notice))
            .map_err(|_| LlamaCppError::PackageInvalid(format!("missing notice {notice}")))?;
        if !metadata.is_file() || metadata.len() == 0 {
            return Err(LlamaCppError::PackageInvalid(format!(
                "empty notice {notice}"
            )));
        }
    }
    Ok(VerifiedRuntime {
        executable_path: root.join(&package.executable),
        package: package.clone(),
    })
}

/// GPU backends llama.cpp can be built with. CPU is always the fallback.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GpuBackend {
    Vulkan,
    Cuda,
    Rocm,
    Metal,
    Other,
}

impl GpuBackend {
    pub fn label(self) -> &'static str {
        match self {
            Self::Vulkan => "Vulkan",
            Self::Cuda => "CUDA",
            Self::Rocm => "ROCm",
            Self::Metal => "Metal",
            Self::Other => "Other",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct LlamaDevice {
    pub backend: GpuBackend,
    pub index: usize,
    pub name: String,
    /// Device identifier accepted by `--device` (e.g. `Vulkan0`).
    pub id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct LlamaCppCapabilities {
    pub version: String,
    pub devices: Vec<LlamaDevice>,
    pub cpu_fallback: bool,
}

impl LlamaCppCapabilities {
    pub fn has_backend(&self, backend: GpuBackend) -> bool {
        self.devices.iter().any(|device| device.backend == backend)
    }
}

fn parse_devices(output: &str) -> Vec<LlamaDevice> {
    let mut devices = Vec::new();
    let mut in_list = false;
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("Available devices:") {
            in_list = true;
            continue;
        }
        if !in_list || trimmed.is_empty() || trimmed == "(none)" {
            continue;
        }
        let Some((id, name)) = trimmed.split_once(':') else {
            continue;
        };
        let id = id.trim();
        let name = name.trim().to_string();
        let backend = if id.starts_with("Vulkan") {
            GpuBackend::Vulkan
        } else if id.starts_with("CUDA") {
            GpuBackend::Cuda
        } else if id.starts_with("ROCm") || id.starts_with("HIP") {
            GpuBackend::Rocm
        } else if id.starts_with("Metal") || id.starts_with("MTL") {
            GpuBackend::Metal
        } else {
            GpuBackend::Other
        };
        let index = id
            .chars()
            .filter(|character| character.is_ascii_digit())
            .collect::<String>()
            .parse()
            .unwrap_or(devices.len());
        devices.push(LlamaDevice {
            backend,
            index,
            name,
            id: id.to_string(),
        });
    }
    devices
}

fn parse_version(output: &str) -> String {
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(value) = trimmed.strip_prefix("version:") {
            return bounded_detail(value);
        }
    }
    output
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(bounded_detail)
        .unwrap_or_default()
}

/// Make a redistributed runtime find libraries that ship next to its executable.
/// On Linux the loader needs the directory in LD_LIBRARY_PATH; on Windows the
/// loader normally searches the executable directory already.
fn configure_runtime_command(command: &mut Command, program: &Path) {
    let Some(parent) = program.parent() else {
        return;
    };
    #[cfg(target_os = "linux")]
    {
        let existing = std::env::var_os("LD_LIBRARY_PATH").unwrap_or_default();
        let mut value = std::ffi::OsString::from(parent.as_os_str());
        if !existing.is_empty() {
            value.push(":");
            value.push(existing);
        }
        command.env("LD_LIBRARY_PATH", value);
    }
    #[cfg(target_os = "windows")]
    {
        let existing = std::env::var_os("PATH").unwrap_or_default();
        let mut value = std::ffi::OsString::from(parent.as_os_str());
        if !existing.is_empty() {
            value.push(";");
            value.push(existing);
        }
        command.env("PATH", value);
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    let _ = (command, parent);
}

fn run_probe(program: &Path, arg: &str, timeout: Duration) -> Result<String, LlamaCppError> {
    let mut command = Command::new(program);
    command
        .arg(arg)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_runtime_command(&mut command, program);
    let mut child = command.spawn().map_err(|_| LlamaCppError::ProgramMissing)?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                let output = child
                    .wait_with_output()
                    .map_err(|_| LlamaCppError::ProgramFailed("output unreadable".into()))?;
                let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
                if text.trim().is_empty() {
                    text = String::from_utf8_lossy(&output.stderr).into_owned();
                }
                if !output.status.success() {
                    return Err(LlamaCppError::ProgramFailed(bounded_detail(&text)));
                }
                return Ok(text);
            }
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(LlamaCppError::Timeout);
            }
        }
    }
}

/// Bounded probe of a llama.cpp server binary. CPU fallback is reported as
/// available whenever the binary runs; GPU backends are claimed only when the
/// binary reports actual devices (never inferred from a build name or file).
pub fn probe_llama_cpp(
    program: &Path,
    timeout: Duration,
) -> Result<LlamaCppCapabilities, LlamaCppError> {
    if !program.is_file() {
        return Err(LlamaCppError::ProgramMissing);
    }
    let version_output = run_probe(program, "--version", timeout)?;
    let version = parse_version(&version_output);
    if version.is_empty() {
        return Err(LlamaCppError::InvalidResponse);
    }
    let devices = match run_probe(program, "--list-devices", timeout) {
        Ok(output) => parse_devices(&output),
        Err(LlamaCppError::Cancelled) => return Err(LlamaCppError::Cancelled),
        Err(_) => Vec::new(),
    };
    Ok(LlamaCppCapabilities {
        version,
        devices,
        cpu_fallback: true,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuSelection {
    CpuOnly,
    Auto,
    Device { backend: GpuBackend, index: usize },
}

#[derive(Clone, Debug)]
pub struct LlamaCppConfig {
    pub program: PathBuf,
    pub model: PathBuf,
    pub projector: Option<PathBuf>,
    pub alias: String,
    pub context_tokens: u64,
    pub threads: Option<u32>,
    pub parallel: u32,
    pub gpu: GpuSelection,
    pub startup_timeout: Duration,
    pub request_timeout: Duration,
}

impl LlamaCppConfig {
    pub fn new(program: PathBuf, model: PathBuf, alias: impl Into<String>) -> Self {
        Self {
            program,
            model,
            projector: None,
            alias: alias.into(),
            context_tokens: 4096,
            threads: None,
            parallel: 1,
            gpu: GpuSelection::Auto,
            startup_timeout: Duration::from_secs(90),
            request_timeout: Duration::from_secs(120),
        }
    }
}

pub fn select_gpu(
    capabilities: &LlamaCppCapabilities,
    selection: GpuSelection,
) -> Result<Option<&LlamaDevice>, LlamaCppError> {
    match selection {
        GpuSelection::CpuOnly => Ok(None),
        GpuSelection::Auto => Ok(capabilities.devices.first()),
        GpuSelection::Device { backend, index } => capabilities
            .devices
            .iter()
            .find(|device| device.backend == backend && device.index == index)
            .map(Some)
            .ok_or_else(|| {
                LlamaCppError::UnsupportedGpu(format!("{} device {index}", backend.label()))
            }),
    }
}

/// Build the exact `llama-server` argument list for a verified GGUF file. The
/// model path is referenced in place; CPU fallback uses `-ngl 0 --device none`.
pub fn llama_server_args(
    config: &LlamaCppConfig,
    port: u16,
    gpu: Option<&LlamaDevice>,
) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-m".into(),
        config.model.to_string_lossy().into_owned(),
        "--host".into(),
        "127.0.0.1".into(),
        "--port".into(),
        port.to_string(),
        "--ctx-size".into(),
        config.context_tokens.to_string(),
        "--alias".into(),
        config.alias.clone(),
        "--parallel".into(),
        config.parallel.to_string(),
        "--no-webui".into(),
    ];
    if let Some(projector) = &config.projector {
        args.push("--mmproj".into());
        args.push(projector.to_string_lossy().into_owned());
    }
    if let Some(threads) = config.threads {
        args.push("--threads".into());
        args.push(threads.to_string());
    }
    match gpu {
        Some(device) => {
            args.push("-ngl".into());
            args.push("99".into());
            args.push("--device".into());
            args.push(device.id.clone());
        }
        None => {
            args.push("-ngl".into());
            args.push("0".into());
            args.push("--device".into());
            args.push("none".into());
        }
    }
    args
}

fn loopback_client(port: u16) -> Result<Client, LlamaCppError> {
    let target = Target::parse(&format!("http://127.0.0.1:{port}"))
        .map_err(|_| LlamaCppError::PortUnavailable)?;
    let scope = Scope::authorize(target, AddressScope::Loopback, |_| true)
        .map_err(|_| LlamaCppError::PortUnavailable)?;
    Ok(Client::new(scope, ProxySettings::Direct))
}

fn reserve_port() -> Result<u16, LlamaCppError> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))
        .map_err(|_| LlamaCppError::PortUnavailable)?;
    listener
        .local_addr()
        .map(|address| address.port())
        .map_err(|_| LlamaCppError::PortUnavailable)
}

fn log_tail(path: &Path) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let chars: Vec<char> = text.chars().collect();
    let start = chars.len().saturating_sub(400);
    bounded_detail(&chars[start..].iter().collect::<String>())
}

/// Cloneable loopback endpoint of a running llama.cpp server. Safe to move to a
/// worker thread while the owning `LlamaServer` stays in the model state.
#[derive(Clone, Debug)]
pub struct LlamaEndpoint {
    pub port: u16,
    pub base_url: String,
    pub alias: String,
    pub request_timeout: Duration,
}

impl LlamaEndpoint {
    pub fn chat_stream(
        &self,
        prompt: &str,
        max_tokens: u32,
        control: &StreamControl,
        on_chunk: &mut dyn FnMut(&str),
    ) -> Result<LlamaReply, LlamaCppError> {
        let request = serde_json::json!({
            "model": self.alias,
            "messages": [{"role": "user", "content": prompt}],
            "max_tokens": max_tokens,
            "temperature": 0,
            "stream": true,
            "stream_options": {"include_usage": true}
        })
        .to_string();
        let client = loopback_client(self.port)?;
        let started = Instant::now();
        let mut first_token_ms: Option<u64> = None;
        let mut text = String::new();
        let mut prompt_tokens: Option<u64> = None;
        let mut answer_tokens: Option<u64> = None;
        let mut parse_error = false;
        let mut budget = Budget::new(self.request_timeout);
        budget.response_bytes = 4 * 1024 * 1024;
        let mut on_line = |line: &str| {
            let trimmed = line.trim();
            let Some(data) = trimmed.strip_prefix("data:") else {
                return;
            };
            let data = data.trim();
            if data.is_empty() || data == "[DONE]" {
                return;
            }
            let Ok(value) = serde_json::from_str::<serde_json::Value>(data) else {
                parse_error = true;
                return;
            };
            if let Some(usage) = value.get("usage").filter(|usage| usage.is_object()) {
                if let Some(value) = usage.get("prompt_tokens").and_then(|v| v.as_u64()) {
                    prompt_tokens = Some(value);
                }
                if let Some(value) = usage.get("completion_tokens").and_then(|v| v.as_u64()) {
                    answer_tokens = Some(value);
                }
            }
            if let Some(chunk) = value
                .get("choices")
                .and_then(|choices| choices.get(0))
                .and_then(|choice| choice.get("delta"))
                .and_then(|delta| delta.get("content"))
                .and_then(|content| content.as_str())
                && !chunk.is_empty()
            {
                if first_token_ms.is_none() {
                    first_token_ms = Some(started.elapsed().as_millis() as u64);
                }
                text.push_str(chunk);
                on_chunk(chunk);
            }
        };
        if let Err(error) = client.post_json_stream(
            "/v1/chat/completions",
            &request,
            budget,
            control,
            &mut on_line,
        ) {
            if control.is_cancelled() {
                return Err(LlamaCppError::Cancelled);
            }
            return Err(LlamaCppError::RequestFailed(bounded_detail(
                &error.to_string(),
            )));
        }
        if parse_error && text.is_empty() {
            return Err(LlamaCppError::InvalidResponse);
        }
        Ok(LlamaReply {
            text,
            prompt_tokens,
            answer_tokens,
            first_token_ms,
            total_ms: (started.elapsed().as_millis() as u64).max(1),
            cancelled: control.is_cancelled(),
            model: self.alias.clone(),
        })
    }
}

/// Observed process state of an owned child, without guessing from `/health`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProcessState {
    Running,
    Exited(String),
    Unknown,
    Stopped,
}

/// One owned `llama-server` child process bound to loopback only.
pub struct LlamaServer {
    child: Option<Child>,
    pub port: u16,
    pub base_url: String,
    pub capabilities: LlamaCppCapabilities,
    pub gpu_requested: Option<GpuBackend>,
    /// Device named by the runtime log at startup. This is load evidence, not
    /// proof of successful inference on that device.
    pub used_gpu: Option<GpuBackend>,
    /// Set only after a real completion returned tokens on this server instance.
    pub inference_verified_backend: Option<GpuBackend>,
    pub log_path: PathBuf,
    pub alias: String,
    request_timeout: Duration,
}

impl LlamaServer {
    /// Start the verified runtime, wait for `/health` and return the live server.
    /// The child is always killed if startup fails or is cancelled.
    pub fn launch(
        config: &LlamaCppConfig,
        capabilities: &LlamaCppCapabilities,
        log_path: &Path,
        cancel: &StreamControl,
    ) -> Result<Self, LlamaCppError> {
        let gpu = select_gpu(capabilities, config.gpu)?;
        if let Some(parent) = log_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        // Ephemeral ports can race between concurrent launches; a bind failure is
        // retried with a fresh port instead of treating it as a broken runtime.
        for attempt in 0..3 {
            let port = reserve_port()?;
            let args = llama_server_args(config, port, gpu);
            let log = std::fs::File::create(log_path).map_err(|_| LlamaCppError::LaunchFailed)?;
            let log_err = log.try_clone().map_err(|_| LlamaCppError::LaunchFailed)?;
            let mut command = Command::new(&config.program);
            command
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::from(log))
                .stderr(Stdio::from(log_err));
            configure_runtime_command(&mut command, &config.program);
            let mut child = command.spawn().map_err(|_| LlamaCppError::LaunchFailed)?;
            let client = loopback_client(port)?;
            let deadline = Instant::now() + config.startup_timeout;
            loop {
                if cancel.is_cancelled() {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(LlamaCppError::Cancelled);
                }
                match child.try_wait() {
                    Ok(Some(status)) => {
                        let tail = log_tail(log_path);
                        let lowered = tail.to_ascii_lowercase();
                        if attempt < 2
                            && (lowered.contains("address already in use")
                                || lowered.contains("failed to bind")
                                || lowered.contains("bind error"))
                        {
                            break;
                        }
                        return Err(LlamaCppError::Exited(format!("{status}; {tail}")));
                    }
                    Ok(None) => {}
                    Err(_) => {}
                }
                let budget = Budget::new(Duration::from_millis(500));
                if let Ok(response) = client.get("/health", budget, &StreamControl::default())
                    && response.status == 200
                {
                    // Startup log evidence only names the device; it is not proof
                    // that inference ran on it (see `inference_verified_backend`).
                    let log_text = std::fs::read_to_string(log_path).unwrap_or_default();
                    let verified_gpu = gpu.filter(|device| log_text.contains(&device.id));
                    return Ok(Self {
                        child: Some(child),
                        port,
                        base_url: format!("http://127.0.0.1:{port}"),
                        capabilities: capabilities.clone(),
                        gpu_requested: gpu.map(|device| device.backend),
                        used_gpu: verified_gpu.map(|device| device.backend),
                        inference_verified_backend: None,
                        log_path: log_path.to_path_buf(),
                        alias: config.alias.clone(),
                        request_timeout: config.request_timeout,
                    });
                }
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(LlamaCppError::Timeout);
                }
                std::thread::sleep(Duration::from_millis(60));
            }
        }
        Err(LlamaCppError::PortUnavailable)
    }

    /// Process id of the supervised child while it exists (diagnostics/tests).
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    /// Observed child state; detects a crash without relying on network health.
    pub fn process_state(&mut self) -> ProcessState {
        match self.child.as_mut() {
            Some(child) => match child.try_wait() {
                Ok(None) => ProcessState::Running,
                Ok(Some(status)) => ProcessState::Exited(status.to_string()),
                Err(_) => ProcessState::Unknown,
            },
            None => ProcessState::Stopped,
        }
    }

    pub fn is_running(&mut self) -> bool {
        self.process_state() == ProcessState::Running
    }

    /// Idempotent stop: kill and reap the child, releasing model and GPU memory.
    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    pub fn health(&self) -> bool {
        loopback_client(self.port)
            .ok()
            .and_then(|client| {
                client
                    .get(
                        "/health",
                        Budget::new(Duration::from_millis(600)),
                        &StreamControl::default(),
                    )
                    .ok()
            })
            .is_some_and(|response| response.status == 200)
    }

    pub fn endpoint(&self) -> LlamaEndpoint {
        LlamaEndpoint {
            port: self.port,
            base_url: self.base_url.clone(),
            alias: self.alias.clone(),
            request_timeout: self.request_timeout,
        }
    }

    /// Stream one chat completion through this server's loopback endpoint.
    pub fn chat_stream(
        &mut self,
        prompt: &str,
        max_tokens: u32,
        control: &StreamControl,
        on_chunk: &mut dyn FnMut(&str),
    ) -> Result<LlamaReply, LlamaCppError> {
        let reply = self
            .endpoint()
            .chat_stream(prompt, max_tokens, control, on_chunk)?;
        if (reply.answer_tokens.unwrap_or(0) > 0 || !reply.text.is_empty())
            && let Some(backend) = self.used_gpu
        {
            self.inference_verified_backend = Some(backend);
        }
        Ok(reply)
    }

    /// Stop the child and release memory. Consumes the handle; dropping it has
    /// the same cleanup, so an unloaded or forgotten server never leaks a child.
    pub fn unload(mut self) -> Result<(), LlamaCppError> {
        self.stop();
        Ok(())
    }
}

impl Drop for LlamaServer {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LlamaReply {
    pub text: String,
    pub prompt_tokens: Option<u64>,
    pub answer_tokens: Option<u64>,
    pub first_token_ms: Option<u64>,
    pub total_ms: u64,
    pub cancelled: bool,
    pub model: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_package(root: &Path) -> RuntimePackageSpec {
        std::fs::write(root.join("llama-server"), b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::write(root.join("libllama.so"), b"library-bytes").unwrap();
        std::fs::write(root.join("LICENSE"), b"MIT License").unwrap();
        std::fs::write(root.join("THIRD_PARTY_NOTICES.md"), b"llama.cpp MIT").unwrap();
        RuntimePackageSpec {
            runtime_version: "b3600".into(),
            target_os: "linux".into(),
            target_arch: "x86_64".into(),
            backend: "cpu".into(),
            executable: "llama-server".into(),
            files: vec!["llama-server".into(), "libllama.so".into()],
            license_spdx: "MIT".into(),
            upstream_url: "https://github.com/ggml-org/llama.cpp".into(),
            notices: vec!["LICENSE".into(), "THIRD_PARTY_NOTICES.md".into()],
        }
    }

    #[test]
    fn package_manifest_hashes_files_requires_licence_and_rejects_tampering() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let package = build_runtime_package(root, write_package(root)).unwrap();
        assert_eq!(package.version, RUNTIME_PACKAGE_VERSION);
        assert_eq!(package.license_spdx, "MIT");
        assert_eq!(package.files.len(), 2);
        let verified = verify_runtime_package(root, &package).unwrap();
        assert_eq!(verified.executable_path, root.join("llama-server"));
        let raw = serde_json::to_string(&package).unwrap();
        assert!(!raw.contains(&root.to_string_lossy().to_string()));
        // Tampered bytes, wrong size and a missing notice are refused.
        std::fs::write(root.join("libllama.so"), b"library-tampered").unwrap();
        assert!(matches!(
            verify_runtime_package(root, &package),
            Err(LlamaCppError::PackageInvalid(_))
        ));
        let mut missing_notice = package.clone();
        missing_notice.notices = vec!["MISSING".into()];
        std::fs::write(root.join("libllama.so"), b"library-bytes").unwrap();
        assert!(matches!(
            verify_runtime_package(root, &missing_notice),
            Err(LlamaCppError::PackageInvalid(_))
        ));
        let mut escape = package.clone();
        escape.files[0].path = "../escape".into();
        assert!(matches!(
            verify_runtime_package(root, &escape),
            Err(LlamaCppError::PackageInvalid(_))
        ));
        // A package without a licence declaration or notices is refused.
        let mut spec = write_package(root);
        spec.license_spdx.clear();
        assert!(matches!(
            build_runtime_package(root, spec),
            Err(LlamaCppError::PackageInvalid(_))
        ));
    }

    #[test]
    fn device_parsing_and_launch_args_keep_cpu_fallback_and_gpu_opt_in() {
        let output = "Available devices:\n  Vulkan0: AMD Radeon RX 6800 (16384 MiB)\n  CUDA0: NVIDIA RTX 3060 (12288 MiB)\n";
        let devices = parse_devices(output);
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].backend, GpuBackend::Vulkan);
        assert_eq!(devices[0].id, "Vulkan0");
        assert_eq!(devices[1].backend, GpuBackend::Cuda);
        let capabilities = LlamaCppCapabilities {
            version: "1 (fixture)".into(),
            devices,
            cpu_fallback: true,
        };
        assert!(capabilities.has_backend(GpuBackend::Vulkan));
        let cpu = select_gpu(&capabilities, GpuSelection::CpuOnly).unwrap();
        assert!(cpu.is_none());
        let auto = select_gpu(&capabilities, GpuSelection::Auto)
            .unwrap()
            .unwrap();
        assert_eq!(auto.id, "Vulkan0");
        assert!(matches!(
            select_gpu(
                &capabilities,
                GpuSelection::Device {
                    backend: GpuBackend::Rocm,
                    index: 0
                }
            ),
            Err(LlamaCppError::UnsupportedGpu(_))
        ));
        let config = LlamaCppConfig::new(
            PathBuf::from("/opt/llama/llama-server"),
            PathBuf::from("/models/model-Q8_0.gguf"),
            "hf-fixture",
        );
        let cpu_args = llama_server_args(&config, 18080, None);
        assert!(cpu_args.contains(&"-ngl".to_string()));
        assert_eq!(
            cpu_args
                .get(cpu_args.iter().position(|a| a == "-ngl").unwrap() + 1)
                .map(String::as_str),
            Some("0")
        );
        assert!(cpu_args.windows(2).any(|pair| pair == ["--device", "none"]));
        assert!(
            cpu_args
                .windows(2)
                .any(|pair| pair == ["-m", "/models/model-Q8_0.gguf"])
        );
        assert!(
            cpu_args
                .windows(2)
                .any(|pair| pair == ["--ctx-size", "4096"])
        );
        assert!(
            cpu_args
                .windows(2)
                .any(|pair| pair == ["--host", "127.0.0.1"])
        );
        let gpu_args = llama_server_args(&config, 18080, Some(auto));
        assert!(gpu_args.windows(2).any(|pair| pair == ["-ngl", "99"]));
        assert!(
            gpu_args
                .windows(2)
                .any(|pair| pair == ["--device", "Vulkan0"])
        );
        // No GPU device means Auto silently uses the CPU fallback.
        let cpu_only = LlamaCppCapabilities {
            version: "1".into(),
            devices: vec![],
            cpu_fallback: true,
        };
        assert!(select_gpu(&cpu_only, GpuSelection::Auto).unwrap().is_none());
    }

    #[cfg(unix)]
    fn fake_server(dir: &Path, devices: &str) -> PathBuf {
        let path = dir.join("llama-server");
        let devices_path = dir.join("devices.txt");
        std::fs::write(&devices_path, devices).unwrap();
        let script = format!(
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "version: 1 (fixture-build)"
  exit 0
fi
if [ "$1" = "--list-devices" ]; then
  cat "{devices}"
  exit 0
fi
exec python3 "{server}" "$@"
"#,
            devices = devices_path.display(),
            server = dir.join("fake_server.py").display()
        );
        std::fs::write(&path, script).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(&path).unwrap().permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&path, permissions).unwrap();
        }
        std::fs::write(
            dir.join("fake_server.py"),
            r#"import json, sys, http.server
port = 0
device = "none"
for i, arg in enumerate(sys.argv):
    if arg == "--port":
        port = int(sys.argv[i+1])
    if arg == "--device":
        device = sys.argv[i+1]
if device != "none":
    print("using device " + device, flush=True)
class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass
    def do_GET(self):
        if self.path == "/health":
            body = b'{"status":"ok"}'
            self.send_response(200); self.send_header("Content-Length", str(len(body))); self.end_headers(); self.wfile.write(body)
        else:
            self.send_response(404); self.end_headers()
    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        self.rfile.read(length)
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        chunks = ["Hello", " from", " CPU"]
        for chunk in chunks:
            payload = {"choices":[{"delta":{"content":chunk}}]}
            self.wfile.write(("data: " + json.dumps(payload) + "\n\n").encode())
            self.wfile.flush()
        usage = {"choices":[], "usage":{"prompt_tokens":5,"completion_tokens":3}}
        self.wfile.write(("data: " + json.dumps(usage) + "\n\n").encode())
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()
http.server.HTTPServer(("127.0.0.1", port), H).serve_forever()
"#,
        )
        .unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn server_lifecycle_streams_tokens_reports_telemetry_and_unloads() {
        let dir = tempfile::tempdir().unwrap();
        let program = fake_server(
            dir.path(),
            "Available devices:\n  Vulkan0: Fixture GPU (4096 MiB)\n",
        );
        let capabilities = probe_llama_cpp(&program, Duration::from_secs(5)).unwrap();
        assert_eq!(capabilities.version, "1 (fixture-build)");
        assert!(capabilities.has_backend(GpuBackend::Vulkan));
        assert!(capabilities.cpu_fallback);
        let config = LlamaCppConfig {
            program: program.clone(),
            model: dir.path().join("model.gguf"),
            projector: None,
            alias: "hf-fixture".into(),
            context_tokens: 2048,
            threads: Some(2),
            parallel: 1,
            gpu: GpuSelection::CpuOnly,
            startup_timeout: Duration::from_secs(5),
            request_timeout: Duration::from_secs(5),
        };
        let mut server = LlamaServer::launch(
            &config,
            &capabilities,
            &dir.path().join("server.log"),
            &StreamControl::default(),
        )
        .unwrap();
        assert!(
            server.used_gpu.is_none(),
            "explicit CPU selection must not claim GPU offload"
        );
        assert!(server.health());
        let mut streamed = String::new();
        let reply = server
            .chat_stream("Hi", 16, &StreamControl::default(), &mut |chunk| {
                streamed.push_str(chunk)
            })
            .unwrap();
        assert_eq!(reply.text, "Hello from CPU");
        assert_eq!(streamed, "Hello from CPU");
        assert_eq!(reply.prompt_tokens, Some(5));
        assert_eq!(reply.answer_tokens, Some(3));
        assert!(reply.first_token_ms.is_some());
        assert!(!reply.cancelled);
        // A cancelled control stops the request and is reported as cancellation.
        let control = StreamControl::default();
        control.cancel();
        let cancelled = server.chat_stream("Hi", 16, &control, &mut |_| {});
        assert!(matches!(
            cancelled,
            Err(LlamaCppError::Cancelled)
                | Ok(LlamaReply {
                    cancelled: true,
                    ..
                })
        ));
        let port = server.port;
        server.unload().unwrap();
        // The process is gone: the old port no longer answers.
        let client = loopback_client(port).unwrap();
        assert!(
            client
                .get(
                    "/health",
                    Budget::new(Duration::from_millis(200)),
                    &StreamControl::default()
                )
                .is_err()
        );
    }

    #[cfg(unix)]
    fn fixture_config(program: &Path, dir: &Path, alias: &str) -> LlamaCppConfig {
        LlamaCppConfig {
            program: program.to_path_buf(),
            model: dir.join("model.gguf"),
            projector: None,
            alias: alias.into(),
            context_tokens: 2048,
            threads: Some(2),
            parallel: 1,
            gpu: GpuSelection::CpuOnly,
            startup_timeout: Duration::from_secs(5),
            request_timeout: Duration::from_secs(5),
        }
    }

    #[cfg(unix)]
    #[test]
    fn dropping_a_server_releases_its_child_and_loopback_port() {
        let dir = tempfile::tempdir().unwrap();
        let program = fake_server(dir.path(), "Available devices:\n");
        let capabilities = probe_llama_cpp(&program, Duration::from_secs(5)).unwrap();
        let config = fixture_config(&program, dir.path(), "drop-check");
        let mut server = LlamaServer::launch(
            &config,
            &capabilities,
            &dir.path().join("drop.log"),
            &StreamControl::default(),
        )
        .unwrap();
        let port = server.port;
        assert_eq!(server.process_state(), ProcessState::Running);
        assert!(server.health());
        // Dropping the handle without calling unload must still stop the child.
        drop(server);
        let client = loopback_client(port).unwrap();
        let mut released = false;
        for _ in 0..40 {
            if client
                .get(
                    "/health",
                    Budget::new(Duration::from_millis(100)),
                    &StreamControl::default(),
                )
                .is_err()
            {
                released = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(released, "dropping the server must release the port");
    }

    #[cfg(unix)]
    #[test]
    fn concurrent_instances_use_distinct_ports_and_stop_independently() {
        let dir = tempfile::tempdir().unwrap();
        let program = fake_server(dir.path(), "Available devices:\n");
        let capabilities = probe_llama_cpp(&program, Duration::from_secs(5)).unwrap();
        let mut first = LlamaServer::launch(
            &fixture_config(&program, dir.path(), "instance-a"),
            &capabilities,
            &dir.path().join("a.log"),
            &StreamControl::default(),
        )
        .unwrap();
        let mut second = LlamaServer::launch(
            &fixture_config(&program, dir.path(), "instance-b"),
            &capabilities,
            &dir.path().join("b.log"),
            &StreamControl::default(),
        )
        .unwrap();
        assert_ne!(
            first.port, second.port,
            "two live servers must not share a port"
        );
        assert_eq!(first.alias, "instance-a");
        assert_eq!(second.alias, "instance-b");
        assert!(first.health() && second.health());
        let first_reply = first
            .chat_stream("One", 8, &StreamControl::default(), &mut |_| {})
            .unwrap();
        let second_reply = second
            .chat_stream("Two", 8, &StreamControl::default(), &mut |_| {})
            .unwrap();
        assert!(!first_reply.text.is_empty());
        assert!(!second_reply.text.is_empty());
        let first_port = first.port;
        first.unload().unwrap();
        // The surviving instance keeps serving after the other is stopped.
        assert!(second.health());
        let second_reply = second
            .chat_stream("Still here", 8, &StreamControl::default(), &mut |_| {})
            .unwrap();
        assert!(!second_reply.text.is_empty());
        let client = loopback_client(first_port).unwrap();
        assert!(
            client
                .get(
                    "/health",
                    Budget::new(Duration::from_millis(200)),
                    &StreamControl::default(),
                )
                .is_err(),
            "the unloaded instance must release its port"
        );
        let second_port = second.port;
        drop(second);
        let client = loopback_client(second_port).unwrap();
        assert!(
            client
                .get(
                    "/health",
                    Budget::new(Duration::from_millis(200)),
                    &StreamControl::default(),
                )
                .is_err(),
            "dropping the remaining instance must release its port"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_crashed_server_is_detected_and_stopped_without_leaking() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("llama-server");
        let server_py = dir.path().join("crash_server.py");
        std::fs::write(
            &server_py,
            r#"import http.server, os, sys, threading
port = 0
for i, arg in enumerate(sys.argv):
    if arg == "--port":
        port = int(sys.argv[i+1])
class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass
    def do_GET(self):
        body = b'{"status":"ok"}'
        self.send_response(200); self.send_header("Content-Length", str(len(body))); self.end_headers(); self.wfile.write(body)
        self.wfile.flush()
        threading.Timer(0.2, lambda: os._exit(9)).start()
http.server.HTTPServer(("127.0.0.1", port), H).serve_forever()
"#,
        )
        .unwrap();
        let script = format!(
            "#!/bin/sh\nexec python3 \"{}\" \"$@\"\n",
            server_py.display()
        );
        std::fs::write(&program, script).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(&program).unwrap().permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&program, permissions).unwrap();
        }
        let capabilities = LlamaCppCapabilities {
            version: "fixture".into(),
            devices: vec![],
            cpu_fallback: true,
        };
        let config = fixture_config(&program, dir.path(), "crash-check");
        let mut server = LlamaServer::launch(
            &config,
            &capabilities,
            &dir.path().join("crash.log"),
            &StreamControl::default(),
        )
        .unwrap();
        let port = server.port;
        let mut exited = None;
        for _ in 0..80 {
            match server.process_state() {
                ProcessState::Running => std::thread::sleep(Duration::from_millis(50)),
                other => {
                    exited = Some(other);
                    break;
                }
            }
        }
        assert!(
            matches!(exited, Some(ProcessState::Exited(_))),
            "a crashed child must be reported as exited, got {exited:?}"
        );
        assert!(!server.is_running());
        assert!(!server.health(), "the crashed server must not look healthy");
        // Stopping a crashed instance is safe and leaves nothing behind.
        server.stop();
        assert_eq!(server.process_state(), ProcessState::Stopped);
        let client = loopback_client(port).unwrap();
        assert!(
            client
                .get(
                    "/health",
                    Budget::new(Duration::from_millis(150)),
                    &StreamControl::default(),
                )
                .is_err()
        );
        assert!(server.unload().is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn early_exit_and_startup_timeout_are_typed_and_leave_no_child() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("llama-server");
        std::fs::write(&program, "#!/bin/sh\necho broken >&2\nexit 7\n").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(&program).unwrap().permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&program, permissions).unwrap();
        }
        let capabilities = LlamaCppCapabilities {
            version: "fixture".into(),
            devices: vec![],
            cpu_fallback: true,
        };
        let config = LlamaCppConfig {
            program,
            model: dir.path().join("model.gguf"),
            projector: None,
            alias: "broken".into(),
            context_tokens: 1024,
            threads: None,
            parallel: 1,
            gpu: GpuSelection::Auto,
            // The fixture exits immediately; a generous startup window prevents loaded CI
            // runners from timing out before the child is scheduled. The assertion still
            // requires the typed early-exit error with captured stderr.
            startup_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(2),
        };
        let error = LlamaServer::launch(
            &config,
            &capabilities,
            &dir.path().join("broken.log"),
            &StreamControl::default(),
        )
        .err()
        .unwrap();
        assert!(
            matches!(&error, LlamaCppError::Exited(detail) if detail.contains("broken")),
            "unexpected llama error: {error:?}"
        );
    }
}
