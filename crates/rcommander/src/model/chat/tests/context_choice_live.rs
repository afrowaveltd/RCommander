//! Opt-in live acceptance for the unknown-window question (STAB.1a).
//!
//! The recording fixtures prove the pause, the saved choice and the resume. This test drives the
//! same production path against a real Ollama endpoint and a real hosted model, so the owner's
//! reported case — DeepSeek through Ollama with no locally reported window — is observed rather
//! than simulated.
//!
//! It is `#[ignore]`d like the other live checks and additionally skips unless
//! `RCOMMANDER_LIVE_CONTEXT=1` is set. A hosted alias may incur the provider's normal charge; the
//! source is synthetic and small, and the evidence printed is counts and identities only.
//!
//! ```text
//! RCOMMANDER_LIVE_CONTEXT=1 \
//! RCOMMANDER_LIVE_CONTEXT_MODEL=deepseek-v4.1-flash:cloud \
//! cargo test --locked -p rcommander --lib context_choice_live -- --ignored --nocapture
//! ```

use crate::model::{CommandOutcome, Model, Panel, Side};
use rc_core::config::Settings;
use rc_core::location::Location;
use rc_core::model_catalog::{Capability, ModelCatalog, ModelProfile, RoutingPreference};
use rc_core::providers::{ProviderConnection, ProviderKind};
use rc_llm::Provider;
use std::time::{Duration, Instant};

const SWITCH: &str = "RCOMMANDER_LIVE_CONTEXT";

fn setting(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// A small Czech source, written by this test, never the owner's file.
fn synthetic_source() -> String {
    let line = "Uživatel: jak funguje pole a ukazatel v jazyce C?\n\
                Asistent: pole je souvislý blok paměti a ukazatel na jeho první prvek se počítá.\n";
    let mut text = String::new();
    while text.len() < 3_600 {
        text.push_str(line);
    }
    text
}

fn settle(model: &mut Model, deadline: Duration) {
    let until = Instant::now() + deadline;
    while model.chat_is_running() && Instant::now() < until {
        model.poll_chat();
        std::thread::sleep(Duration::from_millis(20));
    }
    model.poll_chat();
    assert!(
        !model.chat_is_running(),
        "the turn finished within {deadline:?}"
    );
}

#[test]
#[ignore = "live: contacts a real Ollama endpoint; opt in with RCOMMANDER_LIVE_CONTEXT=1"]
fn a_real_hosted_alias_asks_for_its_window_before_a_reviewed_analysis_spends_the_stand_in() {
    if setting(SWITCH).as_deref() != Some("1") {
        eprintln!("skipped: set {SWITCH}=1 to run the live context-choice acceptance");
        return;
    }
    let Some(model_name) = setting("RCOMMANDER_LIVE_CONTEXT_MODEL") else {
        eprintln!("skipped: set RCOMMANDER_LIVE_CONTEXT_MODEL to an installed hosted alias");
        return;
    };
    let url = setting("RCOMMANDER_LIVE_CONTEXT_URL")
        .unwrap_or_else(|| "http://127.0.0.1:11434".to_string());
    assert!(
        rc_llm::http::Target::parse(&url).is_ok_and(|target| target.is_loopback()),
        "this acceptance fixture requires a loopback Ollama endpoint"
    );

    let profile = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let source = workspace.path().join("synthetic.txt");
    std::fs::write(&source, synthetic_source()).unwrap();

    let mut settings = Settings::default();
    settings.agent.allow_remote_models = true;
    settings.agent.model_catalog = ModelCatalog {
        connections: vec![ProviderConnection {
            id: "live".into(),
            kind: ProviderKind::Ollama,
            base_url: url.clone(),
            ..ProviderConnection::default()
        }],
        models: vec![ModelProfile {
            id: "live".into(),
            connection_id: "live".into(),
            model_id: model_name.clone(),
            enabled: true,
            local: false,
            capabilities: [Capability::Text].into_iter().collect(),
            ..ModelProfile::default()
        }],
        routes: vec![RoutingPreference {
            task: "chat".into(),
            model_ids: vec!["live".into()],
            ..RoutingPreference::default()
        }],
        ..ModelCatalog::default()
    };
    settings.agent.model = model_name.clone();
    settings.agent.sandbox_roots = vec![workspace.path().display().to_string()];

    let locale_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
    let strings = crate::i18n::TranslatorStrings::discover(&locale_dir, "en");
    let mut model = Model::boot(
        settings,
        Box::new(strings),
        Location::local(workspace.path()),
        Location::local(workspace.path()),
    );
    model.config_dir_override = Some(profile.path().to_path_buf());
    model.left = Panel::new(Location::local(workspace.path()), &model.settings);
    model.left.selection.toggle("synthetic.txt");
    model.focus = Side::Left;
    model.settings.agent.profile = "user".into();
    model.refresh_policy();
    assert_eq!(model.analyze_original(), CommandOutcome::Ok);
    model.chat().input = "Shrň, co zdroj popisuje.".into();

    // A remote original analysis is a reviewed send; this is the owner's actual path.
    assert_eq!(
        model.chat_begin_remote_review(Some("live")),
        CommandOutcome::Ok,
        "the remote review opens"
    );
    let review = model.chat_remote_review().expect("a review sentence");
    println!("review: {}", review.lines().next().unwrap_or_default());
    assert_eq!(model.chat_confirm_remote_review(), CommandOutcome::Ok);
    settle(&mut model, Duration::from_secs(120));

    let choice = model
        .chat_context_choice()
        .expect("the hosted alias reports no window, so the analysis asks")
        .clone();
    println!(
        "question: model={} binding_model={} fallback={:?} recommendation={:?} architecture={:?}",
        model_name,
        choice.binding.name(),
        choice.fallback,
        choice.recommendation,
        choice.architecture
    );
    assert_eq!(choice.binding.name(), model_name);
    assert_eq!(
        choice.fallback,
        Some(rc_runtime::original_analysis::FALLBACK_CONTEXT)
    );
    assert!(
        model.chat_analysis_context().is_none(),
        "no request was assembled while the question is open"
    );
    assert!(
        model.chat_can_continue_analysis(),
        "the prompt and the reviewed sources stay recoverable"
    );

    let chosen = 65_536u64;
    assert_eq!(model.chat_choose_context(chosen), CommandOutcome::Ok);
    settle(&mut model, Duration::from_secs(300));
    for _ in 0..6 {
        if !model.chat_can_continue_analysis() {
            break;
        }
        assert_eq!(model.chat_continue_original(), CommandOutcome::Ok);
        settle(&mut model, Duration::from_secs(300));
    }

    let budget = model
        .chat_analysis_context()
        .expect("the resumed analysis measured its budget");
    println!(
        "budget: context={} range={} range_output={} intermediate={} final={}",
        budget.budget.context,
        budget.budget.range_bytes,
        budget.budget.range_output,
        budget.budget.intermediate_output,
        budget.budget.final_output
    );
    assert_eq!(
        budget.budget.context, chosen,
        "the analysis works in the window the owner chose"
    );
    let findings = model.chat_analysis_evidence(0);
    let finding_bytes: usize = findings.iter().map(|finding| finding.report.len()).sum();
    println!(
        "evidence: findings={} finding_chars={} progress={:?} saved_window={:?}",
        findings.len(),
        finding_bytes,
        model
            .chat_original_progress()
            .map(|progress| (progress.processed, progress.total)),
        model
            .settings
            .agent
            .generation_profiles
            .get(
                &choice.binding,
                Some(rc_core::generation::GenerationTask::Original)
            )
            .and_then(|preferences| preferences.working_context)
    );
    assert!(!findings.is_empty(), "the hosted model returned a report");
    assert!(finding_bytes > 0, "the report is not empty");
    assert_eq!(
        model
            .settings
            .agent
            .generation_profiles
            .get(
                &choice.binding,
                Some(rc_core::generation::GenerationTask::Original)
            )
            .and_then(|preferences| preferences.working_context),
        std::num::NonZeroU64::new(chosen),
        "the chosen window is saved for this binding"
    );
}

/// The local non-regression half: a model that reports its window is not asked.
#[test]
#[ignore = "live: contacts a real Ollama endpoint; opt in with RCOMMANDER_LIVE_CONTEXT=1"]
fn a_real_local_model_that_reports_its_window_is_not_asked_and_keeps_its_own_budget() {
    if setting(SWITCH).as_deref() != Some("1") {
        eprintln!("skipped: set {SWITCH}=1 to run the live context-choice acceptance");
        return;
    }
    let Some(model_name) = setting("RCOMMANDER_LIVE_CONTEXT_LOCAL_MODEL") else {
        eprintln!("skipped: set RCOMMANDER_LIVE_CONTEXT_LOCAL_MODEL to an installed local model");
        return;
    };
    let url = setting("RCOMMANDER_LIVE_CONTEXT_URL")
        .unwrap_or_else(|| "http://127.0.0.1:11434".to_string());
    // Load it first: a loaded local model reports the window its runner actually allocated.
    let provider = rc_llm::OllamaProvider::new(url.clone());
    provider
        .chat(
            &rc_llm::ChatRequest::new(&model_name, vec![rc_llm::Message::user("ok")])
                .max_output_tokens(1),
        )
        .unwrap_or_else(|error| panic!("{url} could not load {model_name}: {error}"));
    let reported = provider.model_context_tokens(&model_name).unwrap_or(None);
    println!("local: model={model_name} reported_window={reported:?}");
    assert!(
        reported.is_some(),
        "a loaded local model reports its allocated window"
    );

    let profile = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("synthetic.txt"), synthetic_source()).unwrap();
    let mut settings = Settings::default();
    settings.agent.model_catalog = ModelCatalog {
        connections: vec![ProviderConnection {
            id: "live".into(),
            kind: ProviderKind::Ollama,
            base_url: url,
            ..ProviderConnection::default()
        }],
        models: vec![ModelProfile {
            id: "live".into(),
            connection_id: "live".into(),
            model_id: model_name.clone(),
            enabled: true,
            local: true,
            capabilities: [Capability::Text].into_iter().collect(),
            ..ModelProfile::default()
        }],
        routes: vec![RoutingPreference {
            task: "chat".into(),
            model_ids: vec!["live".into()],
            ..RoutingPreference::default()
        }],
        ..ModelCatalog::default()
    };
    settings.agent.model = model_name.clone();
    settings.agent.sandbox_roots = vec![workspace.path().display().to_string()];
    let locale_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
    let strings = crate::i18n::TranslatorStrings::discover(&locale_dir, "en");
    let mut model = Model::boot(
        settings,
        Box::new(strings),
        Location::local(workspace.path()),
        Location::local(workspace.path()),
    );
    model.config_dir_override = Some(profile.path().to_path_buf());
    model.left = Panel::new(Location::local(workspace.path()), &model.settings);
    model.left.selection.toggle("synthetic.txt");
    model.focus = Side::Left;
    model.settings.agent.profile = "user".into();
    model.refresh_policy();
    assert_eq!(model.analyze_original(), CommandOutcome::Ok);
    model.chat().input = "Shrň, co zdroj popisuje.".into();
    assert_eq!(model.chat_send_from(Some(Side::Right)), CommandOutcome::Ok);
    settle(&mut model, Duration::from_secs(300));

    assert!(
        model.chat_context_choice().is_none(),
        "a reported window is a fact, not a question"
    );
    let budget = model
        .chat_analysis_context()
        .expect("the local analysis measured its budget");
    println!(
        "landing: asked=false context={} source={:?} findings={}",
        budget.budget.context,
        budget.source,
        model.chat_analysis_evidence(0).len()
    );
    assert!(
        budget.budget.context >= reported.unwrap(),
        "the local analysis works in at least the window the runner reported; it may ask for a \
         recommendation, which is the documented local-runtime behaviour"
    );
    assert!(
        !model.chat_analysis_evidence(0).is_empty(),
        "the local model returned a report"
    );
}
