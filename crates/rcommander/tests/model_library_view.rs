//! The Model Library: its vocabulary, its write paths, and the promise that opening it does nothing.
//!
//! The headless contract has its own fixtures in `rc_runtime`. What is checked here is the *application*
//! side — that every stable code the view can draw has words in every pack, that the panel and window
//! hosts exist for both sides, that the actions write what they claim through the existing setters, and
//! that opening or closing the view never starts a provider and never sets inference running.

use rc_core::config::Settings;
use rc_core::location::Location;
use rc_core::model_catalog::{Capability, ModelCatalog, ModelProfile};
use rc_core::providers::{ProviderConnection, ProviderKind};
use rc_runtime::model_library;
use rcommander::model::{CommandOutcome, Model, Side};

const NOON: i64 = 1_795_780_800;

/// A model whose catalogue holds one local engine with two models: one usable, one switched off.
fn model_with_catalogue(dir: &std::path::Path) -> Model {
    let mut settings = Settings::default();
    settings.agent.model_catalog = ModelCatalog {
        connections: vec![ProviderConnection::new("engine", "http://127.0.0.1:11434")],
        models: vec![
            ModelProfile {
                id: "qwen3:8b".into(),
                connection_id: "engine".into(),
                model_id: "qwen3:8b".into(),
                enabled: true,
                context_tokens: Some(32_768),
                price_class: Some(1),
                capabilities: [Capability::Text, Capability::Coding].into_iter().collect(),
                observed: Some(rc_core::model_catalog::ObservedMetadata {
                    observed_at: NOON,
                    capabilities: [Capability::Text, Capability::Coding].into_iter().collect(),
                    unmapped: Default::default(),
                    parameters: Some("8.2B".into()),
                    size_bytes: Some(4_900_000_000),
                    digest: None,
                    context_tokens: None,
                }),
                ..ModelProfile::default()
            },
            ModelProfile {
                id: "off:4b".into(),
                connection_id: "engine".into(),
                model_id: "off:4b".into(),
                enabled: false,
                context_tokens: Some(8_192),
                capabilities: [Capability::Text].into_iter().collect(),
                ..ModelProfile::default()
            },
        ],
        ..ModelCatalog::default()
    };
    let mut model = Model::for_test(settings, Location::local(dir), Location::local(dir));
    model.config_dir_override = Some(dir.to_path_buf());
    model
}

/// Every stable code the library can put on screen.
fn codes() -> Vec<&'static str> {
    let mut codes: Vec<&'static str> = vec![
        "library.title",
        "library.subtitle",
        "library.summary",
        "library.empty",
        "library.empty.hint",
        "library.empty_filter",
        "library.sort",
        "library.show_details",
        "library.show_details.hint",
        "library.memory.known",
        "library.memory.total_only",
        "library.memory.unknown",
        "library.purposes",
        "library.purposes.more",
        "library.purposes.none",
        "library.locality.confirmed",
        "library.detail.origin",
        "library.detail.capabilities",
        "library.detail.unverified",
        "library.detail.context",
        "library.detail.reasoning",
        "library.detail.performance",
        "library.detail.need",
        "library.detail.fit",
        "library.detail.parameters",
        "library.detail.listed",
        "library.detail.operations",
        "library.status.enabled",
        "library.status.disabled",
        "library.status.chat",
        "library.pane.menu",
        "library.window.menu",
        "library.pane.opened",
        "library.pane.closed",
        "library.window.opened",
    ];
    for section in [
        model_library::Section::Ready,
        model_library::Section::NeedsStart,
        model_library::Section::NeedsHelp,
        model_library::Section::SwitchedOff,
        model_library::Section::NotInstalled,
    ] {
        codes.push(section.label_key());
        codes.push(section.hint_key());
    }
    for availability in [
        model_library::Availability::Ready,
        model_library::Availability::StartableAuthorized,
        model_library::Availability::StartableWithReview,
        model_library::Availability::NeedsCredential,
        model_library::Availability::ModelDisabled,
        model_library::Availability::ProviderDisabled,
        model_library::Availability::ProviderForeign,
        model_library::Availability::OverMemory {
            needed_bytes: 1,
            available_bytes: 0,
        },
        model_library::Availability::NotInstallable,
        model_library::Availability::Unknown,
    ] {
        codes.push(availability.label_key());
    }
    for origin in [
        model_library::Origin::Installed,
        model_library::Origin::Configured,
        model_library::Origin::Downloadable,
    ] {
        codes.push(origin.label_key());
    }
    for repair in [
        model_library::Repair::Discover,
        model_library::Repair::StartProvider,
        model_library::Repair::AddCredential,
        model_library::Repair::EnableModel,
        model_library::Repair::EnableProvider,
        model_library::Repair::OpenProviders,
    ] {
        codes.push(repair.label_key());
    }
    for action in [
        model_library::Action::ToggleEnabled,
        model_library::Action::UseForChat,
        model_library::Action::Discover,
        model_library::Action::StartProvider,
        model_library::Action::OpenProviders,
        model_library::Action::AssignAutomatically,
    ] {
        codes.push(action.label_key());
    }
    for state in [
        model_library::CapabilityState::Verified,
        model_library::CapabilityState::Declared,
        model_library::CapabilityState::Unknown,
    ] {
        codes.push(state.label_key());
    }
    for reasoning in [
        model_library::ReasoningFact::Documented,
        model_library::ReasoningFact::Configured,
        model_library::ReasoningFact::Unknown,
    ] {
        codes.push(reasoning.label_key());
    }
    for performance in [
        model_library::PerformanceFact::Measured {
            output_tokens_per_second: 10,
        },
        model_library::PerformanceFact::Unknown,
    ] {
        codes.push(performance.label_key());
    }
    for basis in [
        rc_core::hardware::NeedBasis::ReportedSizeAndContext,
        rc_core::hardware::NeedBasis::ReportedSizeOnly,
        rc_core::hardware::NeedBasis::Nothing,
    ] {
        codes.push(basis.code());
    }
    for fit in [
        rc_core::hardware::Fit::Fits,
        rc_core::hardware::Fit::Unknown,
        rc_core::hardware::Fit::Exceeds {
            needed_bytes: 1,
            available_bytes: 0,
        },
    ] {
        codes.push(fit.code());
    }
    for filter in [
        model_library::Filter::All,
        model_library::Filter::Ready,
        model_library::Filter::SwitchedOff,
    ] {
        codes.push(filter.label_key());
    }
    for sort in [
        model_library::Sort::Group,
        model_library::Sort::Name,
        model_library::Sort::Context,
        model_library::Sort::Size,
        model_library::Sort::Locality,
    ] {
        codes.push(sort.label_key());
    }
    // Every capability name and every locality answer and source the rows can carry.
    let mut capabilities = [
        Capability::Text,
        Capability::Coding,
        Capability::Reasoning,
        Capability::Translation,
        Capability::ToolCalling,
        Capability::ImageInput,
        Capability::ImageOutput,
        Capability::AudioInput,
        Capability::AudioOutput,
        Capability::Embeddings,
        Capability::StructuredOutput,
    ];
    capabilities.sort();
    for capability in capabilities {
        codes.push(
            model_library::CapabilityFact {
                capability,
                state: model_library::CapabilityState::Verified,
            }
            .label_key(),
        );
    }
    for locality in [
        rc_core::locality::Locality::OnDevice,
        rc_core::locality::Locality::LocalNetwork,
        rc_core::locality::Locality::Remote,
        rc_core::locality::Locality::Unknown,
    ] {
        codes.push(locality.label_key());
        codes.push(locality.explanation_key());
    }
    for source in [
        rc_core::locality::LocalitySource::HostedProvider,
        rc_core::locality::LocalitySource::CloudModel,
        rc_core::locality::LocalitySource::VerifiedLocalWeights,
        rc_core::locality::LocalitySource::WeightsElsewhere,
        rc_core::locality::LocalitySource::LoopbackEndpoint,
        rc_core::locality::LocalitySource::PrivateNetworkEndpoint,
        rc_core::locality::LocalitySource::RemoteEndpoint,
        rc_core::locality::LocalitySource::OwnerStatement,
        rc_core::locality::LocalitySource::ReviewedDisclosure,
        rc_core::locality::LocalitySource::Undetermined,
    ] {
        codes.push(source.label_key());
    }
    codes.push("library.state.ready");
    codes.push("library.state.needs_start");
    codes.push("library.state.needs_help");
    codes.push("library.state.off");
    codes.sort_unstable();
    codes.dedup();
    codes
}

#[test]
fn every_library_code_has_words_in_every_language_pack() {
    let locales = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../locales");
    let packs = rc_i18n::Translator::load_dir(&locales).expect("the shipped packs load");
    for code in ["en", "cs", "ar"] {
        let pack = packs
            .iter()
            .find(|pack| pack.code() == code)
            .unwrap_or_else(|| panic!("the {code} pack is shipped"));
        for key in codes() {
            let text = pack.get(key).unwrap_or_else(|| {
                panic!("the {code} pack is missing {key}: an untranslated key reaches the user as itself")
            });
            assert!(!text.trim().is_empty(), "{code}: {key} is empty");
        }
    }
}

#[test]
fn the_view_can_be_shown_on_both_sides_and_in_its_own_window() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with_catalogue(dir.path());
    for side in [Side::Left, Side::Right] {
        assert!(!model.panel_shows_library(side));
        assert_eq!(model.set_panel_library(side, true), CommandOutcome::Ok);
        assert!(model.panel_shows_library(side));
        assert_eq!(
            model.focus, side,
            "the pane the owner asked for takes focus"
        );
        assert_eq!(model.set_panel_library(side, true), CommandOutcome::None);
        assert_eq!(model.set_panel_library(side, false), CommandOutcome::Ok);
        assert!(!model.panel_shows_library(side));
    }
    assert!(!model.any_panel_shows_library());
    // The commands are the same entry points the menu, a shortcut and a future frontend use.
    assert_eq!(model.open_library_beside_files(), CommandOutcome::Ok);
    assert!(model.any_panel_shows_library());
    assert_eq!(model.execute("cm_LibraryFiles"), CommandOutcome::Ok);
    assert!(!model.any_panel_shows_library());
    assert_eq!(model.execute("cm_LibraryWindow"), CommandOutcome::Ok);
    assert!(model.show_library_window);
    // The window and the panels are independent, as for every other management view.
    assert_eq!(model.execute("cm_LibraryPane"), CommandOutcome::Ok);
    assert!(model.any_panel_shows_library());
    assert!(model.show_library_window);
}

#[test]
fn the_library_surface_never_shares_a_panel_with_another_surface() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with_catalogue(dir.path());
    model.set_panel_providers(Side::Left, true);
    assert!(model.panel_shows_providers(Side::Left));
    model.set_panel_library(Side::Left, true);
    assert!(model.panel_shows_library(Side::Left));
    assert!(!model.panel_shows_providers(Side::Left));
    // And the other way round, including the chat.
    model.set_panel_chat(Side::Left, true);
    assert!(model.panel_shows_chat(Side::Left));
    assert!(!model.panel_shows_library(Side::Left));
    model.set_panel_library(Side::Left, true);
    assert!(!model.panel_shows_chat(Side::Left));
}

#[test]
fn opening_the_library_starts_nothing_and_lists_what_is_configured() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with_catalogue(dir.path());
    // Nothing is running, nothing has been probed and no provider job exists.
    assert!(model.service_phase().is_none());
    assert!(!model.service_is_running());
    let library = model.model_library();
    assert!(
        model.service_phase().is_none(),
        "reading the library is not work"
    );
    assert!(!model.service_is_running());
    assert_eq!(library.rows.len(), 2);
    let ready = library
        .rows
        .iter()
        .find(|row| row.model_id == "qwen3:8b")
        .expect("the installed model");
    assert_eq!(ready.origin, model_library::Origin::Installed);
    assert!(ready.is_ready());
    let off = library
        .rows
        .iter()
        .find(|row| row.model_id == "off:4b")
        .expect("the disabled model");
    assert_eq!(off.availability, model_library::Availability::ModelDisabled);
    // Opening both hosts changes no configuration at all.
    let before = model.settings.agent.model_catalog.clone();
    model.open_library_beside_files();
    model.open_library_window();
    assert_eq!(model.settings.agent.model_catalog, before);
    assert!(!model.settings_dirty, "looking is not configuring");
}

#[test]
fn switching_a_model_on_and_off_goes_through_the_validating_setter() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with_catalogue(dir.path());
    assert_eq!(
        model.library_set_enabled("off:4b", true),
        CommandOutcome::Ok
    );
    assert!(
        model
            .settings
            .agent
            .model_catalog
            .models
            .iter()
            .find(|m| m.id == "off:4b")
            .expect("the model")
            .enabled
    );
    assert!(model.settings_dirty);
    // An unknown id is refused rather than silently ignored.
    assert!(matches!(
        model.library_set_enabled("nope:1b", true),
        CommandOutcome::Failed(_)
    ));
    // And switching it back off is the same operation.
    assert_eq!(
        model.library_set_enabled("off:4b", false),
        CommandOutcome::Ok
    );
    assert!(!model.library_rows(&model.model_library()).is_empty());
}

#[test]
fn using_a_model_for_chat_writes_the_chat_route_and_keeps_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with_catalogue(dir.path());
    // An existing chat route keeps its other models, behind the one just chosen.
    model.settings.agent.model_catalog.routes = vec![rc_core::model_catalog::RoutingPreference {
        task: "chat".into(),
        model_ids: vec!["off:4b".into()],
        ..rc_core::model_catalog::RoutingPreference::default()
    }];
    assert_eq!(model.library_use_for_chat("qwen3:8b"), CommandOutcome::Ok);
    let route = model
        .settings
        .agent
        .model_catalog
        .routes
        .iter()
        .find(|route| route.task == "chat")
        .expect("the chat route");
    assert_eq!(
        route.model_ids,
        vec!["qwen3:8b".to_string(), "off:4b".to_string()]
    );
    assert!(model.settings_dirty);
    // With no route at all, one is created rather than the choice being dropped.
    model.settings.agent.model_catalog.routes.clear();
    assert_eq!(model.library_use_for_chat("off:4b"), CommandOutcome::Ok);
    assert!(
        model
            .settings
            .agent
            .model_catalog
            .routes
            .iter()
            .any(|route| route.task == "chat" && route.model_ids == vec!["off:4b".to_string()])
    );
}

#[test]
fn the_filters_and_the_order_belong_to_looking_rather_than_to_the_configuration() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with_catalogue(dir.path());
    let before = model.settings.agent.model_catalog.clone();
    model.set_library_filter(model_library::Filter::Ready);
    model.set_library_sort(model_library::Sort::Name);
    model.set_library_show_advanced(true);
    assert_eq!(model.library_filter, model_library::Filter::Ready);
    assert_eq!(model.library_sort, model_library::Sort::Name);
    assert!(model.library_show_advanced);
    assert_eq!(
        model.settings.agent.model_catalog, before,
        "a filter is not a setting"
    );
    assert!(!model.settings_dirty);
    let library = model.model_library();
    let rows = model.library_rows(&library);
    assert!(rows.iter().all(|row| row.is_ready()));
    assert_eq!(rows.len(), 1);
}

#[test]
fn a_hosted_provider_without_a_credential_names_the_repair_instead_of_failing() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with_catalogue(dir.path());
    model.settings.agent.model_catalog = ModelCatalog {
        connections: vec![ProviderConnection {
            id: "cloud".into(),
            kind: ProviderKind::DeepSeek,
            base_url: "https://api.deepseek.test".into(),
            ..ProviderConnection::default()
        }],
        models: vec![ModelProfile {
            id: "hosted:flash".into(),
            connection_id: "cloud".into(),
            model_id: "deepseek-flash".into(),
            enabled: true,
            capabilities: [Capability::Text].into_iter().collect(),
            ..ModelProfile::default()
        }],
        ..ModelCatalog::default()
    };
    let library = model.model_library();
    let row = &library.rows[0];
    assert_eq!(
        row.availability,
        model_library::Availability::NeedsCredential
    );
    assert_eq!(row.repair, Some(model_library::Repair::AddCredential));
    // The repair opens the page where a credential is stored; it does not use one.
    assert_eq!(
        model.library_repair(model_library::Repair::AddCredential, "cloud"),
        CommandOutcome::Ok
    );
}
