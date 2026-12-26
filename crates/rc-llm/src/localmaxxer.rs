//! LocalMaxxer's independent `lmx-engine` over its documented stdin/stdout IPC.
//!
//! LocalMaxxer 0.2.0 (protocol 1) speaks framed JSON on standard input/output:
//! a four-byte little-endian body length followed by one UTF-8 JSON object.
//! This adapter owns the engine process it starts and only uses its plain text
//! generation path. LocalMaxxer's own desktop/agent tools are never enabled;
//! RCommander keeps its permissions, tools, approval flow and lifecycle.
//!
//! Upstream: <https://github.com/LocalMaxxer/LocalMaxxer> (MIT).

use crate::{
    ChatReply, ChatRequest, GenerationCapabilities, GenerationMetrics, LlmError, Model,
    ModelDetails, Provider, StreamControl, StreamEvent,
};
use rc_core::generation::{ContextCapacity, ContextSource, Support};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io::{BufRead, BufReader, Read, Write};
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

/// The largest frame the engine accepts (`ipc.rs::MAX_FRAME`).
pub const MAX_FRAME: usize = 16 * 1024 * 1024;
/// Protocol revision implemented by this adapter.
pub const PROTOCOL: u32 = 1;
/// LocalMaxxer's own default working context (`main.rs::DEFAULT_CONTEXT`).
pub const DEFAULT_CONTEXT_TOKENS: u64 = 32_768;
const DEFAULT_CONTEXT: u64 = DEFAULT_CONTEXT_TOKENS;
/// A generation without an explicit budget still gets a finite ceiling.
const DEFAULT_MAX_TOKENS: u64 = 4_096;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const CANCEL_GRACE: Duration = Duration::from_secs(5);
const STDERR_TAIL_LINES: usize = 6;

/// Write one IPC frame: four-byte little-endian length, then UTF-8 JSON.
pub fn write_frame(writer: &mut impl Write, message: &Value) -> Result<(), String> {
    let body = message.to_string();
    let len = u32::try_from(body.len()).map_err(|_| "IPC frame is too large".to_string())?;
    if body.len() > MAX_FRAME {
        return Err(format!(
            "IPC frame of {} bytes exceeds the {MAX_FRAME}-byte limit",
            body.len()
        ));
    }
    writer
        .write_all(&len.to_le_bytes())
        .and_then(|_| writer.write_all(body.as_bytes()))
        .and_then(|_| writer.flush())
        .map_err(|error| format!("cannot write to the LocalMaxxer engine: {error}"))
}

/// Read one IPC frame, rejecting oversized, truncated, non-UTF-8 and non-JSON bodies.
pub fn read_frame(reader: &mut impl Read) -> Result<Option<Value>, String> {
    let mut header = [0u8; 4];
    let mut got = 0;
    while got < 4 {
        match reader.read(&mut header[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => return Err("LocalMaxxer engine closed stdout mid-frame".into()),
            Ok(n) => got += n,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(format!("cannot read from the LocalMaxxer engine: {error}")),
        }
    }
    let len = u32::from_le_bytes(header) as usize;
    if len > MAX_FRAME {
        return Err(format!(
            "LocalMaxxer engine sent a {len}-byte frame above the {MAX_FRAME}-byte limit"
        ));
    }
    let mut body = vec![0u8; len];
    reader
        .read_exact(&mut body)
        .map_err(|error| format!("truncated frame from the LocalMaxxer engine: {error}"))?;
    let text = String::from_utf8(body).map_err(|_| "LocalMaxxer frame is not UTF-8".to_string())?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|error| format!("invalid JSON from the LocalMaxxer engine: {error}"))?;
    if !value.is_object() {
        return Err("LocalMaxxer frame is not a JSON object".into());
    }
    Ok(Some(value))
}

/// One bidirectional frame transport. The provider talks only through this trait,
/// so deterministic tests can supply an in-memory engine without installing anything.
trait LmxLink: fmt::Debug + Send {
    fn send(&mut self, message: &Value) -> Result<(), LlmError>;
    /// `Ok(None)` means the poll window elapsed without a frame.
    fn recv(&mut self, timeout: Duration) -> Result<Option<Value>, LlmError>;
    fn is_closed(&self) -> bool {
        false
    }
    fn close(&mut self);
}

struct ProcessLink {
    child: Child,
    stdin: Option<ChildStdin>,
    frames: Receiver<Result<Value, String>>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    closed: bool,
}

impl fmt::Debug for ProcessLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProcessLink")
            .field("pid", &self.child.id())
            .finish()
    }
}

impl ProcessLink {
    fn spawn(executable: &Path, models_dir: Option<&Path>) -> Result<Self, LlmError> {
        let metadata = std::fs::metadata(executable).map_err(|_| {
            LlmError::new(format!(
                "LocalMaxxer engine executable was not found at {}",
                executable.display()
            ))
        })?;
        if !metadata.is_file() {
            return Err(LlmError::new(format!(
                "LocalMaxxer engine path {} is not a file",
                executable.display()
            )));
        }
        let mut command = Command::new(executable);
        command.arg("serve");
        if let Some(models_dir) = models_dir
            && std::env::var_os("LMX_MODELS").is_none()
        {
            command.env("LMX_MODELS", models_dir);
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // Do not open a console window for RCommander's own engine child.
            command.creation_flags(0x0800_0000);
        }
        let mut child = command.spawn().map_err(|error| {
            LlmError::new(format!(
                "cannot start LocalMaxxer engine at {}: {error}",
                executable.display()
            ))
        })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| LlmError::new("LocalMaxxer engine has no standard input"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| LlmError::new("LocalMaxxer engine has no standard output"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| LlmError::new("LocalMaxxer engine has no standard error"))?;
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("lmx-engine-stdout".into())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    match read_frame(&mut reader) {
                        Ok(Some(frame)) => {
                            if tx.send(Ok(frame)).is_err() {
                                break;
                            }
                        }
                        Ok(None) => {
                            let _ = tx.send(Err("LocalMaxxer engine exited unexpectedly".into()));
                            break;
                        }
                        Err(error) => {
                            let _ = tx.send(Err(error));
                            break;
                        }
                    }
                }
            })
            .map_err(|error| LlmError::new(format!("cannot watch LocalMaxxer output: {error}")))?;
        let stderr_tail = Arc::new(Mutex::new(VecDeque::with_capacity(STDERR_TAIL_LINES)));
        let tail = Arc::clone(&stderr_tail);
        thread::Builder::new()
            .name("lmx-engine-stderr".into())
            .spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    let mut tail = tail.lock().unwrap_or_else(|error| error.into_inner());
                    if tail.len() == STDERR_TAIL_LINES {
                        tail.pop_front();
                    }
                    let mut clipped: String = line.chars().take(240).collect();
                    if clipped.len() < line.len() {
                        clipped.push('…');
                    }
                    tail.push_back(clipped);
                }
            })
            .ok();
        Ok(Self {
            child,
            stdin: Some(stdin),
            frames: rx,
            stderr_tail,
            closed: false,
        })
    }
}

impl LmxLink for ProcessLink {
    fn send(&mut self, message: &Value) -> Result<(), LlmError> {
        let Some(stdin) = self.stdin.as_mut() else {
            return Err(LlmError::new("LocalMaxxer engine input is closed"));
        };
        write_frame(stdin, message).map_err(LlmError::new)
    }

    fn recv(&mut self, timeout: Duration) -> Result<Option<Value>, LlmError> {
        match self.frames.recv_timeout(timeout) {
            Ok(Ok(frame)) => Ok(Some(frame)),
            Ok(Err(error)) => Err(LlmError::new(format!("{error}{}", self.tail_suffix()))),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(LlmError::new(format!(
                "LocalMaxxer engine stopped responding{}",
                self.tail_suffix()
            ))),
        }
    }

    fn is_closed(&self) -> bool {
        self.closed
    }

    fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        let _ = self.send(&json!({"type": "shutdown"}));
        self.stdin.take();
        let deadline = Instant::now() + Duration::from_millis(600);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(15)),
                _ => break,
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for ProcessLink {
    fn drop(&mut self) {
        self.close();
    }
}

impl ProcessLink {
    fn tail_suffix(&self) -> String {
        let tail = self
            .stderr_tail
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if tail.is_empty() {
            String::new()
        } else {
            format!(
                " ({})",
                tail.iter().cloned().collect::<Vec<_>>().join(" | ")
            )
        }
    }
}

fn discover_models_dir(executable: &Path) -> Option<PathBuf> {
    if std::env::var_os("LMX_MODELS").is_some() {
        return None;
    }
    let mut candidates = Vec::new();
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(PathBuf::from(local).join("LocalMaxxer").join("models"));
    }
    if let Some(data) = std::env::var_os("XDG_DATA_HOME") {
        candidates.push(PathBuf::from(data).join("LocalMaxxer").join("models"));
    }
    if let Some(home) = std::env::var_os("HOME") {
        candidates.push(
            PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("LocalMaxxer")
                .join("models"),
        );
    }
    let mut ancestor = executable.parent();
    for _ in 0..4 {
        let Some(dir) = ancestor else { break };
        candidates.push(dir.join("models"));
        ancestor = dir.parent();
    }
    candidates.into_iter().find(|dir| dir.is_dir())
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct LoadedModel {
    id: String,
    context: Option<u64>,
}

struct EngineState {
    link: Box<dyn LmxLink>,
    version: String,
    downloaded: Vec<String>,
    loaded: Option<LoadedModel>,
    /// Set while a generation's events are still being drained.
    busy: bool,
}

impl fmt::Debug for EngineState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EngineState")
            .field("version", &self.version)
            .field("downloaded", &self.downloaded)
            .field("loaded", &self.loaded)
            .finish()
    }
}

/// Facts an explicit detection/discovery step returns for the settings page.
#[derive(Clone, Debug, PartialEq)]
pub struct LocalMaxxerInspection {
    pub engine: String,
    pub version: String,
    pub protocol: u32,
    pub executable: String,
    pub models_dir: Option<String>,
    pub models: Vec<String>,
    pub loaded_model: Option<String>,
    pub loaded_context: Option<u64>,
    pub hardware: Value,
}

/// Reuse one RCommander-owned engine process for compatible requests to the same runtime
/// configuration. Only RCommander starts these children; independently launched LocalMaxxer
/// applications are never attached to, signalled or terminated.
type SharedEngineKey = (String, Option<String>);
type SharedEngineMap = HashMap<SharedEngineKey, Arc<LocalMaxxerProvider>>;
static SHARED_ENGINES: Mutex<Option<SharedEngineMap>> = Mutex::new(None);

fn shared_key(executable: &Path, models_dir: Option<&Path>) -> SharedEngineKey {
    let exe = executable
        .canonicalize()
        .unwrap_or_else(|_| executable.to_path_buf())
        .to_string_lossy()
        .to_string();
    let dir = models_dir.map(|dir| {
        dir.canonicalize()
            .unwrap_or_else(|_| dir.to_path_buf())
            .to_string_lossy()
            .to_string()
    });
    (exe, dir)
}

/// The shared LocalMaxxer provider for `executable` and optional models directory.
pub fn shared(
    executable: impl Into<PathBuf>,
    models_dir: Option<&Path>,
) -> Arc<LocalMaxxerProvider> {
    let executable = executable.into();
    let key = shared_key(&executable, models_dir);
    let mut map = SHARED_ENGINES
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let map = map.get_or_insert_with(HashMap::new);
    if let Some(existing) = map.get(&key) {
        return Arc::clone(existing);
    }
    let mut provider = LocalMaxxerProvider::new(executable);
    if let Some(dir) = models_dir {
        provider = provider.with_models_dir(dir);
    }
    let provider = Arc::new(provider);
    map.insert(key, Arc::clone(&provider));
    provider
}

/// Boxed shared provider for dispatch (reuses one owned engine per runtime configuration).
pub fn shared_provider(
    executable: impl Into<PathBuf>,
    models_dir: Option<&Path>,
) -> Box<dyn Provider> {
    Box::new(shared(executable, models_dir))
}

/// Explicitly shut down every RCommander-owned LocalMaxxer engine at application exit.
pub fn shutdown_all() -> usize {
    let mut map = SHARED_ENGINES
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let providers: Vec<_> = map.take().unwrap_or_default().into_values().collect();
    let count = providers.len();
    for provider in providers {
        provider.shutdown();
    }
    count
}

/// Read-only ownership view for diagnostics: only engines RCommander itself started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnedEngine {
    pub executable: String,
    pub models_dir: Option<String>,
    pub engine_version: Option<String>,
    pub loaded_model: Option<String>,
    pub loaded_context: Option<u64>,
}

pub fn owned_engines() -> Vec<OwnedEngine> {
    let map = SHARED_ENGINES
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    map.as_ref()
        .map(|engines| {
            engines
                .values()
                .map(|provider| {
                    let (loaded_model, loaded_context) = provider.loaded_state();
                    OwnedEngine {
                        executable: provider.executable.to_string_lossy().to_string(),
                        models_dir: provider.models_dir_string(),
                        engine_version: provider.engine_version(),
                        loaded_model,
                        loaded_context,
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Explicit detect/discovery for a configured engine without loading a model.
pub fn inspect_engine(
    executable: &Path,
    models_dir: Option<&Path>,
) -> Result<LocalMaxxerInspection, LlmError> {
    let provider = shared(executable, models_dir);
    let models = provider.list_models()?;
    let version = provider
        .engine_version()
        .ok_or_else(|| LlmError::new("LocalMaxxer engine version was not reported"))?;
    let (loaded_model, loaded_context) = provider.loaded_state();
    let hardware = provider.probe_hardware()?;
    Ok(LocalMaxxerInspection {
        engine: "lmx-engine".into(),
        version,
        protocol: PROTOCOL,
        executable: executable.to_string_lossy().to_string(),
        models_dir: provider.models_dir_string(),
        models: models.into_iter().map(|model| model.id).collect(),
        loaded_model,
        loaded_context,
        hardware,
    })
}

/// Native provider for a LocalMaxxer `lmx-engine` executable owned by RCommander.
pub struct LocalMaxxerProvider {
    executable: PathBuf,
    models_dir: Option<PathBuf>,
    timeout: Duration,
    generation_timeout: Duration,
    state: Mutex<Option<EngineState>>,
    next_id: AtomicU64,
    /// Set by shutdown so an in-flight generation releases the state mutex promptly.
    closing: AtomicBool,
}

impl fmt::Debug for LocalMaxxerProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalMaxxerProvider")
            .field("executable", &self.executable)
            .finish()
    }
}

impl LocalMaxxerProvider {
    /// A provider that starts (and later shuts down) `executable` as its own child.
    pub fn new(executable: impl Into<PathBuf>) -> Self {
        let executable = executable.into();
        Self {
            models_dir: discover_models_dir(&executable),
            executable,
            timeout: Duration::from_secs(15),
            generation_timeout: Duration::from_secs(600),
            state: Mutex::new(None),
            next_id: AtomicU64::new(0),
            closing: AtomicBool::new(false),
        }
    }

    /// Override where LocalMaxxer keeps its downloaded models (sets `LMX_MODELS`).
    pub fn with_models_dir(mut self, models_dir: impl Into<PathBuf>) -> Self {
        self.models_dir = Some(models_dir.into());
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_generation_timeout(mut self, timeout: Duration) -> Self {
        self.generation_timeout = timeout;
        self
    }

    fn next_id(&self, prefix: &str) -> String {
        let value = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        format!("rc-{prefix}-{value}")
    }

    fn lock(&self) -> MutexGuard<'_, Option<EngineState>> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn ensure_started(&self) -> Result<(), LlmError> {
        if self.closing.load(Ordering::Acquire) {
            return Err(LlmError::new("the LocalMaxxer provider is shutting down"));
        }
        let mut slot = self.lock();
        if slot.is_some() {
            return Ok(());
        }
        let link = ProcessLink::spawn(&self.executable, self.models_dir.as_deref())?;
        let hello = self.handshake(Box::new(link))?;
        *slot = Some(hello);
        Ok(())
    }

    fn handshake(&self, mut link: Box<dyn LmxLink>) -> Result<EngineState, LlmError> {
        // A freshly started engine sends `hello` and then `model_state` on its own.
        let deadline = Instant::now() + self.timeout.max(HANDSHAKE_TIMEOUT);
        let mut hello: Option<Value> = None;
        let mut loaded = None;
        let mut downloaded = Vec::new();
        while Instant::now() < deadline && hello.is_none() {
            match link.recv(Duration::from_millis(100))? {
                Some(frame) => match frame["type"].as_str().unwrap_or_default() {
                    "hello" => {
                        if frame["engine"] != "lmx-engine" {
                            return Err(LlmError::new(
                                "the configured executable did not identify itself as lmx-engine",
                            ));
                        }
                        let protocol = frame["protocol"].as_u64().unwrap_or(0);
                        if protocol != u64::from(PROTOCOL) {
                            return Err(LlmError::new(format!(
                                "unsupported LocalMaxxer protocol {protocol}; RCommander speaks protocol {PROTOCOL}"
                            )));
                        }
                        if let Some(items) = frame.get("downloaded").and_then(Value::as_array) {
                            downloaded = items
                                .iter()
                                .filter_map(|value| value.as_str().map(str::to_string))
                                .collect();
                        }
                        hello = Some(frame);
                    }
                    "error" => {
                        return Err(LlmError::new(format!(
                            "LocalMaxxer handshake failed: {}",
                            frame["message"].as_str().unwrap_or("unknown error")
                        )));
                    }
                    _ => {}
                },
                None => continue,
            }
        }
        let mut hello = hello.ok_or_else(|| {
            LlmError::new("the LocalMaxxer engine did not complete its startup handshake")
        })?;
        // The engine's automatic startup hello omits the catalogue; asking explicitly
        // returns the downloaded models (and a fresh model_state).
        if hello.get("downloaded").is_none() {
            let id = self.next_id("hello");
            link.send(&json!({"type": "hello", "id": id}))?;
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(LlmError::new(
                        "the LocalMaxxer engine did not answer the catalogue handshake",
                    ));
                }
                match link.recv(left.min(Duration::from_millis(100)))? {
                    Some(frame) if frame["type"] == "hello" && frame["id"] == id.as_str() => {
                        downloaded = frame["downloaded"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|value| value.as_str().map(str::to_string))
                            .collect();
                        hello = frame;
                        break;
                    }
                    Some(frame) if frame["type"] == "error" => {
                        return Err(LlmError::new(format!(
                            "LocalMaxxer catalogue handshake failed: {}",
                            frame["message"].as_str().unwrap_or("unknown error")
                        )));
                    }
                    Some(frame) if frame["type"] == "model_state" => {
                        loaded = parsed_loaded(&frame);
                    }
                    Some(_) => continue,
                    None => continue,
                }
            }
        }
        // Drain the immediate status frame if it is already queued; do not block long.
        if let Ok(Some(frame)) = link.recv(Duration::from_millis(150))
            && frame["type"] == "model_state"
        {
            loaded = parsed_loaded(&frame);
        }
        Ok(EngineState {
            link,
            version: hello["version"].as_str().unwrap_or("unknown").to_string(),
            downloaded,
            loaded,
            busy: false,
        })
    }

    /// Engine version reported by the last successful handshake, if running.
    pub fn engine_version(&self) -> Option<String> {
        self.lock().as_ref().map(|state| state.version.clone())
    }

    /// The loaded model and working context, when this owned engine has one loaded.
    pub fn loaded_state(&self) -> (Option<String>, Option<u64>) {
        self.lock()
            .as_ref()
            .and_then(|state| state.loaded.clone())
            .map(|loaded| (Some(loaded.id), loaded.context))
            .unwrap_or((None, None))
    }

    /// The models directory this provider passes to the engine, if it knows one.
    pub fn models_dir_string(&self) -> Option<String> {
        self.models_dir
            .as_ref()
            .map(|dir| dir.to_string_lossy().to_string())
    }

    /// Ask the engine for its hardware report (`probe`); useful for diagnostics and benchmarks.
    pub fn probe_hardware(&self) -> Result<Value, LlmError> {
        self.ensure_started()?;
        let mut slot = self.lock();
        let state = slot
            .as_mut()
            .ok_or_else(|| LlmError::new("LocalMaxxer engine is not running"))?;
        let id = self.next_id("probe");
        state.link.send(&json!({"type": "probe", "id": id}))?;
        let deadline = Instant::now() + self.timeout.max(Duration::from_secs(30));
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(LlmError::new("LocalMaxxer hardware probe timed out"));
            }
            match state.link.recv(left.min(Duration::from_millis(100)))? {
                Some(frame) if frame["id"] == id.as_str() => match frame["type"].as_str() {
                    Some("probe_result") => return Ok(frame),
                    Some("error") => {
                        return Err(LlmError::new(format!(
                            "LocalMaxxer hardware probe failed: {}",
                            frame["message"].as_str().unwrap_or("unknown error")
                        )));
                    }
                    _ => {}
                },
                Some(_) | None => continue,
            }
        }
    }

    /// Unload the current model without terminating the engine.
    pub fn unload_model(&self) -> Result<(), LlmError> {
        self.ensure_started()?;
        let mut slot = self.lock();
        let state = slot
            .as_mut()
            .ok_or_else(|| LlmError::new("LocalMaxxer engine is not running"))?;
        let id = self.next_id("unload");
        state.link.send(&json!({"type": "unload", "id": id}))?;
        let deadline = Instant::now() + self.timeout.max(Duration::from_secs(30));
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(LlmError::new("LocalMaxxer unload timed out"));
            }
            match state.link.recv(left.min(Duration::from_millis(100)))? {
                Some(frame) if frame["id"] == id.as_str() => match frame["type"].as_str() {
                    Some("model_state") => {
                        state.loaded = parsed_loaded(&frame);
                        return Ok(());
                    }
                    Some("error") => {
                        return Err(LlmError::new(format!(
                            "LocalMaxxer unload failed: {}",
                            frame["message"].as_str().unwrap_or("unknown error")
                        )));
                    }
                    _ => {}
                },
                Some(_) | None => continue,
            }
        }
    }

    /// Stop the engine RCommander owns. Never touches an independently started app.
    pub fn shutdown(&self) {
        // Signal an in-flight generation first: it holds the state mutex while streaming and
        // checks this flag on every short receive tick, so shutdown cannot deadlock behind a
        // long answer and the engine receives its normal cancel request.
        self.closing.store(true, Ordering::Release);
        if let Some(mut state) = self.lock().take() {
            state.link.close();
        }
    }

    fn model_capabilities() -> Vec<String> {
        // Plain text generation only. RCommander does not expose LocalMaxxer's own
        // desktop/agent tools, and the IPC text path provides no tool schema channel.
        vec!["completion".to_string()]
    }

    fn validate_request(request: &ChatRequest) -> Result<(), LlmError> {
        if !request.tools.is_empty() {
            return Err(LlmError::new(
                "LocalMaxxer provider does not expose RCommander tool calling; use a provider that supports tools for agent work",
            ));
        }
        if request.messages.iter().any(|message| {
            message.role == crate::Role::Tool
                || !message.tool_calls.is_empty()
                || message.tool_call_id.is_some()
        }) {
            return Err(LlmError::new(
                "this conversation contains tool calls, which the LocalMaxxer text interface does not support",
            ));
        }
        Ok(())
    }

    fn load_into(
        &self,
        state: &mut EngineState,
        model: &str,
        context: u64,
    ) -> Result<(), LlmError> {
        if state
            .loaded
            .as_ref()
            .is_some_and(|loaded| loaded.id == model && loaded.context == Some(context))
        {
            return Ok(());
        }
        let id = self.next_id("load");
        state.link.send(&json!({
            "type": "load",
            "id": id,
            "model": model,
            "context": context,
        }))?;
        let deadline = Instant::now() + self.generation_timeout;
        let mut failure: Option<String> = None;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(LlmError::new(format!(
                    "LocalMaxxer did not finish loading {model} in time"
                )));
            }
            match state.link.recv(left.min(Duration::from_millis(100)))? {
                Some(frame) if frame["id"] == id.as_str() => match frame["type"].as_str() {
                    Some("model_state") => {
                        let loaded = parsed_loaded(&frame);
                        state.loaded = loaded.clone();
                        if let Some(error) = failure {
                            return Err(LlmError::new(format!("LocalMaxxer load failed: {error}")));
                        }
                        if !frame["loaded"].as_bool().unwrap_or(false)
                            || loaded.as_ref().is_none_or(|loaded| loaded.id != model)
                        {
                            return Err(LlmError::new(format!(
                                "LocalMaxxer did not load the requested model {model}"
                            )));
                        }
                        return Ok(());
                    }
                    Some("error") => {
                        failure = Some(
                            frame["message"]
                                .as_str()
                                .unwrap_or("unknown error")
                                .to_string(),
                        );
                    }
                    _ => {}
                },
                Some(frame) if frame["type"] == "model_state" => {
                    state.loaded = parsed_loaded(&frame);
                }
                Some(_) | None => continue,
            }
        }
    }

    fn chat_internal(
        &self,
        request: &ChatRequest,
        control: &StreamControl,
        on_event: &mut dyn FnMut(StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        Self::validate_request(request)?;
        if control.is_cancelled() {
            return Err(LlmError::new("request cancelled"));
        }
        self.ensure_started()?;
        let mut slot = self.lock();
        let state = slot
            .as_mut()
            .ok_or_else(|| LlmError::new("LocalMaxxer engine is not running"))?;
        if state.busy {
            return Err(LlmError::new(
                "the LocalMaxxer engine is still finishing the previous request",
            ));
        }
        let context = request
            .requested_runtime_context
            .map(NonZeroU64::get)
            .unwrap_or(DEFAULT_CONTEXT)
            .clamp(2_048, 1 << 20);
        self.load_into(state, &request.model, context)?;

        let messages: Vec<Value> = request
            .messages
            .iter()
            .map(|message| {
                json!({
                    "role": message.role.as_str(),
                    "content": message.content,
                })
            })
            .collect();
        let max_tokens = request
            .max_output_tokens
            .unwrap_or(DEFAULT_MAX_TOKENS)
            .max(1);
        let id = self.next_id("generate");
        // Never send `agent`: that would enable LocalMaxxer's independent desktop/agent loop.
        let generate = json!({
            "type": "generate",
            "id": id,
            "model": request.model,
            "messages": messages,
            "max_tokens": max_tokens,
            "context": context,
        });
        if let Err(error) = state.link.send(&generate) {
            state.link.close();
            *slot = None;
            return Err(error);
        }
        state.busy = true;
        let result = self.read_generation(state, &id, control, on_event);
        let link_closed = state.link.is_closed();
        if let Some(state) = slot.as_mut() {
            state.busy = false;
        }
        if link_closed {
            *slot = None;
        }
        result
    }

    fn read_generation(
        &self,
        state: &mut EngineState,
        id: &str,
        control: &StreamControl,
        on_event: &mut dyn FnMut(StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        let mut content = String::new();
        let mut reasoning = String::new();
        let mut prompt_tokens: Option<u64> = None;
        let mut answer_tokens: Option<u64> = None;
        let deadline = Instant::now() + self.generation_timeout;
        let mut cancel_sent = false;
        let mut cancel_deadline: Option<Instant> = None;
        loop {
            let cancelled = control.is_cancelled() || self.closing.load(Ordering::Acquire);
            if cancelled && !cancel_sent {
                let _ = state.link.send(&json!({"type": "cancel", "id": id}));
                cancel_sent = true;
                cancel_deadline = Some(Instant::now() + CANCEL_GRACE);
            }
            if !cancelled && Instant::now() >= deadline {
                let _ = state.link.send(&json!({"type": "cancel", "id": id}));
                state.link.close();
                let _ = state.link.recv(Duration::from_millis(1));
                return Err(LlmError::new(format!(
                    "LocalMaxxer generation timed out after {} seconds",
                    self.generation_timeout.as_secs()
                )));
            }
            if cancel_deadline.is_some_and(|limit| Instant::now() >= limit) {
                // No terminal frame arrived after cancellation. Drop the engine so a late
                // stream can never be mistaken for a reply to the next conversation.
                state.link.close();
                return Err(LlmError::new("request cancelled"));
            }
            let frame = match state.link.recv(Duration::from_millis(50)) {
                Ok(Some(frame)) => frame,
                Ok(None) => continue,
                Err(error) => {
                    state.link.close();
                    return Err(error);
                }
            };
            let frame_id = frame["id"].as_str();
            if frame_id.is_some_and(|other| other != id) {
                // Stale frame from an earlier cancelled request; never let it leak.
                continue;
            }
            match frame["type"].as_str().unwrap_or_default() {
                "gen_start" => {
                    prompt_tokens = frame["prompt_tokens"].as_u64().or(prompt_tokens);
                    if !cancelled {
                        on_event(StreamEvent::Activity);
                    }
                }
                "tokens" => {
                    let Some(text) = frame["text"].as_str().filter(|text| !text.is_empty()) else {
                        continue;
                    };
                    if cancelled {
                        continue;
                    }
                    if frame["think"].as_bool().unwrap_or(false) {
                        reasoning.push_str(text);
                        on_event(StreamEvent::Reasoning(text));
                    } else {
                        content.push_str(text);
                        on_event(StreamEvent::Text(text));
                    }
                }
                "model_state" => {
                    state.loaded = parsed_loaded(&frame);
                }
                "done" => {
                    let stats = &frame["stats"];
                    prompt_tokens = stats["prompt_tokens"].as_u64().or(prompt_tokens);
                    answer_tokens = stats["tokens"].as_u64().or(answer_tokens);
                    let cached = stats["prefilled_tokens"].as_u64();
                    let duration = duration_from_stats(stats);
                    on_event(StreamEvent::Metrics(GenerationMetrics {
                        prompt_duration: None,
                        generation_duration: duration,
                        reasoning_tokens: None,
                        cached_input_tokens: cached,
                    }));
                    let cancelled = frame["cancelled"].as_bool().unwrap_or(false) || cancelled;
                    if cancelled {
                        return Err(LlmError::new("request cancelled"));
                    }
                    let done_reason = if stats["context_full"].as_bool().unwrap_or(false) {
                        "length"
                    } else {
                        "stop"
                    };
                    return Ok(ChatReply {
                        content,
                        model: String::new(),
                        done_reason: Some(done_reason.into()),
                        prompt_tokens,
                        answer_tokens,
                        tool_calls: Vec::new(),
                        reasoning: (!reasoning.is_empty()).then_some(reasoning),
                    });
                }
                "error" => {
                    let message = frame["message"].as_str().unwrap_or("unknown error");
                    let error = LlmError::new(format!("LocalMaxxer error: {message}"));
                    if cancel_sent || cancelled {
                        state.link.close();
                        return Err(LlmError::new("request cancelled"));
                    }
                    if message.contains("GPU forward failed") || message.contains("engine") {
                        state.link.close();
                    }
                    return Err(error);
                }
                other => {
                    // Future informational events are activity, not answers or authority.
                    let _ = other;
                    if !cancelled {
                        on_event(StreamEvent::Activity);
                    }
                }
            }
        }
    }
}

impl Drop for LocalMaxxerProvider {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn parsed_loaded(frame: &Value) -> Option<LoadedModel> {
    if !frame["loaded"].as_bool().unwrap_or(false) {
        return None;
    }
    let id = frame["model"].as_str()?.to_string();
    Some(LoadedModel {
        id,
        context: frame["context"].as_u64(),
    })
}

fn duration_from_stats(stats: &Value) -> Option<Duration> {
    let tokens = stats["tokens"].as_u64()?;
    let speed = stats["tok_s"].as_f64()?;
    if tokens <= 1 || !speed.is_finite() || speed <= 0.0 {
        return None;
    }
    Some(Duration::from_secs_f64((tokens - 1) as f64 / speed))
}

impl Provider for LocalMaxxerProvider {
    fn kind(&self) -> &'static str {
        "localmaxxer"
    }

    fn base_url(&self) -> &str {
        // The provider has no URL; the executable path is its stable owner-visible identity.
        self.executable.to_str().unwrap_or("")
    }

    fn list_models(&self) -> Result<Vec<Model>, LlmError> {
        self.ensure_started()?;
        let slot = self.lock();
        let Some(state) = slot.as_ref() else {
            return Ok(Vec::new());
        };
        let mut ids = state.downloaded.clone();
        if let Some(loaded) = &state.loaded
            && !ids.contains(&loaded.id)
        {
            ids.push(loaded.id.clone());
        }
        ids.sort();
        ids.dedup();
        let loaded = state.loaded.as_ref();
        Ok(ids
            .into_iter()
            .map(|id| {
                // Loading without another control uses this working context, so report it as
                // the engine's effective capacity instead of pretending capacity is unknown.
                let context = loaded
                    .filter(|entry| entry.id == id)
                    .and_then(|entry| entry.context)
                    .or(Some(DEFAULT_CONTEXT_TOKENS));
                Model {
                    id,
                    size: None,
                    digest: None,
                    parameters: None,
                    capabilities: Self::model_capabilities(),
                    context_tokens: context.and_then(NonZeroU64::new),
                }
            })
            .collect())
    }

    fn model_details(&self, model: &str) -> Result<Option<ModelDetails>, LlmError> {
        self.ensure_started()?;
        let slot = self.lock();
        let Some(state) = slot.as_ref() else {
            return Ok(None);
        };
        let known = state.downloaded.iter().any(|id| id == model)
            || state
                .loaded
                .as_ref()
                .is_some_and(|loaded| loaded.id == model);
        Ok(known.then(|| ModelDetails {
            capabilities: Self::model_capabilities(),
            // The model runs in a process owned by this provider on this machine.
            local_weights: true,
        }))
    }

    fn generation_capabilities(&self, model: &str) -> Result<GenerationCapabilities, LlmError> {
        self.ensure_started()?;
        let slot = self.lock();
        let effective_context = Some(
            slot.as_ref()
                .and_then(|state| state.loaded.as_ref())
                .filter(|loaded| loaded.id == model)
                .and_then(|loaded| loaded.context)
                .unwrap_or(DEFAULT_CONTEXT_TOKENS),
        )
        .and_then(NonZeroU64::new)
        .map(|tokens| ContextCapacity {
            tokens,
            source: ContextSource::ProviderReported,
        });
        Ok(GenerationCapabilities {
            effective_context,
            // The engine clamps its own context per load; no per-request native control is used.
            runtime_context: Support::Unavailable,
            reasoning: Support::Unknown,
            ..GenerationCapabilities::default()
        })
    }

    fn model_context_tokens(&self, model: &str) -> Result<Option<u64>, LlmError> {
        Ok(self
            .generation_capabilities(model)?
            .effective_context
            .map(|capacity| capacity.tokens.get()))
    }

    fn model_loaded(&self, model: &str) -> Result<Option<bool>, LlmError> {
        let slot = self.lock();
        Ok(Some(
            slot.as_ref()
                .and_then(|state| state.loaded.as_ref())
                .is_some_and(|loaded| loaded.id == model),
        ))
    }

    fn chat(&self, request: &ChatRequest) -> Result<ChatReply, LlmError> {
        self.chat_internal(request, &StreamControl::default(), &mut |_| {})
    }

    fn chat_stream(
        &self,
        request: &ChatRequest,
        on_chunk: &mut dyn FnMut(&str),
    ) -> Result<ChatReply, LlmError> {
        self.chat_internal(request, &StreamControl::default(), &mut |event| {
            if let StreamEvent::Text(text) = event {
                on_chunk(text);
            }
        })
    }

    fn chat_stream_controlled(
        &self,
        request: &ChatRequest,
        control: &StreamControl,
        on_event: &mut dyn FnMut(StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        self.chat_internal(request, control, on_event)
    }

    fn is_available(&self) -> bool {
        self.ensure_started().is_ok()
    }
}

impl Provider for Arc<LocalMaxxerProvider> {
    fn kind(&self) -> &'static str {
        (**self).kind()
    }
    fn base_url(&self) -> &str {
        (**self).base_url()
    }
    fn list_models(&self) -> Result<Vec<Model>, LlmError> {
        (**self).list_models()
    }
    fn model_details(&self, model: &str) -> Result<Option<ModelDetails>, LlmError> {
        (**self).model_details(model)
    }
    fn generation_capabilities(&self, model: &str) -> Result<GenerationCapabilities, LlmError> {
        (**self).generation_capabilities(model)
    }
    fn model_context_tokens(&self, model: &str) -> Result<Option<u64>, LlmError> {
        (**self).model_context_tokens(model)
    }
    fn chat(&self, request: &ChatRequest) -> Result<ChatReply, LlmError> {
        (**self).chat(request)
    }
    fn chat_stream(
        &self,
        request: &ChatRequest,
        on_chunk: &mut dyn FnMut(&str),
    ) -> Result<ChatReply, LlmError> {
        (**self).chat_stream(request, on_chunk)
    }
    fn chat_stream_controlled(
        &self,
        request: &ChatRequest,
        control: &StreamControl,
        on_event: &mut dyn FnMut(StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        (**self).chat_stream_controlled(request, control, on_event)
    }
    fn model_loaded(&self, model: &str) -> Result<Option<bool>, LlmError> {
        (**self).model_loaded(model)
    }
    fn model_management(&self) -> crate::ModelManagement {
        (**self).model_management()
    }
    fn is_available(&self) -> bool {
        (**self).is_available()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Message, ToolSpec};
    use std::io::Cursor;
    use std::sync::atomic::AtomicBool;

    fn frame_bytes(value: &Value) -> Vec<u8> {
        let body = value.to_string();
        let mut bytes = (body.len() as u32).to_le_bytes().to_vec();
        bytes.extend_from_slice(body.as_bytes());
        bytes
    }

    #[test]
    fn frames_round_trip_with_little_endian_length_and_utf8() {
        let message = json!({"type": "tokens", "id": "rc-1", "text": "Příliš\nžluťoučký kůň"});
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &message).unwrap();
        assert_eq!(
            u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize,
            bytes.len() - 4
        );
        assert_eq!(read_frame(&mut Cursor::new(bytes)).unwrap(), Some(message));
    }

    #[test]
    fn frames_handle_partial_reads_and_reject_limits_truncation_and_bad_data() {
        struct OneByte<R>(R);
        impl<R: Read> Read for OneByte<R> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if buf.is_empty() {
                    return Ok(0);
                }
                self.0.read(&mut buf[..1])
            }
        }
        let bytes = frame_bytes(&json!({"type": "hello", "text": "český"}));
        let mut one = OneByte(Cursor::new(bytes));
        assert_eq!(
            read_frame(&mut one).unwrap(),
            Some(json!({"type": "hello", "text": "český"}))
        );
        // Clean EOF before the length header is a closed stream, not corrupt data.
        assert_eq!(read_frame(&mut Cursor::new(Vec::new())).unwrap(), None);
        // Truncated length / body.
        assert!(read_frame(&mut Cursor::new(vec![1, 0, 0, 0, b'{'])).is_err());
        let mut mid_eof = frame_bytes(&json!({"x": 1}));
        mid_eof.truncate(6);
        assert!(read_frame(&mut Cursor::new(mid_eof)).is_err());
        // Oversized header.
        let oversize = ((MAX_FRAME + 1) as u32).to_le_bytes().to_vec();
        assert!(
            read_frame(&mut Cursor::new(oversize))
                .unwrap_err()
                .contains("limit")
        );
        // Invalid UTF-8 / invalid JSON / non-object JSON.
        assert!(
            read_frame(&mut Cursor::new([1, 0, 0, 0, 0xff]))
                .unwrap_err()
                .contains("UTF-8")
        );
        let mut bad_json = 7u32.to_le_bytes().to_vec();
        bad_json.extend_from_slice(b"{oops }");
        assert!(
            read_frame(&mut Cursor::new(bad_json))
                .unwrap_err()
                .contains("invalid JSON")
        );
        assert!(
            read_frame(&mut Cursor::new(frame_bytes(&json!([1, 2]))))
                .unwrap_err()
                .contains("object")
        );
        // Oversized write is refused before touching the stream.
        let big = json!({"type": "x", "pad": "a".repeat(MAX_FRAME + 1)});
        assert!(
            write_frame(&mut Vec::new(), &big)
                .unwrap_err()
                .contains("limit")
        );
    }

    #[derive(Debug, Default)]
    struct MockShared {
        incoming: VecDeque<Result<Value, LlmError>>,
        sent: Vec<Value>,
        answer_cancel: bool,
        timeout_when_empty: bool,
        fail_after: Option<usize>,
    }

    #[derive(Clone, Debug)]
    struct MockLink {
        shared: Arc<Mutex<MockShared>>,
        closed: Arc<AtomicBool>,
    }

    impl MockLink {
        fn new(incoming: Vec<Value>) -> Self {
            let shared = Arc::new(Mutex::new(MockShared {
                incoming: incoming.into_iter().map(Ok).collect(),
                ..MockShared::default()
            }));
            Self {
                shared,
                closed: Arc::new(AtomicBool::new(false)),
            }
        }
    }

    impl LmxLink for MockLink {
        fn send(&mut self, message: &Value) -> Result<(), LlmError> {
            let mut shared = self.shared.lock().unwrap();
            shared.sent.push(message.clone());
            if shared.answer_cancel && message["type"] == "cancel" {
                let id = message["id"].as_str().unwrap_or("").to_string();
                shared.incoming.push_back(Ok(json!({
                    "type": "done",
                    "id": id,
                    "cancelled": true,
                    "stats": {"tokens": 1, "prompt_tokens": 4, "prefilled_tokens": 0}
                })));
            }
            if let Some(remaining) = shared.fail_after {
                if remaining == 0 {
                    return Err(LlmError::new("mock engine input failed"));
                }
                shared.fail_after = Some(remaining - 1);
            }
            Ok(())
        }

        fn recv(&mut self, _timeout: Duration) -> Result<Option<Value>, LlmError> {
            let mut shared = self.shared.lock().unwrap();
            match shared.incoming.pop_front() {
                Some(Ok(value)) => Ok(Some(value)),
                Some(Err(error)) => Err(error),
                None if shared.timeout_when_empty => Ok(None),
                None => Err(LlmError::new(
                    "LocalMaxxer engine exited unexpectedly (mock)",
                )),
            }
        }

        fn is_closed(&self) -> bool {
            self.closed.load(Ordering::SeqCst)
        }

        fn close(&mut self) {
            self.closed.store(true, Ordering::SeqCst);
        }
    }

    fn hello_frames(downloaded: &[&str]) -> Vec<Value> {
        vec![
            json!({
                "type": "hello",
                "engine": "lmx-engine",
                "version": "0.2.0",
                "protocol": 1,
                "inference": true,
                "downloaded": downloaded,
            }),
            json!({
                "type": "model_state",
                "loaded": false,
                "model": null,
                "context": null,
            }),
        ]
    }

    fn provider_with(frames: Vec<Value>) -> (LocalMaxxerProvider, Arc<Mutex<MockShared>>) {
        let link = MockLink::new(frames);
        let shared = Arc::clone(&link.shared);
        let provider = LocalMaxxerProvider::new("C:/nonexistent/owned-by-mock/lmx-engine.exe")
            .with_timeout(Duration::from_secs(1))
            .with_generation_timeout(Duration::from_secs(5));
        // Inject the in-memory engine into the provider's state through the same handshake.
        let state = provider.handshake(Box::new(link)).unwrap();
        *provider.lock() = Some(state);
        (provider, shared)
    }

    fn request(model: &str, text: &str) -> ChatRequest {
        ChatRequest::new(model, vec![Message::user(text)])
    }

    #[test]
    fn missing_executable_is_reported_before_any_process_is_left_behind() {
        let provider = LocalMaxxerProvider::new("C:/definitely/not/here/lmx-engine.exe");
        let error = provider.list_models().unwrap_err().to_string();
        assert!(error.contains("was not found"), "{error}");
        assert!(provider.engine_version().is_none());
    }

    #[test]
    fn unsupported_protocol_version_is_refused() {
        let link = MockLink::new(vec![json!({
            "type": "hello",
            "engine": "lmx-engine",
            "version": "9.0.0",
            "protocol": 2
        })]);
        let provider = LocalMaxxerProvider::new("mock");
        let error = provider.handshake(Box::new(link)).unwrap_err().to_string();
        assert!(
            error.contains("unsupported LocalMaxxer protocol 2"),
            "{error}"
        );
    }

    #[test]
    fn another_program_that_does_not_identify_as_lmx_engine_is_refused() {
        let link = MockLink::new(vec![
            json!({"type": "hello", "engine": "other", "protocol": 1}),
        ]);
        let provider = LocalMaxxerProvider::new("mock");
        let error = provider.handshake(Box::new(link)).unwrap_err().to_string();
        assert!(
            error.contains("did not identify itself as lmx-engine"),
            "{error}"
        );
    }

    #[test]
    fn discovery_is_local_completion_only_and_never_claims_rmc_tool_calling() {
        let (provider, _) = provider_with(hello_frames(&["qwen4-35b-a3b", "lfm2.5-8b-a1b"]));
        assert_eq!(provider.engine_version().as_deref(), Some("0.2.0"));
        let models = provider.list_models().unwrap();
        assert_eq!(models.len(), 2);
        assert!(
            models
                .iter()
                .all(|model| model.capabilities == ["completion"])
        );
        assert!(!models[0].supports_tools());
        let details = provider.model_details("qwen4-35b-a3b").unwrap().unwrap();
        assert!(details.local_weights);
        assert_eq!(details.capabilities, ["completion"]);
        assert!(provider.model_details("missing").unwrap().is_none());
        // The adapter will load with its documented 32K working context, so capacity is known
        // before the first load rather than blocking the first chat on an unknown-context prompt.
        let context = provider
            .generation_capabilities("qwen4-35b-a3b")
            .unwrap()
            .effective_context
            .expect("the engine's default working context is reported");
        assert_eq!(context.tokens.get(), 32_768);
        assert!(models.iter().all(|model| model.context_tokens.is_some()));
    }

    #[test]
    fn plain_generation_loads_model_streams_text_and_reasoning_and_reports_usage() {
        let mut frames = hello_frames(&["qwen4-35b-a3b"]);
        frames.extend([
            json!({"type": "model_state", "id": "rc-load-1", "loaded": true, "model": "qwen4-35b-a3b", "context": 32768}),
            json!({"type": "gen_start", "id": "rc-generate-2", "prompt_tokens": 18, "prefilled_tokens": 0}),
            json!({"type": "tokens", "id": "rc-generate-2", "text": "Thinking.", "count": 1, "think": true}),
            json!({"type": "tokens", "id": "rc-generate-2", "text": "Příliš\n", "count": 2, "think": false}),
            json!({"type": "tokens", "id": "rc-generate-2", "text": "žluťoučký", "count": 3, "think": false}),
            json!({"type": "done", "id": "rc-generate-2", "cancelled": false, "stats": {
                "tokens": 3, "prompt_tokens": 18, "prefilled_tokens": 0,
                "ttft_ms": 40.0, "tok_s": 10.0, "context_full": false
            }}),
        ]);
        let (provider, shared) = provider_with(frames);
        let mut request = request("qwen4-35b-a3b", "Ahoj");
        request.max_output_tokens = Some(64);
        let mut events = Vec::new();
        let reply = provider
            .chat_stream_controlled(&request, &StreamControl::default(), &mut |event| {
                events.push(match event {
                    StreamEvent::Text(text) => format!("text:{text}"),
                    StreamEvent::Reasoning(text) => format!("reason:{text}"),
                    StreamEvent::Activity => "activity".into(),
                    StreamEvent::Metrics(_) => "metrics".into(),
                    StreamEvent::LoadDuration(d) => format!("load:{}", d.as_secs()),
                });
            })
            .unwrap();
        assert_eq!(reply.content, "Příliš\nžluťoučký");
        assert_eq!(reply.reasoning.as_deref(), Some("Thinking."));
        assert_eq!(reply.prompt_tokens, Some(18));
        assert_eq!(reply.answer_tokens, Some(3));
        assert_eq!(reply.done_reason.as_deref(), Some("stop"));
        assert!(reply.tool_calls.is_empty());
        assert!(events.contains(&"activity".into()));
        assert!(events.contains(&"reason:Thinking.".into()));
        assert!(events.contains(&"text:Příliš\n".into()));
        assert!(events.contains(&"metrics".into()));
        let shared = shared.lock().unwrap();
        let types: Vec<_> = shared
            .sent
            .iter()
            .map(|m| m["type"].as_str().unwrap())
            .collect();
        assert_eq!(types, ["load", "generate"]);
        assert_eq!(shared.sent[0]["model"], "qwen4-35b-a3b");
        assert_eq!(shared.sent[0]["context"], 32768);
        assert_eq!(shared.sent[1]["max_tokens"], 64);
        assert_eq!(shared.sent[1]["messages"][0]["content"], "Ahoj");
        assert!(
            shared.sent[1].get("agent").is_none(),
            "never enables LocalMaxxer agent tools"
        );
        assert!(shared.sent[1].get("tools").is_none());
        // Loaded context is now reported honestly for this exact model.
        assert_eq!(provider.model_loaded("qwen4-35b-a3b").unwrap(), Some(true));
        let capabilities = provider.generation_capabilities("qwen4-35b-a3b").unwrap();
        assert_eq!(capabilities.effective_context.unwrap().tokens.get(), 32768);
    }

    #[test]
    fn rcommander_tools_and_tool_history_are_refused_without_touching_the_engine() {
        let (provider, shared) = provider_with(hello_frames(&["qwen4-35b-a3b"]));
        let mut with_tool = request("qwen4-35b-a3b", "run it");
        with_tool.tools = vec![ToolSpec {
            name: "fixture_tool".into(),
            description: "fixture".into(),
            parameters: json!({"type": "object"}),
        }];
        let error = provider.chat(&with_tool).unwrap_err().to_string();
        assert!(
            error.contains("does not expose RCommander tool calling"),
            "{error}"
        );
        let tool_history = ChatRequest::new(
            "qwen4-35b-a3b",
            vec![
                Message::user("read file"),
                Message::assistant(""),
                Message::tool("contents"),
            ],
        );
        assert!(provider.chat(&tool_history).is_err());
        assert!(shared.lock().unwrap().sent.is_empty());
    }

    #[test]
    fn model_load_failure_is_surfaced_and_generation_is_not_started() {
        let mut frames = hello_frames(&["qwen4-35b-a3b"]);
        frames.extend([
            json!({"type": "error", "id": "rc-load-1", "message": "qwen4-35b-a3b is not downloaded yet"}),
            json!({"type": "model_state", "id": "rc-load-1", "loaded": false, "model": null}),
        ]);
        let (provider, shared) = provider_with(frames);
        let error = provider
            .chat(&request("qwen4-35b-a3b", "hi"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("not downloaded yet"), "{error}");
        let types: Vec<_> = shared
            .lock()
            .unwrap()
            .sent
            .iter()
            .map(|m| m["type"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(types, ["load"]);
    }

    #[test]
    fn engine_death_mid_generation_is_reported_clearly() {
        let mut frames = hello_frames(&["qwen4-35b-a3b"]);
        frames.extend([
            json!({"type": "model_state", "id": "rc-load-1", "loaded": true, "model": "qwen4-35b-a3b", "context": 32768}),
            json!({"type": "gen_start", "id": "rc-generate-2", "prompt_tokens": 5}),
        ]);
        let (provider, _) = provider_with(frames);
        let error = provider
            .chat(&request("qwen4-35b-a3b", "hi"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("exited unexpectedly"), "{error}");
    }

    #[test]
    fn cancellation_sends_cancel_drains_terminal_event_and_returns_cancelled() {
        let mut frames = hello_frames(&["qwen4-35b-a3b"]);
        frames.extend([
            json!({"type": "model_state", "id": "rc-load-1", "loaded": true, "model": "qwen4-35b-a3b", "context": 32768}),
            json!({"type": "gen_start", "id": "rc-generate-2", "prompt_tokens": 5}),
            json!({"type": "tokens", "id": "rc-generate-2", "text": "first", "think": false}),
        ]);
        let link = MockLink::new(frames);
        let shared = Arc::clone(&link.shared);
        shared.lock().unwrap().answer_cancel = true;
        shared.lock().unwrap().timeout_when_empty = true;
        let provider =
            LocalMaxxerProvider::new("mock").with_generation_timeout(Duration::from_secs(5));
        *provider.lock() = Some(provider.handshake(Box::new(link)).unwrap());
        let control = Arc::new(StreamControl::default());
        let cancel = Arc::clone(&control);
        let handle = thread::spawn(move || {
            thread::sleep(Duration::from_millis(60));
            cancel.cancel();
        });
        let error = provider
            .chat_stream_controlled(&request("qwen4-35b-a3b", "long"), &control, &mut |_| {})
            .unwrap_err()
            .to_string();
        handle.join().unwrap();
        assert_eq!(error, "request cancelled");
        assert!(
            shared
                .lock()
                .unwrap()
                .sent
                .iter()
                .any(|m| m["type"] == "cancel")
        );
    }

    #[test]
    fn successive_requests_use_distinct_ids_and_ignore_stale_frames() {
        let mut frames = hello_frames(&["qwen4-35b-a3b"]);
        frames.extend([
            json!({"type": "model_state", "id": "rc-load-1", "loaded": true, "model": "qwen4-35b-a3b", "context": 32768}),
            json!({"type": "gen_start", "id": "rc-generate-2", "prompt_tokens": 3}),
            // A stale event for a different request id must never leak into this answer.
            json!({"type": "tokens", "id": "rc-generate-999", "text": "STALE", "think": false}),
            json!({"type": "tokens", "id": "rc-generate-2", "text": "first", "think": false}),
            json!({"type": "done", "id": "rc-generate-2", "cancelled": false, "stats": {"tokens": 1, "prompt_tokens": 3}}),
            // Second request reuses the loaded model (no second load).
            json!({"type": "gen_start", "id": "rc-generate-3", "prompt_tokens": 4}),
            json!({"type": "tokens", "id": "rc-generate-3", "text": "second", "think": false}),
            json!({"type": "done", "id": "rc-generate-3", "cancelled": false, "stats": {"tokens": 1, "prompt_tokens": 4, "prefilled_tokens": 3}}),
        ]);
        let (provider, shared) = provider_with(frames);
        let first = provider.chat(&request("qwen4-35b-a3b", "one")).unwrap();
        assert_eq!(first.content, "first");
        let second = provider.chat(&request("qwen4-35b-a3b", "two")).unwrap();
        assert_eq!(second.content, "second");
        let sent = shared.lock().unwrap().sent.clone();
        let generate_ids: Vec<_> = sent
            .iter()
            .filter(|m| m["type"] == "generate")
            .map(|m| m["id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(generate_ids.len(), 2);
        assert_ne!(generate_ids[0], generate_ids[1]);
        assert_eq!(sent.iter().filter(|m| m["type"] == "load").count(), 1);
        assert_eq!(second.prompt_tokens, Some(4));
    }

    #[test]
    fn repeated_requests_after_unload_reload_the_model_and_shutdown_closes_link() {
        let mut frames = hello_frames(&["qwen4-35b-a3b"]);
        frames.extend([
            json!({"type": "model_state", "id": "rc-unload-1", "loaded": false, "model": null}),
        ]);
        let link = MockLink::new(frames);
        let closed = Arc::clone(&link.closed);
        let shared = Arc::clone(&link.shared);
        let provider = LocalMaxxerProvider::new("mock");
        *provider.lock() = Some(provider.handshake(Box::new(link)).unwrap());
        provider.unload_model().unwrap();
        provider.shutdown();
        assert!(closed.load(Ordering::SeqCst));
        assert!(
            shared
                .lock()
                .unwrap()
                .sent
                .iter()
                .any(|m| m["type"] == "unload")
        );
    }

    #[test]
    fn hardware_probe_is_correlated_by_id() {
        let mut frames = hello_frames(&[]);
        frames.push(json!({"type": "probe_result", "id": "rc-probe-1", "hw": {"cpu": "fixture", "ram_gb": 128}, "plan": {"pack": "quality"}}));
        let (provider, _) = provider_with(frames);
        let report = provider.probe_hardware().unwrap();
        assert_eq!(report["hw"]["cpu"], "fixture");
        assert_eq!(report["plan"]["pack"], "quality");
    }
    #[test]
    fn shared_provider_reuses_one_engine_per_runtime_configuration_and_shuts_down() {
        let first = shared("C:/nonexistent/rcommander-shared-test/lmx-engine.exe", None);
        let second = shared("C:/nonexistent/rcommander-shared-test/lmx-engine.exe", None);
        assert!(
            Arc::ptr_eq(&first, &second),
            "compatible requests reuse one provider"
        );
        let other_dir = shared(
            "C:/nonexistent/rcommander-shared-test/lmx-engine.exe",
            Some(Path::new("D:/other-models")),
        );
        assert!(
            !Arc::ptr_eq(&first, &other_dir),
            "different model directories do not share"
        );
        let boxed = shared_provider("C:/nonexistent/rcommander-shared-test/lmx-engine.exe", None);
        assert_eq!(boxed.kind(), "localmaxxer");
        assert!(shutdown_all() >= 2);
        let after = shared("C:/nonexistent/rcommander-shared-test/lmx-engine.exe", None);
        assert!(
            !Arc::ptr_eq(&first, &after),
            "shutdown clears the owned engine cache"
        );
        shutdown_all();
    }
}
