//! Desktop llama.cpp runtime lifecycle, streaming prompt, telemetry and
//! catalogue integration for direct GGUF files in the approved model library.

use crate::model::Model;
use crate::model::hf_storage::library_error_key;
use rc_core::providers::{ProviderConnection, ProviderKind};
use rc_huggingface::gguf::{GgufError, RuntimeKind, inspect_gguf_file};
use rc_huggingface::library::{LocalStorageConfig, STAGING_DIR, safe_join};
use rc_huggingface::register::{
    BINDING_STORE_VERSION, BenchmarkSample, BindingStore, InstallationProbe, RuntimeBinding,
};
use rc_llm::StreamControl;
use rc_runtime::llama_cpp::{
    GpuSelection, LlamaCppCapabilities, LlamaCppConfig, LlamaCppError, LlamaEndpoint, LlamaReply,
    LlamaServer, probe_llama_cpp,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct HfLlamaPrefs {
    pub version: u32,
    #[serde(default)]
    pub program: String,
    #[serde(default = "default_context")]
    pub context_tokens: u64,
    #[serde(default = "default_gpu")]
    pub gpu_mode: String,
}

fn default_context() -> u64 {
    4096
}

fn default_gpu() -> String {
    "auto".into()
}

impl Default for HfLlamaPrefs {
    fn default() -> Self {
        Self {
            version: 1,
            program: String::new(),
            context_tokens: default_context(),
            gpu_mode: default_gpu(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HfLlamaLoaded {
    pub binding_id: String,
    pub model: String,
    pub alias: String,
    pub port: u16,
    pub base_url: String,
    pub context_tokens: u64,
    pub version: String,
    pub gpu_requested: Option<String>,
    /// Device named by the runtime startup log (load evidence).
    pub gpu_used: Option<String>,
    /// Set only after a real local completion returned tokens on that backend.
    pub gpu_inference_verified: Option<String>,
    pub log_path: PathBuf,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HfLlamaTelemetry {
    pub first_token_ms: Option<u64>,
    pub total_ms: Option<u64>,
    pub prompt_tokens: Option<u64>,
    pub answer_tokens: Option<u64>,
    pub tokens_per_second: Option<f64>,
    pub backend: String,
    pub context_tokens: u64,
}

pub enum HfLlamaEvent {
    Probed {
        probe_id: u64,
        owner: String,
        result: Result<LlamaCppCapabilities, String>,
    },
    Loaded {
        action_id: u64,
        owner: String,
        binding_id: String,
        result: Result<Box<LlamaServer>, String>,
    },
    PromptChunk {
        action_id: u64,
        owner: String,
        chunk: String,
    },
    PromptDone {
        action_id: u64,
        owner: String,
        result: Result<LlamaReply, String>,
    },
    Benchmarked {
        action_id: u64,
        owner: String,
        binding_id: String,
        result: Result<InstallationProbe, String>,
    },
}

pub struct HfLlamaUi {
    pub program_input: String,
    pub context_input: String,
    pub gpu_auto: bool,
    pub capabilities: Option<LlamaCppCapabilities>,
    pub selected_binding: Option<String>,
    pub binding_context: u64,
    pub loaded: Option<HfLlamaLoaded>,
    pub prompt_input: String,
    pub streaming_text: String,
    pub reply: Option<String>,
    pub telemetry: Option<HfLlamaTelemetry>,
    pub probing: bool,
    pub loading: bool,
    pub streaming: bool,
    pub benchmarking: bool,
    pub message: Option<String>,
    pub error: Option<String>,
    bound_owner: String,
    probe_id: u64,
    action_id: u64,
    control: Option<StreamControl>,
    receiver: Option<Receiver<HfLlamaEvent>>,
    server: Option<LlamaServer>,
    endpoint: Option<LlamaEndpoint>,
    prefs_loaded: bool,
}

impl Default for HfLlamaUi {
    fn default() -> Self {
        Self {
            program_input: String::new(),
            context_input: "4096".into(),
            gpu_auto: true,
            capabilities: None,
            selected_binding: None,
            binding_context: 4096,
            loaded: None,
            prompt_input: String::new(),
            streaming_text: String::new(),
            reply: None,
            telemetry: None,
            probing: false,
            loading: false,
            streaming: false,
            benchmarking: false,
            message: None,
            error: None,
            bound_owner: String::new(),
            probe_id: 0,
            action_id: 0,
            control: None,
            receiver: None,
            server: None,
            endpoint: None,
            prefs_loaded: false,
        }
    }
}

fn llama_error_key(error: &LlamaCppError) -> String {
    match error {
        LlamaCppError::ProgramMissing => "hf.llama.err.program_missing".into(),
        LlamaCppError::ProgramFailed(_) => "hf.llama.err.probe_failed".into(),
        LlamaCppError::PackageInvalid(_) => "hf.llama.err.package".into(),
        LlamaCppError::UnsupportedGpu(_) => "hf.llama.err.gpu".into(),
        LlamaCppError::PortUnavailable => "hf.llama.err.launch".into(),
        LlamaCppError::LaunchFailed => "hf.llama.err.launch".into(),
        LlamaCppError::Exited(_) => "hf.llama.err.exited".into(),
        LlamaCppError::Timeout => "hf.llama.err.timeout".into(),
        LlamaCppError::NotReady => "hf.llama.err.launch".into(),
        LlamaCppError::Cancelled => "hf.llama.status.cancelled".into(),
        LlamaCppError::RequestFailed(_) => "hf.llama.err.request".into(),
        LlamaCppError::InvalidResponse => "hf.llama.err.request".into(),
        LlamaCppError::ModelInvalid(_) => "hf.llama.err.model".into(),
    }
}

fn now_seconds() -> i64 {
    chrono::Local::now().timestamp()
}

impl Model {
    fn hf_llama_prefs_path(&self) -> PathBuf {
        self.config_dir().join("hf_llama.json")
    }

    fn hf_llama_owner(&self) -> String {
        self.hf_owner()
    }

    pub(crate) fn hf_llama_reload_prefs(&mut self) {
        if self.hf_llama.prefs_loaded {
            return;
        }
        let prefs = std::fs::read(self.hf_llama_prefs_path())
            .ok()
            .and_then(|bytes| serde_json::from_slice::<HfLlamaPrefs>(&bytes).ok())
            .unwrap_or_default();
        if self.hf_llama.program_input.trim().is_empty() {
            self.hf_llama.program_input = prefs.program;
        }
        let context = prefs.context_tokens.clamp(256, 1_048_576);
        self.hf_llama.context_input = context.to_string();
        self.hf_llama.gpu_auto = prefs.gpu_mode != "cpu";
        self.hf_llama.prefs_loaded = true;
    }

    pub fn hf_llama_save_prefs(&mut self) -> Result<(), String> {
        let context = self
            .hf_llama
            .context_input
            .trim()
            .parse::<u64>()
            .unwrap_or(4096)
            .clamp(256, 1_048_576);
        let prefs = HfLlamaPrefs {
            version: 1,
            program: self.hf_llama.program_input.trim().to_string(),
            context_tokens: context,
            gpu_mode: if self.hf_llama.gpu_auto {
                "auto".into()
            } else {
                "cpu".into()
            },
        };
        let path = self.hf_llama_prefs_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|_| "hf.llama.err.prefs".to_string())?;
        }
        let bytes =
            serde_json::to_vec_pretty(&prefs).map_err(|_| "hf.llama.err.prefs".to_string())?;
        std::fs::write(&path, bytes).map_err(|_| "hf.llama.err.prefs".to_string())
    }

    /// Program path used by the first-run bootstrap backend.
    pub(crate) fn hf_llama_program_for_bootstrap(&mut self) -> Option<PathBuf> {
        self.hf_llama_program()
    }

    fn hf_llama_program(&mut self) -> Option<PathBuf> {
        #[cfg(test)]
        if let Some(program) = &self.hf_llama_program_override {
            return Some(program.clone());
        }
        let configured = self.hf_llama.program_input.trim();
        if !configured.is_empty() {
            let path = PathBuf::from(configured);
            if path.is_file() {
                return Some(path);
            }
        }
        let bundled = self
            .config_dir()
            .join("llama-runtime")
            .join(if cfg!(windows) {
                "llama-server.exe"
            } else {
                "llama-server"
            });
        if bundled.is_file() {
            return Some(bundled);
        }
        rc_runtime::local_service::find_program(
            &rc_core::system_info::SystemHost,
            &["llama-server"],
        )
    }

    pub(crate) fn hf_llama_reset_identity(&mut self) {
        if let Some(control) = self.hf_llama.control.take() {
            control.cancel();
        }
        if let Some(server) = self.hf_llama.server.take() {
            let _ = server.unload();
        }
        self.hf_llama.endpoint = None;
        self.hf_llama.loaded = None;
        self.hf_llama.capabilities = None;
        self.hf_llama.streaming_text.clear();
        self.hf_llama.reply = None;
        self.hf_llama.telemetry = None;
        self.hf_llama.probing = false;
        self.hf_llama.loading = false;
        self.hf_llama.streaming = false;
        self.hf_llama.benchmarking = false;
        self.hf_llama.message = None;
        self.hf_llama.error = None;
        self.hf_llama.receiver = None;
        self.hf_llama.bound_owner = self.hf_llama_owner();
    }

    pub(crate) fn hf_llama_identity_changed(&mut self) {
        let owner = self.hf_llama_owner();
        if self.hf_llama.bound_owner != owner {
            if !self.hf_llama.bound_owner.is_empty() {
                self.hf_llama_reset_identity();
                return;
            }
            self.hf_llama.bound_owner = owner;
        }
    }

    /// Bounded capability probe on a background worker.
    pub fn hf_llama_probe(&mut self) -> Result<(), String> {
        self.hf_llama_identity_changed();
        if self.hf_llama.probing || self.hf_llama.loading {
            return Err("hf.error.busy".into());
        }
        let Some(program) = self.hf_llama_program() else {
            self.hf_llama.error = Some("hf.llama.err.program_missing".into());
            return Err("hf.llama.err.program_missing".into());
        };
        self.hf_llama.probe_id = self.hf_llama.probe_id.wrapping_add(1);
        let probe_id = self.hf_llama.probe_id;
        let owner = self.hf_llama_owner();
        let (sender, receiver) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("rc-hf-llama-probe".into())
            .spawn(move || {
                let result = probe_llama_cpp(&program, Duration::from_secs(8))
                    .map_err(|error| llama_error_key(&error));
                let _ = sender.send(HfLlamaEvent::Probed {
                    probe_id,
                    owner,
                    result,
                });
            });
        if spawned.is_err() {
            return Err("hf.error.busy".into());
        }
        self.hf_llama.probing = true;
        self.hf_llama.error = None;
        self.hf_llama.receiver = Some(receiver);
        Ok(())
    }

    fn hf_llama_catalogue_detach(&mut self) {
        if let Some(binding_id) = self
            .hf_llama
            .loaded
            .as_ref()
            .map(|loaded| loaded.binding_id.clone())
        {
            if let Some(model) = self
                .settings
                .agent
                .model_catalog
                .models
                .iter_mut()
                .find(|model| model.id == binding_id)
            {
                model.enabled = false;
                model.removed_at = Some(now_seconds());
            }
            let connection_id = self.hf_llama.loaded.as_ref().and_then(|_| {
                self.settings
                    .agent
                    .model_catalog
                    .models
                    .iter()
                    .find(|model| model.id == binding_id)
                    .map(|model| model.connection_id.clone())
            });
            if let Some(connection_id) = connection_id
                && let Some(connection) = self
                    .settings
                    .agent
                    .model_catalog
                    .connections
                    .iter_mut()
                    .find(|connection| connection.id == connection_id)
            {
                connection.enabled = false;
            }
        }
    }

    /// Load a verified GGUF binding directly in a supervised llama.cpp child.
    pub fn hf_llama_load(&mut self, binding_id: &str) -> Result<(), String> {
        self.hf_llama_identity_changed();
        if self.hf_llama.loading || self.hf_llama.server.is_some() {
            return Err(if self.hf_llama.server.is_some() {
                "hf.llama.block.unload_first".into()
            } else {
                "hf.error.busy".into()
            });
        }
        let capabilities = self
            .hf_llama
            .capabilities
            .clone()
            .ok_or_else(|| "hf.llama.block.probe".to_string())?;
        let program = self
            .hf_llama_program()
            .ok_or_else(|| "hf.llama.err.program_missing".to_string())?;
        let _ = self.hf_register_load_bindings();
        let binding = self
            .hf_register
            .bindings
            .iter()
            .find(|binding| binding.id == binding_id && binding.runtime == RuntimeKind::LlamaCpp)
            .cloned()
            .ok_or_else(|| "hf.register.block.no_binding".to_string())?;
        let config = LocalStorageConfig::load(&self.hf_storage_config_path())
            .map_err(|error| library_error_key(&error).to_string())?;
        let library = config
            .libraries
            .iter()
            .find(|library| library.library_id == binding.library_id)
            .ok_or_else(|| "hf.download.block.target".to_string())?;
        if !library.root.is_dir() {
            return Err("hf.storage.err.unavailable".into());
        }
        let first_shard = binding
            .relative_files
            .iter()
            .find(|path| binding.projector.as_deref() != Some(path.as_str()))
            .ok_or_else(|| "hf.llama.err.model".to_string())?;
        let model_path =
            safe_join(&library.root, first_shard).map_err(|_| "hf.llama.err.model".to_string())?;
        if !model_path.is_file() {
            return Err("hf.llama.err.model".into());
        }
        inspect_gguf_file(&model_path).map_err(|error| match error {
            GgufError::NotGguf => "hf.register.err.not_gguf".to_string(),
            GgufError::UnsupportedVersion => "hf.register.err.unsupported_version".to_string(),
            _ => "hf.register.err.truncated".to_string(),
        })?;
        let projector = match binding.projector.as_deref() {
            Some(relative) => Some(
                safe_join(&library.root, relative).map_err(|_| "hf.llama.err.model".to_string())?,
            ),
            None => None,
        };
        let context_tokens = self
            .hf_llama
            .context_input
            .trim()
            .parse::<u64>()
            .unwrap_or(4096)
            .clamp(256, 1_048_576);
        let gpu = if self.hf_llama.gpu_auto {
            GpuSelection::Auto
        } else {
            GpuSelection::CpuOnly
        };
        let mut config = LlamaCppConfig::new(program, model_path, binding.registered_model.clone());
        config.projector = projector;
        config.context_tokens = context_tokens;
        config.gpu = gpu;
        let log_path = self
            .config_dir()
            .join("logs")
            .join(format!("llama-{}.log", binding_id.replace(['/', ':'], "-")));
        let control = StreamControl::default();
        self.hf_llama.control = Some(control.clone());
        self.hf_llama.action_id = self.hf_llama.action_id.wrapping_add(1);
        let action_id = self.hf_llama.action_id;
        let owner = self.hf_llama_owner();
        let binding_id_owned = binding.id.clone();
        let (sender, receiver) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("rc-hf-llama-load".into())
            .spawn(move || {
                let result = LlamaServer::launch(&config, &capabilities, &log_path, &control)
                    .map(Box::new)
                    .map_err(|error| llama_error_key(&error));
                let _ = sender.send(HfLlamaEvent::Loaded {
                    action_id,
                    owner,
                    binding_id: binding_id_owned,
                    result,
                });
            });
        if spawned.is_err() {
            self.hf_llama.control = None;
            return Err("hf.error.busy".into());
        }
        self.hf_llama.loading = true;
        self.hf_llama.error = None;
        self.hf_llama.message = Some("hf.llama.status.loading".into());
        self.hf_llama.receiver = Some(receiver);
        self.hf_llama.binding_context = context_tokens;
        Ok(())
    }

    /// Stop the child and release its memory; the catalogue entry is disabled.
    pub fn hf_llama_unload(&mut self) -> Result<(), String> {
        self.hf_llama_catalogue_detach();
        self.hf_llama.endpoint = None;
        self.hf_llama.loaded = None;
        self.hf_llama.telemetry = None;
        self.hf_llama.streaming_text.clear();
        if let Some(control) = self.hf_llama.control.take() {
            control.cancel();
        }
        if let Some(server) = self.hf_llama.server.take() {
            server.unload().map_err(|error| llama_error_key(&error))?;
        }
        self.hf_llama.streaming = false;
        self.hf_llama.message = Some("hf.llama.status.unloaded".into());
        Ok(())
    }

    /// Stream one prompt through the loaded server on a worker thread.
    pub fn hf_llama_prompt(&mut self) -> Result<(), String> {
        self.hf_llama_identity_changed();
        if self.hf_llama.streaming || self.hf_llama.benchmarking {
            return Err("hf.error.busy".into());
        }
        let Some(endpoint) = self.hf_llama.endpoint.clone() else {
            return Err("hf.llama.block.load".into());
        };
        let prompt = self.hf_llama.prompt_input.trim().to_string();
        if prompt.is_empty() {
            return Err("hf.register.block.prompt".into());
        }
        let control = StreamControl::default();
        self.hf_llama.control = Some(control.clone());
        self.hf_llama.action_id = self.hf_llama.action_id.wrapping_add(1);
        let action_id = self.hf_llama.action_id;
        let owner = self.hf_llama_owner();
        let (sender, receiver) = mpsc::channel();
        let chunk_sender = sender.clone();
        let chunk_owner = owner.clone();
        let spawned = std::thread::Builder::new()
            .name("rc-hf-llama-prompt".into())
            .spawn(move || {
                let result = endpoint
                    .chat_stream(&prompt, 256, &control, &mut |chunk| {
                        let _ = chunk_sender.send(HfLlamaEvent::PromptChunk {
                            action_id,
                            owner: chunk_owner.clone(),
                            chunk: chunk.to_string(),
                        });
                    })
                    .map_err(|error| llama_error_key(&error));
                let _ = sender.send(HfLlamaEvent::PromptDone {
                    action_id,
                    owner,
                    result,
                });
            });
        if spawned.is_err() {
            self.hf_llama.control = None;
            return Err("hf.error.busy".into());
        }
        self.hf_llama.streaming = true;
        self.hf_llama.streaming_text.clear();
        self.hf_llama.reply = None;
        self.hf_llama.error = None;
        self.hf_llama.receiver = Some(receiver);
        Ok(())
    }

    pub fn hf_llama_cancel(&mut self) -> bool {
        if let Some(control) = self.hf_llama.control.take() {
            control.cancel();
            true
        } else {
            false
        }
    }

    /// Optional bounded performance probe using the loaded llama.cpp server.
    pub fn hf_llama_benchmark(&mut self, binding_id: &str) -> Result<(), String> {
        self.hf_llama_identity_changed();
        if self.hf_llama.benchmarking || self.hf_llama.streaming {
            return Err("hf.error.busy".into());
        }
        let Some(endpoint) = self.hf_llama.endpoint.clone() else {
            return Err("hf.llama.block.load".into());
        };
        if self
            .hf_llama
            .loaded
            .as_ref()
            .is_none_or(|loaded| loaded.binding_id != binding_id)
        {
            return Err("hf.llama.block.load".into());
        }
        let control = StreamControl::default();
        self.hf_llama.control = Some(control.clone());
        self.hf_llama.action_id = self.hf_llama.action_id.wrapping_add(1);
        let action_id = self.hf_llama.action_id;
        let owner = self.hf_llama_owner();
        let binding_owned = binding_id.to_string();
        let (sender, receiver) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("rc-hf-llama-bench".into())
            .spawn(move || {
                let started = Instant::now();
                let mut samples = Vec::new();
                let mut failure = None;
                for _ in 0..3 {
                    if control.is_cancelled() {
                        break;
                    }
                    match endpoint.chat_stream(
                        "Reply with one short sentence about local models.",
                        32,
                        &control,
                        &mut |_| {},
                    ) {
                        Ok(reply) => samples.push(BenchmarkSample {
                            prompt_tokens: reply.prompt_tokens,
                            answer_tokens: reply.answer_tokens,
                            elapsed_ms: reply.total_ms.max(1),
                        }),
                        Err(error) => {
                            failure = Some(llama_error_key(&error));
                            break;
                        }
                    }
                }
                let result = match failure {
                    Some(error) if samples.is_empty() => Err(error),
                    _ => Ok(InstallationProbe::from_samples(
                        RuntimeKind::LlamaCpp,
                        endpoint.alias.clone(),
                        samples,
                        started.elapsed().as_millis() as u64,
                        now_seconds(),
                        control.is_cancelled(),
                        32,
                    )),
                };
                let _ = sender.send(HfLlamaEvent::Benchmarked {
                    action_id,
                    owner,
                    binding_id: binding_owned,
                    result,
                });
            });
        if spawned.is_err() {
            self.hf_llama.control = None;
            return Err("hf.error.busy".into());
        }
        self.hf_llama.benchmarking = true;
        self.hf_llama.error = None;
        self.hf_llama.message = Some("hf.register.status.benchmarking".into());
        self.hf_llama.receiver = Some(receiver);
        Ok(())
    }

    pub fn poll_hf_llama(&mut self) -> bool {
        self.hf_llama_identity_changed();
        let mut events = Vec::new();
        let mut disconnected = false;
        if let Some(receiver) = self.hf_llama.receiver.as_ref() {
            loop {
                match receiver.try_recv() {
                    Ok(event) => events.push(event),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        if disconnected {
            self.hf_llama.receiver = None;
            self.hf_llama.probing = false;
            self.hf_llama.loading = false;
            self.hf_llama.streaming = false;
            self.hf_llama.benchmarking = false;
        }
        let mut changed = false;
        for event in events {
            changed = true;
            self.apply_llama_event(event);
        }
        changed
    }

    fn apply_llama_event(&mut self, event: HfLlamaEvent) {
        match event {
            HfLlamaEvent::Probed {
                probe_id,
                owner,
                result,
            } => {
                self.hf_llama.receiver = None;
                self.hf_llama.probing = false;
                if probe_id != self.hf_llama.probe_id || owner != self.hf_llama_owner() {
                    return;
                }
                match result {
                    Ok(capabilities) => {
                        self.hf_llama.capabilities = Some(capabilities);
                        self.hf_llama.message = Some("hf.llama.status.probed".into());
                        let _ = self.hf_llama_save_prefs();
                    }
                    Err(key) => self.hf_llama.error = Some(key),
                }
            }
            HfLlamaEvent::Loaded {
                action_id,
                owner,
                binding_id,
                result,
            } => {
                self.hf_llama.receiver = None;
                self.hf_llama.loading = false;
                self.hf_llama.control = None;
                if action_id != self.hf_llama.action_id || owner != self.hf_llama_owner() {
                    if let Ok(server) = result {
                        let _ = server.unload();
                    }
                    return;
                }
                match result {
                    Ok(server) => {
                        let loaded = HfLlamaLoaded {
                            binding_id: binding_id.clone(),
                            model: server.endpoint().base_url.clone(),
                            alias: server.alias.clone(),
                            port: server.port,
                            base_url: server.base_url.clone(),
                            context_tokens: self.hf_llama.binding_context,
                            version: server.capabilities.version.clone(),
                            gpu_requested: server
                                .gpu_requested
                                .map(|backend| backend.label().to_string()),
                            gpu_used: server.used_gpu.map(|backend| backend.label().to_string()),
                            gpu_inference_verified: None,
                            log_path: server.log_path.clone(),
                        };
                        self.hf_llama.endpoint = Some(server.endpoint());
                        self.hf_llama.server = Some(*server);
                        self.hf_llama.loaded = Some(loaded.clone());
                        self.hf_llama.selected_binding = Some(binding_id.clone());
                        self.hf_llama_error_clear();
                        self.hf_llama_catalogue_attach(&loaded);
                        self.hf_llama.message = Some("hf.llama.status.loaded".into());
                    }
                    Err(key) => self.hf_llama.error = Some(key),
                }
            }
            HfLlamaEvent::PromptChunk {
                action_id,
                owner,
                chunk,
            } => {
                if action_id != self.hf_llama.action_id || owner != self.hf_llama_owner() {
                    return;
                }
                self.hf_llama.streaming_text.push_str(&chunk);
            }
            HfLlamaEvent::PromptDone {
                action_id,
                owner,
                result,
            } => {
                self.hf_llama.receiver = None;
                self.hf_llama.streaming = false;
                self.hf_llama.control = None;
                if action_id != self.hf_llama.action_id || owner != self.hf_llama_owner() {
                    return;
                }
                match result {
                    Ok(reply) => {
                        if !reply.cancelled
                            && (reply.answer_tokens.unwrap_or(0) > 0 || !reply.text.is_empty())
                            && let Some(loaded) = self.hf_llama.loaded.as_mut()
                            && loaded.gpu_inference_verified.is_none()
                        {
                            loaded.gpu_inference_verified = loaded.gpu_used.clone();
                        }
                        let tokens_per_second = reply
                            .answer_tokens
                            .zip(Some(reply.total_ms))
                            .filter(|(_, total)| *total > 0)
                            .map(|(tokens, total)| tokens as f64 * 1000.0 / total as f64);
                        self.hf_llama.telemetry = Some(HfLlamaTelemetry {
                            first_token_ms: reply.first_token_ms,
                            total_ms: Some(reply.total_ms),
                            prompt_tokens: reply.prompt_tokens,
                            answer_tokens: reply.answer_tokens,
                            tokens_per_second,
                            backend: self
                                .hf_llama
                                .loaded
                                .as_ref()
                                .map(|loaded| {
                                    loaded
                                        .gpu_inference_verified
                                        .clone()
                                        .or_else(|| loaded.gpu_used.clone())
                                        .unwrap_or_else(|| "CPU".into())
                                })
                                .unwrap_or_else(|| "CPU".into()),
                            context_tokens: self.hf_llama.binding_context,
                        });
                        self.hf_llama.reply = Some(reply.text.clone());
                        if reply.cancelled {
                            self.hf_llama.message = Some("hf.llama.status.cancelled".into());
                        }
                    }
                    Err(key) => self.hf_llama.error = Some(key),
                }
            }
            HfLlamaEvent::Benchmarked {
                action_id,
                owner,
                binding_id,
                result,
            } => {
                self.hf_llama.receiver = None;
                self.hf_llama.benchmarking = false;
                self.hf_llama.control = None;
                if action_id != self.hf_llama.action_id || owner != self.hf_llama_owner() {
                    return;
                }
                match result {
                    Ok(probe) => {
                        let cancelled = probe.cancelled;
                        self.hf_register_store_probe(&binding_id, probe);
                        self.hf_llama.message = Some(
                            if cancelled {
                                "hf.register.status.benchmark_cancelled"
                            } else {
                                "hf.register.status.benchmarked"
                            }
                            .into(),
                        );
                    }
                    Err(key) => self.hf_llama.error = Some(key),
                }
            }
        }
    }

    fn hf_llama_error_clear(&mut self) {
        self.hf_llama.error = None;
    }

    pub(crate) fn hf_llama_catalogue_attach(&mut self, loaded: &HfLlamaLoaded) {
        let connection_id = "llama-cpp-local".to_string();
        let base_url = loaded.base_url.clone();
        if let Some(connection) = self
            .settings
            .agent
            .model_catalog
            .connections
            .iter_mut()
            .find(|connection| connection.id == connection_id)
        {
            connection.kind = ProviderKind::LlamaCpp;
            connection.base_url = base_url;
            connection.enabled = true;
        } else {
            let mut connection = ProviderConnection::new(connection_id.clone(), base_url);
            connection.kind = ProviderKind::LlamaCpp;
            self.settings
                .agent
                .model_catalog
                .connections
                .push(connection);
        }
        let profile = rc_core::model_catalog::ModelProfile {
            id: loaded.binding_id.clone(),
            connection_id,
            model_id: loaded.alias.clone(),
            enabled: true,
            local: true,
            context_tokens: Some(loaded.context_tokens),
            capabilities: [rc_core::model_catalog::Capability::Text]
                .into_iter()
                .collect(),
            ..Default::default()
        };
        self.settings
            .agent
            .model_catalog
            .models
            .retain(|model| model.id != profile.id);
        self.settings.agent.model_catalog.models.push(profile);
    }
}

/// Local profile path helper for diagnostics and tests.
pub fn llama_binding_store_path(config_dir: &Path) -> PathBuf {
    config_dir.join("model-bindings.json")
}

/// Keep the staging directory constant referenced for UI guidance only.
pub fn llama_staging_dir() -> &'static str {
    STAGING_DIR
}

/// Validate and save one llama.cpp binding in tests through the shared store.
pub fn save_llama_binding(config_dir: &Path, binding: &RuntimeBinding) -> Result<(), String> {
    let mut store = BindingStore::load(&llama_binding_store_path(config_dir))?;
    let mut binding = binding.clone();
    binding.version = BINDING_STORE_VERSION;
    store.upsert(binding)?;
    store.save(&llama_binding_store_path(config_dir))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::model::Model;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_huggingface::library::{LibraryId, read_descriptor};

    fn gguf_bytes() -> Vec<u8> {
        let mut bytes = b"GGUF".to_vec();
        bytes.extend(3u32.to_le_bytes());
        bytes.extend(2u64.to_le_bytes());
        bytes.extend(0u64.to_le_bytes());
        bytes.extend(vec![0u8; 64]);
        bytes
    }

    #[cfg(unix)]
    fn fake_server(dir: &Path, args_file: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let devices = dir.join("devices.txt");
        std::fs::write(
            &devices,
            "Available devices:\n  Vulkan0: Fixture GPU (4096 MiB)\n",
        )
        .unwrap();
        let script = format!(
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  echo \"version: 1 (fixture-build)\"\n  exit 0\nfi\nif [ \"$1\" = \"--list-devices\" ]; then\n  cat \"{}\"\n  exit 0\nfi\nexec python3 \"{}\" --args-file \"{}\" \"$@\"\n",
            devices.display(),
            dir.join("fake_llama.py").display(),
            args_file.display()
        );
        let path = dir.join("llama-server");
        std::fs::write(&path, script).unwrap();
        let mut permissions = std::fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&path, permissions).unwrap();
        std::fs::write(
            dir.join("fake_llama.py"),
            r#"import json, sys, http.server
args = sys.argv[1:]
args_file = None
if "--args-file" in args:
    i = args.index("--args-file")
    args_file = args[i+1]
    args = args[:i] + args[i+2:]
port = 0
device = "none"
for i, arg in enumerate(args):
    if arg == "--port":
        port = int(args[i+1])
    if arg == "--device":
        device = args[i+1]
if args_file:
    with open(args_file, "w") as handle:
        json.dump(args, handle)
if device != "none":
    print("using device " + device, flush=True)
class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass
    def do_GET(self):
        if self.path == "/health":
            body = b'{"status":"ok"}'
            self.send_response(200); self.send_header("Content-Length", str(len(body))); self.end_headers(); self.wfile.write(body)
        elif self.path == "/v1/models":
            body = json.dumps({"data":[{"id":"hf-fixture"}]}).encode()
            self.send_response(200); self.send_header("Content-Length", str(len(body))); self.end_headers(); self.wfile.write(body)
        else:
            self.send_response(404); self.end_headers()
    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        self.rfile.read(length)
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        for chunk in ["Hello", " from", " llama.cpp"]:
            payload = {"choices":[{"delta":{"content":chunk}}]}
            self.wfile.write(("data: " + json.dumps(payload) + "\n\n").encode()); self.wfile.flush()
        usage = {"choices":[], "usage":{"prompt_tokens":5,"completion_tokens":3}}
        self.wfile.write(("data: " + json.dumps(usage) + "\n\n").encode())
        self.wfile.write(b"data: [DONE]\n\n"); self.wfile.flush()
http.server.HTTPServer(("127.0.0.1", port), H).serve_forever()
"#,
        )
        .unwrap();
        path
    }

    fn wait_llama(
        model: &mut Model,
        timeout: Duration,
        predicate: impl Fn(&Model) -> bool,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            model.poll_hf_llama();
            if predicate(model) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[cfg(unix)]
    fn setup(dir: &Path) -> (Model, String, PathBuf) {
        let config = dir.join("cfg");
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(dir),
            Location::local(dir),
        );
        model.config_dir_override = Some(config.clone());
        model.hf_storage_create_default().unwrap();
        let root = config.join("models");
        let content = gguf_bytes();
        std::fs::write(root.join("model-Q8_0.gguf"), &content).unwrap();
        let descriptor = read_descriptor(&root).unwrap();
        let binding = RuntimeBinding {
            version: BINDING_STORE_VERSION,
            id: "hfb-fixture-llama".into(),
            owner: model.hf_owner(),
            repo_id: "org/model".into(),
            commit: "0123456789abcdef0123456789abcdef01234567".into(),
            variant: "model-Q8_0.gguf".into(),
            library_id: LibraryId::parse(&descriptor.library_id.0).unwrap(),
            runtime: RuntimeKind::LlamaCpp,
            registered_model: "hf-fixture".into(),
            relative_files: vec!["model-Q8_0.gguf".into()],
            projector: None,
            copy_required: false,
            created_at: 1,
            last_test: None,
            last_benchmark: None,
            removed_at: None,
        };
        let mut store = BindingStore::load(&config.join("model-bindings.json")).unwrap();
        store.upsert(binding).unwrap();
        store.save(&config.join("model-bindings.json")).unwrap();
        model.hf_register_load_bindings().unwrap();
        let args_file = dir.join("llama-args.json");
        let program = fake_server(dir, &args_file);
        model.hf_llama_reload_prefs();
        model.hf_llama_program_override = Some(program);
        (model, root.display().to_string(), args_file)
    }

    #[cfg(unix)]
    #[test]
    fn cpu_fallback_loads_directly_streams_benchmarks_and_wires_catalogue() {
        let dir = tempfile::tempdir().unwrap();
        let (mut model, _root, args_file) = setup(dir.path());
        model.hf_llama.gpu_auto = false;
        model.hf_llama.context_input = "2048".into();
        model.hf_llama_probe().unwrap();
        assert!(wait_llama(&mut model, Duration::from_secs(5), |model| {
            !model.hf_llama.probing && model.hf_llama.capabilities.is_some()
        }));
        let capabilities = model.hf_llama.capabilities.clone().unwrap();
        assert_eq!(capabilities.version, "1 (fixture-build)");
        assert!(capabilities.has_backend(rc_runtime::llama_cpp::GpuBackend::Vulkan));
        model.hf_llama_load("hfb-fixture-llama").unwrap();
        assert!(wait_llama(&mut model, Duration::from_secs(5), |model| {
            !model.hf_llama.loading && model.hf_llama.loaded.is_some()
        }));
        let loaded = model.hf_llama.loaded.clone().unwrap();
        assert_eq!(loaded.context_tokens, 2048);
        assert!(loaded.gpu_used.is_none() && loaded.gpu_requested.is_none());
        assert!(loaded.base_url.starts_with("http://127.0.0.1:"));
        let args: Vec<String> =
            serde_json::from_slice(&std::fs::read(&args_file).unwrap()).unwrap();
        assert!(args.windows(2).any(|pair| pair == ["-ngl", "0"]));
        assert!(args.windows(2).any(|pair| pair == ["--device", "none"]));
        assert!(args.windows(2).any(|pair| pair == ["--ctx-size", "2048"]));
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "-m" && pair[1].ends_with("model-Q8_0.gguf"))
        );
        // Direct reference: the library still has only the single verified GGUF
        // file (plus the portable descriptor), never a runtime copy.
        let gguf_count = std::fs::read_dir(dir.path().join("cfg/models"))
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry.file_type().is_ok_and(|kind| kind.is_file())
                    && entry.path().extension().is_some_and(|ext| ext == "gguf")
            })
            .count();
        assert_eq!(gguf_count, 1);
        // Catalogue has an enabled local llama.cpp connection and profile.
        let connection = model
            .settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| connection.kind == ProviderKind::LlamaCpp)
            .unwrap();
        assert!(connection.enabled && connection.base_url == loaded.base_url);
        let profile = model
            .settings
            .agent
            .model_catalog
            .models
            .iter()
            .find(|model| model.id == "hfb-fixture-llama")
            .unwrap();
        assert!(profile.enabled && profile.local && profile.model_id == "hf-fixture");
        assert_eq!(profile.context_tokens, Some(2048));

        model.hf_llama.prompt_input = "Hi".into();
        model.hf_llama_prompt().unwrap();
        assert!(wait_llama(&mut model, Duration::from_secs(5), |model| {
            !model.hf_llama.streaming && model.hf_llama.reply.is_some()
        }));
        assert_eq!(
            model.hf_llama.reply.as_deref(),
            Some("Hello from llama.cpp")
        );
        assert_eq!(model.hf_llama.streaming_text, "Hello from llama.cpp");
        let telemetry = model.hf_llama.telemetry.clone().unwrap();
        assert_eq!(telemetry.prompt_tokens, Some(5));
        assert_eq!(telemetry.answer_tokens, Some(3));
        assert!(telemetry.first_token_ms.is_some());
        assert!(telemetry.tokens_per_second.is_some());
        assert_eq!(telemetry.backend, "CPU");

        model.hf_llama_benchmark("hfb-fixture-llama").unwrap();
        assert!(wait_llama(&mut model, Duration::from_secs(5), |model| {
            !model.hf_llama.benchmarking
        }));
        let stored = BindingStore::load(&model.hf_register_bindings_path()).unwrap();
        let probe = stored
            .active("hfb-fixture-llama")
            .unwrap()
            .last_benchmark
            .clone()
            .unwrap();
        assert_eq!(probe.samples.len(), 3);
        assert_eq!(probe.runtime, RuntimeKind::LlamaCpp);
        assert!(probe.tokens_per_second().is_some());

        model.hf_llama_unload().unwrap();
        assert!(model.hf_llama.loaded.is_none() && model.hf_llama.endpoint.is_none());
        let profile = model
            .settings
            .agent
            .model_catalog
            .models
            .iter()
            .find(|model| model.id == "hfb-fixture-llama")
            .unwrap();
        assert!(!profile.enabled && profile.removed_at.is_some());
        let connection = model
            .settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| connection.kind == ProviderKind::LlamaCpp)
            .unwrap();
        assert!(!connection.enabled);
    }

    #[cfg(unix)]
    #[test]
    fn auto_gpu_requests_vulkan_and_verifies_it_only_after_real_inference() {
        let dir = tempfile::tempdir().unwrap();
        let (mut model, _root, args_file) = setup(dir.path());
        model.hf_llama.gpu_auto = true;
        model.hf_llama_probe().unwrap();
        assert!(wait_llama(&mut model, Duration::from_secs(5), |model| {
            model.hf_llama.capabilities.is_some()
        }));
        model.hf_llama_load("hfb-fixture-llama").unwrap();
        assert!(wait_llama(&mut model, Duration::from_secs(5), |model| {
            !model.hf_llama.loading && model.hf_llama.loaded.is_some()
        }));
        let loaded = model.hf_llama.loaded.clone().unwrap();
        assert_eq!(loaded.gpu_requested.as_deref(), Some("Vulkan"));
        assert_eq!(loaded.gpu_used.as_deref(), Some("Vulkan"));
        assert_eq!(
            loaded.gpu_inference_verified, None,
            "a startup log line is load evidence, not proof of inference"
        );
        let args: Vec<String> =
            serde_json::from_slice(&std::fs::read(&args_file).unwrap()).unwrap();
        assert!(args.windows(2).any(|pair| pair == ["-ngl", "99"]));
        assert!(args.windows(2).any(|pair| pair == ["--device", "Vulkan0"]));
        model.hf_llama.prompt_input = "Hello".into();
        model.hf_llama_prompt().unwrap();
        assert!(wait_llama(&mut model, Duration::from_secs(5), |model| {
            !model.hf_llama.streaming
        }));
        let verified = model.hf_llama.loaded.clone().unwrap();
        assert_eq!(verified.gpu_inference_verified.as_deref(), Some("Vulkan"));
        assert_eq!(
            model
                .hf_llama
                .telemetry
                .as_ref()
                .map(|telemetry| telemetry.backend.as_str()),
            Some("Vulkan")
        );
        assert_eq!(
            model.hf_llama.telemetry.as_ref().unwrap().answer_tokens,
            Some(3)
        );
        model.hf_llama_unload().unwrap();
    }
}
