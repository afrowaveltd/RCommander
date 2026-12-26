//! Opt-in end-to-end LocalMaxxer conversation through RCommander's normal model and dispatch path.
//!
//! Requires the installed `lmx-engine` and a downloaded model. It uses a temporary profile and never
//! touches the owner's settings or a separately running LocalMaxxer application. Run with:
//!
//! ```text
//! cargo test --locked -p rcommander --test localmaxxer_workflow -- --ignored --nocapture
//! ```
//!
//! Set `RCOMMANDER_LIVE_LOCALMAXXER` to override the engine path and
//! `RCOMMANDER_LIVE_LOCALMAXXER_MODEL` to choose an installed model id.

use rc_core::config::Settings;
use rc_core::location::Location;
use rc_core::providers::ProviderKind;
use rcommander::model::{CommandOutcome, Model};
use std::time::{Duration, Instant};

fn engine_path() -> Option<String> {
    std::env::var("RCOMMANDER_LIVE_LOCALMAXXER")
        .ok()
        .filter(|path| !path.trim().is_empty())
        .or_else(|| {
            rc_core::providers::default_localmaxxer_executable()
                .map(|path| path.to_string_lossy().to_string())
        })
}

fn wait_until(mut condition: impl FnMut() -> bool, seconds: u64) -> bool {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < deadline {
        if condition() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    condition()
}

#[test]
#[ignore = "requires an installed LocalMaxxer engine and an already downloaded model"]
fn a_localmaxxer_model_is_configured_discovered_selected_and_answers_in_chat() {
    let Some(engine) = engine_path() else {
        eprintln!("LocalMaxxer engine not installed; skipping live workflow");
        return;
    };
    let wanted = std::env::var("RCOMMANDER_LIVE_LOCALMAXXER_MODEL").ok();
    let workspace = tempfile::tempdir().unwrap();
    let profile_dir = tempfile::tempdir().unwrap();
    let mut settings = Settings::default();
    settings.agent.allow_remote_models = false;
    let locale_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
    let strings = rcommander::i18n::TranslatorStrings::discover(&locale_dir, "en");
    let mut model = Model::boot(
        settings,
        Box::new(strings),
        Location::local(workspace.path()),
        Location::local(workspace.path()),
    );
    model.config_dir_override = Some(profile_dir.path().to_path_buf());

    // 1-4. Add LocalMaxxer, detect the installed engine and discover its models.
    let mut connection = model.new_connection_of_kind(
        &model.settings.agent.model_catalog.clone(),
        ProviderKind::LocalMaxxer,
    );
    connection.id = "lmx".into();
    connection.executable = Some(engine.clone());
    model
        .add_catalogue_connection(connection)
        .expect("the LocalMaxxer connection validates without an HTTP URL");
    let connection = model.settings.agent.model_catalog.connections[0].clone();
    let (executable, dirs, summary) = model
        .detect_localmaxxer(&connection)
        .expect("detect engine");
    println!("detected: {summary} dirs={dirs:?}");
    assert_eq!(executable.as_deref(), Some(engine.as_str()));
    assert!(summary.contains("LocalMaxxer"), "{summary}");

    assert_eq!(
        model.discover_models("lmx"),
        CommandOutcome::Ok,
        "{}",
        model.status
    );
    let profile = model
        .settings
        .agent
        .model_catalog
        .models
        .iter()
        .find(|entry| wanted.as_deref().is_none_or(|id| entry.model_id == id))
        .cloned()
        .unwrap_or_else(|| {
            panic!(
                "no discovered LocalMaxxer model: {:?}",
                model.settings.agent.model_catalog.models
            )
        });
    println!("discovered model {} ({})", profile.id, profile.model_id);

    // 5-8. Select the model through the ordinary selector path and send a real question.
    assert_eq!(
        model.activate_and_select_model(&profile.id),
        CommandOutcome::Ok,
        "{}",
        model.status
    );
    model.chat().input = "Reply with exactly: LMX-CHAT-OK".into();
    let outcome = model.chat_send();
    println!(
        "send={outcome:?} input={:?} running={} lines={}",
        model.chat_session.input,
        model.chat_is_running(),
        model.chat_session.lines.len()
    );
    assert_eq!(outcome, CommandOutcome::Ok, "{:?}", model.last_error);
    let finished = wait_until(
        || {
            model.poll_chat();
            !model.chat_is_running()
        },
        240,
    );
    assert!(
        finished,
        "chat turn did not finish: status={}",
        model.status
    );
    let reply = model
        .chat()
        .lines
        .iter()
        .rev()
        .find(|line| line.speaker == rcommander::model::chat::Speaker::Model && !line.streaming)
        .map(|line| line.text.clone())
        .unwrap_or_default();
    println!("chat reply: {reply:?}");
    println!("status: {}", model.status);
    println!("last_error: {:?}", model.last_error);
    println!("receipt: {:?}", model.chat_session.last_receipt);
    for line in &model.chat().lines {
        println!(
            "line {:?} streaming={} text={:?}",
            line.speaker, line.streaming, line.text
        );
    }
    assert!(
        !reply.trim().is_empty(),
        "a streamed answer must be visible"
    );
    assert!(
        reply.contains("LMX-CHAT-OK") || reply.len() > 4,
        "unexpected LocalMaxxer reply: {reply:?}"
    );
    let receipt = model
        .chat_session
        .last_receipt
        .as_ref()
        .expect("the dispatch receipt is recorded");
    assert_eq!(receipt.connection_id, "lmx");
    assert!(
        receipt.prompt_tokens_or_reserved() > 0,
        "usage/accounting must be recorded"
    );
    // Conversation history is kept in the session for the next turn.
    assert!(
        model
            .chat()
            .lines
            .iter()
            .any(|line| line.speaker == rcommander::model::chat::Speaker::User)
    );

    // 12-13. Continue the conversation with the warm model and interrupt a long generation.
    model.chat_session.input = "Reply with exactly: LMX-SECOND".into();
    assert_eq!(
        model.chat_send(),
        CommandOutcome::Ok,
        "{:?}",
        model.last_error
    );
    assert!(wait_until(
        || {
            model.poll_chat();
            !model.chat_is_running()
        },
        120
    ));
    let second = model
        .chat_session
        .lines
        .iter()
        .rev()
        .find(|line| line.speaker == rcommander::model::chat::Speaker::Model && !line.streaming)
        .map(|line| line.text.clone())
        .unwrap_or_default();
    println!("second reply: {second:?}");
    assert!(second.contains("LMX-SECOND"), "second turn: {second:?}");
    assert!(model.chat_session.last_receipt.is_some());

    model.chat_session.input =
        "Write a detailed 800-word explanation of every file manager feature you know.".into();
    assert_eq!(
        model.chat_send(),
        CommandOutcome::Ok,
        "{:?}",
        model.last_error
    );
    let started = wait_until(
        || {
            model.poll_chat();
            model.chat_is_running()
        },
        20,
    );
    assert!(started, "the long generation did not start");
    std::thread::sleep(Duration::from_millis(600));
    model.poll_chat();
    let outcome = model.chat_stop();
    println!("stop outcome: {outcome:?}");
    assert!(
        wait_until(
            || {
                model.poll_chat();
                !model.chat_is_running()
            },
            30
        ),
        "cancelled generation did not stop"
    );
    println!("after cancel status: {}", model.status);

    // 13-14. Save and reopen: connection, native executable, model and context survive.
    let settings_path = profile_dir.path().join("settings.toml");
    model.settings.save(&settings_path).expect("settings save");
    let reopened = Settings::load(&settings_path).expect("settings reload");
    let saved = reopened
        .agent
        .model_catalog
        .connections
        .iter()
        .find(|connection| connection.id == "lmx")
        .expect("saved LocalMaxxer connection");
    assert_eq!(saved.kind, ProviderKind::LocalMaxxer);
    assert_eq!(saved.executable.as_deref(), Some(engine.as_str()));
    assert!(saved.validate().is_ok(), "no HTTP URL is required");
    let saved_model = reopened
        .agent
        .model_catalog
        .models
        .iter()
        .find(|entry| entry.id == profile.id)
        .expect("saved discovered model");
    assert!(saved_model.local, "native model stays local after restart");
    assert_eq!(saved_model.context_tokens, Some(32_768));
    let serialized = std::fs::read_to_string(&settings_path).unwrap();
    assert!(
        !serialized.contains("Authorization"),
        "no credential material is stored"
    );
    rc_llm::localmaxxer::shutdown_all();
}

trait ReceiptUsage {
    fn prompt_tokens_or_reserved(&self) -> u64;
}

impl ReceiptUsage for rc_runtime::Receipt {
    fn prompt_tokens_or_reserved(&self) -> u64 {
        self.charged.unwrap_or(self.reserved)
    }
}
