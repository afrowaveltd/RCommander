//! Turning a configured connection into the exact command that starts its engine (LIS.2).
//!
//! The plan is data: a program, its arguments, its environment and the run configuration it needs. The
//! owner sees all four before anything runs, and the same value is what
//! [`super::launch`] executes. Nothing in this module touches the machine except a bounded directory
//! search for the program and whatever [`super::Profiles`] the caller supplied.
//!
//! Every refusal here is a sentence the owner can act on — *this program is not installed*, *this
//! engine needs a run configuration and none matches the model you configured* — because the
//! alternative, starting an engine with arguments this build guessed, is how a feature silently
//! loads the wrong model onto someone's GPU.

use super::engines::LocalEngine;
use super::profiles::{Profiles, RunProfile};
use rc_core::providers::ProviderConnection;
use rc_core::system_info::Host;
use rc_llm::http::Target;
use std::path::{Path, PathBuf};

/// Longest reason kept in a refusal.
const MAX_REASON: usize = 200;

/// What the owner may override about a start.
///
/// Everything is empty by default, and the defaults are the documented answer for each engine: the
/// program its package installs, the run configuration its own listing reports, and no extra arguments.
/// These are persisted per connection (`rc_core::providers::StartupConfig`), so an installation
/// somewhere unusual is configured once rather than rediscovered with an argument every time.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StartOptions {
    /// A program the owner names instead of the engine's default, for an installation elsewhere.
    pub program: Option<PathBuf>,
    /// The run configuration the owner names instead of the discovered one.
    pub run_configuration: Option<PathBuf>,
    /// Extra arguments, in order, appended after the engine's own documented ones.
    pub arguments: Vec<String>,
}

impl StartOptions {
    /// The options a reviewed connection carries, or the defaults.
    pub fn from_connection(connection: &ProviderConnection) -> Self {
        let Some(startup) = &connection.startup else {
            return StartOptions::default();
        };
        StartOptions {
            program: startup.program.as_ref().map(PathBuf::from),
            run_configuration: startup.run_configuration.as_ref().map(PathBuf::from),
            arguments: startup.arguments.clone(),
        }
    }
}

/// Everything needed to start one connection's local engine, with nothing invented.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartPlan {
    /// The connection this plan serves.
    pub connection: String,
    pub engine: LocalEngine,
    /// Canonical `scheme://host:port` of the endpoint, for the review dialog.
    pub endpoint: String,
    /// The resolved program, as an absolute path when the search path answered.
    pub program: PathBuf,
    pub args: Vec<String>,
    pub environment: Vec<(String, String)>,
    /// The engine's run configuration, when starting it needs one.
    pub run_configuration: Option<PathBuf>,
    /// How the run configuration was chosen, in bounded words, so the review is honest about it.
    pub note: Option<String>,
}

impl StartPlan {
    /// The command as one line, for the review dialog and the audit trail.
    ///
    /// This is text for a human. Nothing executes it: [`super::launch`] passes [`Self::program`] and
    /// [`Self::args`] to `Command` separately, so a quoting bug is impossible by construction.
    pub fn command_line(&self) -> String {
        let mut line = self.program.to_string_lossy().into_owned();
        for argument in &self.args {
            line.push(' ');
            line.push_str(&quoted(argument));
        }
        for (name, value) in &self.environment {
            line.push_str(&format!(" ({name}={})", quoted(value)));
        }
        line
    }
}

/// True when this connection may be started without asking again.
///
/// One implementation, used by the application and by the live acceptance, because it is the whole
/// guarantee behind unattended startup: the plan derived *now* is the command the owner reviewed. A
/// changed program, run configuration, argument or endpoint is a materially different command and needs a
/// fresh review — approving a command is not approving whatever it later becomes.
pub fn may_start_automatically(connection: &ProviderConnection, plan: &StartPlan) -> bool {
    connection.startup.as_ref().is_some_and(|startup| {
        startup.automatic
            && startup.approved()
            && startup.approved_command.trim() == plan.command_line().trim()
    })
}

/// Why a connection has no start plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanError {
    /// The connection is not a local engine this build starts: a hosted kind, or a kind with none.
    NotLocal,
    /// The endpoint is not on this machine, so the application cannot start it.
    Remote,
    /// The endpoint is HTTPS. Neither supported engine serves TLS itself, so starting one there would
    /// not answer the configured address.
    TlsEndpoint,
    /// The program is not installed on the owner's search path.
    NotInstalled {
        engine: LocalEngine,
        programs: Vec<String>,
    },
    /// The engine needs a run configuration and this build could not find one that fits.
    NoRunConfiguration { engine: LocalEngine, detail: String },
    /// The engine has several run configurations and the connection's models do not choose one.
    AmbiguousRunConfiguration {
        engine: LocalEngine,
        candidates: Vec<String>,
    },
    /// The engine's own start command could not be expressed for this endpoint.
    Refused { reason: String },
}

impl std::fmt::Display for PlanError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PlanError::NotLocal => formatter.write_str("this connection is not a local engine"),
            PlanError::Remote => formatter.write_str("the endpoint is not on this machine"),
            PlanError::TlsEndpoint => {
                formatter.write_str("a local engine is started on plain HTTP, not HTTPS")
            }
            PlanError::NotInstalled { engine, programs } => write!(
                formatter,
                "{} is not installed (looked for {})",
                engine.label(),
                programs.join(", ")
            ),
            PlanError::NoRunConfiguration { engine, detail } => {
                write!(
                    formatter,
                    "{} has no usable run configuration: {detail}",
                    engine.label()
                )
            }
            PlanError::AmbiguousRunConfiguration { engine, candidates } => write!(
                formatter,
                "{} has several run configurations ({}) and the connection's model matches none",
                engine.label(),
                candidates.join(", ")
            ),
            PlanError::Refused { reason } => formatter.write_str(reason),
        }
    }
}

impl std::error::Error for PlanError {}

/// Build the start plan for one connection.
///
/// `models` are the model identifiers the owner configured *on this connection*, in their own order.
/// They are how a run configuration is chosen when an engine has several: the model the owner
/// configured is the model that gets started, and a configuration nothing matches is a refusal rather
/// than a guess.
pub fn start_plan(
    connection: &ProviderConnection,
    models: &[String],
    host: &dyn Host,
    profiles: &dyn Profiles,
) -> Result<StartPlan, PlanError> {
    // The configuration lives with the connection, so a caller cannot forget to pass it and silently
    // start the engine with defaults the owner already changed.
    let options = &StartOptions::from_connection(connection);
    plan_for(
        connection.kind,
        &connection.id,
        &connection.base_url,
        models,
        options,
        host,
        profiles,
    )
}

/// The same plan, from the facts a caller already holds.
///
/// A caller that has a kind and an endpoint but no [`ProviderConnection`] — a diagnostic surface, or a
/// test — uses this rather than rebuilding a connection to satisfy a signature.
pub fn plan_for(
    kind: rc_core::providers::ProviderKind,
    connection: &str,
    base_url: &str,
    models: &[String],
    options: &StartOptions,
    host: &dyn Host,
    profiles: &dyn Profiles,
) -> Result<StartPlan, PlanError> {
    let engine = LocalEngine::for_kind(kind).ok_or(PlanError::NotLocal)?;
    let target = Target::parse(base_url).map_err(|error| PlanError::Refused {
        reason: bounded(&error.to_string(), MAX_REASON),
    })?;
    if !target.is_loopback() {
        return Err(PlanError::Remote);
    }
    if target.is_tls() {
        return Err(PlanError::TlsEndpoint);
    }
    let program = match &options.program {
        Some(named) => {
            if host.is_executable(named) {
                named.clone()
            } else {
                return Err(PlanError::NotInstalled {
                    engine,
                    programs: vec![named.to_string_lossy().into_owned()],
                });
            }
        }
        None => find_program(host, engine.programs()).ok_or_else(|| PlanError::NotInstalled {
            engine,
            programs: engine
                .programs()
                .iter()
                .map(|name| name.to_string())
                .collect(),
        })?,
    };
    let (run_configuration, note) = if engine.needs_run_configuration() {
        let (profile, note) = choose_profile(engine, &program, models, options, profiles)?;
        (Some(profile.config), Some(note))
    } else {
        (None, None)
    };
    let mut command = engine
        .start_command(&target, run_configuration.as_deref())
        .map_err(|reason| PlanError::Refused { reason })?;
    // The owner's extra arguments come last, so they can refine the engine's own command rather than
    // replace a flag the engine requires.
    command.args.extend(options.arguments.iter().cloned());
    Ok(StartPlan {
        connection: connection.to_string(),
        engine,
        endpoint: endpoint_text(&target),
        program,
        args: command.args,
        environment: command.environment,
        run_configuration,
        note,
    })
}

/// Choose the run configuration to start, from the model the owner configured.
fn choose_profile(
    engine: LocalEngine,
    program: &Path,
    models: &[String],
    options: &StartOptions,
    profiles: &dyn Profiles,
) -> Result<(RunProfile, String), PlanError> {
    let installed =
        profiles
            .installed(engine, program)
            .map_err(|detail| PlanError::NoRunConfiguration {
                engine,
                detail: bounded(&detail, MAX_REASON),
            })?;
    // An owner-named configuration wins, and is checked against what the engine reports: a path
    // nothing installed would fail at start time, which is later and less useful than saying so now.
    if let Some(named) = &options.run_configuration {
        let found = installed
            .iter()
            .find(|profile| profile.config == *named)
            .cloned()
            .ok_or_else(|| PlanError::NoRunConfiguration {
                engine,
                detail: format!(
                    "{} is not one of the run configurations {} reports",
                    named.to_string_lossy(),
                    engine.label()
                ),
            })?;
        return Ok((found, "named by the owner".to_string()));
    }
    if installed.is_empty() {
        return Err(PlanError::NoRunConfiguration {
            engine,
            detail: format!("{} reports no installed model", engine.label()),
        });
    }
    // The configured model decides. Matching is exact first and then case-insensitive, and the
    // configuration's own id is accepted too, because that is how the engine names itself.
    for wanted in models {
        let wanted = wanted.trim();
        if wanted.is_empty() {
            continue;
        }
        if let Some(found) = installed.iter().find(|profile| {
            profile.model == wanted
                || profile.id == wanted
                || profile.model.eq_ignore_ascii_case(wanted)
                || profile.id.eq_ignore_ascii_case(wanted)
        }) {
            return Ok((
                found.clone(),
                format!("chosen by the connection's model {wanted}"),
            ));
        }
    }
    if installed.len() == 1 {
        let only = installed[0].clone();
        return Ok((
            only,
            "the only run configuration this installation reports".to_string(),
        ));
    }
    Err(PlanError::AmbiguousRunConfiguration {
        engine,
        candidates: installed
            .iter()
            .map(|profile| profile.model.clone())
            .collect(),
    })
}

/// The first installed program among the candidate names, searching in path order.
///
/// This is the same search [`rc_core::system_info`] performs for its catalogue, over the same [`Host`]
/// abstraction: one detector, reused, so a fixture host answers here and in the system inventory
/// alike.
pub fn find_program(host: &dyn Host, names: &[&str]) -> Option<PathBuf> {
    let search_path = host.search_path();
    for directory in &search_path {
        for name in names {
            for file in program_names(name) {
                let candidate = directory.join(file);
                if host.is_executable(&candidate) {
                    return Some(candidate);
                }
            }
        }
    }
    // An owner-named absolute program is not expected here, but a bare name the shell would find
    // through the current directory is deliberately not accepted: the search path is the contract.
    None
}

/// The file names one program may be installed under on this platform.
fn program_names(base: &str) -> Vec<String> {
    if cfg!(windows) {
        vec![
            format!("{base}.exe"),
            format!("{base}.cmd"),
            format!("{base}.bat"),
        ]
    } else {
        vec![base.to_string()]
    }
}

/// `scheme://host:port`, with a bracketed IPv6 literal so the review cannot be misread.
fn endpoint_text(target: &Target) -> String {
    let scheme = if target.is_tls() { "https" } else { "http" };
    if target.host.contains(':') {
        format!("{scheme}://[{}]:{}", target.host, target.port)
    } else {
        format!("{scheme}://{}:{}", target.host, target.port)
    }
}

/// Quote one argument for display only.
fn quoted(argument: &str) -> String {
    if argument.is_empty() || argument.contains([' ', '\t', '"']) {
        format!("\"{}\"", argument.replace('"', "\\\""))
    } else {
        argument.to_string()
    }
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
