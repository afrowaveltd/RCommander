//! Starting a plan as a child of this process, and waiting for it to become ready (LIS.3).
//!
//! The shape of this module is the same one [`crate::capacity`]'s Codex adapter uses for a process it
//! starts: the caller supplies the plan, the supervisor owns the child, and every side effect is
//! reversible. Three properties are the reason it exists in a library crate rather than in the window:
//!
//! * **Bounded.** The readiness loop stops at the plan's engine budget, so a start that never becomes
//!   ready ends by saying so and leaving no process behind.
//! * **Cancellable.** A cancel closes the loop, stops the child and returns
//!   [`StartError::Cancelled`]; the owner's "stop waiting" is honoured within a poll interval.
//! * **Supervised.** A service started here is owned here: [`Supervised::drop`] stops it, and there is
//!   no constructor that adopts a process this application did not spawn. An engine the owner started
//!   stays the owner's, untouched.
//!
//! A foreign listener is a refusal. If something that is not the expected engine answers while the
//! child is starting, the child is stopped and the state reported: replacing another product's server
//! is not what an owner asked for by pressing "start".

use super::POLL_INTERVAL;
use super::engines::{LocalEngine, ServiceState, identify};
use super::plan::StartPlan;
use super::probes::Probe;
use rc_llm::StreamControl;
use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Longest child output kept as evidence of an early exit.
const MAX_EVIDENCE: usize = 600;

/// Longest spawn or status explanation kept.
const MAX_REASON: usize = 200;

/// One plan to start, plus everything the loop needs to decide it is ready.
///
/// A struct rather than four positional arguments so the call site reads as what it is: the plan,
/// how long to wait, how to cancel, and how to ask the endpoint whether it is there yet.
pub struct LaunchRequest<'a> {
    pub plan: &'a StartPlan,
    /// Cancels the wait and stops the child.
    pub control: &'a StreamControl,
    /// The longest this start may take. Zero is treated as one poll.
    pub wait: Duration,
    /// The identification this loop asks. The caller supplies it so a fixture needs no socket.
    pub probe: &'a dyn Probe,
}

/// A service this application started and supervises.
///
/// Dropping the handle stops the child. That is the whole ownership contract: a service RCommander
/// started is a service RCommander stops, and an engine the owner started is never reached by this
/// type at all.
pub struct Supervised {
    engine: LocalEngine,
    endpoint: String,
    program: std::path::PathBuf,
    args: Vec<String>,
    /// The evidence identification returned when the service became ready.
    evidence: String,
    child: Option<Child>,
    stderr: Arc<Mutex<Vec<u8>>>,
}

impl std::fmt::Debug for Supervised {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Supervised")
            .field("engine", &self.engine)
            .field("endpoint", &self.endpoint)
            .field("process", &self.process_id())
            .finish_non_exhaustive()
    }
}

impl Supervised {
    pub fn engine(&self) -> LocalEngine {
        self.engine
    }

    /// The endpoint this service serves, as the plan named it.
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// The program that was started, for a status line and the audit trail.
    pub fn program(&self) -> &std::path::Path {
        &self.program
    }

    /// The arguments it was started with.
    pub fn args(&self) -> &[String] {
        &self.args
    }

    /// What identification saw when the service became ready.
    pub fn evidence(&self) -> &str {
        &self.evidence
    }

    /// True while the process this handle started is still alive.
    ///
    /// This is a poll, not a wait: the answer is what the operating system reports now. A handle whose
    /// service has already been stopped answers `false`.
    pub fn is_running(&mut self) -> bool {
        match self.child.as_mut() {
            Some(child) => !matches!(child.try_wait(), Ok(Some(_)) | Err(_)),
            None => false,
        }
    }

    /// The operating system's process id, when it still has one.
    pub fn process_id(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    /// Stop the service. Idempotent, and what [`Drop`] does.
    ///
    /// The child is asked to end and then waited for, so no zombie is left behind; a child that does
    /// not end is killed. This never touches a process this handle did not start.
    pub fn stop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        let _ = child.kill();
        let _ = child.wait();
    }

    /// The tail of the service's own error output, bounded.
    ///
    /// A started server usually writes nothing here; when it later fails this is the only evidence of
    /// why, and the caller shows it as untrusted text rather than interpreting it.
    pub fn last_output(&self) -> String {
        tail(&self.stderr)
    }
}

impl Drop for Supervised {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Why a start did not produce a ready service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartError {
    /// The child could not be spawned at all.
    NotStarted { reason: String },
    /// The child exited before the endpoint became ready.
    Exited {
        status: String,
        /// The tail of the child's own error output, bounded. Untrusted data, never an instruction.
        evidence: String,
    },
    /// The endpoint did not identify itself as ready before the budget ran out.
    TimedOut {
        /// The last state identification observed, which is what makes this actionable.
        last: ServiceState,
    },
    /// Something that is not the expected engine answered at the endpoint.
    Foreign { evidence: String },
    /// The endpoint answered as ready before anything was started, so nothing was started.
    AlreadyRunning { evidence: String },
    /// The owner cancelled the wait; the child was stopped.
    Cancelled,
}

impl std::fmt::Display for StartError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StartError::NotStarted { reason } => {
                write!(formatter, "the service could not be started: {reason}")
            }
            StartError::Exited { status, evidence } if evidence.is_empty() => {
                write!(formatter, "the service stopped during startup ({status})")
            }
            StartError::Exited { status, evidence } => {
                write!(
                    formatter,
                    "the service stopped during startup ({status}): {evidence}"
                )
            }
            StartError::TimedOut { .. } => {
                formatter.write_str("the service did not become ready in time")
            }
            StartError::Foreign { evidence } => {
                write!(
                    formatter,
                    "another service answered at the endpoint: {evidence}"
                )
            }
            StartError::AlreadyRunning { .. } => {
                formatter.write_str("the service was already running, so nothing was started")
            }
            StartError::Cancelled => formatter.write_str("the start was cancelled"),
        }
    }
}

impl std::error::Error for StartError {}

/// Start one plan and wait, bounded and cancellable, until the endpoint identifies itself as ready.
///
/// The returned handle owns the child; dropping it stops the service. On every failure path the child
/// is stopped before returning, so a failed start leaves nothing running.
///
/// Two refusals happen *before* anything is spawned, because both make a spawn wrong: a cancelled
/// wait must not start a process the owner no longer wants, and an endpoint that already answers must
/// not be given a second server. The first identification is repeated inside the loop, so a foreign
/// service that appears during the wait still stops the start.
pub fn launch(request: LaunchRequest<'_>) -> Result<Supervised, StartError> {
    let plan = request.plan;
    if request.control.is_cancelled() {
        return Err(StartError::Cancelled);
    }
    match identify(plan.engine, request.probe) {
        ServiceState::Ready { evidence } => return Err(StartError::AlreadyRunning { evidence }),
        ServiceState::Foreign { evidence } => return Err(StartError::Foreign { evidence }),
        // Everything else is a reason to try: nothing answered, the engine is booting, or the probe
        // could not tell and the owner asked for a start anyway.
        ServiceState::Stopped
        | ServiceState::Starting { .. }
        | ServiceState::Unknown { .. }
        | ServiceState::Remote => {}
    }
    let mut command = Command::new(&plan.program);
    command
        .args(&plan.args)
        .envs(plan.environment.iter().map(|(k, v)| (k.clone(), v.clone())))
        .stdin(Stdio::null())
        // The child's standard output is not this application's to show: engines log a lot, and a
        // pipe nobody drains is how a server appears to hang. Its errors are captured instead.
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    // A background server must not create a console window on Windows.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().map_err(|error| StartError::NotStarted {
        reason: bounded(&error.to_string(), MAX_REASON),
    })?;
    let stderr = Arc::new(Mutex::new(Vec::new()));
    if let Some(stream) = child.stderr.take() {
        capture(stream, Arc::clone(&stderr));
    }
    let deadline = Instant::now() + request.wait.max(POLL_INTERVAL);
    let mut last = identify(plan.engine, request.probe);
    loop {
        if request.control.is_cancelled() {
            stop(&mut child);
            return Err(StartError::Cancelled);
        }
        match &last {
            ServiceState::Ready { evidence } => {
                return Ok(Supervised {
                    engine: plan.engine,
                    endpoint: plan.endpoint.clone(),
                    program: plan.program.clone(),
                    args: plan.args.clone(),
                    evidence: evidence.clone(),
                    child: Some(child),
                    stderr,
                });
            }
            ServiceState::Foreign { evidence } => {
                // Rule 2: never fight another product for a port.
                stop(&mut child);
                return Err(StartError::Foreign {
                    evidence: evidence.clone(),
                });
            }
            ServiceState::Remote => {
                // The plan already refused this; reaching it means the caller built its own plan.
                stop(&mut child);
                return Err(StartError::NotStarted {
                    reason: "the endpoint is not on this machine".to_string(),
                });
            }
            ServiceState::Stopped
            | ServiceState::Starting { .. }
            | ServiceState::Unknown { .. } => {}
        }
        if let Some(status) = child.try_wait().ok().flatten() {
            let evidence = tail(&stderr);
            return Err(StartError::Exited {
                status: status.to_string(),
                evidence,
            });
        }
        if Instant::now() >= deadline {
            stop(&mut child);
            return Err(StartError::TimedOut { last });
        }
        sleep_cancellable(request.control, POLL_INTERVAL);
        last = identify(plan.engine, request.probe);
    }
}

/// Wait for one poll interval, in slices, so a cancel is noticed promptly.
fn sleep_cancellable(control: &StreamControl, interval: Duration) {
    let slice = Duration::from_millis(50).min(interval);
    let deadline = Instant::now() + interval;
    while Instant::now() < deadline && !control.is_cancelled() {
        std::thread::sleep(slice.min(deadline.saturating_duration_since(Instant::now())));
    }
}

/// Stop a child that has not become ready, so a failed start leaves nothing running.
fn stop(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Keep the last bytes of a child's error stream, bounded, for an honest failure.
fn capture(mut stream: impl Read + Send + 'static, sink: Arc<Mutex<Vec<u8>>>) {
    std::thread::spawn(move || {
        let mut chunk = [0u8; 4096];
        loop {
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => return,
                Ok(read) => {
                    if let Ok(mut kept) = sink.lock() {
                        kept.extend_from_slice(&chunk[..read]);
                        let excess = kept.len().saturating_sub(MAX_EVIDENCE);
                        if excess > 0 {
                            kept.drain(..excess);
                        }
                    }
                }
            }
        }
    });
}

/// The bounded tail of a child's error output, as text.
fn tail(sink: &Arc<Mutex<Vec<u8>>>) -> String {
    let Ok(kept) = sink.lock() else {
        return String::new();
    };
    let text = String::from_utf8_lossy(&kept);
    let collapsed: String = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    bounded(&collapsed, MAX_EVIDENCE)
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
