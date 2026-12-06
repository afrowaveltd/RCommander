//! The reviewed automatic assignment: its vocabulary and its write path.
//!
//! Two things are checked here. Every stable code the headless contract can produce has words in each
//! language pack — a code with no translation renders as the raw key, which is how a label like
//! `assignment.reason.cost` ends up in front of a user. And the application's write path does exactly
//! what the review promises: only confirmed responsibilities become routes, a lock is never overwritten,
//! and a discarded proposal leaves the catalogue untouched.

use rc_core::config::Settings;
use rc_core::location::Location;
use rc_core::model_assignment::{Exclusion, QualitySource, Responsibility, Uncertainty};
use rc_core::model_catalog::{Capability, ModelCatalog, ModelProfile, RoutingPreference};
use rc_core::providers::ProviderConnection;

/// Every stable code the assignment contract can put on screen.
fn codes() -> Vec<&'static str> {
    // Only the *label* keys need translating: `code()` is the route task identifier, which is stored as
    // written and shown monospace, exactly like a route the owner typed by hand.
    let mut codes: Vec<&'static str> = Responsibility::ALL
        .into_iter()
        .map(|role| role.label_key())
        .collect();
    for uncertainty in [
        Uncertainty::Quality,
        Uncertainty::Price,
        Uncertainty::Capacity,
        Uncertainty::Performance,
        Uncertainty::Memory,
        Uncertainty::Reachability,
        Uncertainty::Quota,
        Uncertainty::Reliability,
        Uncertainty::Reasoning,
    ] {
        codes.push(uncertainty.code());
    }
    for exclusion in [
        Exclusion::Disabled,
        Exclusion::PrivateMaterial,
        Exclusion::MissingCapability(Capability::ImageInput),
        Exclusion::Unreachable,
        Exclusion::NotStartable,
        Exclusion::NotOnDevice {
            locality: rc_core::locality::Locality::Remote,
        },
        Exclusion::QuotaShort {
            remaining: 0,
            needed: 1,
        },
        Exclusion::ContextTooSmall {
            capacity: 1,
            needed: 2,
        },
        Exclusion::OutputTooSmall {
            capacity: 1,
            needed: 2,
        },
        Exclusion::TooExpensive {
            price_class: 5,
            limit: 1,
        },
        Exclusion::InsufficientMemory {
            needed_bytes: 1,
            available_bytes: 0,
        },
    ] {
        codes.push(exclusion.code());
    }
    codes.extend([
        QualitySource::Benchmark.code(),
        QualitySource::PracticalExperience.code(),
    ]);
    // The reason codes are produced in the contract rather than derived from an enum, so they are
    // listed here: a new one that nobody translates fails this test instead of reaching a user.
    codes.extend([
        "assignment.reason.verified_capability",
        "assignment.reason.declared_capability",
        "assignment.reason.context",
        "assignment.reason.measured_rate",
        "assignment.reason.cost",
        "assignment.reason.on_device",
        "assignment.reason.reasoning",
        "assignment.reason.specialty",
        "assignment.reason.reliability",
        "assignment.reason.engine_stopped",
        "assignment.reason.needs_review",
        "assignment.reason.memory_fits",
    ]);
    codes.sort();
    codes.dedup();
    codes
}

#[test]
fn every_assignment_code_has_words_in_every_language_pack() {
    let locales = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../locales");
    for code in ["en", "cs", "ar"] {
        let locale = rc_i18n::Translator::load_dir(&locales)
            .expect("the shipped packs load")
            .into_iter()
            .find(|locale| locale.code() == code)
            .unwrap_or_else(|| panic!("the {code} pack is shipped"));
        for key in codes() {
            let text = locale.get(key).unwrap_or_else(|| {
                panic!("the {code} pack is missing {key}: an untranslated key reaches the user as itself")
            });
            assert!(!text.trim().is_empty(), "{code}: {key} is empty");
        }
    }
}

/// A model whose catalogue holds two local models, so a proposal has something to rank.
fn model_with_catalogue(dir: &std::path::Path) -> rcommander::model::Model {
    let mut settings = Settings::default();
    settings.agent.model_catalog = ModelCatalog {
        connections: vec![ProviderConnection::new("engine", "http://127.0.0.1:11434")],
        models: vec![
            ModelProfile {
                id: "large:30b".into(),
                connection_id: "engine".into(),
                model_id: "large:30b".into(),
                enabled: true,
                context_tokens: Some(32_768),
                price_class: Some(3),
                capabilities: [Capability::Text, Capability::Coding].into_iter().collect(),
                ..ModelProfile::default()
            },
            ModelProfile {
                id: "small:4b".into(),
                connection_id: "engine".into(),
                model_id: "small:4b".into(),
                enabled: true,
                context_tokens: Some(8_192),
                price_class: Some(1),
                capabilities: [Capability::Text].into_iter().collect(),
                ..ModelProfile::default()
            },
        ],
        ..ModelCatalog::default()
    };
    let mut model =
        rcommander::model::Model::for_test(settings, Location::local(dir), Location::local(dir));
    model.config_dir_override = Some(dir.to_path_buf());
    model
}

#[test]
fn confirming_writes_only_the_reviewed_responsibilities_and_a_lock_is_never_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with_catalogue(dir.path());
    // The owner locked programming to the larger model earlier.
    model.settings.agent.model_catalog.routes = vec![RoutingPreference {
        task: Responsibility::Programming.code().to_string(),
        model_ids: vec!["large:30b".into()],
        locked: true,
        ..RoutingPreference::default()
    }];
    let before = model.settings.agent.model_catalog.clone();

    let proposal = model.propose_assignments();
    assert_eq!(
        model.settings.agent.model_catalog, before,
        "proposing writes nothing"
    );
    assert!(
        !proposal.assignments.is_empty(),
        "two local models are enough for a proposal"
    );
    // The locked responsibility arrives locked, with the owner's model.
    let programming = proposal
        .assignments
        .iter()
        .find(|assignment| assignment.requirement.responsibility == Responsibility::Programming)
        .expect("programming is proposed");
    assert!(programming.locked);
    assert_eq!(
        programming
            .chosen
            .as_ref()
            .map(|chosen| chosen.model_id.as_str()),
        Some("large:30b")
    );

    // The owner keeps only two rows and discards the rest of the proposal.
    let accepted = vec![Responsibility::Classification, Responsibility::Routine];
    assert_eq!(
        model.accept_assignments(&proposal, &accepted),
        rcommander::model::CommandOutcome::Ok
    );
    let routes = &model.settings.agent.model_catalog.routes;
    for role in &accepted {
        let route = routes
            .iter()
            .find(|route| route.task == role.code())
            .unwrap_or_else(|| panic!("{} was confirmed", role.code()));
        let proposed = proposal
            .assignments
            .iter()
            .find(|assignment| assignment.requirement.responsibility == *role)
            .and_then(|assignment| assignment.chosen.as_ref())
            .map(|chosen| chosen.model_id.clone());
        assert_eq!(route.model_ids.first().cloned(), proposed);
    }
    // A row the owner cleared wrote nothing, and the lock is untouched.
    assert!(
        !routes
            .iter()
            .any(|route| route.task == Responsibility::Summarization.code()),
        "an unchecked row is not written"
    );
    let locked = routes
        .iter()
        .find(|route| route.task == Responsibility::Programming.code())
        .expect("the locked route survives");
    assert!(locked.locked);
    assert_eq!(locked.model_ids, vec!["large:30b".to_string()]);
    assert!(model.settings_dirty, "a confirmed assignment is persisted");
}

#[test]
fn a_discarded_proposal_leaves_the_catalogue_exactly_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with_catalogue(dir.path());
    let before = model.settings.agent.model_catalog.clone();
    // The review is opened and then closed without confirming, which is what cancelling does.
    assert_eq!(
        model.open_assignment_review(),
        rcommander::model::CommandOutcome::Ok
    );
    assert!(model.assignment_review_open());
    let proposal = model
        .assignment_review
        .as_ref()
        .map(|review| review.proposal.clone())
        .expect("a proposal is under review");
    assert!(!proposal.assignments.is_empty());
    model.assignment_review = None;
    assert_eq!(
        model.settings.agent.model_catalog, before,
        "discarding a proposal changes nothing"
    );
    assert!(!model.settings_dirty, "nothing was even marked dirty");
}

#[test]
fn a_row_can_be_moved_to_an_alternative_without_a_second_proposal() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model_with_catalogue(dir.path());
    model.open_assignment_review();
    let mut review = model.assignment_review.take().expect("a review");
    let role = review
        .proposal
        .assignments
        .iter()
        .find(|assignment| !assignment.alternatives.is_empty() && !assignment.locked)
        .map(|assignment| assignment.requirement.responsibility)
        .expect("a row with an alternative");
    let alternative = review
        .proposal
        .assignments
        .iter()
        .find(|assignment| assignment.requirement.responsibility == role)
        .and_then(|assignment| assignment.alternatives.first())
        .map(|selection| selection.model_id.clone())
        .expect("an alternative");
    review.choose(role, &alternative);
    let chosen = review
        .proposal
        .assignments
        .iter()
        .find(|assignment| assignment.requirement.responsibility == role)
        .and_then(|assignment| assignment.chosen.as_ref())
        .map(|selection| selection.model_id.clone());
    assert_eq!(
        chosen,
        Some(alternative.clone()),
        "the row now proposes the alternative first"
    );
    // And the previous choice is still offered, so the change is reversible in the same review.
    let alternatives: Vec<String> = review
        .proposal
        .assignments
        .iter()
        .find(|assignment| assignment.requirement.responsibility == role)
        .map(|assignment| {
            assignment
                .alternatives
                .iter()
                .map(|selection| selection.model_id.clone())
                .collect()
        })
        .unwrap_or_default();
    assert!(!alternatives.contains(&alternative));
    assert!(
        !alternatives.is_empty(),
        "the proposal's own choice remains selectable: {alternatives:?}"
    );
    model.assignment_review = Some(review);
}
