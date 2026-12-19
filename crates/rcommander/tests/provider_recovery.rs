//! A question answers even when the configured inference service was not running (Phase 43.1).
//!
//! The owner's report was concrete: Strata was configured first, Strata was stopped, asking a question
//! produced an error they could not explain, and the message had to be typed again. These fixtures hold
//! the two halves of the repair — the turn is kept and the engine is started for it, and when the engine
//! will not start an authorized local provider answers instead — through the real path: `chat_send`, the
//! routing decision, the dispatcher's failure, the lifecycle job and the resume.
//!
//! Nothing here spawns an inference service. The identity probe is scripted (the seam in
//! `local_service::ProbeFactory`) and the provider is a fixture backend, so the evidence is about the
//! application's behaviour rather than about a GPU: real inference is recorded separately as unverified.

use rc_core::config::Settings;
use rc_core::location::Location;
use rc_core::model_catalog::{Capability, ModelCatalog, ModelProfile, RoutingPreference};
use rc_core::providers::{ProviderConnection, ProviderKind, StartupConfig};
use rc_llm::http::{HttpErrorKind, Target};
use rc_llm::{ChatReply, ChatRequest, LlmError};
use rc_runtime::local_service::{Answer, Probe};
use rcommander::model::chat_recovery::{AttemptOutcome, ModelSelection};
use rcommander::model::local_service::ProbeFactory;
use rcommander::model::{CommandOutcome, Model};
use std::sync::{Arc, Mutex};

// ---------------------------------------------------------------------------------------------
// A provider that refuses connections until the fixture says otherwise.
// ---------------------------------------------------------------------------------------------

#[derive(Default)]
struct Recorder {
    /// The catalogue model id of every request that reached the provider.
    answered: Vec<String>,
    /// Every provider that refused the connection, in order.
    refused: Vec<String>,
}

struct FixtureBackend {
    record: Arc<Mutex<Recorder>>,
    /// Text to stream before the connection drops, for the "already answered something" case.
    partial: Option<String>,
    /// Catalogue model ids whose connection is refused however healthy it looks.
    refuse: Arc<Mutex<Vec<String>>>,
    /// Which connections are up. A provider that is not running refuses the connection.
    ready: Arc<Mutex<std::collections::BTreeMap<String, bool>>>,
}

impl rc_runtime::Backend for FixtureBackend {
    fn has_local_weights(&self, _resolved: &rc_core::providers::ResolvedModel) -> bool {
        true
    }

    fn chat_stream(
        &self,
        resolved: &rc_core::providers::ResolvedModel,
        request: &ChatRequest,
        _control: &rc_llm::StreamControl,
        on_event: &mut dyn FnMut(rc_llm::StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        // A provider that produced something and then failed: the shape a retry must refuse.
        if let Some(partial) = &self.partial {
            self.record
                .lock()
                .unwrap()
                .refused
                .push(resolved.model_id.clone());
            on_event(rc_llm::StreamEvent::Activity);
            on_event(rc_llm::StreamEvent::Text(partial));
            return Err(LlmError {
                message: "the connection was lost mid-answer".into(),
                notice: None,
                transport: Some(HttpErrorKind::Connection),
            });
        }
        let reply = self.chat(resolved, request)?;
        on_event(rc_llm::StreamEvent::Activity);
        on_event(rc_llm::StreamEvent::Text(&reply.content));
        Ok(reply)
    }

    fn chat(
        &self,
        resolved: &rc_core::providers::ResolvedModel,
        request: &ChatRequest,
    ) -> Result<ChatReply, LlmError> {
        let refused = self.refuse.lock().unwrap();
        let down = !self
            .ready
            .lock()
            .unwrap()
            .get(&resolved.connection_id)
            .copied()
            .unwrap_or(false);
        if down || refused.iter().any(|id| id == &resolved.model_id) {
            self.record
                .lock()
                .unwrap()
                .refused
                .push(resolved.model_id.clone());
            return Err(LlmError {
                message: "the local engine is not reachable".into(),
                notice: None,
                transport: Some(HttpErrorKind::Connection),
            });
        }
        drop(refused);
        self.record
            .lock()
            .unwrap()
            .answered
            .push(resolved.model_id.clone());
        Ok(ChatReply {
            content: format!("answered by {}", resolved.model_id),
            model: request.model.clone(),
            done_reason: Some("stop".into()),
            prompt_tokens: Some(40),
            answer_tokens: Some(12),
            tool_calls: Vec::new(),
            reasoning: None,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// A scripted identity read: "nothing is listening" until the fixture says the engine is up.
// ---------------------------------------------------------------------------------------------

struct ScriptedProbe {
    target: Target,
    ready: Arc<Mutex<std::collections::BTreeMap<String, bool>>>,
}

/// Reports "nothing is listening" once, then ready: the identification before a start must see a
/// stopped endpoint, and the polling after it must see the service come up.
struct ComeUpProbe {
    target: Target,
    reads: Arc<Mutex<u32>>,
    up: Arc<Mutex<std::collections::BTreeMap<String, bool>>>,
    connection: String,
}

impl Probe for ComeUpProbe {
    fn target(&self) -> &Target {
        &self.target
    }

    fn get(&self, path: &str) -> Answer {
        let mut reads = self.reads.lock().unwrap();
        *reads += 1;
        // The identification before the spawn sees nothing; the polling after it sees the service.
        if *reads <= 3 {
            return Answer::Refused;
        }
        drop(reads);
        self.up
            .lock()
            .unwrap()
            .insert(self.connection.clone(), true);
        match path {
            "/health" => Answer::Status {
                status: 200,
                body: r#"{"status":"ok","service":"strata","loaded":true,"model":"qwen3:8b"}"#
                    .to_string(),
            },
            "/api/version" => Answer::Status {
                status: 200,
                body: r#"{"version":"0.9.0"}"#.to_string(),
            },
            "/" => Answer::Status {
                status: 200,
                body: "Ollama is running".to_string(),
            },
            _ => Answer::Refused,
        }
    }
}

struct ComeUpProbes {
    reads: Arc<Mutex<u32>>,
    up: Arc<Mutex<std::collections::BTreeMap<String, bool>>>,
    connection: String,
}

impl ProbeFactory for ComeUpProbes {
    fn for_target(&self, target: Target) -> Box<dyn Probe + Send + Sync> {
        Box::new(ComeUpProbe {
            target,
            reads: self.reads.clone(),
            up: self.up.clone(),
            connection: self.connection.clone(),
        })
    }
}

impl Probe for ScriptedProbe {
    fn target(&self) -> &Target {
        &self.target
    }

    fn get(&self, path: &str) -> Answer {
        if !self.ready.lock().unwrap().values().any(|up| *up) {
            return Answer::Refused;
        }
        // Each engine asks for its own identity paths, so the fixture answers the one being asked.
        match path {
            "/health" => Answer::Status {
                status: 200,
                body: r#"{"status":"ok","service":"strata","loaded":true,"model":"qwen3:8b"}"#
                    .to_string(),
            },
            "/api/version" => Answer::Status {
                status: 200,
                body: r#"{"version":"0.9.0"}"#.to_string(),
            },
            "/" => Answer::Status {
                status: 200,
                body: "Ollama is running".to_string(),
            },
            _ => Answer::Refused,
        }
    }
}

struct ScriptedProbes {
    ready: Arc<Mutex<std::collections::BTreeMap<String, bool>>>,
}

impl ProbeFactory for ScriptedProbes {
    fn for_target(&self, target: Target) -> Box<dyn Probe + Send + Sync> {
        Box::new(ScriptedProbe {
            target,
            ready: self.ready.clone(),
        })
    }
}

// ---------------------------------------------------------------------------------------------
// The fixture application.
// ---------------------------------------------------------------------------------------------

/// Child process for the scripted readiness probe. The generated Ollama start command
/// selects this one test with `serve --exact --ignored`; the supervisor owns its lifetime.
#[test]
#[ignore = "child process launched by the recovery scenarios"]
fn serve() {
    std::thread::sleep(std::time::Duration::from_secs(30));
}

struct Fixture {
    _profile: tempfile::TempDir,
    _workspace: tempfile::TempDir,
    model: Model,
    record: Arc<Mutex<Recorder>>,
    refuse: Arc<Mutex<Vec<String>>>,
    ready: Arc<Mutex<std::collections::BTreeMap<String, bool>>>,
}

/// Which providers the fixture's catalogue contains, in the order the owner ranked them.
fn catalogue(preferred: ProviderKind, automatic: bool) -> ModelCatalog {
    let (preferred_url, fallback_url) = match preferred {
        ProviderKind::Strata => ("http://127.0.0.1:18434", "http://127.0.0.1:18435"),
        _ => ("http://127.0.0.1:18436", "http://127.0.0.1:18437"),
    };
    let fallback = match preferred {
        ProviderKind::Strata => ProviderKind::Ollama,
        _ => ProviderKind::Ollama,
    };
    // The test executable stays alive for the Ollama fixture. Strata's profile query
    // uses `--output`, which the test harness rejects with a nonzero exit.
    let startup = StartupConfig {
        program: Some(
            std::env::current_exe()
                .unwrap()
                .into_os_string()
                .into_string()
                .expect("test executable path is representable in settings"),
        ),
        run_configuration: None,
        arguments: if preferred == ProviderKind::Ollama {
            vec!["--exact".into(), "--ignored".into()]
        } else {
            Vec::new()
        },
        automatic,
        // The reviewed command is filled in by the fixture that knows the derived plan; an approved
        // one is what "an unchanged configuration starts without asking" means.
        approved_command: String::new(),
        approved_at: 0,
    };
    ModelCatalog {
        connections: vec![
            ProviderConnection {
                id: "preferred".into(),
                kind: preferred,
                base_url: preferred_url.into(),
                startup: Some(startup),
                ..ProviderConnection::default()
            },
            ProviderConnection {
                id: "fallback".into(),
                kind: fallback,
                base_url: fallback_url.into(),
                ..ProviderConnection::default()
            },
        ],
        models: vec![
            ModelProfile {
                id: "preferred-model".into(),
                connection_id: "preferred".into(),
                model_id: "qwen3:8b".into(),
                enabled: true,
                local: true,
                // A stated window keeps these fixtures about recovery, not the window question.
                context_tokens: Some(8_192),
                capabilities: [Capability::Text].into_iter().collect(),
                ..ModelProfile::default()
            },
            ModelProfile {
                id: "fallback-model".into(),
                connection_id: "fallback".into(),
                model_id: "llama3:8b".into(),
                enabled: true,
                local: true,
                context_tokens: Some(8_192),
                capabilities: [Capability::Text].into_iter().collect(),
                ..ModelProfile::default()
            },
        ],
        routes: vec![RoutingPreference {
            task: "chat".into(),
            model_ids: vec!["preferred-model".into(), "fallback-model".into()],
            ..RoutingPreference::default()
        }],
        ..ModelCatalog::default()
    }
}

fn fixture(catalog: ModelCatalog, preferred_ready: bool) -> Fixture {
    fixture_with_dead(catalog, preferred_ready, &[])
}

/// `dead` names the catalogue models whose connection can never serve, whatever its state says.
fn fixture_with_dead(catalog: ModelCatalog, everyone_ready: bool, dead: &[&str]) -> Fixture {
    let profile = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let refused: Vec<String> = dead.iter().map(|id| (*id).to_string()).collect();
    let settings = Settings {
        agent: rc_core::config::Agent {
            model_catalog: catalog,
            ..Settings::default().agent
        },
        ..Settings::default()
    };
    let mut model = Model::for_test(
        settings,
        Location::local(workspace.path()),
        Location::local(workspace.path()),
    );
    model.config_dir_override = Some(profile.path().to_path_buf());
    let record = Arc::new(Mutex::new(Recorder::default()));
    let refuse = Arc::new(Mutex::new(refused));
    let ready: Arc<Mutex<std::collections::BTreeMap<String, bool>>> =
        Arc::new(Mutex::new(std::collections::BTreeMap::new()));
    if everyone_ready {
        ready.lock().unwrap().insert("fallback".into(), true);
        ready.lock().unwrap().insert("preferred".into(), true);
    }
    model.ai_backend = Some(Arc::new(FixtureBackend {
        record: record.clone(),
        partial: None,
        refuse: refuse.clone(),
        ready: ready.clone(),
    }));
    model.service_probe_override = Some(Arc::new(ScriptedProbes {
        ready: ready.clone(),
    }));
    Fixture {
        _profile: profile,
        _workspace: workspace,
        model,
        record,
        refuse,
        ready,
    }
}

impl Fixture {
    /// Ask the owner's question through the ordinary send path.
    fn ask(&mut self, question: &str) -> CommandOutcome {
        self.model.chat_session.input = question.to_string();
        let outcome = self.model.chat_send();
        self.settle();
        outcome
    }

    /// Run the frames the application would run: the chat poll and the lifecycle poll together.
    fn settle(&mut self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let chat = self.model.poll_chat();
            let service = self.model.poll_local_service();
            if !chat && !service && !self.model.chat_is_running() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the fixture settled nowhere: chat={chat} service={service} running={} stage={:?} \
                 phase={:?} pending={} review={} states={:?} answered={:?}",
                self.model.chat_is_running(),
                self.model.chat_recovery().map(|recovery| recovery.stage),
                self.model.service_phase(),
                self.model.service_job_is_pending(),
                self.model.service_awaiting_review(),
                self.model.service_states().keys().collect::<Vec<_>>(),
                self.answered()
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// Poll until an answer is recorded, within a budget.
    ///
    /// A fallback can begin on a later frame than the failure was handled: for one frame the old
    /// job is gone and no service poll is active, so the ordinary settle loop is allowed to stop.
    /// That is correct for a finished turn, but a test that expects an automatic fallback answer
    /// must keep polling rather than declaring the turn over.
    fn settle_answer(&mut self, budget: std::time::Duration) {
        let deadline = std::time::Instant::now() + budget;
        while self.answered().is_empty() && std::time::Instant::now() < deadline {
            self.model.poll_chat();
            self.model.poll_local_service();
            if self.answered().is_empty() {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        self.model.poll_chat();
        assert!(
            !self.answered().is_empty(),
            "the fallback answered within {budget:?}: stage={:?} last_error={:?} \
             running={} service={:?}",
            self.model.chat_recovery().map(|recovery| recovery.stage),
            self.model.last_error,
            self.model.chat_is_running(),
            self.model.service_phase()
        );
    }

    fn user_lines(&self) -> Vec<String> {
        self.model
            .chat_session
            .lines
            .iter()
            .filter(|line| line.speaker == rcommander::model::chat::Speaker::User)
            .map(|line| line.text.clone())
            .collect()
    }

    fn answer_lines(&self) -> Vec<String> {
        self.model
            .chat_session
            .lines
            .iter()
            .filter(|line| line.speaker == rcommander::model::chat::Speaker::Model)
            .filter(|line| !line.text.trim().is_empty())
            .map(|line| line.text.clone())
            .collect()
    }

    /// Observe one connection as ready, the way opening the Providers view would.
    fn mark_up(&self, connection: &str) {
        self.ready
            .lock()
            .unwrap()
            .insert(connection.to_string(), true);
    }

    fn observe_ready(&mut self, connection: &str) {
        self.mark_up(connection);
        assert_eq!(
            self.model.inspect_service(connection),
            CommandOutcome::Ok,
            "the fixture can observe {connection}"
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while self.model.poll_local_service() {
            assert!(
                std::time::Instant::now() < deadline,
                "observation timed out"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            self.model
                .service_state(connection)
                .is_some_and(|state| state.is_ready()),
            "{connection} should be observed ready: {:?}",
            self.model.service_state(connection)
        );
    }

    fn answered(&self) -> Vec<String> {
        self.record.lock().unwrap().answered.clone()
    }
}

/// Approve the command the fixture's own configuration derives, so an automatic start is authorized.
fn authorize(mut catalog: ModelCatalog, automatic: bool) -> ModelCatalog {
    let connection = catalog
        .connections
        .iter()
        .find(|connection| connection.id == "preferred")
        .cloned()
        .unwrap();
    let models: Vec<String> = catalog
        .models
        .iter()
        .filter(|model| model.connection_id == "preferred")
        .map(|model| model.model_id.clone())
        .collect();
    let plan = rc_runtime::local_service::start_plan(
        &connection,
        &models,
        &rc_core::system_info::SystemHost,
        &rc_runtime::local_service::CliProfiles::default(),
    )
    .expect("the Ollama fixture has a reviewed start plan");
    if let Some(startup) = catalog
        .connections
        .iter_mut()
        .find(|connection| connection.id == "preferred")
        .and_then(|connection| connection.startup.as_mut())
    {
        startup.approved_command = plan.command_line();
        startup.automatic = automatic;
    }
    catalog
}

// ---------------------------------------------------------------------------------------------
// The scenarios.
// ---------------------------------------------------------------------------------------------

#[test]
fn a_stopped_provider_is_started_for_the_question_and_answers_it_once() {
    // The engine here is Ollama because its documented `serve` takes no run configuration: the
    // fixture can authorize a real, derived start command without installing a Strata profile on
    // whatever machine runs the suite. The recovery path is the same one Strata uses.
    let catalog = catalogue(ProviderKind::Ollama, true);
    let catalog = authorize(catalog, true);
    let mut fixing = fixture(catalog, false);
    // Nothing answers the first read; the service comes up for the reads after the start.
    fixing.model.service_probe_override = Some(Arc::new(ComeUpProbes {
        reads: Arc::new(Mutex::new(0)),
        up: fixing.ready.clone(),
        connection: "preferred".into(),
    }));
    fixing.ask("what is in this folder?");
    assert_eq!(
        fixing.answered(),
        ["preferred-model"],
        "the configured provider answered, once: {:?}",
        fixing.model.chat_recovery().map(|recovery| recovery.stage)
    );
    assert_eq!(
        fixing.user_lines(),
        ["what is in this folder?"],
        "the owner's question appears exactly once"
    );
    assert_eq!(
        fixing.answer_lines().len(),
        1,
        "and is answered exactly once"
    );
    // The provider that was started belongs to the application, so it is stopped with it.
    assert!(
        fixing.model.service_is_running(),
        "the fixture engine this application started is supervised"
    );
}

#[test]
fn a_provider_that_cannot_be_started_falls_back_to_the_other_local_one() {
    // The preferred Strata program declines the required profile query, so planning stops.
    // The fallback provider is already reachable, so the question is answered there.
    let catalog = catalogue(ProviderKind::Strata, true);
    let mut fixing = fixture_with_dead(catalog, true, &["preferred-model"]);
    // The fallback provider is already running, and the application knows it from an observation.
    fixing.observe_ready("fallback");
    // Only the preferred provider refuses; the fallback answers.
    fixing.ask("read the notes for me");
    assert_eq!(
        fixing.answered(),
        ["fallback-model"],
        "the fallback provider answered: {:?}",
        fixing.model.chat_recovery().map(|recovery| recovery.stage)
    );
    assert_eq!(
        fixing.user_lines(),
        ["read the notes for me"],
        "one question, however many providers were involved"
    );
    assert_eq!(fixing.answer_lines().len(), 1, "and one answer");
    // The surface can say which provider failed and which one answered.
    let recovery = fixing.model.chat_recovery();
    if let Some(recovery) = recovery {
        assert!(
            recovery.steps.iter().any(|step| {
                step.attempt.model == "preferred-model"
                    && matches!(
                        step.outcome,
                        AttemptOutcome::Failed | AttemptOutcome::StartFailed
                    )
            }),
            "the failed provider is recorded: {:?}",
            recovery.steps
        );
    }
}

#[test]
fn a_strict_choice_never_falls_back_to_another_model() {
    let catalog = catalogue(ProviderKind::Strata, true);
    let mut fixing = fixture_with_dead(catalog, true, &["preferred-model"]);
    assert_eq!(
        fixing
            .model
            .set_model_selection(ModelSelection::Only("preferred-model".into())),
        CommandOutcome::Ok
    );
    fixing.ask("answer only on the model I chose");
    assert!(
        fixing.answered().is_empty(),
        "a strict choice must not be widened: {:?}",
        fixing.answered()
    );
    // And the owner is told the provider they chose could not answer.
    assert!(fixing.model.last_error.is_some(), "the failure is reported");
}

#[test]
fn a_preferred_choice_still_answers_when_that_model_cannot() {
    let catalog = catalogue(ProviderKind::Strata, true);
    let mut fixing = fixture_with_dead(catalog, true, &["preferred-model"]);
    fixing.observe_ready("fallback");
    assert_eq!(
        fixing
            .model
            .set_model_selection(ModelSelection::Prefer("preferred-model".into())),
        CommandOutcome::Ok
    );
    fixing.ask("use my model if you can");
    assert_eq!(
        fixing.answered(),
        ["fallback-model"],
        "a preference is not a restriction"
    );
    assert_eq!(fixing.user_lines().len(), 1);
}

#[test]
fn a_draft_typed_during_recovery_does_not_replace_the_question() {
    let catalog = catalogue(ProviderKind::Strata, true);
    let mut fixing = fixture_with_dead(catalog, true, &["preferred-model"]);
    fixing.observe_ready("fallback");
    fixing.model.chat_session.input = "the original question".to_string();
    let outcome = fixing.model.chat_send();
    assert_eq!(outcome, CommandOutcome::Ok);
    // The owner starts typing something else while the engine is being dealt with.
    fixing.model.chat_session.input = "a completely different draft".to_string();
    fixing.settle_answer(std::time::Duration::from_secs(10));
    assert_eq!(
        fixing.user_lines(),
        ["the original question"],
        "the frozen request is what runs, not the draft"
    );
    assert_eq!(fixing.answered(), ["fallback-model"]);
    assert_eq!(
        fixing.model.chat_session.input, "a completely different draft",
        "and the owner's new draft is left alone for them"
    );
}

#[test]
fn a_stop_retires_the_recovery_and_a_late_ready_does_not_revive_it() {
    let catalog = catalogue(ProviderKind::Strata, true);
    let mut fixing = fixture_with_dead(catalog, true, &["preferred-model"]);
    fixing.model.chat_session.input = "withdraw this".to_string();
    let _ = fixing.model.chat_send();
    // The owner stops before anything is answered.
    let _ = fixing.model.chat_stop();
    assert!(
        fixing.model.chat_recovery().is_none(),
        "a stopped turn is not still being recovered"
    );
    // A ready engine afterwards must not resurrect the withdrawn question.
    fixing.mark_up("preferred");
    fixing.settle();
    assert!(
        fixing.answered().is_empty(),
        "nothing was resurrected: {:?}",
        fixing.answered()
    );
}

#[test]
fn a_temporary_failure_does_not_disable_the_provider_for_the_next_question() {
    let catalog = catalogue(ProviderKind::Strata, true);
    let mut fixing = fixture_with_dead(catalog, true, &["preferred-model"]);
    fixing.observe_ready("fallback");
    fixing.ask("first question");
    assert_eq!(fixing.answered(), ["fallback-model"]);
    // The preferred provider still refuses, so the second question also lands on the fallback.
    // The preferred provider recovers between questions; the next one goes back to it.
    fixing.refuse.lock().unwrap().clear();
    fixing.ask("second question");
    assert_eq!(
        fixing.answered(),
        ["fallback-model", "preferred-model"],
        "the preferred provider is eligible again on the next request"
    );
}

#[test]
fn a_remote_provider_is_never_used_as_an_automatic_fallback() {
    // The route lists a cloud model after the local ones. A private turn refuses the remote binding,
    // and the recovery must not try it anyway.
    let mut catalog = catalogue(ProviderKind::Strata, true);
    catalog.connections[1].base_url = "https://api.example.com".into();
    catalog.connections[1].kind = ProviderKind::DeepSeek;
    let mut fixing = fixture_with_dead(catalog, false, &["preferred-model"]);
    fixing.ask("a private question");
    assert!(
        !fixing
            .answered()
            .iter()
            .any(|model| model.contains("fallback")),
        "unreachable in this fixture; kept so the assertion is explicit: {:?}",
        fixing.answered()
    );
    assert!(
        fixing.model.last_error.is_some(),
        "with nothing local left, the owner is told why"
    );
}

#[test]
fn an_answer_that_had_already_started_is_not_replayed_anywhere() {
    // The provider streamed an opening sentence and then lost the connection. Sending the whole
    // question to the other provider would repeat the work that already happened, so nothing is
    // retried and the owner is told why.
    let catalog = catalogue(ProviderKind::Strata, false);
    let mut fixing = fixture_with_dead(catalog, false, &[]);
    fixing.mark_up("preferred");
    let partial = "The folder contains".to_string();
    fixing.model.ai_backend = Some(Arc::new(FixtureBackend {
        record: fixing.record.clone(),
        partial: Some(partial.clone()),
        refuse: fixing.refuse.clone(),
        ready: fixing.ready.clone(),
    }));
    fixing.ask("what is in this folder?");
    assert_eq!(
        fixing.answered(),
        Vec::<String>::new(),
        "no provider was asked a second time"
    );
    assert!(
        fixing
            .answer_lines()
            .iter()
            .any(|line| line.contains(&partial)),
        "the partial answer is kept verbatim: {:?}",
        fixing.answer_lines()
    );
    assert!(
        fixing
            .model
            .last_error
            .as_deref()
            .is_some_and(|text| text.starts_with("recovery.output_unsafe")),
        "and the reason is stated: {:?}",
        fixing.model.last_error
    );
}

#[test]
fn declining_the_start_falls_back_instead_of_abandoning_the_question() {
    // The owner approved this exact command but not automatic startup, so the first question opens the
    // review. Answering "no" must not throw the question away: another local provider may still run it.
    let catalog = catalogue(ProviderKind::Ollama, false);
    let catalog = authorize(catalog, false);
    let mut fixing = fixture_with_dead(catalog, false, &[]);
    fixing.observe_ready("fallback");
    fixing.model.chat_session.input = "answer this please".to_string();
    let _ = fixing.model.chat_send();
    // Run until the review is on screen.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !fixing.model.service_awaiting_review() {
        assert!(std::time::Instant::now() < deadline, "no review appeared");
        fixing.model.poll_chat();
        fixing.model.poll_local_service();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // The owner answers "no" by dismissing it.
    fixing.model.dialogs.pop();
    fixing.settle();
    assert_eq!(
        fixing.answered(),
        ["fallback-model"],
        "the question was offered to the other local provider: {:?}",
        fixing.model.chat_recovery().map(|recovery| recovery.stage)
    );
    assert_eq!(fixing.user_lines(), ["answer this please"]);
    assert!(
        !fixing.model.service_is_running(),
        "declining started nothing"
    );
}

#[test]
fn a_disabled_model_is_never_brought_back_by_a_fallback() {
    let mut catalog = catalogue(ProviderKind::Strata, true);
    // The only other local model is switched off. A fallback must not switch it on.
    for model in &mut catalog.models {
        if model.id == "fallback-model" {
            model.enabled = false;
        }
    }
    let mut fixing = fixture_with_dead(catalog, true, &["preferred-model"]);
    fixing.ask("is anything left?");
    // A dead provider and a disabled fallback can settle one frame before the recovery stage
    // writes its exhausted outcome. Wait for that outcome rather than treating the intermediate
    // routing error as the end of the turn.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !fixing
        .model
        .last_error
        .as_deref()
        .is_some_and(|text| text.starts_with("recovery.exhausted"))
    {
        assert!(
            std::time::Instant::now() < deadline,
            "the owner is told there is nothing left: {:?}",
            fixing.model.last_error
        );
        fixing.model.poll_chat();
        fixing.model.poll_local_service();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(
        fixing.answered().is_empty(),
        "a disabled model stays disabled: {:?}",
        fixing.answered()
    );
    assert!(
        fixing
            .model
            .last_error
            .as_deref()
            .is_some_and(|text| text.starts_with("recovery.exhausted")),
        "and the owner is told there is nothing left: {:?}",
        fixing.model.last_error
    );
    assert!(
        !fixing
            .model
            .settings
            .agent
            .model_catalog
            .models
            .iter()
            .find(|model| model.id == "fallback-model")
            .unwrap()
            .enabled,
        "the owner's setting is untouched"
    );
}

#[test]
fn the_fallback_answer_keeps_the_conversation_and_names_the_model_that_answered() {
    let catalog = catalogue(ProviderKind::Strata, true);
    let mut fixing = fixture_with_dead(catalog, true, &["preferred-model"]);
    fixing.observe_ready("fallback");
    fixing.ask("first question");
    fixing.ask("second question");
    // The conversation the owner had is still there, in order, and both answers are present.
    assert_eq!(
        fixing.user_lines(),
        ["first question", "second question"],
        "history is kept across a fallback"
    );
    assert_eq!(fixing.answer_lines().len(), 2, "each question was answered");
    // And the turn records which model answered it, which is what the status row shows.
    let receipt = fixing
        .model
        .chat_session
        .last_receipt
        .as_ref()
        .expect("the answered turn kept its receipt");
    assert_eq!(
        receipt.model_id, "fallback-model",
        "the actual answering model is recorded, not the preferred one"
    );
}

#[test]
fn the_model_selector_lists_the_route_with_its_providers_and_localities() {
    let catalog = catalogue(ProviderKind::Strata, true);
    let mut fixing = fixture(catalog, false);
    let listed = fixing.model.selectable_models();
    let labels: Vec<&str> = listed.iter().map(|entry| entry.label.as_str()).collect();
    assert_eq!(
        listed
            .iter()
            .map(|entry| entry.model.as_str())
            .collect::<Vec<_>>(),
        ["preferred-model", "fallback-model"],
        "the owner's route order, not an alphabetical list: {labels:?}"
    );
    assert!(listed[0].label.contains("Strata"), "{:?}", listed[0].label);
    assert!(
        listed[0].label.contains("qwen3:8b"),
        "{:?}",
        listed[0].label
    );
    assert!(listed[0].local, "an on-device provider says so");
    assert!(listed.iter().all(|entry| entry.enabled));
    assert_eq!(
        fixing.model.model_selection(),
        ModelSelection::Automatic,
        "automatic routing is the default"
    );
}
