//! Read-only capacity from an installed Codex App Server (Phase 25.11.2).
//!
//! The evidence behind this adapter is the protocol the installed CLI generates, not
//! documentation that may have moved: `codex app-server generate-json-schema --out <dir>` produced
//! the definitions this code reads, and the compatibility test asserts they are still there.
//!
//! The exchange is deliberately three lines, all of them reads:
//!
//! ```text
//! {"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{…}}}
//! {"jsonrpc":"2.0","method":"initialized"}
//! {"jsonrpc":"2.0","id":2,"method":"account/rateLimits/read","params":{…}}
//! ```
//!
//! `account/rateLimits/read` carries `excludeResetCreditDetails`, the option the protocol defines
//! for background usage polls. This adapter never needs the detailed reset-credit list, and
//! not asking for it also means no reset-credit identifier ever reaches the application: there is
//! nothing for a later mistake to consume. **Nothing in this module can redeem a reset credit,
//! buy credits, send a nudge email, upgrade a plan or run a command.**
//!
//! What the answer means, and what it must not be made to mean:
//!
//! * `usedPercent` is provider-reported, so it becomes the remaining share of **that window** and
//!   is never converted into tokens, a currency amount or a duration of work;
//! * `resetsAt` is a Unix second the provider stated, kept per window;
//! * `credits.balance` is the provider's own text and is displayed as text;
//! * `ordinaryUsageAllowed` is the provider's permission for ordinary included usage. It is a
//!   separate fact from the percentages, and recovery is never inferred from a percentage or a
//!   reset time;
//! * `rateLimitReachedType` names the kind of block when there is one; a kind this build does not
//!   recognise is kept verbatim instead of being rounded into a guess.

use rc_core::provider_capacity::{
    Availability, Credit, Exhaustion, ExhaustionKind, Report, Window, remaining_basis_points,
};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// The handshake method the protocol requires before any account request.
pub const INITIALIZE: &str = "initialize";
/// The read-only account method this adapter depends on.
pub const RATE_LIMITS_READ: &str = "account/rateLimits/read";
/// The notification the protocol uses to push a sparse update of the same payload.
pub const RATE_LIMITS_UPDATED: &str = "account/rateLimits/updated";
/// The JSON-RPC id of the one capacity read, so its answer can be recognised among notifications.
const READ_REQUEST_ID: i64 = 2;
/// Longest provider-supplied label this adapter keeps, so a hostile answer cannot grow the record.
const MAX_LABEL: usize = 64;
/// Longest transport failure text kept in an unanswered reading.
const MAX_REASON: usize = 200;
/// How long the adapter keeps reading after the last line, so one burst is collected whole and a
/// completed exchange does not wait for the whole timeout.
const IDLE_AFTER_ANSWER: Duration = Duration::from_millis(250);

/// The transport, so a test supplies a transcript instead of a process.
///
/// Implementations own their child for as long as they need it: the adapter performs two rounds,
/// the handshake and then the read.
pub trait AppServer {
    /// Send these serialized JSON lines and collect the answer lines up to `deadline`.
    ///
    /// A transport that could not exchange anything returns an error with bounded text; the
    /// adapter turns that into an unanswered reading rather than an exception.
    fn exchange(&mut self, lines: &[String], deadline: Instant) -> Result<Vec<String>, String>;
}

/// A Codex App Server started as a child process over stdio.
#[derive(Debug)]
pub struct ProcessAppServer {
    program: PathBuf,
    args: Vec<String>,
    /// Answers are collected on a helper thread so one silent provider cannot block the caller.
    timeout: Duration,
    child: Option<Child>,
    lines: Option<mpsc::Receiver<String>>,
    stderr: Option<StdioCapture>,
}

impl ProcessAppServer {
    /// The adapter for `program` started as `app-server`.
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: vec!["app-server".into()],
            timeout: Duration::from_secs(20),
            child: None,
            lines: None,
            stderr: None,
        }
    }

    /// Replace the arguments used to start the server, for a differently packaged installation.
    pub fn with_args(mut self, args: impl IntoIterator<Item = String>) -> Self {
        self.args = args.into_iter().collect();
        self
    }

    /// Bound the whole exchange.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// The program this adapter starts, for a status surface that names what it did.
    pub fn program(&self) -> &std::path::Path {
        &self.program
    }

    fn start(&mut self) -> Result<(), String> {
        if self.child.is_some() {
            return Ok(());
        }
        let mut child = Command::new(&self.program)
            .args(&self.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("the app-server could not be started: {error}"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "the app-server gave no output stream".to_string())?;
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                match line {
                    Ok(line) => {
                        if sender.send(line).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
        if let Some(stderr) = child.stderr.take() {
            self.stderr = Some(StdioCapture::spawn(stderr));
        }
        self.lines = Some(receiver);
        self.child = Some(child);
        Ok(())
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            // Closing standard input is the documented way to let the server finish by itself; the
            // process is killed only when that does not happen quickly.
            drop(child.stdin.take());
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                match child.try_wait() {
                    Ok(Some(_)) => return,
                    Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                    Err(_) => break,
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        self.lines = None;
        self.stderr = None;
    }
}

impl Drop for ProcessAppServer {
    fn drop(&mut self) {
        self.stop();
    }
}

impl AppServer for ProcessAppServer {
    fn exchange(&mut self, lines: &[String], deadline: Instant) -> Result<Vec<String>, String> {
        self.start()?;
        let child = self
            .child
            .as_mut()
            .ok_or_else(|| "the app-server is not running".to_string())?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| "the app-server gave no input stream".to_string())?;
        for line in lines {
            writeln!(stdin, "{line}")
                .map_err(|error| format!("the request was not sent: {error}"))?;
        }
        stdin
            .flush()
            .map_err(|error| format!("the request was not sent: {error}"))?;
        // Keep the input stream open: an app-server treats end-of-input as a shutdown request.
        child.stdin = Some(stdin);

        let deadline = deadline.min(Instant::now() + self.timeout);
        let receiver = self
            .lines
            .as_ref()
            .ok_or_else(|| "the app-server is not running".to_string())?;
        let mut answers = Vec::new();
        // Wait for the first answer up to the deadline, then keep collecting only while the server
        // is still talking. The short idle bound is what stops a completed exchange from holding
        // the caller for the whole timeout.
        let mut wait = deadline.saturating_duration_since(Instant::now());
        while !wait.is_zero() {
            match receiver.recv_timeout(wait) {
                Ok(line) => {
                    answers.push(line);
                    wait =
                        IDLE_AFTER_ANSWER.min(deadline.saturating_duration_since(Instant::now()));
                }
                Err(_) => break,
            }
        }
        if answers.is_empty() {
            let reported = self
                .stderr
                .as_ref()
                .map(StdioCapture::text)
                .unwrap_or_default();
            return Err(bounded(
                &format!("the app-server answered nothing: {reported}"),
                MAX_REASON,
            ));
        }
        Ok(answers)
    }
}

/// A bounded stderr reader, drained on its own thread so the child cannot block on a full pipe.
#[derive(Debug)]
struct StdioCapture {
    text: std::sync::Arc<std::sync::Mutex<String>>,
}

impl StdioCapture {
    fn spawn(mut stderr: impl Read + Send + 'static) -> Self {
        let text = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let shared = std::sync::Arc::clone(&text);
        std::thread::spawn(move || {
            let mut buffer = [0u8; 512];
            loop {
                match stderr.read(&mut buffer) {
                    Ok(0) | Err(_) => return,
                    Ok(count) => {
                        let Ok(mut text) = shared.lock() else { return };
                        if text.len() >= 2_048 {
                            continue;
                        }
                        text.push_str(&String::from_utf8_lossy(&buffer[..count]));
                    }
                }
            }
        });
        Self { text }
    }

    fn text(&self) -> String {
        self.text
            .lock()
            .map(|text| text.trim().to_string())
            .unwrap_or_default()
    }
}

/// One installed Codex installation's read-only capacity interface.
///
/// The adapter is used by one worker at a time, so it takes the transport by value and needs no
/// interior mutability: the same handle cannot be polled from two threads by accident.
pub struct CodexCapacity {
    server: Box<dyn AppServer>,
    /// How long a reading stays usable, when the caller states it.
    freshness: Option<i64>,
    /// The client name and version reported in the handshake.
    client: (String, String),
}

impl std::fmt::Debug for CodexCapacity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CodexCapacity")
            .field("freshness", &self.freshness)
            .field("client", &self.client)
            .finish_non_exhaustive()
    }
}

impl CodexCapacity {
    /// A reading through `server`, identified in the handshake as `client`.
    pub fn new(server: Box<dyn AppServer>, client: (String, String)) -> Self {
        Self {
            server,
            freshness: None,
            client,
        }
    }

    /// A reading from the `codex` on the search path, handshaking as this build.
    pub fn from_program(program: impl Into<PathBuf>) -> Self {
        Self::new(
            Box::new(ProcessAppServer::new(program)),
            ("rcommander".into(), env!("CARGO_PKG_VERSION").to_string()),
        )
    }

    /// Declare how long a reading stays usable. An absent value leaves the reading fresh.
    pub fn with_freshness(mut self, seconds: i64) -> Self {
        self.freshness = Some(seconds);
        self
    }

    /// The lines this adapter sends, in order, for a caller that must show what it will do.
    pub fn requests(&self) -> Vec<String> {
        let (name, version) = &self.client;
        let initialize = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": INITIALIZE,
            "params": { "clientInfo": { "name": name, "version": version } },
        });
        let initialized = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "initialized",
        });
        let read = serde_json::json!({
            "jsonrpc": "2.0",
            "id": READ_REQUEST_ID,
            "method": RATE_LIMITS_READ,
            // The protocol's own option for background usage polls: the detailed reset-credit list
            // is not needed here, so it is never requested.
            "params": { "excludeResetCreditDetails": true },
        });
        vec![
            initialize.to_string(),
            initialized.to_string(),
            read.to_string(),
        ]
    }

    /// Perform the handshake and the read, and return the account's capacity.
    ///
    /// Every failure mode is a reading, not an error: a server that will not start, an answer that
    /// names an error, and an answer that arrived without a capacity payload all become an
    /// unanswered [`Report`], which is a different fact from "the provider said no".
    pub fn read_within(&mut self, now: i64, timeout: Duration) -> Report {
        let provider = "codex".to_string();
        let requests = self.requests();
        let deadline = Instant::now() + timeout;
        let mut answers = match self.server.exchange(&requests[..1], deadline) {
            Ok(lines) => lines,
            Err(reason) => return unanswered(provider, reason, now, self.freshness),
        };
        match self.server.exchange(&requests[1..], deadline) {
            Ok(lines) => answers.extend(lines),
            Err(reason) => return unanswered(provider, reason, now, self.freshness),
        }
        parse_reading(&provider, &answers, now, self.freshness)
    }
}

/// The adapter obeys the neutral contract, so a caller can hold it as `Box<dyn Reader>` and hand
/// it to infrastructure that must not know which provider answered.
impl rc_core::provider_capacity::Reader for CodexCapacity {
    fn read(&mut self, now: i64) -> Report {
        self.read_within(now, DEFAULT_READ_TIMEOUT)
    }
}

/// The bound a caller gets when it does not name one.
pub const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(20);

fn unanswered(provider: String, reason: String, now: i64, freshness: Option<i64>) -> Report {
    let mut report = Report::unanswered(provider, bounded(&reason, MAX_REASON), now);
    report.stale_at = freshness.map(|seconds| now.saturating_add(seconds));
    report
}

/// Read the capacity payload out of the answer lines.
///
/// Notifications are ignored here; the adapter takes the one answer to its own read request. An
/// answer carrying `error` is unanswered, and its message is kept as bounded evidence.
pub fn parse_reading(
    provider: &str,
    answers: &[String],
    now: i64,
    freshness: Option<i64>,
) -> Report {
    for line in answers {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if value.get("id").and_then(serde_json::Value::as_i64) != Some(READ_REQUEST_ID) {
            continue;
        }
        if let Some(error) = value.get("error") {
            let message = error
                .get("message")
                .and_then(serde_json::Value::as_str)
                .map(|message| bounded(message, MAX_REASON))
                .unwrap_or_else(|| "the app-server reported an error".to_string());
            return unanswered(provider.to_string(), message, now, freshness);
        }
        let Some(result) = value.get("result") else {
            continue;
        };
        return match from_payload(provider, result, now) {
            Ok(mut report) => {
                report.stale_at = freshness.map(|seconds| now.saturating_add(seconds));
                report
            }
            Err(reason) => unanswered(provider.to_string(), reason, now, freshness),
        };
    }
    unanswered(
        provider.to_string(),
        "the app-server did not answer the capacity request".into(),
        now,
        freshness,
    )
}

/// Map one `account/rateLimits/read` result onto the neutral reading.
fn from_payload(provider: &str, result: &serde_json::Value, now: i64) -> Result<Report, String> {
    let default = result
        .get("rateLimits")
        .ok_or_else(|| "the answer carried no rate-limit payload".to_string())?;
    let mut windows = Vec::new();
    // The multi-bucket view is authoritative when present: `rateLimits` is the historical
    // single-bucket mirror of it, so reading both would count the same window twice.
    match result
        .get("rateLimitsByLimitId")
        .and_then(serde_json::Value::as_object)
        .filter(|buckets| !buckets.is_empty())
    {
        Some(buckets) => {
            for (limit_id, bucket) in buckets {
                windows.extend(windows_of(bucket, Some(limit_id)));
            }
        }
        None => windows.extend(windows_of(default, None)),
    }
    let credit = default.get("credits").and_then(credit_of);
    Ok(Report {
        provider: provider.to_string(),
        availability: Availability::Answered,
        windows,
        credit,
        exhaustion: match default
            .get("rateLimitReachedType")
            .and_then(serde_json::Value::as_str)
        {
            Some(kind) => Exhaustion::Reached {
                kind: exhaustion_kind(kind),
            },
            // No named kind. `ordinaryUsageAllowed` still carries the provider's verdict on its
            // own, and `Report::is_exhausted` reads it, so nothing is invented here.
            None => Exhaustion::NotReported,
        },
        ordinary_usage: result
            .get("ordinaryUsageAllowed")
            .and_then(serde_json::Value::as_bool),
        observed_at: now,
        stale_at: None,
    })
}

fn windows_of(bucket: &serde_json::Value, limit_id: Option<&str>) -> Vec<Window> {
    let mut windows = Vec::new();
    for which in ["primary", "secondary"] {
        let Some(window) = bucket.get(which).filter(|window| !window.is_null()) else {
            continue;
        };
        // `usedPercent` is required by the protocol and is the only value this adapter trusts to
        // become a share. An out-of-range value is a provider that answered nonsense, so that
        // window is dropped rather than clamped.
        let Some(used) = window.get("usedPercent").and_then(json_percent) else {
            continue;
        };
        let Some(remaining) = remaining_basis_points(used) else {
            continue;
        };
        windows.push(Window {
            label: Some(match limit_id {
                Some(limit) => bounded(&format!("{limit}/{which}"), MAX_LABEL),
                None => which.to_string(),
            }),
            remaining_basis_points: remaining,
            duration_minutes: window
                .get("windowDurationMins")
                .and_then(json_non_negative)
                .and_then(|minutes| u32::try_from(minutes).ok()),
            resets_at: window.get("resetsAt").and_then(serde_json::Value::as_i64),
        });
    }
    windows
}

fn credit_of(credits: &serde_json::Value) -> Option<Credit> {
    if credits.is_null() {
        return None;
    }
    Some(Credit {
        has_credits: credits
            .get("hasCredits")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        unlimited: credits
            .get("unlimited")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        balance: credits
            .get("balance")
            .and_then(serde_json::Value::as_str)
            .map(|balance| bounded(balance, MAX_LABEL)),
    })
}

/// The provider's own exhaustion kind, kept verbatim when this build does not know it.
fn exhaustion_kind(kind: &str) -> ExhaustionKind {
    match kind {
        "rate_limit_reached" => ExhaustionKind::RateLimit,
        "workspace_owner_credits_depleted" | "workspace_member_credits_depleted" => {
            ExhaustionKind::CreditsDepleted
        }
        "workspace_owner_usage_limit_reached" | "workspace_member_usage_limit_reached" => {
            ExhaustionKind::UsageLimit
        }
        other => ExhaustionKind::Unrecognised(bounded(other, MAX_LABEL)),
    }
}

fn json_percent(value: &serde_json::Value) -> Option<u8> {
    let raw = value.as_i64()?;
    u8::try_from(raw).ok()
}

fn json_non_negative(value: &serde_json::Value) -> Option<u64> {
    u64::try_from(value.as_i64()?).ok()
}

/// Keep provider text bounded and free of control characters before it enters a record.
fn bounded(text: &str, limit: usize) -> String {
    let cleaned: String = text
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.chars().count() <= limit {
        return trimmed.to_string();
    }
    let kept: String = trimmed.chars().take(limit).collect();
    format!("{kept}…")
}
