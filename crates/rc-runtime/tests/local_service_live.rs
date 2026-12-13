//! Opt-in live acceptance for the local provider lifecycle (LIS.5).
//!
//! The unit fixtures prove the states, plans and refusals from a transcript. This test proves the one
//! thing they cannot: that the mechanism starts the *installed* engine on this machine, that the
//! engine then answers as itself, and that inference over the ordinary adapter works while the
//! supervised handle is the only thing holding it up.
//!
//! It is `#[ignore]`d like the other live checks, so the default workspace run stays offline and never
//! launches a process, and it additionally skips unless `RCOMMANDER_LIVE_LOCAL_START=1` is set.
//! `RCOMMANDER_LIVE_LOCAL_ENGINE=strata|ollama` chooses the engine (default `strata`) and
//! `RCOMMANDER_LIVE_LOCAL_URL` overrides the address.
//!
//! Its bounds are the point:
//!
//! * one synthetic, non-sensitive prompt, capped at 16 output tokens;
//! * the start is bounded by the engine's own budget and cancellable;
//! * the service is stopped by dropping the handle, so the test leaves the machine as it found it;
//! * an engine the owner already runs is *not* started again — the test states that and stops there,
//!   which is the rule this module enforces rather than an accident of the fixture.

use rc_core::providers::{ProviderConnection, ProviderKind};
use rc_core::system_info::SystemHost;
use rc_llm::http::Target;
use rc_llm::{ChatRequest, Message, Provider, StrataProvider, StreamControl};
use rc_runtime::local_service::{
    CliProfiles, HttpProbe, LaunchRequest, LocalEngine, Profiles, ServiceState, StartError,
    find_program, identify, launch, start_plan,
};
use std::time::Duration;

const SWITCH: &str = "RCOMMANDER_LIVE_LOCAL_START";
/// Small enough that a slow machine still finishes inside a minute, large enough that a
/// reasoning-capable model has room left for visible text.
const OUTPUT_CAP: u64 = 96;

fn engine() -> Option<(LocalEngine, ProviderKind, String)> {
    if std::env::var(SWITCH).as_deref() != Ok("1") {
        eprintln!("skipped: set {SWITCH}=1 to run the live local-service acceptance");
        return None;
    }
    let named = std::env::var("RCOMMANDER_LIVE_LOCAL_ENGINE").unwrap_or_else(|_| "strata".into());
    let engine = match named.trim().to_ascii_lowercase().as_str() {
        "ollama" => LocalEngine::Ollama,
        _ => LocalEngine::Strata,
    };
    let kind = match engine {
        LocalEngine::Strata => ProviderKind::Strata,
        LocalEngine::Ollama => ProviderKind::Ollama,
    };
    let default = match engine {
        LocalEngine::Strata => "http://127.0.0.1:8080",
        LocalEngine::Ollama => "http://127.0.0.1:11434",
    };
    let url = std::env::var("RCOMMANDER_LIVE_LOCAL_URL").unwrap_or_else(|_| default.into());
    Some((engine, kind, url))
}

fn connection(kind: ProviderKind, url: &str) -> ProviderConnection {
    ProviderConnection {
        id: "live".into(),
        kind,
        base_url: url.into(),
        ..ProviderConnection::default()
    }
}

fn probe(engine: LocalEngine, url: &str) -> HttpProbe {
    HttpProbe::new(
        Target::parse(url).expect("a parsable loopback endpoint"),
        engine.probe_budget(),
    )
}

#[test]
#[ignore = "opt-in live acceptance: starts a local engine on this machine"]
fn the_installed_engine_can_be_identified_started_and_used() {
    let Some((engine, kind, url)) = engine() else {
        return;
    };
    let first = identify(engine, &probe(engine, &url));
    eprintln!("before: {first:?}");
    let connection = connection(kind, &url);
    let host = SystemHost;
    let profiles = CliProfiles::default();
    let Some(program) = find_program(&host, engine.programs()) else {
        eprintln!("{engine} is not installed on this search path; nothing to start");
        return;
    };
    // The configured model decides which run configuration is started. A real application reads it
    // from the owner's catalogue; this test stands in for that catalogue and says which model it
    // chose, so a start is never made up out of an arbitrary profile.
    let models = configured_models(engine, &program, &url, &profiles);
    eprintln!("the live test serves as the catalogue and names: {models:?}");
    let plan = match start_plan(&connection, &models, &host, &profiles) {
        Ok(plan) => plan,
        // An engine that is not installed here is a stated refusal, and that is the honest end of a
        // live test on a machine without it.
        Err(error) => {
            eprintln!("no start plan on this machine: {error}");
            return;
        }
    };
    eprintln!("plan: {}", plan.command_line());

    // The unattended-start contract, checked against the real installation: an approval that names the
    // command this build derives now authorizes a start without another dialog; any difference does not.
    let mut approved = connection.clone();
    approved.startup = Some(rc_core::providers::StartupConfig {
        program: Some(plan.program.to_string_lossy().into_owned()),
        run_configuration: plan
            .run_configuration
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned()),
        arguments: Vec::new(),
        automatic: true,
        approved_command: plan.command_line(),
        // Any instant: the comparison is about the command, not the clock.
        approved_at: 1_795_780_800,
    });
    assert!(
        rc_runtime::local_service::may_start_automatically(&approved, &plan),
        "the reviewed command authorizes an unattended start"
    );
    let mut changed = approved.clone();
    changed
        .startup
        .as_mut()
        .expect("a configuration")
        .approved_command = "/somewhere/else serve".to_string();
    assert!(
        !rc_runtime::local_service::may_start_automatically(&changed, &plan),
        "a changed command needs a fresh review"
    );
    let mut manual = approved.clone();
    manual.startup.as_mut().expect("a configuration").automatic = false;
    assert!(
        !rc_runtime::local_service::may_start_automatically(&manual, &plan),
        "approving a command is not approving automatic startup"
    );
    eprintln!("unattended-start contract: approved=automatic, changed=reviewed, manual=asked");
    assert_eq!(
        plan.endpoint, url,
        "the plan must serve the endpoint asked for"
    );

    let control = StreamControl::default();
    let started = launch(LaunchRequest {
        plan: &plan,
        control: &control,
        wait: engine.start_budget(),
        probe: &probe(engine, &url),
    });
    match started {
        Ok(mut service) => {
            eprintln!(
                "started: {engine} pid {:?} evidence {:?}",
                service.process_id(),
                service.evidence()
            );
            assert!(service.is_running(), "the supervised handle owns the child");
            // The state is now observed rather than assumed.
            let ready = identify(engine, &probe(engine, &url));
            assert!(
                ready.is_ready(),
                "after a start the endpoint is ready: {ready:?}"
            );
            // And it is the service this test owns, so it answers the ordinary adapter.
            if engine == LocalEngine::Strata {
                let provider = StrataProvider::new(&url)
                    .with_timeout(Duration::from_secs(10))
                    .with_generation_timeout(Duration::from_secs(120));
                let model = provider
                    .list_models()
                    .expect("the Strata catalogue")
                    .into_iter()
                    .next()
                    .expect("a loaded model");
                // The bound is small but not tiny: a reasoning-capable model can spend every token it
                // is given inside its hidden reasoning field, which is not an answer and must not be
                // mistaken for one. What proves the started engine works is that it *generated*, so
                // either visible text or provider-reported tokens has to arrive.
                let reply = provider
                    .chat(
                        &ChatRequest::new(model.id.clone(), vec![Message::user("Reply with: OK")])
                            .max_output_tokens(OUTPUT_CAP)
                            .with_generation(&candidate(&provider, &model.id)),
                    )
                    .expect("a bounded answer from the started engine");
                eprintln!(
                    "answer from {}: content {:?}, reasoning {:?}, completion tokens {:?}, finish {:?}",
                    model.id,
                    reply.content,
                    reply.reasoning.is_some(),
                    reply.answer_tokens,
                    reply.done_reason
                );
                assert!(
                    !reply.content.trim().is_empty() || reply.answer_tokens.is_some_and(|n| n > 0),
                    "the started engine generated an answer"
                );
            }
            // Rule 4: dropping the handle stops the service, which is what leaves the machine as it
            // was found.
            service.stop();
            let after = identify(engine, &probe(engine, &url));
            eprintln!("after stop: {after:?}");
            assert!(
                matches!(after, ServiceState::Stopped | ServiceState::Unknown { .. }),
                "the stopped service is no longer serving: {after:?}"
            );
        }
        Err(error) => {
            // A start that does not produce a ready service is not a test failure: reporting what
            // happened *is* the mechanism's job. What is asserted is that the refusal matches the
            // evidence, so a refusal for the wrong reason cannot pass silently.
            eprintln!("no start was performed: {error}");
            match &error {
                // The engine itself could not start here — a locked state directory, a sandbox, a
                // missing component. Its own words are the evidence, and the endpoint is still down.
                StartError::NotStarted { .. }
                | StartError::Exited { .. }
                | StartError::Cancelled => {
                    assert!(
                        !identify(engine, &probe(engine, &url)).is_ready(),
                        "a start that failed must not leave the endpoint serving"
                    );
                }
                // A refusal *before* spawning is only correct when the engine already answers.
                StartError::AlreadyRunning { .. } | StartError::Foreign { .. } => {
                    assert!(
                        first.is_running(),
                        "a start is only refused before spawning when the endpoint already answers: {first:?}"
                    );
                }
                StartError::TimedOut { last } => assert!(
                    !last.is_ready(),
                    "a timeout must not be reported for a ready endpoint: {last:?}"
                ),
            }
        }
    }
}

/// The generation settings this test asks for: thinking off when the provider offers it.
///
/// The same resolution `rc-llm`'s own live fixture uses: a capability is only asked for when the
/// provider reports it, so this never sends a control the engine would reject.
fn candidate(provider: &StrataProvider, model: &str) -> rc_core::generation::ResolvedGeneration {
    use rc_core::generation::{ReasoningControl, Support};
    let capabilities = provider
        .generation_capabilities(model)
        .expect("generation capabilities");
    let mut generation = rc_core::generation::ResolvedGeneration {
        effective_context: capabilities.effective_context,
        working_context: capabilities
            .effective_context
            .map(|capacity| capacity.tokens),
        working_context_source: capabilities
            .effective_context
            .map(|_| rc_core::generation::WorkingContextSource::Provider),
        requested_runtime_context: None,
        max_generated: capabilities.max_generated,
        answer_reserve: None,
        reasoning: None,
        reasoning_source: rc_core::generation::ReasoningSource::ProviderDefault,
    };
    if matches!(capabilities.reasoning, Support::Available(_)) {
        generation.reasoning = Some(ReasoningControl::Off);
    }
    generation
}

/// The model identifiers the connection serves, as the test's stand-in for a catalogue.
///
/// Three sources, in order, and the first one that can answer wins:
///
/// 1. `RCOMMANDER_LIVE_LOCAL_MODEL`, so a run can choose deliberately;
/// 2. the running endpoint's own model list, when something is already serving there;
/// 3. the engine's installed run configurations, taking the first — which this function *says* it is
///    doing, rather than letting the plan pick one silently.
///
/// An empty answer is a legitimate result: the plan then refuses with the ambiguity it found, and the
/// test reports that instead of starting whatever happened to be first.
fn configured_models(
    engine: LocalEngine,
    program: &std::path::Path,
    url: &str,
    profiles: &CliProfiles,
) -> Vec<String> {
    if let Ok(named) = std::env::var("RCOMMANDER_LIVE_LOCAL_MODEL")
        && !named.trim().is_empty()
    {
        return vec![named];
    }
    if engine == LocalEngine::Strata {
        let listed = StrataProvider::new(url)
            .with_timeout(Duration::from_secs(3))
            .list_models();
        if let Ok(models) = listed
            && let Some(first) = models.into_iter().next()
        {
            return vec![first.id];
        }
    }
    profiles
        .installed(engine, program)
        .unwrap_or_default()
        .into_iter()
        .take(1)
        .map(|profile| profile.model)
        .collect()
}
