//! The engine table: how this build recognises one local inference server and how it starts it.
//!
//! Adding a third local engine is a row in [`LocalEngine`] and its three answers — the programs a
//! package installs, the paths that carry its identity, and the command that starts it. No window code
//! and no second lifecycle mechanism is involved, which is the whole point of the table.
//!
//! Identity is deliberately strict. PCX.3's rule is that an open port or a generic model list does not
//! establish which product is answering, so each engine has to say its own name: Strata brands its
//! `/health` answer (`service: "strata"`) and Ollama's documented root answer is the sentence
//! "Ollama is running". A service that shares a protocol with one of them — every OpenAI-compatible
//! server shares Chat Completions — is [`ServiceState::Foreign`] here, and the application says so
//! instead of starting something else on top of it.

use super::probes::{Answer, Probe};
use rc_core::providers::ProviderKind;
use rc_llm::http::Target;
use serde_json::Value;
use std::time::Duration;

/// Longest provider-reported detail this module keeps, so a hostile answer cannot grow a record.
const MAX_EVIDENCE: usize = 96;

/// Longest app-owned explanation kept in a state.
const MAX_REASON: usize = 160;

/// A local engine whose lifecycle this build can observe and start.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LocalEngine {
    /// The owner's Strata server, over its documented Chat Completions endpoint.
    Strata,
    /// A local Ollama server over its native HTTP API.
    Ollama,
}

impl LocalEngine {
    /// The engine behind a connection kind, when that kind is a *local* engine.
    ///
    /// A hosted kind has none however its address reads: "Ollama Cloud" is a service this machine does
    /// not run, and a loopback address that forwards inference elsewhere is still not local inference.
    pub fn for_kind(kind: ProviderKind) -> Option<Self> {
        match kind {
            ProviderKind::Strata => Some(LocalEngine::Strata),
            ProviderKind::Ollama => Some(LocalEngine::Ollama),
            ProviderKind::LlamaCpp
            | ProviderKind::DeepSeek
            | ProviderKind::OllamaCloud
            | ProviderKind::LocalMaxxer
            | ProviderKind::OpenAiCompatible => None,
        }
    }

    /// Stable identifier used in records, settings and the audit trail.
    pub fn label(self) -> &'static str {
        match self {
            LocalEngine::Strata => "strata",
            LocalEngine::Ollama => "ollama",
        }
    }

    /// The programs a normal installation provides, in the order they are tried.
    ///
    /// The names are the ones each project documents for its own command, never a path from one
    /// developer's machine: the search path decides which is installed.
    pub fn programs(self) -> &'static [&'static str] {
        match self {
            LocalEngine::Strata => &["strata"],
            LocalEngine::Ollama => &["ollama"],
        }
    }

    /// The documented read-only paths that carry this engine's identity.
    pub fn identity_paths(self) -> &'static [&'static str] {
        match self {
            // Strata's health answer names the service, the loaded model and whether it is loaded.
            LocalEngine::Strata => &["/health"],
            // Ollama documents both: the version answer and the plain root sentence.
            LocalEngine::Ollama => &["/api/version", "/"],
        }
    }

    /// The bounded time one identity read may take.
    pub fn probe_budget(self) -> Duration {
        match self {
            LocalEngine::Strata => Duration::from_secs(3),
            LocalEngine::Ollama => Duration::from_secs(2),
        }
    }

    /// The upper bound of a start before the child is stopped.
    ///
    /// This is a bound for an unusually slow machine, not an expectation: the readiness loop returns
    /// the moment the endpoint identifies itself. Strata loads its engine and weights before it
    /// answers, so it earns a longer bound than a server that loads a model per request.
    pub fn start_budget(self) -> Duration {
        match self {
            LocalEngine::Strata => Duration::from_secs(240),
            LocalEngine::Ollama => Duration::from_secs(90),
        }
    }

    /// Does starting this engine need a run configuration file?
    ///
    /// Strata's documented `serve` takes `--profile`, so a start without one would be an invented
    /// command line; Ollama's documented `serve` takes none and is told where to listen by
    /// `OLLAMA_HOST`.
    pub fn needs_run_configuration(self) -> bool {
        matches!(self, LocalEngine::Strata)
    }

    /// The arguments and environment that start a server on `target`.
    ///
    /// `run_configuration` is the engine's own run configuration file, when it needs one.
    pub(crate) fn start_command(
        self,
        target: &Target,
        run_configuration: Option<&std::path::Path>,
    ) -> Result<StartCommand, String> {
        let port = target.port.to_string();
        match self {
            LocalEngine::Strata => {
                let Some(profile) = run_configuration else {
                    return Err(
                        "Strata's documented serve command needs a run configuration (--profile)"
                            .into(),
                    );
                };
                Ok(StartCommand {
                    args: vec![
                        "serve".to_string(),
                        "--profile".to_string(),
                        profile.to_string_lossy().into_owned(),
                        "--host".to_string(),
                        target.host.clone(),
                        "--port".to_string(),
                        port,
                    ],
                    environment: Vec::new(),
                })
            }
            LocalEngine::Ollama => Ok(StartCommand {
                args: vec!["serve".to_string()],
                // `ollama serve` takes no address arguments; its documented variable is the only
                // way to bind the endpoint the owner configured instead of its own default.
                environment: vec![("OLLAMA_HOST".to_string(), format!("{}:{port}", target.host))],
            }),
        }
    }
}

impl std::fmt::Display for LocalEngine {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.label())
    }
}

/// What one engine's start command is made of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StartCommand {
    pub args: Vec<String>,
    pub environment: Vec<(String, String)>,
}

/// What a bounded, read-only probe concluded about one endpoint.
///
/// Every variant is something an owner can act on, which is why there is no "error" variant: a probe
/// that could not decide says so ([`ServiceState::Unknown`]) instead of pretending the service is
/// down. The evidence text is app-owned or bounded provider data, never a whole response body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServiceState {
    /// Nothing is listening on that port: this is the case a start action exists for.
    Stopped,
    /// The engine answers as itself and reports that it is not ready to infer yet.
    Starting { evidence: String },
    /// The engine answers as itself and is ready.
    Ready { evidence: String },
    /// Something answers, but it does not identify itself as this engine.
    ///
    /// Starting another server on that port would fight it, so this is never a start candidate.
    Foreign { evidence: String },
    /// The endpoint is not on this machine, so none of this applies.
    Remote,
    /// The probe could not decide, and the application says so rather than guessing.
    Unknown { evidence: String },
}

impl ServiceState {
    /// Localisation key naming the state.
    pub fn label_key(&self) -> &'static str {
        match self {
            ServiceState::Stopped => "service.state.stopped",
            ServiceState::Starting { .. } => "service.state.starting",
            ServiceState::Ready { .. } => "service.state.ready",
            ServiceState::Foreign { .. } => "service.state.foreign",
            ServiceState::Remote => "service.state.remote",
            ServiceState::Unknown { .. } => "service.state.unknown",
        }
    }

    /// The bounded evidence this state carries, when it carries any.
    pub fn evidence(&self) -> Option<&str> {
        match self {
            ServiceState::Starting { evidence }
            | ServiceState::Ready { evidence }
            | ServiceState::Foreign { evidence }
            | ServiceState::Unknown { evidence } => Some(evidence),
            ServiceState::Stopped | ServiceState::Remote => None,
        }
    }

    /// True when the engine is answering and ready to take a request.
    pub fn is_ready(&self) -> bool {
        matches!(self, ServiceState::Ready { .. })
    }

    /// True when this state shows the service is up, even if it is still booting.
    pub fn is_running(&self) -> bool {
        matches!(
            self,
            ServiceState::Ready { .. } | ServiceState::Starting { .. }
        )
    }

    /// True when offering a start is honest: nothing answered, or the probe could not tell.
    ///
    /// A foreign listener and a remote endpoint are deliberately excluded. Both would make a start
    /// either a fight over a port or an operation on a machine this build cannot see.
    pub fn may_be_started(&self) -> bool {
        matches!(self, ServiceState::Stopped | ServiceState::Unknown { .. })
    }
}

/// Identify what is answering at one endpoint, using one bounded read per identity path.
///
/// The probe is the caller's, so a fixture supplies a transcript instead of a socket; the real one is
/// [`super::HttpProbe`]. Nothing here sends a credential, performs inference or follows a redirect.
pub fn identify(engine: LocalEngine, probe: &dyn Probe) -> ServiceState {
    let target = probe.target();
    if !target.is_loopback() {
        // Rule 3: a LAN or public endpoint is not this machine's to start.
        return ServiceState::Remote;
    }
    let answers: Vec<Answer> = engine
        .identity_paths()
        .iter()
        .map(|path| probe.get(path))
        .collect();
    interpret(engine, &answers)
}

/// Read the answers one engine's identity paths returned.
fn interpret(engine: LocalEngine, answers: &[Answer]) -> ServiceState {
    let answer = answers.first().cloned().unwrap_or(Answer::Refused);
    match answer {
        Answer::Refused => ServiceState::Stopped,
        Answer::TimedOut => ServiceState::Unknown {
            evidence: "the endpoint did not answer within the budget".to_string(),
        },
        Answer::Failed(reason) => ServiceState::Unknown {
            evidence: bounded(&reason, MAX_REASON),
        },
        Answer::Status { status, body } => match engine {
            LocalEngine::Strata => strata_state(status, &body),
            LocalEngine::Ollama => ollama_state(status, &body, answers.get(1)),
        },
    }
}

/// Strata's `/health`: `{"status":"ok","service":"strata","loaded":bool,"model":"…"}`.
fn strata_state(status: u16, body: &str) -> ServiceState {
    let Ok(health) = serde_json::from_str::<Value>(body) else {
        return if (200..300).contains(&status) {
            ServiceState::Foreign {
                evidence: "answered without a readable health body".to_string(),
            }
        } else {
            ServiceState::Unknown {
                evidence: format!("the endpoint answered {status}"),
            }
        };
    };
    if health["service"] != "strata" || health["status"] != "ok" {
        return if (200..300).contains(&status) {
            ServiceState::Foreign {
                evidence: "answered without identifying itself as Strata".to_string(),
            }
        } else {
            ServiceState::Unknown {
                evidence: format!("the endpoint answered {status}"),
            }
        };
    }
    if health["loaded"] != true {
        // The engine is up and says a model is not loaded yet: this is the booting state, not a
        // failure, and a start would be wrong because the service is already serving.
        return ServiceState::Starting {
            evidence: "a model is not loaded yet".to_string(),
        };
    }
    let model = health["model"]
        .as_str()
        .map(|name| bounded(name, MAX_EVIDENCE))
        .filter(|name| !name.is_empty());
    ServiceState::Ready {
        evidence: model.unwrap_or_else(|| "a model is loaded".to_string()),
    }
}

/// Ollama's `/api/version` plus its documented root sentence.
fn ollama_state(status: u16, body: &str, root: Option<&Answer>) -> ServiceState {
    let version = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|value| value["version"].as_str().map(str::to_string))
        .filter(|version| !version.trim().is_empty());
    let Some(version) = version else {
        return if (200..300).contains(&status) {
            ServiceState::Foreign {
                evidence: "answered without a version field".to_string(),
            }
        } else {
            ServiceState::Unknown {
                evidence: format!("the endpoint answered {status}"),
            }
        };
    };
    // A version field alone is weak evidence: another product can have one too. Ollama documents the
    // sentence its root path answers, so both reads have to agree before this build calls it Ollama.
    let confirms = matches!(
        root,
        Some(Answer::Status { status, body })
            if (200..300).contains(status) && body.trim().starts_with(OLLAMA_ROOT_SENTENCE)
    );
    if !confirms {
        return ServiceState::Foreign {
            evidence: "answered with a version but not with Ollama's own root answer".to_string(),
        };
    }
    ServiceState::Ready {
        evidence: bounded(&version, MAX_EVIDENCE),
    }
}

/// The sentence Ollama's documented root path answers.
const OLLAMA_ROOT_SENTENCE: &str = "Ollama is running";

/// Keep the first `limit` characters of untrusted text, on a character boundary.
fn bounded(text: &str, limit: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= limit {
        return trimmed.to_string();
    }
    let kept: String = trimmed.chars().take(limit).collect();
    format!("{kept}…")
}
