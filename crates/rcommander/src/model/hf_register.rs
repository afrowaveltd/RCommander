//! HF.4 desktop registration and first local use: verified runtime detection,
//! plain-language recommendation, reviewed registration, local prompt test and
//! safe unregistration.

use crate::model::Model;
use rc_core::hardware::Fit;
use rc_core::providers::{ProviderConnection, ProviderKind};
use rc_huggingface::download::ReviewReceipt;
use rc_huggingface::gguf::{
    DEFAULT_LOCAL_CONTEXT, GgufError, HardwareEvidence, RuntimeAdvice, RuntimeEvidence,
    RuntimeKind, advise_runtimes, inspect_gguf_file, llama_cpp_command,
};
use rc_huggingface::library::{STAGING_DIR, safe_join};
use rc_huggingface::register::{
    BINDING_STORE_VERSION, BenchmarkSample, BindingStore, InstallationProbe, LocalPromptReply,
    LocalPromptRequest, LocalTestResult, RuntimeBinding,
};
use rc_llm::http::Target;
use rc_runtime::local_service::{HttpProbe, LocalEngine, ServiceState, find_program, identify};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

/// Backend boundary for the actual engine mutation and local prompt. Production
/// uses the installed engine interfaces; tests inject a recording backend.
pub trait HfRegisterBackend: Send + Sync {
    fn register_ollama(
        &self,
        model_name: &str,
        first_shard: &Path,
        work_dir: &Path,
    ) -> Result<(), String>;
    fn unregister_ollama(&self, model_name: &str) -> Result<(), String>;
    fn prompt(&self, request: &LocalPromptRequest) -> Result<LocalPromptReply, String>;
    /// One measured generation for the optional installation performance probe.
    fn benchmark(&self, request: &LocalPromptRequest) -> Result<BenchmarkSample, String>;
    fn llama_cpp_program(&self) -> Option<PathBuf>;
}

#[derive(Clone, Debug)]
pub struct HfRegisterPreview {
    pub receipt_id: String,
    pub repo_id: String,
    pub commit: String,
    pub variant: String,
    pub library_name: String,
    pub library_root: PathBuf,
    pub runtime: RuntimeKind,
    pub model_name: String,
    pub gguf_version: u32,
    pub architecture: Option<String>,
    pub files: Vec<String>,
    pub first_shard: String,
    pub projector: Option<String>,
    pub weights_bytes: u64,
    pub projector_bytes: u64,
    pub copy_required: bool,
    pub extra_copy_bytes: u64,
    pub ram_fit: Fit,
    pub vram_fit: Fit,
    pub estimated_need_bytes: Option<u64>,
    pub reason_key: String,
    pub recommended: bool,
    pub can_register: bool,
    pub blocker: Option<String>,
    pub command_preview: Option<Vec<String>>,
}

pub enum HfRegisterEvent {
    Probed {
        probe_id: u64,
        owner: String,
        evidence: Vec<RuntimeEvidence>,
        hardware: HardwareEvidence,
    },
    Registered {
        action_id: u64,
        owner: String,
        result: Result<Box<RuntimeBinding>, String>,
    },
    Prompted {
        action_id: u64,
        owner: String,
        binding_id: String,
        result: Result<LocalPromptReply, String>,
    },
    Unregistered {
        action_id: u64,
        owner: String,
        binding_id: String,
        result: Result<(), String>,
    },
    Benchmarked {
        action_id: u64,
        owner: String,
        binding_id: String,
        result: Result<InstallationProbe, String>,
    },
}

#[derive(Default)]
pub struct HfRegisterUi {
    pub evidence: Vec<RuntimeEvidence>,
    pub hardware: HardwareEvidence,
    pub advice: Vec<RuntimeAdvice>,
    pub bindings: Vec<RuntimeBinding>,
    pub selected_runtime: Option<RuntimeKind>,
    pub model_name: String,
    pub preview: Option<HfRegisterPreview>,
    pub probing: bool,
    pub busy: bool,
    pub prompt_input: String,
    pub prompt_reply: Option<String>,
    pub benchmark: Option<InstallationProbe>,
    pub benchmarking: bool,
    pub message: Option<String>,
    pub error: Option<String>,
    pub show_panel: bool,
    bound_owner: String,
    probe_id: u64,
    action_id: u64,
    benchmark_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    benchmark_binding: Option<String>,
    receiver: Option<Receiver<HfRegisterEvent>>,
}

fn now_seconds() -> i64 {
    chrono::Local::now().timestamp()
}

fn bounded_detail(text: &str) -> String {
    text.trim().chars().take(240).collect()
}

fn valid_model_name(name: &str) -> bool {
    let name = name.trim();
    !name.is_empty()
        && name.len() <= 128
        && name.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b':' | b'/')
        })
}

/// Inspect the configured local connections once (read-only probes) plus the
/// installed llama.cpp binary. No engine is started and no configuration changed.
pub fn detect_runtime_evidence(connections: &[ProviderConnection]) -> Vec<RuntimeEvidence> {
    let mut evidence = Vec::new();
    let llama = find_program(&rc_core::system_info::SystemHost, &["llama-server"]);
    evidence.push(RuntimeEvidence {
        kind: RuntimeKind::LlamaCpp,
        present: llama.is_some(),
        version: None,
        can_register_gguf: llama.is_some(),
        copies_bytes: false,
        detail: Some(if llama.is_some() {
            "hf.register.detail.llama_found".into()
        } else {
            "hf.register.detail.llama_missing".into()
        }),
    });
    let ollama_connection = connections.iter().find(|connection| {
        connection.enabled
            && connection.kind == ProviderKind::Ollama
            && connection.base_url.starts_with("http://127.0.0.1")
    });
    let (ollama_present, ollama_version, ollama_detail) = match ollama_connection {
        Some(connection) => match Target::parse(&connection.base_url) {
            Ok(target) => {
                let probe = HttpProbe::new(target, LocalEngine::Ollama.probe_budget());
                match identify(LocalEngine::Ollama, &probe) {
                    ServiceState::Ready { evidence } => {
                        (true, Some(bounded_detail(&evidence)), None)
                    }
                    ServiceState::Starting { evidence: _ } => (
                        false,
                        None,
                        Some("hf.register.detail.ollama_starting".into()),
                    ),
                    _ => (
                        false,
                        None,
                        Some("hf.register.detail.ollama_unavailable".into()),
                    ),
                }
            }
            Err(_) => (
                false,
                None,
                Some("hf.register.detail.ollama_invalid".into()),
            ),
        },
        None => (false, None, Some("hf.register.detail.ollama_none".into())),
    };
    evidence.push(RuntimeEvidence {
        kind: RuntimeKind::Ollama,
        present: ollama_present,
        version: ollama_version,
        can_register_gguf: ollama_present,
        copies_bytes: true,
        detail: Some(ollama_detail.unwrap_or_else(|| "hf.register.detail.ollama_ready".into())),
    });
    let strata_connection = connections.iter().find(|connection| {
        connection.enabled
            && connection.kind == ProviderKind::Strata
            && connection.base_url.starts_with("http://127.0.0.1")
    });
    let strata_present = strata_connection.is_some_and(|connection| {
        Target::parse(&connection.base_url).is_ok_and(|target| {
            let probe = HttpProbe::new(target, LocalEngine::Strata.probe_budget());
            matches!(
                identify(LocalEngine::Strata, &probe),
                ServiceState::Ready { .. }
            )
        })
    });
    evidence.push(RuntimeEvidence {
        kind: RuntimeKind::Strata,
        present: strata_present,
        version: None,
        can_register_gguf: false,
        copies_bytes: false,
        detail: Some("hf.register.detail.strata_unsupported".into()),
    });
    evidence
}

/// Production backend: the installed Ollama CLI/HTTP interface and existing
/// provider transport. It never touches the model library files.
pub struct LocalRegisterBackend {
    ollama_base_url: Option<String>,
    ollama_program: Option<PathBuf>,
}

impl LocalRegisterBackend {
    pub fn detect(config_dir: PathBuf, connections: &[ProviderConnection]) -> Self {
        let ollama_connection = connections.iter().find(|connection| {
            connection.enabled
                && connection.kind == ProviderKind::Ollama
                && connection.base_url.starts_with("http://127.0.0.1")
        });
        let _ = config_dir;
        Self {
            ollama_base_url: ollama_connection.map(|connection| connection.base_url.clone()),
            ollama_program: find_program(&rc_core::system_info::SystemHost, &["ollama"]),
        }
    }

    fn ollama_host_env(&self) -> Option<String> {
        self.ollama_base_url
            .as_deref()
            .and_then(|url| url.strip_prefix("http://"))
            .map(|rest| rest.trim_end_matches('/').to_string())
    }

    fn ollama_provider(&self) -> Result<rc_llm::OllamaProvider, String> {
        let base = self
            .ollama_base_url
            .clone()
            .ok_or_else(|| "hf.register.err.ollama_missing".to_string())?;
        Ok(rc_llm::OllamaProvider::new(base).with_timeout(Duration::from_secs(30)))
    }
}

fn run_bounded(
    mut command: std::process::Command,
    timeout: Duration,
) -> Result<std::process::Output, String> {
    let mut child = command
        .spawn()
        .map_err(|_| "hf.register.err.engine_failed".to_string())?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                return child
                    .wait_with_output()
                    .map_err(|_| "hf.register.err.engine_failed".to_string());
            }
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(100));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("hf.register.err.timeout".into());
            }
        }
    }
}

impl HfRegisterBackend for LocalRegisterBackend {
    fn register_ollama(
        &self,
        model_name: &str,
        first_shard: &Path,
        work_dir: &Path,
    ) -> Result<(), String> {
        let program = self
            .ollama_program
            .clone()
            .ok_or_else(|| "hf.register.err.ollama_missing".to_string())?;
        let provider = self.ollama_provider()?;
        let modelfile = work_dir.join(format!(
            "Modelfile.hf-{}",
            model_name.replace([':', '/'], "-")
        ));
        let body = format!("FROM {}\n", first_shard.to_string_lossy());
        std::fs::write(&modelfile, body)
            .map_err(|_| "hf.register.err.engine_failed".to_string())?;
        let mut command = std::process::Command::new(&program);
        command.args(["create", model_name, "-f"]).arg(&modelfile);
        if let Some(host) = self.ollama_host_env() {
            command.env("OLLAMA_HOST", host);
        }
        let output = run_bounded(command, Duration::from_secs(180));
        let _ = std::fs::remove_file(&modelfile);
        let output = output?;
        if !output.status.success() {
            let detail = String::from_utf8_lossy(&output.stderr);
            return Err(format!(
                "hf.register.err.engine_failed: {}",
                bounded_detail(&detail)
            ));
        }
        // Verify the model is listed by the engine; a zero exit alone is not proof.
        use rc_llm::Provider;
        let models = provider
            .list_models()
            .map_err(|_| "hf.register.err.verify_failed".to_string())?;
        let present = models.iter().any(|model| {
            model.id == model_name
                || model.id == format!("{model_name}:latest")
                || model.id.strip_suffix(":latest") == Some(model_name)
        });
        if present {
            Ok(())
        } else {
            Err("hf.register.err.verify_failed".into())
        }
    }

    fn unregister_ollama(&self, model_name: &str) -> Result<(), String> {
        use rc_llm::Provider;
        let provider = self.ollama_provider()?;
        provider
            .remove_model(model_name)
            .map_err(|_| "hf.register.err.engine_failed".to_string())?;
        // Verify the engine no longer lists it.
        let models = provider.list_models().unwrap_or_default();
        if models.iter().any(|model| model.id == model_name) {
            Err("hf.register.err.verify_failed".into())
        } else {
            Ok(())
        }
    }

    fn prompt(&self, request: &LocalPromptRequest) -> Result<LocalPromptReply, String> {
        match request.runtime {
            RuntimeKind::Ollama => {
                use rc_llm::Provider;
                let provider = self.ollama_provider()?;
                let mut chat = rc_llm::ChatRequest::new(
                    request.registered_model.clone(),
                    vec![rc_llm::Message::user(request.prompt.clone())],
                );
                chat.max_output_tokens = Some(request.max_tokens as u64);
                let reply = provider.chat(&chat).map_err(|error| {
                    format!(
                        "hf.register.err.prompt_failed: {}",
                        bounded_detail(&error.to_string())
                    )
                })?;
                Ok(LocalPromptReply {
                    runtime: RuntimeKind::Ollama,
                    model: request.registered_model.clone(),
                    text: reply.content,
                })
            }
            RuntimeKind::LlamaCpp => {
                // A verified llama.cpp launch/prompt adapter is not part of this
                // build; report that plainly instead of pretending to run it.
                Err("hf.register.err.llama_prompt_unverified".into())
            }
            RuntimeKind::Strata => Err("hf.register.err.strata_unsupported".into()),
        }
    }

    fn benchmark(&self, request: &LocalPromptRequest) -> Result<BenchmarkSample, String> {
        match request.runtime {
            RuntimeKind::Ollama => {
                use rc_llm::Provider;
                let provider = self.ollama_provider()?;
                let mut chat = rc_llm::ChatRequest::new(
                    request.registered_model.clone(),
                    vec![rc_llm::Message::user(request.prompt.clone())],
                );
                chat.max_output_tokens = Some(request.max_tokens as u64);
                let started = Instant::now();
                let reply = provider.chat(&chat).map_err(|error| {
                    format!(
                        "hf.register.err.prompt_failed: {}",
                        bounded_detail(&error.to_string())
                    )
                })?;
                let elapsed_ms = started.elapsed().as_millis().max(1) as u64;
                Ok(BenchmarkSample {
                    prompt_tokens: reply.prompt_tokens,
                    answer_tokens: reply.answer_tokens,
                    elapsed_ms,
                })
            }
            RuntimeKind::LlamaCpp => Err("hf.register.err.llama_prompt_unverified".into()),
            RuntimeKind::Strata => Err("hf.register.err.strata_unsupported".into()),
        }
    }

    fn llama_cpp_program(&self) -> Option<PathBuf> {
        find_program(&rc_core::system_info::SystemHost, &["llama-server"])
    }
}

impl Model {
    pub fn hf_register_bindings_path(&self) -> PathBuf {
        self.config_dir().join("model-bindings.json")
    }

    fn hf_register_owner(&self) -> String {
        self.hf_owner()
    }

    fn hf_register_backend(&self) -> Arc<dyn HfRegisterBackend> {
        #[cfg(test)]
        if let Some(backend) = &self.hf_register_backend_override {
            return Arc::clone(backend);
        }
        let connections = self.hf_register_connections();
        Arc::new(LocalRegisterBackend::detect(
            self.config_dir(),
            &connections,
        ))
    }

    fn hf_register_connections(&self) -> Vec<ProviderConnection> {
        self.settings.agent.model_catalog.connections.clone()
    }

    pub(crate) fn hf_register_reset_identity(&mut self) {
        if let Some(receiver) = self.hf_register.receiver.take() {
            drop(receiver);
        }
        self.hf_register.evidence.clear();
        self.hf_register.advice.clear();
        self.hf_register.bindings.clear();
        self.hf_register.preview = None;
        self.hf_register.prompt_reply = None;
        self.hf_register.probing = false;
        self.hf_register.busy = false;
        self.hf_register.error = None;
        self.hf_register.message = None;
        self.hf_register.bound_owner = self.hf_register_owner();
    }

    pub(crate) fn hf_register_identity_changed(&mut self) {
        let owner = self.hf_register_owner();
        if self.hf_register.bound_owner != owner {
            if !self.hf_register.bound_owner.is_empty() {
                self.hf_register_reset_identity();
                return;
            }
            self.hf_register.bound_owner = owner;
        }
    }

    pub fn hf_register_load_bindings(&mut self) -> Result<(), String> {
        self.hf_register_identity_changed();
        let store = BindingStore::load(&self.hf_register_bindings_path())?;
        self.hf_register.bindings = store.list_active(&self.hf_register_owner());
        Ok(())
    }

    /// Run runtime/hardware detection on a background thread.
    pub fn hf_register_probe(&mut self) -> Result<(), String> {
        self.hf_register_identity_changed();
        if self.hf_register.probing || self.hf_register.busy {
            return Err("hf.error.busy".into());
        }
        let _ = self.hf_register_load_bindings();
        self.hf_register.probe_id = self.hf_register.probe_id.wrapping_add(1);
        let probe_id = self.hf_register.probe_id;
        let owner = self.hf_register_owner();
        let connections = self.hf_register_connections();
        #[cfg(test)]
        let fixture_evidence = self.hf_runtime_evidence.clone();
        #[cfg(not(test))]
        let fixture_evidence: Option<Vec<RuntimeEvidence>> = None;
        #[cfg(test)]
        let fixture_hardware = self.hf_register_hardware;
        #[cfg(not(test))]
        let fixture_hardware: Option<HardwareEvidence> = None;
        let (sender, receiver) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("rc-hf-runtimes".into())
            .spawn(move || {
                let evidence = match fixture_evidence {
                    Some(evidence) => evidence,
                    None => detect_runtime_evidence(&connections),
                };
                let hardware = match fixture_hardware {
                    Some(hardware) => hardware,
                    None => HardwareEvidence::now(),
                };
                let _ = sender.send(HfRegisterEvent::Probed {
                    probe_id,
                    owner,
                    evidence,
                    hardware,
                });
            });
        if spawned.is_err() {
            return Err("hf.error.busy".into());
        }
        self.hf_register.probing = true;
        self.hf_register.error = None;
        self.hf_register.receiver = Some(receiver);
        Ok(())
    }

    /// Source model for registration: the latest completed download, or a
    /// recovered complete receipt when no job exists.
    fn hf_register_source(&mut self) -> Option<(ReviewReceipt, String, PathBuf)> {
        let (receipt_id, root, name) = if let Some(job) = self
            .hf_download
            .job
            .as_ref()
            .filter(|job| job.state == rc_huggingface::download::DownloadState::Completed)
        {
            (
                job.receipt_id.clone(),
                job.library_root.clone(),
                job.library_name.clone(),
            )
        } else {
            let recovered = self
                .hf_download
                .recovered
                .iter()
                .find(|job| job.recovery == rc_huggingface::download::RecoveryState::Complete)?
                .clone();
            (
                recovered.receipt_id,
                recovered.library_root,
                recovered.library_name,
            )
        };
        let receipt = ReviewReceipt::load(&root, &receipt_id).ok()?;
        Some((receipt, name, root))
    }

    /// Human-readable label of the downloaded model that can be registered now.
    pub fn hf_register_source_label(&mut self) -> Option<String> {
        let (receipt, library, _) = self.hf_register_source()?;
        Some(format!(
            "{} · {} → {}",
            receipt.repo_id, receipt.variant, library
        ))
    }

    pub fn hf_register_select_runtime(&mut self, runtime: RuntimeKind) {
        self.hf_register.selected_runtime = Some(runtime);
        self.hf_register.preview = None;
    }

    /// Build the reviewed registration plan for the selected runtime and name.
    pub fn hf_register_preview(&mut self) -> Result<HfRegisterPreview, String> {
        self.hf_register_identity_changed();
        let runtime = self
            .hf_register
            .selected_runtime
            .ok_or_else(|| "hf.register.block.runtime".to_string())?;
        let model_name = self.hf_register.model_name.trim().to_string();
        let (receipt, library_name, library_root) = self
            .hf_register_source()
            .ok_or_else(|| "hf.register.block.no_model".to_string())?;
        let mut files = Vec::new();
        let mut shards = Vec::new();
        let mut projector = None;
        let mut projector_bytes = 0u64;
        let mut weights_bytes = 0u64;
        let mut first_info = None;
        for file in &receipt.files {
            let path = safe_join(&library_root, &file.path)
                .map_err(|_| "hf.register.err.path".to_string())?;
            let info = inspect_gguf_file(&path).map_err(|error| match error {
                GgufError::NotGguf => "hf.register.err.not_gguf".to_string(),
                GgufError::UnsupportedVersion => "hf.register.err.unsupported_version".to_string(),
                _ => "hf.register.err.truncated".to_string(),
            })?;
            if first_info.is_none() {
                first_info = Some(info);
            }
            let basename = file
                .path
                .rsplit('/')
                .next()
                .unwrap_or(&file.path)
                .to_ascii_lowercase();
            if basename.starts_with("mmproj") {
                projector = Some(file.path.clone());
                projector_bytes = projector_bytes.saturating_add(file.size);
            } else {
                weights_bytes = weights_bytes.saturating_add(file.size);
                shards.push(file.path.clone());
            }
            files.push(file.path.clone());
        }
        let first_info = first_info.ok_or_else(|| "hf.register.err.not_gguf".to_string())?;
        let first_shard = shards
            .first()
            .cloned()
            .ok_or_else(|| "hf.register.err.not_gguf".to_string())?;
        let advice = advise_runtimes(
            &self.hf_register.evidence,
            weights_bytes,
            projector_bytes,
            DEFAULT_LOCAL_CONTEXT,
            &self.hf_register.hardware,
        );
        self.hf_register.advice = advice.clone();
        let runtime_advice = advice.iter().find(|item| item.kind == runtime);
        let mut blocker: Option<String> = None;
        if model_name.is_empty() || !valid_model_name(&model_name) {
            blocker = Some("hf.register.block.name".into());
        } else if let Some(advice) = runtime_advice {
            if !advice.available {
                blocker = Some(advice.reason_key.into());
            } else if runtime == RuntimeKind::Ollama && (shards.len() > 1 || projector.is_some()) {
                blocker = Some("hf.register.block.ollama_single_file".into());
            }
        } else {
            blocker = Some("hf.register.block.runtime".into());
        }
        let runtime_advice = runtime_advice.cloned().unwrap_or(RuntimeAdvice {
            kind: runtime,
            available: false,
            recommended: false,
            can_register: false,
            copy_required: false,
            extra_copy_bytes: 0,
            reason_key: "hf.register.block.runtime",
            estimated_need_bytes: None,
            ram_fit: Fit::Unknown,
            vram_fit: Fit::Unknown,
        });
        if blocker.is_none() && runtime_advice.copy_required {
            let free = rc_core::drive::free_space(&library_root).map(|space| space.available);
            if free.is_some_and(|free| free < runtime_advice.extra_copy_bytes) {
                blocker = Some("hf.storage.err.space".into());
            }
        }
        let command_preview = (runtime == RuntimeKind::LlamaCpp).then(|| {
            llama_cpp_command(
                Path::new("llama-server"),
                Path::new(&first_shard),
                projector.as_deref().map(Path::new),
                DEFAULT_LOCAL_CONTEXT,
                8080,
            )
        });
        let preview = HfRegisterPreview {
            receipt_id: receipt.receipt_id.clone(),
            repo_id: receipt.repo_id.clone(),
            commit: receipt.commit.clone(),
            variant: receipt.variant.clone(),
            library_name,
            library_root,
            runtime,
            model_name,
            gguf_version: first_info.version,
            architecture: first_info.architecture,
            files,
            first_shard,
            projector,
            weights_bytes,
            projector_bytes,
            copy_required: runtime_advice.copy_required,
            extra_copy_bytes: runtime_advice.extra_copy_bytes,
            ram_fit: runtime_advice.ram_fit,
            vram_fit: runtime_advice.vram_fit,
            estimated_need_bytes: runtime_advice.estimated_need_bytes,
            reason_key: runtime_advice.reason_key.to_string(),
            recommended: runtime_advice.recommended,
            can_register: blocker.is_none(),
            blocker,
            command_preview,
        };
        self.hf_register.preview = Some(preview.clone());
        Ok(preview)
    }

    /// Apply the reviewed registration on a background worker.
    pub fn hf_register_apply(&mut self) -> Result<(), String> {
        self.hf_register_identity_changed();
        if self.hf_register.busy {
            return Err("hf.error.busy".into());
        }
        let preview = self
            .hf_register
            .preview
            .clone()
            .ok_or_else(|| "hf.register.block.preview".to_string())?;
        if !preview.can_register {
            return Err(preview
                .blocker
                .clone()
                .unwrap_or_else(|| "hf.register.block.runtime".to_string()));
        }
        let receipt = ReviewReceipt::load(&preview.library_root, &preview.receipt_id)
            .map_err(|e| e.to_string())?;
        let first_shard = safe_join(&preview.library_root, &preview.first_shard)
            .map_err(|_| "hf.register.err.path".to_string())?;
        let backend = self.hf_register_backend();
        let config_dir = self.config_dir();
        let owner = self.hf_register_owner();
        let owner_event = owner.clone();
        self.hf_register.action_id = self.hf_register.action_id.wrapping_add(1);
        let action_id = self.hf_register.action_id;
        let (sender, receiver) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("rc-hf-register".into())
            .spawn(move || {
                let result = (|| -> Result<RuntimeBinding, String> {
                    // Re-verify the actual file bytes before any engine mutation.
                    inspect_gguf_file(&first_shard).map_err(|error| match error {
                        GgufError::NotGguf => "hf.register.err.not_gguf".to_string(),
                        GgufError::UnsupportedVersion => {
                            "hf.register.err.unsupported_version".to_string()
                        }
                        _ => "hf.register.err.truncated".to_string(),
                    })?;
                    match preview.runtime {
                        RuntimeKind::Ollama => {
                            backend.register_ollama(
                                &preview.model_name,
                                &first_shard,
                                &config_dir,
                            )?;
                        }
                        RuntimeKind::LlamaCpp => {
                            if backend.llama_cpp_program().is_none() {
                                return Err("hf.register.advice.not_found".into());
                            }
                        }
                        RuntimeKind::Strata => {
                            return Err("hf.register.advice.unsupported".into());
                        }
                    }
                    let binding = RuntimeBinding {
                        version: BINDING_STORE_VERSION,
                        id: format!(
                            "hfb-{}-{}",
                            preview.receipt_id,
                            preview.runtime.label().replace('.', "-")
                        ),
                        owner,
                        repo_id: receipt.repo_id.clone(),
                        commit: receipt.commit.clone(),
                        variant: receipt.variant.clone(),
                        library_id: receipt.library_id.clone(),
                        runtime: preview.runtime,
                        registered_model: preview.model_name.clone(),
                        relative_files: receipt
                            .files
                            .iter()
                            .map(|file| file.path.clone())
                            .collect(),
                        projector: preview.projector.clone(),
                        copy_required: preview.copy_required,
                        created_at: now_seconds(),
                        last_test: None,
                        last_benchmark: None,
                        removed_at: None,
                    };
                    binding.validate()?;
                    Ok(binding)
                })();
                let _ = sender.send(HfRegisterEvent::Registered {
                    action_id,
                    owner: owner_event,
                    result: result.map(Box::new),
                });
            });
        if spawned.is_err() {
            return Err("hf.error.busy".into());
        }
        self.hf_register.busy = true;
        self.hf_register.error = None;
        self.hf_register.message = Some("hf.register.status.registering".into());
        self.hf_register.receiver = Some(receiver);
        Ok(())
    }

    /// Run one bounded local test prompt through the chosen binding backend.
    pub fn hf_register_test_prompt(&mut self, binding_id: &str) -> Result<(), String> {
        self.hf_register_identity_changed();
        if self.hf_register.busy {
            return Err("hf.error.busy".into());
        }
        let binding = self
            .hf_register
            .bindings
            .iter()
            .find(|binding| binding.id == binding_id)
            .cloned()
            .ok_or_else(|| "hf.register.block.no_binding".to_string())?;
        let prompt = self.hf_register.prompt_input.trim().to_string();
        if prompt.is_empty() {
            return Err("hf.register.block.prompt".into());
        }
        let backend = self.hf_register_backend();
        self.hf_register.action_id = self.hf_register.action_id.wrapping_add(1);
        let action_id = self.hf_register.action_id;
        let owner = self.hf_register_owner();
        let (sender, receiver) = mpsc::channel();
        let request = LocalPromptRequest {
            runtime: binding.runtime,
            registered_model: binding.registered_model.clone(),
            prompt,
            max_tokens: 64,
        };
        let binding_id = binding_id.to_string();
        let spawned = std::thread::Builder::new()
            .name("rc-hf-prompt".into())
            .spawn(move || {
                let result = backend.prompt(&request);
                let _ = sender.send(HfRegisterEvent::Prompted {
                    action_id,
                    owner,
                    binding_id,
                    result,
                });
            });
        if spawned.is_err() {
            return Err("hf.error.busy".into());
        }
        self.hf_register.busy = true;
        self.hf_register.prompt_reply = None;
        self.hf_register.error = None;
        self.hf_register.receiver = Some(receiver);
        Ok(())
    }

    /// Safe unregistration: removes the runtime binding and, for Ollama, its own
    /// copy; library files are never deleted.
    pub fn hf_register_unregister(&mut self, binding_id: &str) -> Result<(), String> {
        self.hf_register_identity_changed();
        if self.hf_register.busy {
            return Err("hf.error.busy".into());
        }
        let binding = self
            .hf_register
            .bindings
            .iter()
            .find(|binding| binding.id == binding_id)
            .cloned()
            .ok_or_else(|| "hf.register.block.no_binding".to_string())?;
        let backend = self.hf_register_backend();
        self.hf_register.action_id = self.hf_register.action_id.wrapping_add(1);
        let action_id = self.hf_register.action_id;
        let owner = self.hf_register_owner();
        let (sender, receiver) = mpsc::channel();
        let runtime = binding.runtime;
        let name = binding.registered_model.clone();
        let binding_id = binding_id.to_string();
        let spawned = std::thread::Builder::new()
            .name("rc-hf-unregister".into())
            .spawn(move || {
                let result = match runtime {
                    RuntimeKind::Ollama => backend.unregister_ollama(&name),
                    RuntimeKind::LlamaCpp | RuntimeKind::Strata => Ok(()),
                };
                let _ = sender.send(HfRegisterEvent::Unregistered {
                    action_id,
                    owner,
                    binding_id,
                    result,
                });
            });
        if spawned.is_err() {
            return Err("hf.error.busy".into());
        }
        self.hf_register.busy = true;
        self.hf_register.error = None;
        self.hf_register.receiver = Some(receiver);
        Ok(())
    }

    /// Run the optional bounded installation performance probe (3 short
    /// generations) on a worker. Cancellation is honoured before each sample.
    pub fn hf_register_benchmark(&mut self, binding_id: &str) -> Result<(), String> {
        self.hf_register_identity_changed();
        if self.hf_register.busy || self.hf_register.benchmarking {
            return Err("hf.error.busy".into());
        }
        let binding = self
            .hf_register
            .bindings
            .iter()
            .find(|binding| binding.id == binding_id)
            .cloned()
            .ok_or_else(|| "hf.register.block.no_binding".to_string())?;
        if binding.runtime != RuntimeKind::Ollama {
            return Err("hf.register.err.llama_prompt_unverified".into());
        }
        let backend = self.hf_register_backend();
        let owner = self.hf_register_owner();
        let binding_id = binding_id.to_string();
        let binding_event = binding_id.clone();
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancel_worker = Arc::clone(&cancel);
        self.hf_register.action_id = self.hf_register.action_id.wrapping_add(1);
        let action_id = self.hf_register.action_id;
        let (sender, receiver) = mpsc::channel();
        let runtime = binding.runtime;
        let model_name = binding.registered_model.clone();
        let spawned = std::thread::Builder::new()
            .name("rc-hf-benchmark".into())
            .spawn(move || {
                let started = Instant::now();
                let mut samples = Vec::new();
                let mut error = None;
                for _ in 0..3 {
                    if cancel_worker.load(std::sync::atomic::Ordering::Acquire) {
                        break;
                    }
                    let request = LocalPromptRequest {
                        runtime,
                        registered_model: model_name.clone(),
                        prompt: "Reply with one short sentence about local models.".into(),
                        max_tokens: 32,
                    };
                    match backend.benchmark(&request) {
                        Ok(sample) => samples.push(sample),
                        Err(failure) => {
                            error = Some(failure);
                            break;
                        }
                    }
                }
                let result = match error {
                    Some(error) if samples.is_empty() => Err(error),
                    _ => Ok(InstallationProbe::from_samples(
                        runtime,
                        model_name,
                        samples,
                        started.elapsed().as_millis() as u64,
                        now_seconds(),
                        cancel_worker.load(std::sync::atomic::Ordering::Acquire),
                        32,
                    )),
                };
                let _ = sender.send(HfRegisterEvent::Benchmarked {
                    action_id,
                    owner,
                    binding_id: binding_event,
                    result,
                });
            });
        if spawned.is_err() {
            return Err("hf.error.busy".into());
        }
        self.hf_register.busy = true;
        self.hf_register.benchmarking = true;
        self.hf_register.benchmark_cancel = Some(cancel);
        self.hf_register.benchmark_binding = Some(binding_id);
        self.hf_register.error = None;
        self.hf_register.message = Some("hf.register.status.benchmarking".into());
        self.hf_register.receiver = Some(receiver);
        Ok(())
    }

    pub fn hf_register_cancel_benchmark(&mut self) -> bool {
        if let Some(cancel) = &self.hf_register.benchmark_cancel {
            cancel.store(true, std::sync::atomic::Ordering::Release);
            self.hf_register.message = Some("hf.register.status.benchmark_cancelling".into());
            true
        } else {
            false
        }
    }

    pub fn poll_hf_register(&mut self) -> bool {
        self.hf_register_identity_changed();
        let mut events = Vec::new();
        let mut disconnected = false;
        if let Some(receiver) = self.hf_register.receiver.as_ref() {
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
            self.hf_register.receiver = None;
            self.hf_register.probing = false;
            self.hf_register.busy = false;
        }
        let mut changed = false;
        for event in events {
            changed = true;
            self.apply_register_event(event);
        }
        changed
    }

    fn apply_register_event(&mut self, event: HfRegisterEvent) {
        match event {
            HfRegisterEvent::Probed {
                probe_id,
                owner,
                evidence,
                hardware,
            } => {
                self.hf_register.receiver = None;
                self.hf_register.probing = false;
                if probe_id != self.hf_register.probe_id || owner != self.hf_register_owner() {
                    return;
                }
                self.hf_register.evidence = evidence;
                self.hf_register.hardware = hardware;
                self.hf_register.message = Some("hf.register.status.probed".into());
            }
            HfRegisterEvent::Registered {
                action_id,
                owner,
                result,
            } => {
                self.hf_register.receiver = None;
                self.hf_register.busy = false;
                if action_id != self.hf_register.action_id || owner != self.hf_register_owner() {
                    return;
                }
                match result {
                    Ok(binding) => {
                        let binding = *binding;
                        if let Err(error) = self.store_binding(&binding) {
                            self.hf_register.error = Some(error);
                            return;
                        }
                        if let Some(preview) = self.hf_register.preview.clone() {
                            self.upsert_catalogue_binding(&preview, &binding);
                        }
                        self.hf_register.message = Some("hf.register.status.registered".into());
                        self.hf_register.preview = None;
                        let _ = self.hf_register_load_bindings();
                    }
                    Err(error) => {
                        self.hf_register.error = Some(error);
                    }
                }
            }
            HfRegisterEvent::Prompted {
                action_id,
                owner,
                binding_id,
                result,
            } => {
                self.hf_register.receiver = None;
                self.hf_register.busy = false;
                if action_id != self.hf_register.action_id || owner != self.hf_register_owner() {
                    return;
                }
                let (ok, text) = match result {
                    Ok(reply) => {
                        self.hf_register.prompt_reply = Some(reply.text.clone());
                        (true, reply.text)
                    }
                    Err(error) => {
                        self.hf_register.error = Some(error.clone());
                        (false, error)
                    }
                };
                self.record_binding_test(&binding_id, ok, text);
            }
            HfRegisterEvent::Unregistered {
                action_id,
                owner,
                binding_id,
                result,
            } => {
                self.hf_register.receiver = None;
                self.hf_register.busy = false;
                if action_id != self.hf_register.action_id || owner != self.hf_register_owner() {
                    return;
                }
                match result {
                    Ok(()) => {
                        if let Err(error) = self.remove_binding_record(&binding_id) {
                            self.hf_register.error = Some(error);
                            return;
                        }
                        self.disable_catalogue_binding(&binding_id);
                        self.hf_register.message = Some("hf.register.status.unregistered".into());
                        let _ = self.hf_register_load_bindings();
                    }
                    Err(error) => self.hf_register.error = Some(error),
                }
            }
            HfRegisterEvent::Benchmarked {
                action_id,
                owner,
                binding_id,
                result,
            } => {
                self.hf_register.receiver = None;
                self.hf_register.busy = false;
                self.hf_register.benchmarking = false;
                self.hf_register.benchmark_cancel = None;
                self.hf_register.benchmark_binding = None;
                if action_id != self.hf_register.action_id || owner != self.hf_register_owner() {
                    return;
                }
                match result {
                    Ok(probe) => {
                        self.hf_register.benchmark = Some(probe.clone());
                        self.record_binding_benchmark(&binding_id, probe);
                        self.hf_register.message = Some(
                            if self
                                .hf_register
                                .benchmark
                                .as_ref()
                                .is_some_and(|probe| probe.cancelled)
                            {
                                "hf.register.status.benchmark_cancelled"
                            } else {
                                "hf.register.status.benchmarked"
                            }
                            .into(),
                        );
                    }
                    Err(error) => self.hf_register.error = Some(error),
                }
            }
        }
    }

    pub(crate) fn hf_register_store_probe(&mut self, binding_id: &str, probe: InstallationProbe) {
        self.hf_register.benchmark = Some(probe.clone());
        self.record_binding_benchmark(binding_id, probe);
    }

    fn record_binding_benchmark(&mut self, binding_id: &str, probe: InstallationProbe) {
        let path = self.hf_register_bindings_path();
        let Ok(mut store) = BindingStore::load(&path) else {
            return;
        };
        let Some(binding) = store.bindings.iter_mut().find(|item| item.id == binding_id) else {
            return;
        };
        binding.last_benchmark = Some(probe);
        let _ = store.save(&path);
        let _ = self.hf_register_load_bindings();
    }

    fn store_binding(&self, binding: &RuntimeBinding) -> Result<(), String> {
        let path = self.hf_register_bindings_path();
        let mut store = BindingStore::load(&path)?;
        store.upsert(binding.clone())?;
        store.save(&path)
    }

    fn record_binding_test(&mut self, binding_id: &str, ok: bool, detail: String) {
        let path = self.hf_register_bindings_path();
        let Ok(mut store) = BindingStore::load(&path) else {
            return;
        };
        let Some(binding) = store.bindings.iter_mut().find(|item| item.id == binding_id) else {
            return;
        };
        let test = LocalTestResult {
            runtime: binding.runtime,
            model: binding.registered_model.clone(),
            ok,
            detail,
            at: now_seconds(),
        };
        binding.last_test = Some(test);
        let _ = store.save(&path);
        let _ = self.hf_register_load_bindings();
    }

    fn remove_binding_record(&mut self, binding_id: &str) -> Result<(), String> {
        let path = self.hf_register_bindings_path();
        let mut store = BindingStore::load(&path)?;
        if store.unregister(binding_id, now_seconds()).is_none() {
            return Err("hf.register.block.no_binding".into());
        }
        store.save(&path)
    }

    fn upsert_catalogue_binding(&mut self, preview: &HfRegisterPreview, binding: &RuntimeBinding) {
        if binding.runtime != RuntimeKind::Ollama {
            // No llama.cpp provider adapter exists in the catalogue; the local
            // binding record is honest about what is wired.
            return;
        }
        let base_url = self
            .hf_register_connections()
            .into_iter()
            .find(|connection| {
                connection.enabled
                    && connection.kind == ProviderKind::Ollama
                    && connection.base_url.starts_with("http://127.0.0.1")
            })
            .map(|connection| connection.base_url)
            .unwrap_or_else(|| "http://127.0.0.1:11434".to_string());
        let connection_id = self
            .settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| {
                connection.kind == ProviderKind::Ollama
                    && connection.base_url == base_url
                    && connection.enabled
            })
            .map(|connection| connection.id.clone());
        let connection_id = match connection_id {
            Some(id) => id,
            None => {
                let mut id = "ollama-local".to_string();
                let mut suffix = 2;
                while self
                    .settings
                    .agent
                    .model_catalog
                    .connections
                    .iter()
                    .any(|connection| connection.id == id)
                {
                    id = format!("ollama-local-{suffix}");
                    suffix += 1;
                }
                self.settings
                    .agent
                    .model_catalog
                    .connections
                    .push(ProviderConnection::new(id.clone(), base_url));
                id
            }
        };
        let profile = rc_core::model_catalog::ModelProfile {
            id: binding.id.clone(),
            connection_id,
            model_id: binding.registered_model.clone(),
            enabled: true,
            local: true,
            context_tokens: Some(DEFAULT_LOCAL_CONTEXT),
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
        let _ = preview;
    }

    fn disable_catalogue_binding(&mut self, binding_id: &str) {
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
    }
}

/// Relative model files of a receipt that live directly under the library root
/// (used by UI hints; never writes).
pub fn receipt_file_count(receipt: &ReviewReceipt) -> usize {
    receipt.files.len()
}

/// The default library staging directory name, re-exported for UI labels.
pub fn staging_dir_name() -> &'static str {
    STAGING_DIR
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Model;
    use crate::model::hf_download::HfDownloadJob;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_huggingface::download::{DownloadState, NetworkScope, ReceiptFile};
    use rc_huggingface::library::read_descriptor;
    use sha2::{Digest, Sha256};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct RecordingState {
        register_calls: Vec<(String, PathBuf)>,
        unregister_calls: Vec<String>,
        prompt_calls: Vec<LocalPromptRequest>,
    }

    struct RecordingBackend {
        state: Mutex<RecordingState>,
    }

    impl RecordingBackend {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                state: Mutex::new(RecordingState::default()),
            })
        }
    }

    impl HfRegisterBackend for RecordingBackend {
        fn register_ollama(
            &self,
            model_name: &str,
            first_shard: &Path,
            _work_dir: &Path,
        ) -> Result<(), String> {
            self.state
                .lock()
                .unwrap()
                .register_calls
                .push((model_name.to_string(), first_shard.to_path_buf()));
            Ok(())
        }

        fn unregister_ollama(&self, model_name: &str) -> Result<(), String> {
            self.state
                .lock()
                .unwrap()
                .unregister_calls
                .push(model_name.to_string());
            Ok(())
        }

        fn prompt(&self, request: &LocalPromptRequest) -> Result<LocalPromptReply, String> {
            let mut state = self.state.lock().unwrap();
            state.prompt_calls.push(request.clone());
            Ok(LocalPromptReply {
                runtime: request.runtime,
                model: request.registered_model.clone(),
                text: format!("recorded reply to: {}", request.prompt),
            })
        }

        fn benchmark(&self, request: &LocalPromptRequest) -> Result<BenchmarkSample, String> {
            self.state
                .lock()
                .unwrap()
                .prompt_calls
                .push(request.clone());
            Ok(BenchmarkSample {
                prompt_tokens: Some(8),
                answer_tokens: Some(12),
                elapsed_ms: 500,
            })
        }

        fn llama_cpp_program(&self) -> Option<PathBuf> {
            Some(PathBuf::from("/usr/bin/llama-server"))
        }
    }

    fn gguf_bytes() -> Vec<u8> {
        let mut bytes = b"GGUF".to_vec();
        bytes.extend(3u32.to_le_bytes());
        bytes.extend(2u64.to_le_bytes());
        bytes.extend(2u64.to_le_bytes());
        for (key, value) in [
            ("general.architecture", "gemma3"),
            ("general.name", "Fixture"),
        ] {
            bytes.extend((key.len() as u64).to_le_bytes());
            bytes.extend(key.as_bytes());
            bytes.extend(8u32.to_le_bytes());
            bytes.extend((value.len() as u64).to_le_bytes());
            bytes.extend(value.as_bytes());
        }
        bytes
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    fn wait_until(
        model: &mut Model,
        timeout: Duration,
        predicate: impl Fn(&Model) -> bool,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            model.poll_hf_register();
            if predicate(model) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn setup(backend: Arc<dyn HfRegisterBackend>) -> (tempfile::TempDir, Model, String, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("cfg");
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(dir.path()),
            Location::local(dir.path()),
        );
        model.config_dir_override = Some(config.clone());
        model.hf_storage_create_default().unwrap();
        let root = config.join("models");
        let content = gguf_bytes();
        let file = "model-Q8_0.gguf";
        std::fs::write(root.join(file), &content).unwrap();
        let descriptor = read_descriptor(&root).unwrap();
        let receipt = ReviewReceipt {
            version: 1,
            receipt_id: "hfdl-fixture".into(),
            owner: model.hf_owner(),
            operation: "hf.download".into(),
            repo_id: "org/model".into(),
            commit: "0123456789abcdef0123456789abcdef01234567".into(),
            variant: "Q8_0".into(),
            files: vec![ReceiptFile {
                path: file.into(),
                size: content.len() as u64,
                sha256: Some(hex(&Sha256::digest(&content))),
            }],
            license: Some("apache-2.0".into()),
            license_acknowledged: true,
            library_id: descriptor.library_id.clone(),
            destination_root: root.to_string_lossy().into(),
            required_bytes: content.len() as u64,
            expected_free_after: Some(1024),
            network: NetworkScope {
                origins: vec!["https://huggingface.co".into()],
                max_bytes: content.len() as u64 + 1024,
                purpose: "fixture".into(),
            },
            created_at: 1,
            result: None,
        };
        receipt.save(&root).unwrap();
        model.hf_download.job = Some(HfDownloadJob {
            job_id: 1,
            receipt_id: receipt.receipt_id.clone(),
            repo_id: receipt.repo_id.clone(),
            commit: receipt.commit.clone(),
            variant: receipt.variant.clone(),
            library_name: "default".into(),
            library_root: root.clone(),
            library_id: descriptor.library_id.clone(),
            total_bytes: receipt.required_bytes,
            file_count: 1,
            state: DownloadState::Completed,
            file_index: 0,
            file_path: file.into(),
            transferred: receipt.required_bytes,
            bytes_per_second: None,
            eta_seconds: Some(0),
            detail: None,
            published: true,
            verified: true,
            completed_path: Some(root.join(file)),
            publish_only: false,
        });
        model.hf_runtime_evidence = Some(vec![
            RuntimeEvidence {
                kind: RuntimeKind::LlamaCpp,
                present: true,
                version: None,
                can_register_gguf: true,
                copies_bytes: false,
                detail: None,
            },
            RuntimeEvidence {
                kind: RuntimeKind::Ollama,
                present: true,
                version: Some("0.40.25".into()),
                can_register_gguf: true,
                copies_bytes: true,
                detail: None,
            },
            RuntimeEvidence {
                kind: RuntimeKind::Strata,
                present: true,
                version: None,
                can_register_gguf: false,
                copies_bytes: false,
                detail: None,
            },
        ]);
        model.hf_register_hardware = Some(HardwareEvidence {
            ram_available: Some(8 * 1024 * 1024 * 1024),
            ram_total: Some(16 * 1024 * 1024 * 1024),
            vram_available: Some(4 * 1024 * 1024 * 1024),
            vram_total: Some(8 * 1024 * 1024 * 1024),
        });
        model.hf_register_backend_override = Some(backend);
        (dir, model, file.into(), root)
    }

    #[test]
    fn verified_gguf_registers_in_ollama_catalogue_tests_prompt_and_unregisters_safely() {
        let backend = RecordingBackend::new();
        let (_dir, mut model, file, root) =
            setup(Arc::clone(&backend) as Arc<dyn HfRegisterBackend>);
        model.hf_register_probe().unwrap();
        assert!(wait_until(&mut model, Duration::from_secs(5), |model| {
            !model.hf_register.probing && !model.hf_register.evidence.is_empty()
        }));
        assert_eq!(model.hf_register.evidence.len(), 3);

        model.hf_register_select_runtime(RuntimeKind::Ollama);
        model.hf_register.model_name = "bad name".into();
        let preview = model.hf_register_preview().unwrap();
        assert_eq!(preview.blocker.as_deref(), Some("hf.register.block.name"));
        model.hf_register.model_name = "hf-fixture:q8".into();
        model.hf_register.preview = None;
        let preview = model.hf_register_preview().unwrap();
        assert!(preview.can_register, "{preview:?}");
        assert_eq!(preview.gguf_version, 3);
        assert_eq!(preview.architecture.as_deref(), Some("gemma3"));
        assert!(preview.copy_required);
        assert_eq!(preview.extra_copy_bytes, gguf_bytes().len() as u64);
        // llama.cpp is the recommended no-copy option; Ollama remains available.
        let llama_advice = model
            .hf_register
            .advice
            .iter()
            .find(|item| item.kind == RuntimeKind::LlamaCpp)
            .unwrap();
        assert!(llama_advice.recommended);
        assert!(!preview.recommended);

        model.hf_register_apply().unwrap();
        assert!(wait_until(&mut model, Duration::from_secs(5), |model| {
            !model.hf_register.busy && !model.hf_register.bindings.is_empty()
        }));
        assert_eq!(model.hf_register.bindings.len(), 1);
        let binding = model.hf_register.bindings[0].clone();
        assert_eq!(binding.runtime, RuntimeKind::Ollama);
        assert_eq!(binding.registered_model, "hf-fixture:q8");
        assert_eq!(binding.relative_files, vec![file.clone()]);
        let calls = backend.state.lock().unwrap();
        assert_eq!(calls.register_calls.len(), 1);
        assert_eq!(calls.register_calls[0].0, "hf-fixture:q8");
        assert_eq!(calls.register_calls[0].1, root.join(&file));
        drop(calls);
        let raw = std::fs::read_to_string(model.hf_register_bindings_path()).unwrap();
        assert!(!raw.contains("/home") && !raw.contains(&root.to_string_lossy().to_string()));
        assert!(
            model
                .settings
                .agent
                .model_catalog
                .connections
                .iter()
                .any(|connection| connection.kind == ProviderKind::Ollama
                    && connection.base_url.starts_with("http://127.0.0.1"))
        );
        let profile = model
            .settings
            .agent
            .model_catalog
            .models
            .iter()
            .find(|entry| entry.id == binding.id)
            .unwrap();
        assert_eq!(profile.model_id, "hf-fixture:q8");
        assert!(profile.enabled && profile.local);

        model.hf_register.prompt_input = "Hello local".into();
        model.hf_register_test_prompt(&binding.id).unwrap();
        assert!(wait_until(&mut model, Duration::from_secs(5), |model| {
            !model.hf_register.busy && model.hf_register.prompt_reply.is_some()
        }));
        assert_eq!(
            model.hf_register.prompt_reply.as_deref(),
            Some("recorded reply to: Hello local")
        );
        let expected_prompt = "Hello local".to_string();
        assert_eq!(
            backend.state.lock().unwrap().prompt_calls[0].registered_model,
            "hf-fixture:q8"
        );
        assert_eq!(
            backend.state.lock().unwrap().prompt_calls[0].prompt,
            expected_prompt
        );
        let reloaded = BindingStore::load(&model.hf_register_bindings_path()).unwrap();
        let stored = reloaded.active(&binding.id).unwrap();
        assert!(stored.last_test.as_ref().unwrap().ok);
        assert!(
            stored
                .last_test
                .as_ref()
                .unwrap()
                .detail
                .contains("recorded reply")
        );

        model.hf_register_benchmark(&binding.id).unwrap();
        assert!(wait_until(&mut model, Duration::from_secs(5), |model| {
            !model.hf_register.busy && !model.hf_register.benchmarking
        }));
        let probe = model.hf_register.benchmark.clone().expect("probe result");
        assert_eq!(probe.samples.len(), 3);
        assert_eq!(probe.tokens_per_second(), Some(24.0));
        assert!(!probe.cancelled);
        let reloaded = BindingStore::load(&model.hf_register_bindings_path()).unwrap();
        assert_eq!(
            reloaded
                .active(&binding.id)
                .unwrap()
                .last_benchmark
                .as_ref()
                .map(|probe| probe.tokens_per_second()),
            Some(Some(24.0))
        );

        model.hf_register_unregister(&binding.id).unwrap();
        assert!(wait_until(&mut model, Duration::from_secs(5), |model| {
            !model.hf_register.busy && model.hf_register.bindings.is_empty()
        }));
        assert_eq!(
            backend.state.lock().unwrap().unregister_calls,
            vec!["hf-fixture:q8".to_string()]
        );
        let profile = model
            .settings
            .agent
            .model_catalog
            .models
            .iter()
            .find(|entry| entry.id == binding.id)
            .unwrap();
        assert!(!profile.enabled && profile.removed_at.is_some());
        // The original verified file is never deleted by unregistration.
        assert_eq!(std::fs::read(root.join(&file)).unwrap(), gguf_bytes());
    }

    #[test]
    fn llama_cpp_recommendation_references_file_and_rejects_fake_gguf() {
        let backend = RecordingBackend::new();
        let (_dir, mut model, _file, root) =
            setup(Arc::clone(&backend) as Arc<dyn HfRegisterBackend>);
        model.hf_register_probe().unwrap();
        assert!(wait_until(&mut model, Duration::from_secs(5), |model| {
            !model.hf_register.probing
        }));
        model.hf_register_select_runtime(RuntimeKind::LlamaCpp);
        model.hf_register.model_name = "hf-fixture-q8".into();
        let preview = model.hf_register_preview().unwrap();
        assert!(preview.can_register && preview.recommended && !preview.copy_required);
        assert_eq!(preview.reason_key, "hf.register.advice.llama_cpp_direct");
        assert!(preview.extra_copy_bytes == 0);
        let command = preview.command_preview.clone().unwrap();
        assert_eq!(command[0], "llama-server");
        assert!(command.contains(&"--ctx-size".to_string()));
        model.hf_register_apply().unwrap();
        assert!(wait_until(&mut model, Duration::from_secs(5), |model| {
            !model.hf_register.busy && !model.hf_register.bindings.is_empty()
        }));
        let binding = model.hf_register.bindings[0].clone();
        assert_eq!(binding.runtime, RuntimeKind::LlamaCpp);
        assert!(!binding.copy_required);
        assert!(backend.state.lock().unwrap().register_calls.is_empty());
        assert!(
            !model
                .settings
                .agent
                .model_catalog
                .models
                .iter()
                .any(|entry| entry.id == binding.id),
            "no provider adapter exists for llama.cpp; no false catalogue entry"
        );
        // A text file with a .gguf name is refused by the header check.
        model.hf_register_select_runtime(RuntimeKind::LlamaCpp);
        model.hf_register.preview = None;
        std::fs::write(root.join("model-Q8_0.gguf"), b"this is not a GGUF file").unwrap();
        assert_eq!(
            model.hf_register_preview().err().as_deref(),
            Some("hf.register.err.not_gguf")
        );
    }

    struct SlowBackend {
        calls: AtomicUsize,
    }

    impl HfRegisterBackend for SlowBackend {
        fn register_ollama(
            &self,
            _model_name: &str,
            _first_shard: &Path,
            _work_dir: &Path,
        ) -> Result<(), String> {
            Ok(())
        }
        fn unregister_ollama(&self, _model_name: &str) -> Result<(), String> {
            Ok(())
        }
        fn prompt(&self, request: &LocalPromptRequest) -> Result<LocalPromptReply, String> {
            Ok(LocalPromptReply {
                runtime: request.runtime,
                model: request.registered_model.clone(),
                text: "slow reply".into(),
            })
        }
        fn benchmark(&self, _request: &LocalPromptRequest) -> Result<BenchmarkSample, String> {
            self.calls.fetch_add(1, Ordering::AcqRel);
            std::thread::sleep(Duration::from_millis(80));
            Ok(BenchmarkSample {
                prompt_tokens: Some(8),
                answer_tokens: Some(16),
                elapsed_ms: 80,
            })
        }
        fn llama_cpp_program(&self) -> Option<PathBuf> {
            Some(PathBuf::from("/usr/bin/llama-server"))
        }
    }

    #[test]
    fn running_benchmark_can_be_cancelled_after_the_current_sample() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let backend = Arc::new(SlowBackend {
            calls: AtomicUsize::new(0),
        });
        let (_dir, mut model, _file, _root) =
            setup(Arc::clone(&backend) as Arc<dyn HfRegisterBackend>);
        model.hf_register_probe().unwrap();
        assert!(wait_until(&mut model, Duration::from_secs(5), |model| {
            !model.hf_register.probing && !model.hf_register.evidence.is_empty()
        }));
        model.hf_register_select_runtime(RuntimeKind::Ollama);
        model.hf_register.model_name = "hf-fixture-q8".into();
        assert!(model.hf_register_preview().unwrap().can_register);
        model.hf_register_apply().unwrap();
        assert!(wait_until(&mut model, Duration::from_secs(5), |model| {
            !model.hf_register.busy && !model.hf_register.bindings.is_empty()
        }));
        let binding_id = model.hf_register.bindings[0].id.clone();
        model.hf_register_benchmark(&binding_id).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        assert!(model.hf_register_cancel_benchmark());
        assert!(wait_until(&mut model, Duration::from_secs(5), |model| {
            !model.hf_register.busy && !model.hf_register.benchmarking
        }));
        let probe = model.hf_register.benchmark.clone().unwrap();
        assert!(probe.cancelled);
        assert!(probe.samples.len() <= 1);
        assert_eq!(backend.calls.load(Ordering::Acquire), probe.samples.len());
        let stored = BindingStore::load(&model.hf_register_bindings_path()).unwrap();
        assert!(
            stored
                .active(&binding_id)
                .unwrap()
                .last_benchmark
                .as_ref()
                .is_some_and(|probe| probe.cancelled)
        );
        assert!(
            model
                .hf_register
                .message
                .as_deref()
                .is_some_and(|key| key.contains("benchmark_cancelled"))
        );
    }
}
