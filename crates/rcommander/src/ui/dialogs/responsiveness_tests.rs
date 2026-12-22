//! The configuration window while a model is answering (Phase 43.2).
//!
//! The defect these fixtures exist for was reported from a real Linux desktop: with a progressive
//! original-file analysis running against a local Ollama model, opening **Models and Routing** froze the
//! window badly enough for the window manager to call the application unresponsive.
//!
//! The cause was structural, so these tests are too: a provider that is deliberately held inside its own
//! request, and a configuration page that must render *before* that provider is released. A fixture that
//! rendered the page after inference finished would prove nothing, so the blocked provider is a barrier
//! and the assertion is what happened while the barrier was still up.
//!
//! Every wait here is bounded: a regression fails with a sentence instead of hanging CI overnight.

use super::*;
use crate::model::dialogs::OptionsState;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use rc_core::config::Settings;
use rc_core::generation::{
    ContextCapacity, ContextSource, GenerationBinding, GenerationCapabilities,
};
use rc_core::location::Location;
use rc_core::model_catalog::{
    Capability, ModelCatalog, ModelProfile, ObservedMetadata, ProbedCapacity, RoutingPreference,
};
use rc_core::providers::{ProviderConnection, ProviderKind};
use rc_llm::{ChatReply, ChatRequest, LlmError};
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a blocked provider may be held before the fixture gives up and releases it.
///
/// This is the *failure* path, not the happy path: on a correct build the release never happens before
/// the assertions run. It is generous so that a slow CI machine does not turn a passing test into a
/// failure, and finite so that a regression reports rather than hangs.
const RELEASE_AFTER: Duration = Duration::from_secs(20);

/// A provider that stays inside `chat_stream` until the fixture lets it out.
struct BlockedBackend {
    /// Signalled once the worker is inside the provider, holding whatever the request path holds.
    entered: Mutex<Option<Sender<()>>>,
    release: Mutex<Receiver<()>>,
    released: Arc<AtomicBool>,
}

impl rc_runtime::Backend for BlockedBackend {
    fn has_local_weights(&self, _resolved: &rc_core::providers::ResolvedModel) -> bool {
        true
    }

    fn chat(
        &self,
        resolved: &rc_core::providers::ResolvedModel,
        request: &ChatRequest,
    ) -> Result<ChatReply, LlmError> {
        self.block_until_released();
        Ok(reply(resolved, request))
    }

    fn chat_stream(
        &self,
        resolved: &rc_core::providers::ResolvedModel,
        request: &ChatRequest,
        control: &rc_llm::StreamControl,
        on_event: &mut dyn FnMut(rc_llm::StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        // Announce before blocking, so the test knows the provider — and everything the request path
        // holds around it — is genuinely in flight.
        if let Some(sender) = self.entered.lock().unwrap().take() {
            let _ = sender.send(());
        }
        // A cancelled request leaves immediately: the Stop control must work while this is blocked.
        let deadline = Instant::now() + RELEASE_AFTER;
        while !control.is_cancelled() {
            if Instant::now() > deadline {
                break;
            }
            match self
                .release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_millis(5))
            {
                Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
        self.released.store(true, Ordering::SeqCst);
        if control.is_cancelled() {
            return Err(LlmError::new("request cancelled"));
        }
        on_event(rc_llm::StreamEvent::Activity);
        on_event(rc_llm::StreamEvent::Text("answer after the wait"));
        Ok(reply(resolved, request))
    }
}

impl BlockedBackend {
    fn block_until_released(&self) {
        let deadline = Instant::now() + RELEASE_AFTER;
        while Instant::now() < deadline {
            match self
                .release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_millis(5))
            {
                Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
        self.released.store(true, Ordering::SeqCst);
    }
}

fn reply(resolved: &rc_core::providers::ResolvedModel, request: &ChatRequest) -> ChatReply {
    ChatReply {
        content: "answer after the wait".into(),
        model: request.model.clone(),
        done_reason: Some("stop".into()),
        prompt_tokens: Some(40),
        answer_tokens: Some(8),
        tool_calls: Vec::new(),
        reasoning: None,
    }
    .tap_model(&resolved.model_id)
}

/// Keeps the resolved model id visible in the fixture's answer, so a test can name who answered.
trait TapModel {
    fn tap_model(self, model: &str) -> Self;
}

impl TapModel for ChatReply {
    fn tap_model(mut self, model: &str) -> Self {
        if self.content.is_empty() {
            self.content = format!("answered by {model}");
        }
        self
    }
}

struct Fixture {
    _profile: tempfile::TempDir,
    model: Model,
    entered: Receiver<()>,
    release: Sender<()>,
    released: Arc<AtomicBool>,
}

/// A routed application whose only provider is the blocked one.
fn fixture() -> Fixture {
    let profile = tempfile::tempdir().unwrap();
    let (entered_tx, entered) = channel();
    let (release, release_rx) = channel();
    let released = Arc::new(AtomicBool::new(false));

    let mut settings = Settings::default();
    settings.agent.model_catalog = ModelCatalog {
        connections: vec![ProviderConnection {
            id: "local".into(),
            kind: ProviderKind::Ollama,
            base_url: "http://127.0.0.1:11434".into(),
            ..ProviderConnection::default()
        }],
        models: vec![ModelProfile {
            id: "local-model".into(),
            connection_id: "local".into(),
            model_id: "qwen3:8b".into(),
            enabled: true,
            local: true,
            // A stated window: this fixture is about a blocked provider, not the window question.
            context_tokens: Some(8_192),
            capabilities: [Capability::Text].into_iter().collect(),
            ..ModelProfile::default()
        }],
        routes: vec![RoutingPreference {
            task: "chat".into(),
            model_ids: vec!["local-model".into()],
            ..RoutingPreference::default()
        }],
        ..ModelCatalog::default()
    };
    let mut model = Model::for_test(
        settings,
        Location::local(profile.path()),
        Location::local(profile.path()),
    );
    model.config_dir_override = Some(profile.path().to_path_buf());
    model.ai_backend = Some(Arc::new(BlockedBackend {
        entered: Mutex::new(Some(entered_tx)),
        release: Mutex::new(release_rx),
        released: released.clone(),
    }));
    Fixture {
        _profile: profile,
        model,
        entered,
        release,
        released,
    }
}

impl Fixture {
    /// Start a question and wait until the provider is inside it.
    fn start_answering(&mut self) {
        self.model.chat_session.input = "what is in this folder?".to_string();
        assert_eq!(
            self.model.chat_send(),
            crate::model::CommandOutcome::Ok,
            "the fixture can start a question"
        );
        let deadline = Instant::now() + Duration::from_secs(30);
        while self.entered.try_recv().is_err() {
            assert!(
                Instant::now() < deadline,
                "the provider was never entered: {:?}",
                self.model.last_error
            );
            self.model.poll_chat();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn release(&self) {
        let _ = self.release.send(());
    }

    /// Run the chat and lifecycle polls until the answer is finished.
    fn settle(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while self.model.chat_is_running() {
            assert!(Instant::now() < deadline, "the answer never finished");
            self.model.poll_chat();
            self.model.poll_local_service();
            std::thread::sleep(Duration::from_millis(2));
        }
        self.model.poll_chat();
    }
}

#[test]
fn models_and_routing_saves_exact_and_preset_working_contexts_and_returns_to_auto() {
    let Fixture {
        _profile: profile,
        mut model,
        ..
    } = fixture();
    let locale_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
    model.strings = Box::new(crate::i18n::TranslatorStrings::discover(&locale_dir, "en"));
    let original = &mut model.settings.agent.model_catalog.models[0];
    original.context_tokens = Some(137_777);
    original.provider_context_tokens = Some(1_048_576);
    let state = OptionsState::new(&model.settings, OptionsTab::Models);
    let mut harness = Harness::builder().with_size([960.0, 680.0]).build_ui_state(
        |ui, (model, state)| {
            let palette = crate::theme::Palette::for_model(model);
            model_rows(ui, model, state, &palette);
        },
        (model, state),
    );
    let open = |harness: &mut Harness<'_, (Model, OptionsState)>| {
        harness
            .get_by_role_and_label(egui::accesskit::Role::ComboBox, "Maximum working context")
            .click();
        harness.run();
    };
    open(&mut harness);
    for (preset, tokens) in [
        (4, 4_096),
        (512, 524_288),
        (1024, 1_048_576),
        (2048, 2_097_152),
    ] {
        assert!(
            harness
                .query_by_label(&format!("{preset}K ({tokens} tokens)"))
                .is_some()
        );
    }
    harness.get_by_label("512K (524288 tokens)").click();
    harness.run();
    let path = profile.path().join("settings.toml");
    harness.state().1.draft.save(&path).unwrap();
    let reloaded = Settings::load(&path).unwrap();
    let saved = &reloaded.agent.model_catalog.models[0];
    assert_eq!(saved.context_tokens, Some(524_288));
    assert_eq!(saved.effective_context_tokens(), Some(524_288));
    assert_eq!(
        harness.state().0.settings.agent.model_catalog.models[0].context_tokens,
        Some(137_777)
    );

    harness.get_by_label("Custom context").click();
    harness.run();
    harness.get_by_label("Exact token count").click();
    harness.run();
    harness
        .get_by_label("Exact token count")
        .type_text("128001");
    harness.run();
    harness.get_by_label("Set exact context").click();
    harness.run();
    assert_eq!(
        harness.state().1.draft.agent.model_catalog.models[0].context_tokens,
        Some(128_001)
    );

    open(&mut harness);
    harness.get_by_label("2048K (2097152 tokens)").click();
    harness.run();
    harness.get_by_label("The provider reports a lower limit of 1048576 tokens.");
    assert_eq!(
        harness.state().1.draft.agent.model_catalog.models[0].effective_context_tokens(),
        Some(1_048_576)
    );

    open(&mut harness);
    harness
        .get_by_label("Auto / Recommended (1048576 tokens)")
        .click();
    harness.run();
    let automatic = &harness.state().1.draft.agent.model_catalog.models[0];
    assert_eq!(automatic.context_tokens, None);
    assert_eq!(automatic.effective_context_tokens(), Some(1_048_576));
}

#[test]
fn the_catalogue_names_where_the_context_figure_came_from_and_when() {
    // STAB.1 asks the catalogue for the recommended working context with evidence and date. The
    // provider's listing and a separately recorded cap are two different facts, so both are shown,
    // the listing with the moment it was read; the effective figure still decides what applies.
    let Fixture {
        _profile,
        mut model,
        ..
    } = fixture();
    let locale_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
    model.strings = Box::new(crate::i18n::TranslatorStrings::discover(&locale_dir, "en"));
    let observed_at = 1_766_000_000;
    let entry = &mut model.settings.agent.model_catalog.models[0];
    entry.observed = Some(ObservedMetadata {
        observed_at,
        context_tokens: NonZeroU64::new(1_048_576),
        ..ObservedMetadata::default()
    });
    entry.provider_context_tokens = Some(524_288);
    entry.context_tokens = Some(262_144);
    let state = OptionsState::new(&model.settings, OptionsTab::Models);
    let harness = Harness::builder().with_size([960.0, 680.0]).build_ui_state(
        |ui, (model, state)| {
            let palette = crate::theme::Palette::for_model(model);
            model_rows(ui, model, state, &palette);
        },
        (model, state),
    );
    let evidence = format!(
        "Provider listed 1048576 tokens on {} · Recorded provider cap: 524288 tokens",
        date_text(observed_at)
    );
    harness.get_by_label(&evidence);
    // The owner's setting is still the smaller effective limit, and the row says so separately.
    assert_eq!(
        harness.state().1.draft.agent.model_catalog.models[0].effective_context_tokens(),
        Some(262_144)
    );

    // A listing recorded without a date must not pretend to a 1970 timestamp, and an equal cap
    // adds no second sentence.
    let Fixture {
        _profile,
        mut model,
        ..
    } = fixture();
    model.strings = Box::new(crate::i18n::TranslatorStrings::discover(&locale_dir, "en"));
    let entry = &mut model.settings.agent.model_catalog.models[0];
    entry.observed = Some(ObservedMetadata {
        observed_at: 0,
        context_tokens: NonZeroU64::new(1_048_576),
        ..ObservedMetadata::default()
    });
    entry.provider_context_tokens = Some(1_048_576);
    let state = OptionsState::new(&model.settings, OptionsTab::Models);
    let harness = Harness::builder().with_size([960.0, 680.0]).build_ui_state(
        |ui, (model, state)| {
            let palette = crate::theme::Palette::for_model(model);
            model_rows(ui, model, state, &palette);
        },
        (model, state),
    );
    harness.get_by_label("Provider listed 1048576 tokens (the listing has no date)");
    assert!(
        harness
            .query_by_label("Recorded provider cap: 1048576 tokens")
            .is_none(),
        "a cap equal to the listing is one fact, not two"
    );

    // No evidence at all: the default fixture has neither a listing nor a cap, and the row adds
    // no sentence it cannot support.
    let Fixture {
        _profile,
        mut model,
        ..
    } = fixture();
    model.strings = Box::new(crate::i18n::TranslatorStrings::discover(&locale_dir, "en"));
    let state = OptionsState::new(&model.settings, OptionsTab::Models);
    let harness = Harness::builder().with_size([960.0, 680.0]).build_ui_state(
        |ui, (model, state)| {
            let palette = crate::theme::Palette::for_model(model);
            model_rows(ui, model, state, &palette);
        },
        (model, state),
    );
    assert!(
        harness
            .query_by_label("Provider listed 1048576 tokens (the listing has no date)")
            .is_none()
    );
}

#[test]
fn a_capability_check_is_recorded_against_the_entry_it_checked() {
    // The dialog's Check button measures one binding. The result is evidence for the catalogue,
    // attached only to the entry whose connection and provider model the binding names.
    let Fixture {
        _profile,
        mut model,
        ..
    } = fixture();
    let binding = GenerationBinding::new(
        Some("local"),
        "Ollama",
        "http://127.0.0.1:11434",
        "qwen3:8b",
    )
    .unwrap();
    let capabilities = GenerationCapabilities {
        architecture_context: NonZeroU64::new(32_768),
        effective_context: Some(ContextCapacity {
            tokens: NonZeroU64::new(4_096).unwrap(),
            source: ContextSource::ProviderReported,
        }),
        max_generated: NonZeroU64::new(2_048),
        ..GenerationCapabilities::default()
    };
    assert!(model.record_generation_probe(&binding, &capabilities, 1_766_000_900));
    assert_eq!(
        model.settings.agent.model_catalog.models[0].probed,
        Some(ProbedCapacity {
            architecture_context: Some(32_768),
            effective_context: Some(4_096),
            max_generated: Some(2_048),
            probed_at: 1_766_000_900,
        })
    );
    assert!(
        model.settings_dirty,
        "recorded evidence is saved with settings"
    );

    // A different connection is a different peer, even when it publishes the same model name.
    let elsewhere = GenerationBinding::new(
        Some("elsewhere"),
        "Ollama",
        "http://127.0.0.1:11434",
        "qwen3:8b",
    )
    .unwrap();
    assert!(!model.record_generation_probe(&elsewhere, &capabilities, 1_766_000_901));
    assert_eq!(
        model.settings.agent.model_catalog.models[0]
            .probed
            .as_ref()
            .map(|probed| probed.probed_at),
        Some(1_766_000_900),
        "the checked entry keeps its own date"
    );

    // A direct binding has no catalogue connection id; the endpoint still identifies the peer.
    let direct =
        GenerationBinding::new(None, "Ollama", "http://127.0.0.1:11434", "qwen3:8b").unwrap();
    assert!(model.record_generation_probe(&direct, &capabilities, 1_766_000_902));
    assert_eq!(
        model.settings.agent.model_catalog.models[0]
            .probed
            .as_ref()
            .map(|probed| probed.probed_at),
        Some(1_766_000_902)
    );
}

#[test]
fn the_catalogue_shows_what_an_explicit_check_measured() {
    // The architecture maximum exists only after a check; the catalogue must show it with the
    // date and must not turn an all-unknown answer into "never checked".
    let Fixture {
        _profile,
        mut model,
        ..
    } = fixture();
    let locale_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
    model.strings = Box::new(crate::i18n::TranslatorStrings::discover(&locale_dir, "en"));
    let at = 1_766_000_900;
    model.settings.agent.model_catalog.models[0].probed = Some(ProbedCapacity {
        architecture_context: Some(32_768),
        effective_context: Some(4_096),
        max_generated: Some(2_048),
        probed_at: at,
    });
    let state = OptionsState::new(&model.settings, OptionsTab::Models);
    let harness = Harness::builder().with_size([960.0, 680.0]).build_ui_state(
        |ui, (model, state)| {
            let palette = crate::theme::Palette::for_model(model);
            model_rows(ui, model, state, &palette);
        },
        (model, state),
    );
    let measured = format!(
        "Checked {}: architecture maximum 32768 tokens · measured window 4096 tokens · provider output cap 2048 tokens",
        date_text(at)
    );
    harness.get_by_label(&measured);

    let Fixture {
        _profile,
        mut model,
        ..
    } = fixture();
    model.strings = Box::new(crate::i18n::TranslatorStrings::discover(&locale_dir, "en"));
    model.settings.agent.model_catalog.models[0].probed = Some(ProbedCapacity {
        probed_at: at,
        ..ProbedCapacity::default()
    });
    let state = OptionsState::new(&model.settings, OptionsTab::Models);
    let harness = Harness::builder().with_size([960.0, 680.0]).build_ui_state(
        |ui, (model, state)| {
            let palette = crate::theme::Palette::for_model(model);
            model_rows(ui, model, state, &palette);
        },
        (model, state),
    );
    harness.get_by_label(&format!("Checked {}: nothing was reported", date_text(at)));
}

/// Render one configuration page, returning what the page asked the application to do.
///
/// The harness owns the model while it runs, so the fixture is rebuilt around it afterwards.
fn render(model: Model, tab: OptionsTab) -> (Model, DialogAction, bool) {
    render_with(model, tab, true)
}

#[test]
fn settings_resize_both_ways_and_keep_the_draft_and_footer() {
    let Fixture {
        _profile,
        mut model,
        ..
    } = fixture();
    model.open_options_on(OptionsTab::Display);
    let Dialog::Options(options) = model.dialogs.last_mut().unwrap() else {
        panic!("settings dialog expected");
    };
    let original = model.settings.display.show_hidden;
    options.draft.display.show_hidden = !original;

    let mut harness = Harness::builder()
        .with_size([1440.0, 1000.0])
        .build_ui_state(
            |ui, model| {
                show(ui.ctx(), model);
            },
            model,
        );
    harness.run();
    let bounds = |harness: &Harness<'_, Model>| {
        harness
            .ctx
            .memory(|memory| memory.area_rect(egui::Id::unique("settings_options")))
            .unwrap()
    };
    let resize = |harness: &mut Harness<'_, Model>, shift: f32| {
        let rect = bounds(harness);
        let from = egui::pos2(rect.right() - 1.0, rect.center().y);
        let to = from + egui::vec2(shift, 0.0);
        harness.hover_at(from);
        harness.step();
        harness.drag_at(from);
        harness.step();
        harness.hover_at(to);
        harness.step();
        harness.drop_at(to);
        harness.run();
    };
    let initial = bounds(&harness);
    resize(&mut harness, 140.0);
    let grown = bounds(&harness);
    assert!(
        grown.width() > initial.width() + 100.0,
        "{initial:?} -> {grown:?}"
    );
    resize(&mut harness, -360.0);
    let shrunk = bounds(&harness);
    assert!(
        shrunk.width() < initial.width() - 100.0,
        "{initial:?} -> {shrunk:?}"
    );

    harness.set_size(egui::vec2(680.0, 540.0));
    harness.run();
    let recovered = bounds(&harness);
    assert!(
        recovered.right() <= 680.0 && recovered.bottom() <= 540.0,
        "{recovered:?}"
    );
    harness.get_by_label(&harness.state().t("dialog.config.ok"));
    harness.get_by_label(&harness.state().t("dialog.config.cancel"));
    let Dialog::Options(options) = harness.state().dialogs.last().unwrap() else {
        panic!("settings dialog expected");
    };
    assert_eq!(options.draft.display.show_hidden, !original);
    assert_eq!(harness.state().settings.display.show_hidden, original);
}

/// The same, with the accessibility check optionally off.
///
/// The check stays **on** for the Models and Routing page — the surface the owner's report was about,
/// and whose unlabelled combo boxes this slice named. Other settings pages still contain widgets that
/// egui_kittest reports as unnamed (the theme chooser and a text field among them); that is a real
/// accessibility gap, recorded in the status as its own piece of work, and it is not what these fixtures
/// are measuring.
fn render_with(
    model: Model,
    tab: OptionsTab,
    check_accessibility: bool,
) -> (Model, DialogAction, bool) {
    let released = Arc::new(AtomicBool::new(true));
    let state = OptionsState::new(&model.settings, tab);
    let mut harness = Harness::builder()
        .with_size([1100.0, 800.0])
        .with_accessibility_check(check_accessibility)
        .build_ui_state(
            |ui, (model, state, action): &mut (Model, OptionsState, DialogAction)| {
                let keys = SettingsKeys {
                    enter: false,
                    escape: false,
                    popup: false,
                };
                let outcome = options(ui, model, state, keys);
                if outcome != DialogAction::None {
                    *action = outcome;
                }
            },
            (model, state, DialogAction::None),
        );
    harness.run();
    let (model, _, action) = harness.into_state();
    (model, action, released.load(Ordering::SeqCst))
}

#[test]
fn the_models_and_routing_page_renders_while_a_model_is_answering() {
    let mut fixture = fixture();
    fixture.start_answering();
    // The watchdog: a build that waits for the ledger hangs here, so the provider is released after a
    // bounded wait and the assertion below reports the regression instead of the test hanging.
    let released = fixture.released.clone();
    let release = fixture.release.clone();
    let watchdog = std::thread::spawn(move || {
        let deadline = Instant::now() + RELEASE_AFTER;
        while Instant::now() < deadline {
            if released.load(Ordering::SeqCst) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = release.send(());
    });
    let (model, _action, _) = render(fixture.model, OptionsTab::Models);
    fixture.model = model;
    assert!(
        !fixture.released.load(Ordering::SeqCst),
        "the configuration page waited for the model instead of rendering"
    );
    fixture.release();
    let _ = watchdog.join();
    fixture.settle();
    assert!(
        fixture
            .model
            .chat_session
            .lines
            .iter()
            .any(|line| line.text.contains("answer after the wait")),
        "the answer still arrived afterwards"
    );
}

#[test]
fn every_configuration_tab_renders_while_a_model_is_answering() {
    let mut fixture = fixture();
    fixture.start_answering();
    for tab in OptionsTab::all() {
        let (model, _action, _) = render_with(fixture.model, tab, tab == OptionsTab::Models);
        fixture.model = model;
        assert!(
            !fixture.released.load(Ordering::SeqCst),
            "the {} page waited for the model",
            tab.key()
        );
    }
    fixture.release();
    fixture.settle();
}

/// How long the page takes to render while a request is blocked inside its provider.
///
/// The number is a headless measurement of the affected path, and it is printed rather than asserted so
/// it can be quoted honestly: it says nothing about a real desktop, where the window manager's own
/// latency is part of the answer.
#[test]
fn measure_the_configuration_page_while_a_model_is_answering() {
    let mut fixture = fixture();
    fixture.start_answering();
    let started = Instant::now();
    let (model, _action, _) = render(fixture.model, OptionsTab::Models);
    let elapsed = started.elapsed();
    fixture.model = model;
    println!("models page rendered in {elapsed:?} while a provider was blocked");
    assert!(
        !fixture.released.load(Ordering::SeqCst),
        "the measurement is only meaningful while the provider is still blocked"
    );
    fixture.release();
    fixture.settle();
}

#[test]
fn the_stop_control_works_while_the_configuration_page_is_open() {
    let mut fixture = fixture();
    fixture.start_answering();
    let (model, _action, _) = render(fixture.model, OptionsTab::Models);
    fixture.model = model;
    // Stop is a chat control; it must work with the settings page up and the provider blocked.
    assert_eq!(
        fixture.model.chat_stop(),
        crate::model::CommandOutcome::Ok,
        "stop must not wait for the provider"
    );
    assert!(!fixture.model.chat_is_running(), "the answer was stopped");
    fixture.release();
    fixture.settle();
}

#[test]
fn streaming_events_keep_arriving_while_the_configuration_page_is_open() {
    let mut fixture = fixture();
    fixture.start_answering();
    // Render the page *while* the provider is blocked, then let the answer finish: the round must
    // complete, which is only possible if the chat job was never dropped or stalled by the render.
    let (model, _action, _) = render(fixture.model, OptionsTab::Models);
    fixture.model = model;
    fixture.release();
    fixture.settle();
    assert!(
        !fixture.model.chat_is_running(),
        "the round finished after the page was rendered"
    );
    assert!(
        fixture
            .model
            .chat_session
            .lines
            .iter()
            .any(|line| line.text.contains("answer after the wait")),
        "the streamed answer reached the transcript"
    );
    assert!(
        fixture
            .model
            .chat_session
            .last_receipt
            .as_ref()
            .is_some_and(|receipt| receipt.model_id == "local-model"),
        "and accounting settled for the model that answered"
    );
}

#[test]
fn the_configuration_page_does_not_wait_for_a_busy_ledger() {
    // A worker is inside its own accounting: between admission and settlement the ledger *is* held for
    // a moment. The page must render anyway, and it must say that the quota-dependent part of the
    // preview is unavailable rather than computing it from an empty ledger.
    let mut fixture = fixture();
    let shared = fixture
        .model
        .quota_ledger()
        .expect("routing is enabled")
        .expect("a ledger exists");
    let (holding_tx, holding) = channel();
    let (release_tx, release_rx) = channel();
    let holder = std::thread::spawn(move || {
        let guard = shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = holding_tx.send(());
        let timed_out = release_rx.recv_timeout(RELEASE_AFTER).is_err();
        drop(guard);
        timed_out
    });
    holding
        .recv_timeout(Duration::from_secs(10))
        .expect("the fixture can hold the ledger");

    let started = Instant::now();
    let (model, _action, _) = render(fixture.model, OptionsTab::Models);
    let elapsed = started.elapsed();
    fixture.model = model;

    assert!(
        elapsed < Duration::from_secs(2),
        "the page waited {elapsed:?} for a busy ledger"
    );
    let _ = release_tx.send(());
    let timed_out = holder.join().expect("the holder finished");
    assert!(
        !timed_out,
        "the page did not finish while the ledger was held"
    );
}

#[test]
fn the_ledger_is_readable_while_a_model_is_answering() {
    let mut fixture = fixture();
    // Load the ledger the way the application does before anything is dispatched.
    let shared = fixture
        .model
        .quota_ledger()
        .expect("routing is enabled")
        .expect("a ledger exists");
    fixture.start_answering();
    // The reservation taken for the running request must be visible, and readable without waiting.
    let guard = shared
        .try_lock()
        .expect("the ledger is not held while the provider is generating");
    assert!(
        !guard.outstanding().is_empty(),
        "the running request's reservation is visible while it runs"
    );
    drop(guard);
    fixture.release();
    fixture.settle();
    let guard = shared.try_lock().expect("readable after settlement");
    assert!(
        guard.outstanding().is_empty(),
        "and settled once the answer arrived"
    );
}

#[test]
fn provider_key_storage_labels_are_localized_and_never_show_key_material() {
    let locale_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
    let cases = [
        (
            "en",
            "Key stored",
            "No key stored",
            "Wallet locked",
            "Wallet unavailable",
        ),
        (
            "cs",
            "Klíč uložen",
            "Klíč není uložen",
            "Peněženka je uzamčena",
            "Peněženka není dostupná",
        ),
        (
            "ar",
            "المفتاح محفوظ",
            "لا يوجد مفتاح محفوظ",
            "المحفظة مقفلة",
            "المحفظة غير متاحة",
        ),
    ];
    for (language, stored_label, missing_label, locked_label, unavailable_label) in cases {
        for state in ["missing", "stored", "locked", "unavailable"] {
            let profile = tempfile::tempdir().unwrap();
            let mut settings = Settings::default();
            settings.agent.model_catalog = ModelCatalog {
                connections: vec![ProviderConnection {
                    id: "work".into(),
                    kind: ProviderKind::DeepSeek,
                    base_url: "https://api.deepseek.com".into(),
                    ..ProviderConnection::default()
                }],
                ..ModelCatalog::default()
            };
            let mut model = Model::for_test(
                settings,
                Location::local(profile.path()),
                Location::local(profile.path()),
            );
            model.config_dir_override = Some(profile.path().to_path_buf());
            model.strings = Box::new(crate::i18n::TranslatorStrings::discover(
                &locale_dir,
                language,
            ));
            let connection = model.settings.agent.model_catalog.connections[0].clone();
            let slot = connection.provider_secret_id().unwrap();
            let secret = "sk-ui-secret-987654321";
            use rc_core::secrets::SecretStore;
            match state {
                "stored" => {
                    let mut store = rc_core::secrets::MemoryStore::new();
                    store.set(&slot, secret).unwrap();
                    model.set_secret_store(Box::new(store));
                }
                "locked" => {
                    model.unlock_secrets("passphrase").unwrap();
                    model.secrets.set(&slot, secret).unwrap();
                    model.persist_secrets().unwrap();
                    model.lock_secrets();
                }
                "unavailable" => {
                    struct Failing;
                    impl rc_core::secrets::SecretStore for Failing {
                        fn get(&self, _: &str) -> rc_core::CoreResult<Option<String>> {
                            Err(rc_core::CoreError::Config("wallet unavailable".into()))
                        }
                        fn set(&mut self, _: &str, _: &str) -> rc_core::CoreResult<()> {
                            Err(rc_core::CoreError::Config("wallet unavailable".into()))
                        }
                        fn delete(&mut self, _: &str) -> rc_core::CoreResult<()> {
                            Err(rc_core::CoreError::Config("wallet unavailable".into()))
                        }
                        fn source(&self) -> rc_core::secrets::SecretSource {
                            rc_core::secrets::SecretSource::Missing
                        }
                        fn accounts(&self) -> Vec<String> {
                            Vec::new()
                        }
                    }
                    model.set_secret_store(Box::new(Failing));
                }
                _ => {}
            }
            let options_state = OptionsState::new(&model.settings, OptionsTab::Models);
            let mut harness = Harness::builder()
                .allow_missing_glyphs()
                .with_size([1200.0, 900.0])
                .build_ui_state(
                    |ui, (model, state): &mut (Model, OptionsState)| {
                        let keys = SettingsKeys {
                            enter: false,
                            escape: false,
                            popup: false,
                        };
                        options(ui, model, state, keys);
                    },
                    (model, options_state),
                );
            harness.run();
            let expected = match state {
                "stored" => stored_label,
                "locked" => locked_label,
                "unavailable" => unavailable_label,
                _ => missing_label,
            };
            harness.get_by_label(expected);
            let rendered_model = &harness.state().0;
            assert!(!rendered_model.settings.to_toml().unwrap().contains(secret));
            assert!(!format!("{:?}", rendered_model.provider_key_statuses).contains(secret));
        }
    }
}

#[test]
fn provider_key_status_refreshes_on_wallet_lock_and_unlock_while_settings_are_open() {
    let profile = tempfile::tempdir().unwrap();
    let mut settings = Settings::default();
    settings.agent.model_catalog = ModelCatalog {
        connections: vec![ProviderConnection {
            id: "work".into(),
            kind: ProviderKind::DeepSeek,
            base_url: "https://api.deepseek.com".into(),
            ..ProviderConnection::default()
        }],
        ..ModelCatalog::default()
    };
    let mut model = Model::for_test(
        settings,
        Location::local(profile.path()),
        Location::local(profile.path()),
    );
    model.config_dir_override = Some(profile.path().to_path_buf());
    model.strings = Box::new(crate::i18n::TranslatorStrings::discover(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales"),
        "en",
    ));
    model.unlock_secrets("passphrase").unwrap();
    let connection = model.settings.agent.model_catalog.connections[0].clone();
    assert!(
        model
            .remember_provider_key(&connection, "sk-open-secret")
            .is_ok()
    );
    let options_state = OptionsState::new(&model.settings, OptionsTab::Models);
    let mut harness = Harness::builder()
        .allow_missing_glyphs()
        .with_size([1200.0, 900.0])
        .build_ui_state(
            |ui, (model, state): &mut (Model, OptionsState)| {
                let keys = SettingsKeys {
                    enter: false,
                    escape: false,
                    popup: false,
                };
                options(ui, model, state, keys);
            },
            (model, options_state),
        );
    harness.run();
    harness.get_by_label("Key stored");
    harness.state_mut().0.lock_secrets();
    harness.run();
    harness.get_by_label("Wallet locked");
    harness
        .state_mut()
        .0
        .unlock_existing_secrets("passphrase")
        .unwrap();
    harness.run();
    harness.get_by_label("Key stored");
    assert!(!format!("{:?}", harness.state().0.provider_key_statuses).contains("sk-open-secret"));
}
