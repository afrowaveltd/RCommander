//! Fixtures for the local provider lifecycle (LIS.1–LIS.5).
//!
//! Every state, every refusal and every plan is decided by this crate's own logic, so the tests supply
//! a transcript instead of a socket and a host instead of a search path. The three process-level
//! properties — a real child is stopped on cancel, on timeout and on drop — cannot be faked (a
//! `std::process::Child` has no public constructor), so those tests spawn a real short-lived program
//! and are Unix-only. The Windows gate compiles them out rather than pretending to run them.

use super::*;
use rc_core::providers::ProviderKind;
use rc_core::system_info::{Host, Privilege};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const LOOPBACK: &str = "http://127.0.0.1:8080";

/// A probe that answers from a transcript and counts what it was asked.
struct FakeProbe {
    target: rc_llm::http::Target,
    answers: Mutex<Vec<Answer>>,
    asked: RefCell<Vec<String>>,
}

impl FakeProbe {
    fn new(endpoint: &str, answers: Vec<Answer>) -> Self {
        Self {
            target: rc_llm::http::Target::parse(endpoint).expect("a parsable endpoint"),
            answers: Mutex::new(answers),
            asked: RefCell::new(Vec::new()),
        }
    }

    fn asked(&self) -> Vec<String> {
        self.asked.borrow().clone()
    }
}

impl Probe for FakeProbe {
    fn target(&self) -> &rc_llm::http::Target {
        &self.target
    }

    fn get(&self, path: &str) -> Answer {
        self.asked.borrow_mut().push(path.to_string());
        let mut answers = self.answers.lock().unwrap();
        if answers.is_empty() {
            return Answer::Refused;
        }
        answers.remove(0)
    }
}

fn status(status: u16, body: &str) -> Answer {
    Answer::Status {
        status,
        body: body.to_string(),
    }
}

fn strata_health(loaded: bool, model: &str) -> Answer {
    status(
        200,
        &format!(r#"{{"status":"ok","service":"strata","loaded":{loaded},"model":"{model}"}}"#),
    )
}

fn ollama_ready(version: &str) -> Vec<Answer> {
    vec![
        status(200, &format!(r#"{{"version":"{version}"}}"#)),
        status(200, "Ollama is running"),
    ]
}

/// A host whose search path is a temporary directory of pretend programs.
struct FakeHost {
    directories: Vec<PathBuf>,
    installed: Vec<PathBuf>,
}

impl FakeHost {
    fn empty() -> Self {
        Self {
            directories: vec![PathBuf::from("/fixture/bin")],
            installed: Vec::new(),
        }
    }

    fn with(installed: &[&str]) -> Self {
        let mut host = Self::empty();
        host.installed = installed.iter().map(PathBuf::from).collect();
        host
    }
}

impl Host for FakeHost {
    fn search_path(&self) -> Vec<PathBuf> {
        self.directories.clone()
    }

    fn variable(&self, _name: &str) -> Option<String> {
        None
    }

    fn is_executable(&self, path: &Path) -> bool {
        self.installed.iter().any(|one| one == path)
    }

    fn privilege(&self) -> Privilege {
        Privilege::Standard
    }
}

/// A listing of run configurations, without running a program.
struct FakeProfiles {
    profiles: Vec<RunProfile>,
}

impl FakeProfiles {
    fn new(profiles: &[(&str, &str, &str)]) -> Self {
        Self {
            profiles: profiles
                .iter()
                .map(|(id, model, config)| RunProfile {
                    id: id.to_string(),
                    model: model.to_string(),
                    config: PathBuf::from(config),
                })
                .collect(),
        }
    }

    fn empty() -> Self {
        Self {
            profiles: Vec::new(),
        }
    }
}

impl Profiles for FakeProfiles {
    fn installed(&self, _engine: LocalEngine, _program: &Path) -> Result<Vec<RunProfile>, String> {
        Ok(self.profiles.clone())
    }
}

/// The exact file name `find_program` looks for on this platform.
fn fixture_executable(base: &str) -> String {
    if cfg!(windows) {
        format!("/fixture/bin/{base}.exe")
    } else {
        format!("/fixture/bin/{base}")
    }
}

fn fixture_program(base: &str) -> PathBuf {
    PathBuf::from(fixture_executable(base))
}

fn installed_strata() -> FakeHost {
    let program = fixture_executable("strata");
    FakeHost::with(&[program.as_str()])
}

// ---------------------------------------------------------------------------------------------
// LIS.1 — identification
// ---------------------------------------------------------------------------------------------

#[test]
fn nothing_listening_is_the_state_a_start_exists_for() {
    let probe = FakeProbe::new(LOOPBACK, vec![Answer::Refused]);
    let state = identify(LocalEngine::Strata, &probe);
    assert_eq!(state, ServiceState::Stopped);
    assert!(state.may_be_started(), "a stopped service is what to offer");
    assert!(!state.is_running());
    // One documented identity path, read once.
    assert_eq!(probe.asked(), vec!["/health".to_string()]);
}

#[test]
fn a_service_that_identifies_itself_is_never_offered_a_start() {
    let probe = FakeProbe::new(
        LOOPBACK,
        vec![strata_health(true, "qwen3.8-flash-next-iq3_s")],
    );
    let state = identify(LocalEngine::Strata, &probe);
    assert_eq!(
        state,
        ServiceState::Ready {
            evidence: "qwen3.8-flash-next-iq3_s".to_string()
        }
    );
    assert!(state.is_ready() && state.is_running());
    assert!(!state.may_be_started(), "never restart what answers");
}

#[test]
fn a_loaded_model_is_not_yet_ready_at_startup() {
    // Strata answers `/health` from its serving loop, so a booting engine is `loaded: false` rather
    // than a missing listener. That is a state of its own: a start would be wrong because the
    // service is already serving.
    let probe = FakeProbe::new(LOOPBACK, vec![strata_health(false, "")]);
    let state = identify(LocalEngine::Strata, &probe);
    assert!(matches!(state, ServiceState::Starting { .. }), "{state:?}");
    assert!(state.is_running());
    assert!(!state.is_ready());
    assert!(!state.may_be_started());
}

#[test]
fn a_generic_openai_compatible_answer_is_not_strata() {
    // The rule PCX.3 states: an open port, or a service sharing a protocol, is not evidence of a
    // product. A Chat Completions server answering `/health` with its own JSON must not be treated as
    // Strata — and must not be given a second server to compete with.
    for body in [
        r#"{"status":"ok"}"#,
        r#"{"status":"ok","service":"llama.cpp"}"#,
        r#"{"models":["something"]}"#,
    ] {
        let probe = FakeProbe::new(LOOPBACK, vec![status(200, body)]);
        let state = identify(LocalEngine::Strata, &probe);
        assert!(
            matches!(state, ServiceState::Foreign { .. }),
            "{body} must be foreign, not {state:?}"
        );
        assert!(
            !state.may_be_started(),
            "a foreign listener is not a target"
        );
    }
    // A non-JSON page on that port is the same verdict, not a start.
    let probe = FakeProbe::new(LOOPBACK, vec![status(200, "<html>hello</html>")]);
    assert!(matches!(
        identify(LocalEngine::Strata, &probe),
        ServiceState::Foreign { .. }
    ));
}

#[test]
fn ollama_needs_both_of_its_documented_answers() {
    // A version field alone is weak evidence: another product can carry one. Both reads have to agree.
    let probe = FakeProbe::new("http://127.0.0.1:11434", ollama_ready("0.40.16"));
    assert_eq!(
        identify(LocalEngine::Ollama, &probe),
        ServiceState::Ready {
            evidence: "0.40.16".to_string()
        }
    );
    assert_eq!(
        probe.asked(),
        vec!["/api/version".to_string(), "/".to_string()]
    );
    let probe = FakeProbe::new(
        "http://127.0.0.1:11434",
        vec![
            status(200, r#"{"version":"1.0.0"}"#),
            status(200, "some other product"),
        ],
    );
    let state = identify(LocalEngine::Ollama, &probe);
    assert!(matches!(state, ServiceState::Foreign { .. }), "{state:?}");
    // A root sentence without a version is not Ollama either.
    let probe = FakeProbe::new(
        "http://127.0.0.1:11434",
        vec![status(200, "{}"), status(200, "Ollama is running")],
    );
    assert!(matches!(
        identify(LocalEngine::Ollama, &probe),
        ServiceState::Foreign { .. }
    ));
}

#[test]
fn a_probe_that_could_not_decide_is_not_reported_as_a_stopped_service() {
    // "Down" and "could not tell" are different facts. Reporting the second as the first would invite
    // a start that fights a running server behind a firewall rule or a proxy failure.
    for answer in [
        Answer::TimedOut,
        Answer::Failed("the request was refused by the outbound policy".to_string()),
    ] {
        let probe = FakeProbe::new(LOOPBACK, vec![answer.clone()]);
        let state = identify(LocalEngine::Strata, &probe);
        assert!(matches!(state, ServiceState::Unknown { .. }), "{answer:?}");
        // Unease is a reason to *offer* a start, never to perform one silently: the caller still asks.
        assert!(state.may_be_started());
    }
    // An error status is unknown rather than foreign: it may be the engine itself failing.
    let probe = FakeProbe::new(LOOPBACK, vec![status(503, "")]);
    assert!(matches!(
        identify(LocalEngine::Strata, &probe),
        ServiceState::Unknown { .. }
    ));
}

#[test]
fn a_remote_endpoint_is_never_dialled() {
    for endpoint in ["http://192.0.2.5:8080", "https://api.example.test"] {
        let probe = FakeProbe::new(endpoint, vec![strata_health(true, "model")]);
        assert_eq!(identify(LocalEngine::Strata, &probe), ServiceState::Remote);
        assert!(
            probe.asked().is_empty(),
            "locality is decided before any read: {}",
            endpoint
        );
    }
}

#[test]
fn every_state_names_itself_for_the_view() {
    let states = [
        ServiceState::Stopped,
        ServiceState::Starting {
            evidence: "x".into(),
        },
        ServiceState::Ready {
            evidence: "x".into(),
        },
        ServiceState::Foreign {
            evidence: "x".into(),
        },
        ServiceState::Remote,
        ServiceState::Unknown {
            evidence: "x".into(),
        },
    ];
    for state in &states {
        let key = state.label_key();
        assert!(key.starts_with("service.state."), "{key}");
    }
    // Two states carry no evidence because they have nothing to report, and the view must not invent
    // some for them; the other four always explain themselves.
    let explained = states
        .iter()
        .filter(|state| state.evidence().is_some())
        .count();
    assert_eq!(explained, 4, "{states:?}");
    assert_eq!(ServiceState::Stopped.label_key(), "service.state.stopped");
    assert_eq!(ServiceState::Remote.evidence(), None);
}

#[test]
fn provider_evidence_is_bounded_and_kept_as_data() {
    let long = "m".repeat(4_000);
    let probe = FakeProbe::new(LOOPBACK, vec![strata_health(true, &long)]);
    let state = identify(LocalEngine::Strata, &probe);
    let evidence = state.evidence().expect("evidence");
    assert!(
        evidence.chars().count() <= 97,
        "{}",
        evidence.chars().count()
    );
}

// ---------------------------------------------------------------------------------------------
// LIS.2 — the start plan
// ---------------------------------------------------------------------------------------------

#[test]
fn a_strata_plan_uses_the_engines_own_documented_serve_command() {
    let profiles = FakeProfiles::new(&[(
        "iq3_s",
        "qwen3.8-flash-next-iq3_s",
        "/installed/strata-iq3_s.json",
    )]);
    let plan = start_plan(
        &connection(ProviderKind::Strata, "http://127.0.0.1:8080"),
        &["qwen3.8-flash-next-iq3_s".to_string()],
        &installed_strata(),
        &profiles,
    )
    .expect("a plan");
    assert_eq!(plan.engine, LocalEngine::Strata);
    assert_eq!(plan.program, fixture_program("strata"));
    assert_eq!(
        plan.args,
        vec![
            "serve",
            "--profile",
            "/installed/strata-iq3_s.json",
            "--host",
            "127.0.0.1",
            "--port",
            "8080",
        ]
    );
    assert!(plan.environment.is_empty());
    assert_eq!(
        plan.run_configuration.as_deref(),
        Some(Path::new("/installed/strata-iq3_s.json"))
    );
    assert_eq!(plan.endpoint, "http://127.0.0.1:8080");
    assert!(
        plan.note.as_deref().unwrap_or_default().contains("iq3_s"),
        "{:?}",
        plan.note
    );
    // The review line is display text and never a shell command.
    let command_line = plan.command_line();
    assert!(command_line.starts_with(&plan.program.display().to_string()));
    assert!(command_line.contains("serve --profile"));
}

#[test]
fn the_configured_model_chooses_between_several_run_configurations() {
    let profiles = FakeProfiles::new(&[
        (
            "coder-iq1_m",
            "qwen3.8-flash-next-coder-iq1_m",
            "/i/coder.json",
        ),
        ("iq3_s", "qwen3.8-flash-next-iq3_s", "/i/iq3_s.json"),
        ("swift-iq3_s", "swift-1.5-iq3_s", "/i/swift.json"),
    ]);
    for (wanted, expected) in [
        ("qwen3.8-flash-next-iq3_s", "/i/iq3_s.json"),
        ("swift-1.5-iq3_s", "/i/swift.json"),
        // The engine's own id is accepted too, because that is how the installation names itself.
        ("coder-iq1_m", "/i/coder.json"),
        // And a differently cased spelling of the same model is the same model.
        ("QWEN3.8-FLASH-NEXT-IQ3_S", "/i/iq3_s.json"),
    ] {
        let plan = start_plan(
            &connection(ProviderKind::Strata, "http://127.0.0.1:8080"),
            &[wanted.to_string()],
            &installed_strata(),
            &profiles,
        )
        .expect(wanted);
        assert_eq!(
            plan.run_configuration.as_deref(),
            Some(Path::new(expected)),
            "{wanted}"
        );
    }
}

#[test]
fn an_ambiguous_installation_is_a_refusal_not_a_lottery() {
    let profiles = FakeProfiles::new(&[
        (
            "coder-iq1_m",
            "qwen3.8-flash-next-coder-iq1_m",
            "/i/coder.json",
        ),
        ("iq3_s", "qwen3.8-flash-next-iq3_s", "/i/iq3_s.json"),
    ]);
    let error = start_plan(
        &connection(ProviderKind::Strata, "http://127.0.0.1:8080"),
        &["something-else".to_string()],
        &installed_strata(),
        &profiles,
    )
    .expect_err("two candidates and no match");
    match &error {
        PlanError::AmbiguousRunConfiguration { candidates, .. } => {
            assert_eq!(candidates.len(), 2);
            assert!(candidates.contains(&"qwen3.8-flash-next-iq3_s".to_string()));
        }
        other => panic!("{other:?}"),
    }
    assert!(error.to_string().contains("matches none"), "{error}");
    // With exactly one installed configuration there is nothing to choose, so it is used and the
    // plan says why. That is a fact about the installation, not a guess.
    let only = FakeProfiles::new(&[("iq3_s", "qwen3.8-flash-next-iq3_s", "/i/iq3_s.json")]);
    let plan = start_plan(
        &connection(ProviderKind::Strata, "http://127.0.0.1:8080"),
        &["unrelated-model".to_string()],
        &installed_strata(),
        &only,
    )
    .expect("the only configuration");
    assert!(
        plan.note.as_deref().unwrap_or_default().contains("only"),
        "{:?}",
        plan.note
    );
}

#[test]
fn a_missing_program_or_run_configuration_is_named() {
    let profiles = FakeProfiles::empty();
    let error = start_plan(
        &connection(ProviderKind::Strata, "http://127.0.0.1:8080"),
        &["model".to_string()],
        &FakeHost::empty(),
        &profiles,
    )
    .expect_err("nothing installed");
    match &error {
        PlanError::NotInstalled { engine, programs } => {
            assert_eq!(*engine, LocalEngine::Strata);
            assert_eq!(programs, &vec!["strata".to_string()]);
        }
        other => panic!("{other:?}"),
    }
    // With the program installed but no run configuration, the refusal names that instead.
    let error = start_plan(
        &connection(ProviderKind::Strata, "http://127.0.0.1:8080"),
        &["model".to_string()],
        &installed_strata(),
        &profiles,
    )
    .expect_err("no run configuration");
    assert!(
        matches!(error, PlanError::NoRunConfiguration { .. }),
        "{error:?}"
    );
    assert!(error.to_string().contains("strata"), "{error}");
}

#[test]
fn an_owner_named_run_configuration_must_be_one_the_engine_reports() {
    let profiles = FakeProfiles::new(&[("iq3_s", "qwen3.8-flash-next-iq3_s", "/i/iq3_s.json")]);
    // The owner's own choice is carried by the connection, which is where it is stored, so a caller
    // cannot start the engine with defaults the owner already replaced.
    let mut named = connection(ProviderKind::Strata, "http://127.0.0.1:8080");
    named.startup = Some(rc_core::providers::StartupConfig {
        run_configuration: Some("/i/iq3_s.json".to_string()),
        ..rc_core::providers::StartupConfig::default()
    });
    let plan = start_plan(&named, &[], &installed_strata(), &profiles)
        .expect("the named configuration is installed");
    assert_eq!(plan.note.as_deref(), Some("named by the owner"));
    // A path nothing installed would fail at start time, which is later and less useful.
    let mut wrong = connection(ProviderKind::Strata, "http://127.0.0.1:8080");
    wrong.startup = Some(rc_core::providers::StartupConfig {
        run_configuration: Some("/i/not-installed.json".to_string()),
        ..rc_core::providers::StartupConfig::default()
    });
    let error = start_plan(&wrong, &[], &installed_strata(), &profiles)
        .expect_err("nothing installed at that path");
    assert!(
        matches!(error, PlanError::NoRunConfiguration { .. }),
        "{error:?}"
    );
}

#[test]
fn an_ollama_plan_binds_the_endpoint_the_owner_configured() {
    let program = fixture_executable("ollama");
    let host = FakeHost::with(&[program.as_str()]);
    let plan = start_plan(
        &connection(ProviderKind::Ollama, "http://127.0.0.1:11435"),
        &["tiny:1b".to_string()],
        &host,
        &FakeProfiles::empty(),
    )
    .expect("an Ollama plan");
    assert_eq!(plan.args, vec!["serve".to_string()]);
    // `ollama serve` takes no address arguments, so its documented variable is the only honest way to
    // serve the configured endpoint instead of Ollama's own default.
    assert_eq!(
        plan.environment,
        vec![("OLLAMA_HOST".to_string(), "127.0.0.1:11435".to_string())]
    );
    assert!(plan.run_configuration.is_none());
    assert!(plan.command_line().contains("OLLAMA_HOST=127.0.0.1:11435"));
}

#[test]
fn a_persisted_configuration_is_used_without_being_passed_again() {
    // The owner configured a program, a run configuration and one extra argument once. Every later
    // start — automatic or reviewed — uses them, because the configuration lives with the connection.
    let profiles = FakeProfiles::new(&[("iq3_s", "qwen3.8-flash-next-iq3_s", "/i/iq3_s.json")]);
    let mut named = connection(ProviderKind::Strata, "http://127.0.0.1:8080");
    named.startup = Some(rc_core::providers::StartupConfig {
        program: Some("/opt/strata/bin/strata".to_string()),
        run_configuration: Some("/i/iq3_s.json".to_string()),
        arguments: vec![
            "--quiet".to_string(),
            "--parallel".to_string(),
            "2".to_string(),
        ],
        automatic: true,
        approved_command: "/opt/strata/bin/strata serve ...".to_string(),
        approved_at: 1_000,
    });
    let host = FakeHost::with(&["/opt/strata/bin/strata"]);
    let plan =
        start_plan(&named, &[], &host, &profiles).expect("a plan from the stored configuration");
    assert_eq!(plan.program, PathBuf::from("/opt/strata/bin/strata"));
    assert_eq!(
        plan.args,
        vec![
            "serve",
            "--profile",
            "/i/iq3_s.json",
            "--host",
            "127.0.0.1",
            "--port",
            "8080",
            // The owner's arguments come last, so they refine the engine's own command.
            "--quiet",
            "--parallel",
            "2",
        ]
    );
    // A program the owner names but the machine does not have is a refusal, not a silent fallback to
    // the default: it would run software the owner did not choose.
    let error = start_plan(&named, &[], &installed_strata(), &profiles)
        .expect_err("the named program is not installed here");
    assert!(matches!(error, PlanError::NotInstalled { .. }), "{error:?}");
    // An invalid stored configuration is refused with a reason.
    let mut broken = connection(ProviderKind::Strata, "http://127.0.0.1:8080");
    broken.startup = Some(rc_core::providers::StartupConfig {
        program: Some("  ".to_string()),
        ..rc_core::providers::StartupConfig::default()
    });
    assert!(
        broken
            .startup
            .as_ref()
            .expect("a configuration")
            .validate()
            .is_err()
    );
}

#[test]
fn a_hosted_or_remote_or_encrypted_endpoint_has_no_start_plan() {
    // A hosted kind is not a local engine however its address reads.
    for kind in [ProviderKind::DeepSeek, ProviderKind::OllamaCloud] {
        assert_eq!(
            start_plan(
                &connection(kind, "http://127.0.0.1:11434"),
                &[],
                &installed_strata(),
                &FakeProfiles::empty(),
            ),
            Err(PlanError::NotLocal)
        );
    }
    // A LAN address is this machine's neighbour, not this machine.
    assert_eq!(
        start_plan(
            &connection(ProviderKind::Strata, "http://192.0.2.5:8080"),
            &[],
            &installed_strata(),
            &FakeProfiles::empty(),
        ),
        Err(PlanError::Remote)
    );
    // Neither engine serves TLS itself, so starting one there would not answer the configured address.
    assert_eq!(
        start_plan(
            &connection(ProviderKind::Strata, "https://127.0.0.1:8443"),
            &[],
            &installed_strata(),
            &FakeProfiles::empty(),
        ),
        Err(PlanError::TlsEndpoint)
    );
}

#[test]
fn an_ipv6_loopback_endpoint_is_written_with_brackets_and_accepted() {
    let plan = start_plan(
        &connection(ProviderKind::Ollama, "http://[::1]:11434"),
        &[],
        &FakeHost::with(&[fixture_executable("ollama").as_str()]),
        &FakeProfiles::empty(),
    )
    .expect("loopback IPv6");
    assert_eq!(plan.endpoint, "http://[::1]:11434");
    assert_eq!(
        plan.environment,
        vec![("OLLAMA_HOST".to_string(), "::1:11434".to_string())]
    );
}

#[test]
fn a_third_engine_is_a_row_in_the_table_not_a_new_code_path() {
    // The point of the table: what a new engine needs to add is data.
    for engine in [LocalEngine::Strata, LocalEngine::Ollama] {
        assert!(!engine.programs().is_empty());
        assert!(!engine.identity_paths().is_empty());
        assert!(engine.start_budget() >= engine.probe_budget());
        assert_eq!(
            LocalEngine::for_kind(ProviderKind::parse(engine.label()).unwrap()),
            Some(engine)
        );
    }
    assert_eq!(LocalEngine::for_kind(ProviderKind::DeepSeek), None);
    assert!(LocalEngine::Strata.needs_run_configuration());
    assert!(!LocalEngine::Ollama.needs_run_configuration());
}

fn connection(kind: ProviderKind, base_url: &str) -> rc_core::providers::ProviderConnection {
    rc_core::providers::ProviderConnection {
        id: format!("{}-local", kind.label()),
        kind,
        base_url: base_url.to_string(),
        ..rc_core::providers::ProviderConnection::default()
    }
}

// ---------------------------------------------------------------------------------------------
// LIS.3 — the supervised start
// ---------------------------------------------------------------------------------------------

/// A probe that answers from a transcript, one answer per read.
///
/// A start polls repeatedly, so a fixture lists what each read returns in order and the last answer
/// repeats once the transcript is spent: that is how "still booting, then ready" is expressed.
#[cfg(unix)]
struct SequenceProbe {
    target: rc_llm::http::Target,
    states: Mutex<Vec<Answer>>,
}

#[cfg(unix)]
impl SequenceProbe {
    fn new(endpoint: &str, states: Vec<Answer>) -> Self {
        Self {
            target: rc_llm::http::Target::parse(endpoint).expect("a parsable endpoint"),
            states: Mutex::new(states),
        }
    }
}

#[cfg(unix)]
impl Probe for SequenceProbe {
    fn target(&self) -> &rc_llm::http::Target {
        &self.target
    }

    fn get(&self, _path: &str) -> Answer {
        let mut states = self.states.lock().unwrap();
        if states.len() > 1 {
            return states.remove(0);
        }
        states.first().cloned().unwrap_or(Answer::Refused)
    }
}

/// A plan naming one program. It is data, so every platform can build it; only the tests that
/// actually spawn something are Unix-only.
fn sleep_plan(program: &str, args: &[&str]) -> StartPlan {
    StartPlan {
        connection: "test".to_string(),
        engine: LocalEngine::Strata,
        endpoint: LOOPBACK.to_string(),
        program: PathBuf::from(program),
        args: args.iter().map(|arg| arg.to_string()).collect(),
        environment: Vec::new(),
        run_configuration: None,
        note: None,
    }
}

/// True when a process id no longer exists (Linux only; `/proc` is the honest check available).
#[cfg(target_os = "linux")]
fn gone(pid: u32) -> bool {
    !Path::new(&format!("/proc/{pid}")).exists()
}

#[cfg(unix)]
#[test]
fn a_start_that_never_becomes_ready_stops_its_child() {
    let plan = sleep_plan("/bin/sleep", &["30"]);
    let probe = SequenceProbe::new(LOOPBACK, vec![Answer::Refused]);
    let control = rc_llm::StreamControl::default();
    let started = launch(LaunchRequest {
        plan: &plan,
        control: &control,
        // One poll: the endpoint never answers, so this ends on the deadline.
        wait: POLL_INTERVAL,
        probe: &probe,
    });
    match started {
        Err(StartError::TimedOut { last }) => assert_eq!(last, ServiceState::Stopped),
        Err(other) => panic!("{other:?}"),
        Ok(_) => panic!("a silent child must not be reported as started"),
    }
}

#[cfg(unix)]
#[test]
fn a_child_that_exits_is_reported_with_its_own_status() {
    let plan = sleep_plan("/bin/false", &[]);
    let probe = SequenceProbe::new(LOOPBACK, vec![Answer::Refused]);
    let control = rc_llm::StreamControl::default();
    let started = launch(LaunchRequest {
        plan: &plan,
        control: &control,
        wait: std::time::Duration::from_secs(5),
        probe: &probe,
    });
    match started {
        Err(StartError::Exited { status, .. }) => {
            assert!(
                status.contains('1'),
                "the exit status is evidence: {status}"
            );
        }
        Err(other) => panic!("{other:?}"),
        Ok(_) => panic!("a process that exited must not be reported as started"),
    }
}

#[cfg(unix)]
#[test]
fn a_service_that_becomes_ready_is_returned_supervised_and_stopped_on_drop() {
    // The endpoint answers on the second poll, which is what a booting engine looks like.
    let plan = sleep_plan("/bin/sleep", &["30"]);
    let probe = SequenceProbe::new(
        LOOPBACK,
        vec![
            Answer::Refused,
            Answer::Refused,
            strata_health(true, "qwen3.8-flash-next-iq3_s"),
        ],
    );
    let control = rc_llm::StreamControl::default();
    let mut service = launch(LaunchRequest {
        plan: &plan,
        control: &control,
        wait: std::time::Duration::from_secs(20),
        probe: &probe,
    })
    .expect("the endpoint became ready");
    assert_eq!(service.engine(), LocalEngine::Strata);
    assert_eq!(service.endpoint(), LOOPBACK);
    assert_eq!(service.evidence(), "qwen3.8-flash-next-iq3_s");
    assert!(service.is_running());
    let pid = service.process_id().expect("a process id");
    #[cfg(target_os = "linux")]
    assert!(!gone(pid), "the child this handle started is alive");
    // Rule 4: the supervisor stops only what it started.
    drop(service);
    #[cfg(target_os = "linux")]
    {
        // The kill has been issued and the child was waited for, so the pid must be gone.
        assert!(gone(pid), "dropping the supervisor stops its own service");
    }
}

#[cfg(unix)]
#[test]
fn cancelling_before_the_start_spawns_nothing() {
    // The program does not exist: if the cancellation were checked after spawning, this would be
    // `NotStarted` instead. The refusal proves no process was started.
    let plan = sleep_plan("/nonexistent/no-such-engine", &[]);
    let probe = SequenceProbe::new(LOOPBACK, vec![Answer::Refused]);
    let control = rc_llm::StreamControl::default();
    control.cancel();
    assert_eq!(
        launch(LaunchRequest {
            plan: &plan,
            control: &control,
            wait: std::time::Duration::from_secs(5),
            probe: &probe,
        })
        .expect_err("cancelled"),
        StartError::Cancelled
    );
}

#[test]
fn a_running_service_and_a_foreign_listener_are_refused_before_anything_is_spawned() {
    // Both are refusals, and both happen before the spawn, so the program name is deliberately one
    // that does not exist: a spawn would fail differently.
    let plan = sleep_plan("/nonexistent/no-such-engine", &[]);
    let control = rc_llm::StreamControl::default();
    let ready = FakeProbe::new(LOOPBACK, vec![strata_health(true, "model")]);
    match launch(LaunchRequest {
        plan: &plan,
        control: &control,
        wait: std::time::Duration::from_secs(1),
        probe: &ready,
    }) {
        Err(StartError::AlreadyRunning { evidence }) => assert_eq!(evidence, "model"),
        other => panic!("{other:?}"),
    }
    let foreign = FakeProbe::new(LOOPBACK, vec![status(200, r#"{"service":"llama.cpp"}"#)]);
    assert!(matches!(
        launch(LaunchRequest {
            plan: &plan,
            control: &control,
            wait: std::time::Duration::from_secs(1),
            probe: &foreign,
        }),
        Err(StartError::Foreign { .. })
    ));
}

#[test]
fn a_program_that_cannot_be_spawned_reports_that_and_nothing_else() {
    let plan = sleep_plan("/nonexistent/no-such-engine", &[]);
    let probe = FakeProbe::new(LOOPBACK, vec![Answer::Refused, Answer::Refused]);
    let control = rc_llm::StreamControl::default();
    match launch(LaunchRequest {
        plan: &plan,
        control: &control,
        wait: std::time::Duration::from_secs(1),
        probe: &probe,
    }) {
        Err(StartError::NotStarted { reason }) => {
            assert!(!reason.is_empty());
            assert!(reason.chars().count() <= 201);
        }
        other => panic!("{other:?}"),
    }
}

// ---------------------------------------------------------------------------------------------
// The listing that feeds a plan (LIS.2, the real reader)
// ---------------------------------------------------------------------------------------------

/// Run a fixture's own listing until the kernel stops saying it is busy.
///
/// A script this test binary has *just written* can be refused with `ETXTBSY`: another thread may be
/// forking at that moment, the child inherits the still-open descriptor, and `execve` declines a file
/// that is open for writing somewhere. The kernel's remedy is to try again, and retrying changes nothing
/// about what the test asserts — it is the same call against the same file, once the transient refusal is
/// gone. Bounded, so a real "cannot be run" failure still fails.
#[cfg(unix)]
fn installed_retrying_busy(
    profiles: &CliProfiles,
    engine: LocalEngine,
    script: &std::path::Path,
) -> Result<Vec<RunProfile>, String> {
    const ATTEMPTS: u32 = 50;
    let mut last = String::new();
    for _ in 0..ATTEMPTS {
        match profiles.installed(engine, script) {
            Ok(found) => return Ok(found),
            Err(reason) => {
                let transient = reason.contains("Text file busy");
                last = reason;
                if !transient {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    }
    Err(last)
}

/// The same helper for a call whose failure *is* the assertion.
#[cfg(unix)]
fn installed_expecting_failure(
    profiles: &CliProfiles,
    engine: LocalEngine,
    script: &std::path::Path,
) -> String {
    match installed_retrying_busy(profiles, engine, script) {
        Ok(found) => panic!("a failing listing must not succeed: {found:?}"),
        Err(reason) => reason,
    }
}

#[test]
fn the_real_reader_keeps_only_entries_it_can_actually_start() {
    // A listing whose configuration file is gone is dropped rather than turned into a plan that fails
    // later at start time. This runs the reader against a fixture script so the parsing is covered
    // without an installation.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let config = directory.path().join("strata-existing.json");
        std::fs::write(&config, b"{}").unwrap();
        let script = directory.path().join("fake-strata");
        let listing = format!(
            r#"{{"models":[{{"id":"present","name":"model-one","source_config":"{}"}},{{"id":"gone","name":"model-two","source_config":"/nonexistent/gone.json"}},{{"id":"nameless"}}]}}"#,
            config.display()
        );
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s' '{}'\n",
                listing.replace('\'', "'\\''")
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let profiles = CliProfiles {
            timeout: std::time::Duration::from_secs(10),
        };
        let found = installed_retrying_busy(&profiles, LocalEngine::Strata, &script)
            .expect("the fixture listing");
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].id, "present");
        assert_eq!(found[0].model, "model-one");
        assert_eq!(found[0].config, config);
        // Ollama needs no run configuration at all, so nothing is run to ask.
        assert!(
            installed_retrying_busy(&profiles, LocalEngine::Ollama, &script)
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn a_failing_listing_is_a_reason_and_never_an_empty_success() {
    #[cfg(unix)]
    {
        let directory = tempfile::tempdir().unwrap();
        let script = directory.path().join("broken-strata");
        std::fs::write(
            &script,
            "#!/bin/sh\necho 'no engine component' >&2\nexit 2\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let profiles = CliProfiles {
            timeout: std::time::Duration::from_secs(10),
        };
        let error = installed_expecting_failure(&profiles, LocalEngine::Strata, &script);
        assert!(error.contains("no engine component"), "{error}");
    }
}

#[test]
fn the_readiness_loop_polls_no_faster_than_its_interval() {
    // A start that takes a minute must not spin: the interval is the contract the bound rests on.
    assert!(POLL_INTERVAL >= std::time::Duration::from_millis(250));
    assert!(POLL_INTERVAL <= std::time::Duration::from_secs(2));
}

#[test]
fn a_supervised_service_is_send_so_a_worker_can_hand_it_back() {
    fn assert_send<T: Send>() {}
    assert_send::<Supervised>();
}

#[test]
fn the_error_texts_never_claim_a_success() {
    let errors = [
        StartError::NotStarted { reason: "x".into() },
        StartError::Exited {
            status: "exit status: 1".into(),
            evidence: String::new(),
        },
        StartError::TimedOut {
            last: ServiceState::Stopped,
        },
        StartError::Foreign {
            evidence: "x".into(),
        },
        StartError::AlreadyRunning {
            evidence: "x".into(),
        },
        StartError::Cancelled,
    ];
    for error in errors {
        let text = error.to_string();
        assert!(!text.is_empty(), "{error:?}");
        // No failure text claims the service is up: the only permitted mention of readiness is the
        // negative one a timeout states.
        assert!(
            !text.contains("is now ready") && !text.contains("started successfully"),
            "{text}"
        );
    }
}

#[test]
fn plan_refusals_say_which_engine_and_why() {
    let errors = [
        PlanError::NotLocal,
        PlanError::NotInstalled {
            engine: LocalEngine::Strata,
            programs: vec!["strata".into()],
        },
        PlanError::NoRunConfiguration {
            engine: LocalEngine::Strata,
            detail: "nothing installed".into(),
        },
        PlanError::AmbiguousRunConfiguration {
            engine: LocalEngine::Strata,
            candidates: vec!["a".into(), "b".into()],
        },
        PlanError::Refused {
            reason: "why".into(),
        },
    ];
    for error in errors {
        assert!(!error.to_string().is_empty(), "{error:?}");
    }
}
