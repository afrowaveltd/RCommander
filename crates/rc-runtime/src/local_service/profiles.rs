//! Where a local engine keeps the run configurations this build may start it from.
//!
//! A start plan needs the engine's own configuration file, and there are only two honest ways to get
//! one: the owner names it, or the engine's documented listing is asked. This module is the second,
//! behind [`Profiles`] so a fixture supplies a listing instead of running a program.
//!
//! Two rules matter here:
//!
//! * **Read-only.** Only the engine's own documented listing is run (`strata models list --output
//!   json`), one process, bounded in time and output. Nothing is installed, resolved, downloaded or
//!   written.
//! * **Never guessed.** A listing that cannot be read leaves the plan without a run configuration,
//!   which is a refusal the owner sees — not a path this build made up.

use super::engines::LocalEngine;
use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Longest listing output this module keeps, so a runaway program cannot grow a record.
const MAX_OUTPUT: usize = 512 * 1024;

/// Longest transport or parse explanation kept in a refusal.
const MAX_REASON: usize = 200;

/// One run configuration an installed engine can be started from.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct RunProfile {
    /// What the engine calls the configuration (`iq3_s`).
    pub id: String,
    /// The model name it serves (`qwen3.8-flash-next-iq3_s`), so a plan can match the model the owner
    /// configured on the connection instead of picking one at random.
    pub model: String,
    /// The file the engine starts from.
    pub config: PathBuf,
}

/// How the lifecycle learns which run configurations an installed engine has.
pub trait Profiles {
    /// Every run configuration `program` reports, or a bounded reason why none could be read.
    fn installed(&self, engine: LocalEngine, program: &Path) -> Result<Vec<RunProfile>, String>;
}

/// The documented read-only listing, run as a bounded child process.
#[derive(Clone, Copy, Debug)]
pub struct CliProfiles {
    /// How long the listing may take. A listing is a directory read, not a model load.
    pub timeout: Duration,
}

impl Default for CliProfiles {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(20),
        }
    }
}

impl Profiles for CliProfiles {
    fn installed(&self, engine: LocalEngine, program: &Path) -> Result<Vec<RunProfile>, String> {
        match engine {
            // Ollama's documented serve command takes no run configuration: a model is named per
            // request and loaded by the server, so there is nothing to look up.
            LocalEngine::Ollama => Ok(Vec::new()),
            LocalEngine::Strata => strata_profiles(program, self.timeout),
        }
    }
}

/// Read Strata's own listing of installed run configurations.
///
/// `strata models list --output json` is the documented read-only interface for this
/// ("list local installed-model config candidates"); its envelope is `{"models":[{...}]}` with `id`,
/// `name` and `source_config` per entry. A field this build does not find leaves the entry out rather
/// than inventing a value, and an entry whose configuration file does not exist is dropped: a plan
/// that named it would fail at start time, which is later and less useful.
fn strata_profiles(program: &Path, timeout: Duration) -> Result<Vec<RunProfile>, String> {
    let output = run_bounded(
        program,
        &["models", "list", "--output", "json"],
        timeout,
        MAX_OUTPUT,
    )?;
    let listing: serde_json::Value = serde_json::from_str(&output).map_err(|error| {
        format!(
            "the installed models could not be read: {}",
            bounded(&error.to_string(), MAX_REASON)
        )
    })?;
    let entries = listing["models"]
        .as_array()
        .ok_or_else(|| "the installed models listing carried no list".to_string())?;
    let mut seen = BTreeSet::new();
    let mut profiles = Vec::new();
    for entry in entries {
        let (Some(id), Some(model), Some(config)) = (
            entry["id"].as_str(),
            entry["name"].as_str(),
            entry["source_config"].as_str(),
        ) else {
            continue;
        };
        let config = PathBuf::from(config);
        if !config.is_file() {
            continue;
        }
        let profile = RunProfile {
            id: id.to_string(),
            model: model.to_string(),
            config,
        };
        if seen.insert(profile.config.clone()) {
            profiles.push(profile);
        }
    }
    Ok(profiles)
}

/// Run one short read-only program and return its standard output.
///
/// Both streams are drained on their own thread so a chatty program cannot block on a full pipe, and
/// the whole call is bounded: past the deadline the child is killed and asked for, so a listing that
/// hangs leaves no process behind.
fn run_bounded(
    program: &Path,
    args: &[&str],
    timeout: Duration,
    limit: usize,
) -> Result<String, String> {
    let mut command = std::process::Command::new(program);
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    // A background read must not create a console window on Windows.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().map_err(|error| {
        format!(
            "{} could not be run: {}",
            program.to_string_lossy(),
            bounded(&error.to_string(), MAX_REASON)
        )
    })?;
    let stdout = drain(child.stdout.take(), limit);
    // Joined in both paths: a listing that failed has to say why, and a listing that succeeded must not
    // leave its reader behind.
    let stderr = drain(child.stderr.take(), limit / 8);
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("the installed models listing did not finish in time".to_string());
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "the installed models listing could not be watched: {}",
                    bounded(&error.to_string(), MAX_REASON)
                ));
            }
        }
    };
    let standard_output = stdout.join().unwrap_or_default();
    if !status.success() {
        // The reader thread has to finish before the reason is read, or a fast child reports nothing.
        let reason = stderr.join().unwrap_or_default();
        return Err(format!(
            "the installed models listing failed: {}",
            bounded(reason.trim(), MAX_REASON)
        ));
    }
    Ok(standard_output)
}

/// Read one stream to the end on its own thread, keeping at most `limit` bytes.
fn drain<R: Read + Send + 'static>(
    stream: Option<R>,
    limit: usize,
) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        if let Some(mut stream) = stream {
            let mut chunk = [0u8; 8192];
            while buffer.len() < limit {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => buffer.extend_from_slice(&chunk[..read]),
                }
            }
            // Keep draining so the writer is never blocked by a full pipe.
            let mut sink = [0u8; 8192];
            while matches!(stream.read(&mut sink), Ok(read) if read > 0) {}
        }
        buffer.truncate(limit.min(buffer.len()));
        String::from_utf8_lossy(&buffer).into_owned()
    })
}

/// Keep the first `limit` characters of untrusted text, on a character boundary.
fn bounded(text: &str, limit: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= limit {
        return trimmed.to_string();
    }
    let kept: String = trimmed.chars().take(limit).collect();
    format!("{kept}…")
}
