//! The automatic assignment contract, against the cases the owner named.
//!
//! These are headless and offline by design: a proposal is pure data computed from facts the catalogue,
//! a ledger, hardware discovery and measurements actually hold. No provider is dialled, no process is
//! started and no setting is written — the tests assert exactly that, because "select automatically"
//! must not be able to spend money, disclose a file or change a permission.

use rc_core::generation::{ReasoningOptions, ReasoningSetting, Support};
use rc_core::knowledge::Privacy;
use rc_core::locality::{Locality, LocalitySource};
use rc_core::model_assignment::{
    self, Availability, Candidate, Exclusion, LockedChoice, QualitySource, Requirement,
    ResourceFit, Responsibility, TaskQuality, Uncertainty, Verdict,
};
use rc_core::model_catalog::{Capability, ModelCatalog, ModelProfile, RoutingPreference};
use rc_core::providers::ProviderConnection;
use std::collections::BTreeSet;

const NOON: i64 = 1_795_780_800;

/// A catalogue with one connection and the models named beside it.
fn catalogue(connections: Vec<ProviderConnection>, models: Vec<ModelProfile>) -> ModelCatalog {
    ModelCatalog {
        connections,
        models,
        ..ModelCatalog::default()
    }
}

fn connection(id: &str, url: &str) -> ProviderConnection {
    ProviderConnection::new(id, url)
}

fn model(id: &str, connection_id: &str, capabilities: &[Capability]) -> ModelProfile {
    ModelProfile {
        id: id.into(),
        connection_id: connection_id.into(),
        model_id: id.into(),
        enabled: true,
        capabilities: capabilities
            .iter()
            .copied()
            .collect::<BTreeSet<Capability>>(),
        ..ModelProfile::default()
    }
}

/// One small local model: 4k of context, text only, no measurements, no price.
fn small_local(catalog: &ModelCatalog) -> Candidate {
    let profile = catalog.models.first().expect("a model");
    Candidate::from_catalogue(catalog, profile)
        .with_availability(Availability::Ready)
        .with_reachability(Some(true))
        .with_quota(Some(1_000_000))
}

fn assigned(proposal: &model_assignment::Proposal, role: Responsibility) -> Option<String> {
    proposal
        .assignments
        .iter()
        .find(|assignment| assignment.requirement.responsibility == role)
        .and_then(|assignment| assignment.chosen.as_ref())
        .map(|chosen| chosen.model_id.clone())
}

fn unassigned_reasons(
    proposal: &model_assignment::Proposal,
    role: Responsibility,
) -> Vec<Exclusion> {
    proposal
        .unassigned
        .iter()
        .find(|entry| entry.requirement.responsibility == role)
        .map(|entry| entry.reasons.clone())
        .unwrap_or_default()
}

#[test]
fn one_small_local_model_still_gets_a_useful_proposal() {
    // The modest-hardware case: one 4k-context local model and nothing else. It must not be an apology
    // ("no model can do this") where the model genuinely can, and the responsibilities it cannot serve
    // must be named with the reason rather than quietly dropped.
    let catalog = catalogue(
        vec![connection("engine", "http://127.0.0.1:11434")],
        vec![model("tiny:4b", "engine", &[Capability::Text])],
    );
    let profile = &catalog.models[0];
    let mut profile_with_context = profile.clone();
    profile_with_context.context_tokens = Some(4_096);
    let catalog = catalogue(catalog.connections.clone(), vec![profile_with_context]);
    let candidates = vec![small_local(&catalog)];
    let proposal = model_assignment::propose(&candidates, &Responsibility::ALL, &[], NOON);

    // Work that fits a 4k window is assigned — several responsibilities on the one model.
    for role in [Responsibility::Classification, Responsibility::Routine] {
        assert_eq!(
            assigned(&proposal, role).as_deref(),
            Some("tiny:4b"),
            "{role:?} is within this model's reach"
        );
    }
    // Summarising a whole document does not fit a 4k window either, and the proposal says so instead of
    // proposing a model that would fail mid-answer.
    assert!(
        unassigned_reasons(&proposal, Responsibility::Summarization)
            .iter()
            .any(|reason| matches!(reason, Exclusion::ContextTooSmall { .. }))
    );
    // Work that does not fit is reported honestly, with the fact that decided it.
    let reasons = unassigned_reasons(&proposal, Responsibility::DocumentAnalysis);
    assert!(
        reasons
            .iter()
            .any(|reason| matches!(reason, Exclusion::ContextTooSmall { .. })),
        "a 4k window cannot hold a document analysis: {reasons:?}"
    );
    let shared = proposal.shared_models();
    assert_eq!(shared.len(), 1, "one model absorbs the roles it can do");
    assert_eq!(shared[0].0, "tiny:4b");
    assert!(
        shared[0].1 >= 2,
        "several responsibilities share it rather than being left unassigned: {shared:?}"
    );
    // Nothing was invented to make the proposal look better.
    let chosen = proposal
        .assignments
        .iter()
        .find_map(|assignment| assignment.chosen.as_ref())
        .unwrap();
    assert!(
        chosen.uncertainty.contains(&Uncertainty::Quality)
            && chosen.uncertainty.contains(&Uncertainty::Price)
            && chosen
                .reasons
                .iter()
                .all(|reason| reason.code != "assignment.quality.benchmark"),
        "the basis is stated: {:?}",
        chosen.uncertainty
    );
}

#[test]
fn eligibility_is_decided_before_preference_for_every_mandatory_requirement() {
    // One candidate, one hard requirement at a time. A very high suitability score must never revive a
    // candidate the facts exclude: each case below would otherwise win on quality alone.
    let catalog = catalogue(
        vec![
            connection("engine", "http://127.0.0.1:11434"),
            connection("cloud", "https://api.deepseek.test"),
        ],
        vec![
            model(
                "local:30b",
                "engine",
                &[Capability::Text, Capability::Coding],
            ),
            model(
                "hosted:flash",
                "cloud",
                &[Capability::Text, Capability::Coding],
            ),
        ],
    );
    let best = TaskQuality {
        score: 100,
        source: QualitySource::Benchmark,
        basis: "benchmark-v1".into(),
        samples: 5,
    };
    let local = Candidate::from_catalogue(&catalog, &catalog.models[0])
        .with_quality(best.clone())
        .with_quota(Some(10_000_000));
    let hosted = Candidate::from_catalogue(&catalog, &catalog.models[1])
        .with_quality(best)
        .with_quota(Some(10_000_000));

    // Private material: the hosted binding is excluded however good it is.
    let private = Requirement::of(Responsibility::Summarization).private();
    let verdict = model_assignment::eligibility(&hosted, &private);
    assert!(
        matches!(
            verdict,
            Verdict::Excluded(Exclusion::NotOnDevice { .. } | Exclusion::PrivateMaterial)
        ),
        "private material never reaches a hosted binding: {verdict:?}"
    );
    assert!(model_assignment::eligibility(&local, &private).is_eligible());

    // A capability the work needs and the model does not have.
    let mut needs_vision = Requirement::of(Responsibility::Multimodal);
    needs_vision.privacy = Privacy::Public;
    let without_vision =
        Candidate::from_catalogue(&catalog, &catalog.models[0]).with_quality(TaskQuality {
            score: 100,
            source: QualitySource::PracticalExperience,
            basis: "sustained use".into(),
            samples: 12,
        });
    match model_assignment::eligibility(&without_vision, &needs_vision) {
        Verdict::Excluded(Exclusion::MissingCapability(capability)) => {
            assert_eq!(capability, Capability::ImageInput)
        }
        other => panic!("a missing capability is a known no: {other:?}"),
    }

    // Exhausted allowance.
    let exhausted = Candidate::from_catalogue(&catalog, &catalog.models[0]).with_quota(Some(0));
    assert!(matches!(
        model_assignment::eligibility(&exhausted, &Requirement::of(Responsibility::Routine)),
        Verdict::Excluded(Exclusion::QuotaShort { remaining: 0, .. })
    ));

    // A model larger than the machine can hold.
    let too_large =
        Candidate::from_catalogue(&catalog, &catalog.models[0]).with_memory(ResourceFit::Exceeds {
            needed_bytes: 40_000_000_000,
            available_bytes: 8_000_000_000,
        });
    assert!(matches!(
        model_assignment::eligibility(&too_large, &Requirement::of(Responsibility::Routine)),
        Verdict::Excluded(Exclusion::InsufficientMemory { .. })
    ));

    // Nothing can be started and nothing answers.
    let gone = Candidate::from_catalogue(&catalog, &catalog.models[0])
        .with_availability(Availability::Unavailable);
    assert!(matches!(
        model_assignment::eligibility(&gone, &Requirement::of(Responsibility::Routine)),
        Verdict::Excluded(Exclusion::NotStartable)
    ));

    // A price above what the owner allows, and an answer with nowhere to go.
    let mut expensive = Candidate::from_catalogue(&catalog, &catalog.models[1]);
    expensive.price_class = Some(5);
    assert!(matches!(
        model_assignment::eligibility(
            &expensive,
            &Requirement::of(Responsibility::Programming).costing_at_most(2)
        ),
        Verdict::Excluded(Exclusion::TooExpensive { .. })
    ));
    let mut narrow_output = Candidate::from_catalogue(&catalog, &catalog.models[0]);
    narrow_output.max_output_tokens = Some(256);
    assert!(matches!(
        model_assignment::eligibility(&narrow_output, &Requirement::of(Responsibility::Planning)),
        Verdict::Excluded(Exclusion::OutputTooSmall { .. })
    ));
}

#[test]
fn different_local_models_are_matched_to_what_each_can_actually_do() {
    // Two local models with different capabilities: vision goes to the one with vision, and the small
    // cheap one keeps the short judgements rather than losing them to a larger model that has no
    // advantage for the task.
    let mut catalog = catalogue(
        vec![connection("engine", "http://127.0.0.1:11434")],
        vec![
            model("big:30b", "engine", &[Capability::Text, Capability::Coding]),
            model("small:4b", "engine", &[Capability::Text]),
            model(
                "eyes:8b",
                "engine",
                &[Capability::Text, Capability::ImageInput],
            ),
        ],
    );
    for profile in &mut catalog.models {
        // A genuinely larger model costs more and holds more; the role decides which of those matters.
        let (context, price) = match profile.id.as_str() {
            "big:30b" => (32_768, 3),
            "eyes:8b" => (16_384, 2),
            _ => (8_192, 1),
        };
        profile.context_tokens = Some(context);
        profile.price_class = Some(price);
    }
    let candidates: Vec<Candidate> = catalog
        .models
        .iter()
        .map(|profile| {
            Candidate::from_catalogue(&catalog, profile)
                .with_quota(Some(500_000))
                .with_availability(Availability::Ready)
        })
        .collect();
    let proposal = model_assignment::propose(&candidates, &Responsibility::ALL, &[], NOON);

    assert_eq!(
        assigned(&proposal, Responsibility::Multimodal).as_deref(),
        Some("eyes:8b"),
        "only one model can take an image"
    );
    assert_eq!(
        assigned(&proposal, Responsibility::Classification).as_deref(),
        Some("small:4b"),
        "a short judgement does not need the larger model, and the cheaper known price wins"
    );
    assert_eq!(
        assigned(&proposal, Responsibility::Programming).as_deref(),
        Some("big:30b"),
        "coding plus room for the work is what programming needs"
    );
    // The reason a surface shows is recorded, not reconstructed.
    let programming = proposal
        .assignments
        .iter()
        .find(|assignment| assignment.requirement.responsibility == Responsibility::Programming)
        .unwrap()
        .chosen
        .as_ref()
        .unwrap();
    assert!(
        programming
            .reasons
            .iter()
            .any(|reason| reason.code == "assignment.reason.context"),
        "{:?}",
        programming.reasons
    );
    assert!(!programming.reasons.is_empty());
}

#[test]
fn a_cheaper_model_outperforms_an_expensive_one_where_the_evidence_says_so() {
    // The owner's rule in action: the expensive model is not the default answer. Here the cheaper one is
    // measurably better at this work and faster on this machine, and it wins on evidence.
    let mut catalog = catalogue(
        vec![connection("engine", "http://127.0.0.1:11434")],
        vec![
            model("premium:70b", "engine", &[Capability::Text]),
            model("modest:8b", "engine", &[Capability::Text]),
        ],
    );
    for profile in &mut catalog.models {
        profile.context_tokens = Some(32_768);
    }
    catalog.models[0].price_class = Some(5);
    catalog.models[1].price_class = Some(1);
    let premium = Candidate::from_catalogue(&catalog, &catalog.models[0])
        .with_quality(TaskQuality {
            score: 55,
            source: QualitySource::Benchmark,
            basis: "benchmark-v1, 5 runs".into(),
            samples: 5,
        })
        .with_measurements(Some(12), Some(70))
        .with_quota(Some(1_000_000));
    let modest = Candidate::from_catalogue(&catalog, &catalog.models[1])
        .with_quality(TaskQuality {
            score: 82,
            source: QualitySource::Benchmark,
            basis: "benchmark-v1, 5 runs".into(),
            samples: 5,
        })
        .with_measurements(Some(60), Some(95))
        .with_quota(Some(1_000_000));
    let proposal = model_assignment::propose(
        &[premium, modest],
        &[Responsibility::Summarization, Responsibility::Routine],
        &[],
        NOON,
    );
    for role in [Responsibility::Summarization, Responsibility::Routine] {
        assert_eq!(
            assigned(&proposal, role).as_deref(),
            Some("modest:8b"),
            "{role:?} follows the evidence rather than the price tag"
        );
    }
    // And the expensive model is still listed, as an alternative, instead of being removed.
    let alternative = proposal
        .assignments
        .iter()
        .flat_map(|assignment| assignment.alternatives.iter())
        .any(|selection| selection.model_id == "premium:70b");
    assert!(
        alternative,
        "an eligible model is offered as an alternative"
    );
}

#[test]
fn missing_benchmark_and_price_information_is_reported_rather_than_filled_in() {
    // No measurement, no price, no reliability data. The proposal exists, the ordering is still
    // deterministic, and every absent fact is named as unknown — with no invented score or price.
    let catalog = catalogue(
        vec![connection("engine", "http://127.0.0.1:11434")],
        vec![
            model("a:8b", "engine", &[Capability::Text]),
            model("b:8b", "engine", &[Capability::Text]),
        ],
    );
    let candidates: Vec<Candidate> = catalog
        .models
        .iter()
        .map(|profile| Candidate::from_catalogue(&catalog, profile))
        .collect();
    let proposal = model_assignment::propose(&candidates, &[Responsibility::Routine], &[], NOON);
    let chosen = proposal
        .assignments
        .iter()
        .find_map(|assignment| assignment.chosen.as_ref())
        .expect("a proposal exists even with no evidence");
    for expected in [
        Uncertainty::Quality,
        Uncertainty::Price,
        Uncertainty::Capacity,
        Uncertainty::Performance,
        Uncertainty::Reliability,
    ] {
        assert!(
            chosen.uncertainty.contains(&expected),
            "{expected:?} is named: {:?}",
            chosen.uncertainty
        );
    }
    assert!(
        chosen
            .reasons
            .iter()
            .all(|reason| reason.code != "assignment.reason.cost"),
        "no cost reason is manufactured: {:?}",
        chosen.reasons
    );
    assert!(
        chosen
            .reasons
            .iter()
            .all(|reason| !reason.code.starts_with("assignment.quality")),
        "no quality figure is invented"
    );
    // Two indistinguishable candidates still arrive in a stable, non-brand order.
    assert_eq!(chosen.model_id, "a:8b", "the catalogue id breaks the tie");
}

#[test]
fn local_and_hosted_providers_are_both_used_where_each_fits() {
    let mut catalog = catalogue(
        vec![
            connection("engine", "http://127.0.0.1:11434"),
            connection("cloud", "https://api.deepseek.test"),
        ],
        vec![
            model(
                "local:30b",
                "engine",
                &[Capability::Text, Capability::Coding],
            ),
            model(
                "hosted:flash",
                "cloud",
                &[Capability::Text, Capability::Coding],
            ),
        ],
    );
    catalog.models[0].context_tokens = Some(32_768);
    catalog.models[0].price_class = Some(2);
    catalog.models[1].context_tokens = Some(1_000_000);
    catalog.models[1].price_class = Some(1);
    let candidates: Vec<Candidate> = catalog
        .models
        .iter()
        .map(|profile| {
            Candidate::from_catalogue(&catalog, profile)
                .with_reachability(Some(true))
                .with_quota(Some(10_000_000))
        })
        .collect();
    let proposal = model_assignment::propose(&candidates, &Responsibility::ALL, &[], NOON);
    // Both appear across the proposal: neither provider is excluded wholesale and neither is privileged.
    let used: BTreeSet<String> = proposal
        .assignments
        .iter()
        .filter_map(|assignment| assignment.chosen.as_ref())
        .map(|chosen| chosen.connection_id.clone())
        .collect();
    assert_eq!(used.len(), 2, "both providers serve something: {used:?}");
    // The locality of each is stated from derived evidence, not from a checkbox.
    let local = proposal
        .assignments
        .iter()
        .filter_map(|assignment| assignment.chosen.as_ref())
        .find(|chosen| chosen.connection_id == "engine")
        .expect("a local assignment");
    assert_eq!(local.locality, Locality::OnDevice);
    assert_eq!(local.locality_source, LocalitySource::LoopbackEndpoint);
}

#[test]
fn a_stopped_but_authorized_local_provider_is_proposed_and_nothing_is_started() {
    // Two shapes of "not running": authorized to start unattended, and needing a reviewed dialog. Both
    // are proposed; the difference is stated and it costs the reviewed one some preference. Nothing in
    // this module can start anything, which is checked by the catalogue being byte-identical after.
    let catalog = catalogue(
        vec![connection("engine", "http://127.0.0.1:11434")],
        vec![model("local:8b", "engine", &[Capability::Text])],
    );
    let before = catalog.clone();
    let authorized = Candidate::from_catalogue(&catalog, &catalog.models[0])
        .with_availability(Availability::StartableAuthorized)
        .with_quota(Some(100_000));
    let reviewed = Candidate::from_catalogue(&catalog, &catalog.models[0])
        .with_availability(Availability::StartableWithReview {
            startup_seconds: Some(90),
        })
        .with_quota(Some(100_000));
    let authorized_proposal =
        model_assignment::propose(&[authorized], &[Responsibility::Routine], &[], NOON);
    let authorized_choice = authorized_proposal.assignments[0].chosen.as_ref().unwrap();
    assert!(!authorized_choice.needs_review());
    assert!(
        authorized_choice
            .reasons
            .iter()
            .any(|reason| reason.code == "assignment.reason.engine_stopped"),
        "the engine is not running, and that is said"
    );
    let reviewed_proposal =
        model_assignment::propose(&[reviewed], &[Responsibility::Routine], &[], NOON);
    let reviewed_choice = reviewed_proposal.assignments[0].chosen.as_ref().unwrap();
    assert!(reviewed_choice.needs_review());
    assert!(
        reviewed_choice.score < authorized_choice.score,
        "a cold start that needs a question costs more than one already approved"
    );
    assert_eq!(catalog, before, "a proposal changes no configuration");
}

#[test]
fn private_material_restricts_the_proposal_without_authorizing_anything() {
    // The caller says the work is private. Only on-device inference may be proposed, and a hosted model
    // — however capable — is excluded with that reason. The proposal still cannot send anything.
    let catalog = catalogue(
        vec![
            connection("engine", "http://127.0.0.1:11434"),
            connection("cloud", "https://api.deepseek.test"),
        ],
        vec![
            model("local:8b", "engine", &[Capability::Text]),
            model("hosted:flash", "cloud", &[Capability::Text]),
        ],
    );
    let candidates: Vec<Candidate> = catalog
        .models
        .iter()
        .map(|profile| Candidate::from_catalogue(&catalog, profile).with_quota(Some(1_000_000)))
        .collect();
    let proposal = model_assignment::propose_with(
        &candidates,
        &[Responsibility::DocumentAnalysis],
        &[],
        NOON,
        &|responsibility| Requirement::of(responsibility).private(),
    );
    let assignment = &proposal.assignments[0];
    assert_eq!(
        assignment
            .chosen
            .as_ref()
            .map(|chosen| chosen.model_id.as_str()),
        Some("local:8b")
    );
    assert!(
        assignment
            .alternatives
            .iter()
            .all(|alternative| alternative.model_id != "hosted:flash"),
        "the hosted binding is not even an eligible alternative"
    );
}

#[test]
fn unsupported_reasoning_settings_are_never_manufactured() {
    // Three providers, three different documented states of the reasoning control. Only the one that
    // documents levels receives a setting, and `Preferred` reasoning never becomes a hard requirement.
    let mut catalog = catalogue(
        vec![connection("engine", "http://127.0.0.1:11434")],
        vec![
            model("documented:8b", "engine", &[Capability::Text]),
            model("unknown:8b", "engine", &[Capability::Text]),
            model("none:8b", "engine", &[Capability::Text]),
        ],
    );
    for profile in &mut catalog.models {
        profile.context_tokens = Some(32_768);
        profile.price_class = Some(1);
    }
    let documented = Candidate::from_catalogue(&catalog, &catalog.models[0])
        .with_reasoning(Support::Available(ReasoningOptions {
            off: true,
            on: true,
            efforts: vec!["low".into(), "high".into()],
            lowest_effort: Some("low".into()),
            budget: None,
            default: None,
        }))
        .with_quota(Some(1_000_000));
    let unknown = Candidate::from_catalogue(&catalog, &catalog.models[1])
        .with_reasoning(Support::Unknown)
        .with_quota(Some(1_000_000));
    let unsupported = Candidate::from_catalogue(&catalog, &catalog.models[2])
        .with_reasoning(Support::Unavailable)
        .with_quota(Some(1_000_000));
    let proposal = model_assignment::propose(
        &[documented, unknown.clone(), unsupported.clone()],
        &[Responsibility::Planning, Responsibility::Routine],
        &[],
        NOON,
    );
    let planning = proposal
        .assignments
        .iter()
        .find(|assignment| assignment.requirement.responsibility == Responsibility::Planning)
        .unwrap();
    assert_eq!(
        planning
            .chosen
            .as_ref()
            .and_then(|chosen| chosen.generation.reasoning.clone()),
        Some(ReasoningSetting::Effort("high".into())),
        "the highest documented level is proposed for planning"
    );
    // A model with no control is still eligible — reasoning was preferred, not required — and proposes
    // no setting at all.
    for candidate in [&unknown, &unsupported] {
        let requirement = Requirement::of(Responsibility::Planning);
        assert!(
            model_assignment::eligibility(candidate, &requirement).is_eligible(),
            "an undocumented control is not a refusal"
        );
        let score = {
            let fit = match model_assignment::eligibility(candidate, &requirement) {
                Verdict::Eligible { fit } => fit,
                Verdict::Excluded(_) => unreachable!(),
            };
            model_assignment::suitability(candidate, &requirement, &fit)
        };
        let _ = score;
    }
    let unknown_choice = proposal
        .assignments
        .iter()
        .flat_map(|assignment| assignment.alternatives.iter())
        .find(|selection| selection.model_id == "unknown:8b");
    if let Some(unknown_choice) = unknown_choice {
        assert_eq!(unknown_choice.generation.reasoning, None);
    }
}

#[test]
fn locked_assignments_are_honoured_and_the_rest_is_still_optimised() {
    // The owner pinned summarisation to a model the proposal would not have chosen. It stays, with the
    // lock recorded; every other responsibility is still proposed. A lock on a model that can no longer
    // do the work is kept too — and says why it is questionable — rather than being silently replaced.
    let mut catalog = catalogue(
        vec![connection("engine", "http://127.0.0.1:11434")],
        vec![
            model("preferred:30b", "engine", &[Capability::Text]),
            model("pinned:8b", "engine", &[Capability::Text]),
        ],
    );
    for profile in &mut catalog.models {
        profile.context_tokens = Some(32_768);
        profile.price_class = Some(1);
    }
    catalog.routes.push(RoutingPreference {
        task: Responsibility::Summarization.code().to_string(),
        model_ids: vec!["pinned:8b".into()],
        locked: true,
        ..RoutingPreference::default()
    });
    let locks = model_assignment::locks_in(&catalog);
    assert_eq!(
        locks,
        vec![LockedChoice {
            responsibility: Responsibility::Summarization,
            model_id: "pinned:8b".into()
        }]
    );
    let candidates: Vec<Candidate> = catalog
        .models
        .iter()
        .map(|profile| {
            Candidate::from_catalogue(&catalog, profile).with_quality(TaskQuality {
                score: if profile.id == "preferred:30b" {
                    90
                } else {
                    40
                },
                source: QualitySource::PracticalExperience,
                basis: "sustained use".into(),
                samples: 8,
            })
        })
        .collect();
    let proposal = model_assignment::propose(
        &candidates,
        &[Responsibility::Summarization, Responsibility::Routine],
        &locks,
        NOON,
    );
    let summarization = proposal
        .assignments
        .iter()
        .find(|assignment| assignment.requirement.responsibility == Responsibility::Summarization)
        .unwrap();
    assert!(summarization.locked);
    assert_eq!(
        summarization
            .chosen
            .as_ref()
            .map(|chosen| chosen.model_id.as_str()),
        Some("pinned:8b"),
        "the owner's choice is an input, not a candidate"
    );
    assert!(summarization.locked_but_excluded.is_none());
    assert_eq!(
        assigned(&proposal, Responsibility::Routine).as_deref(),
        Some("preferred:30b"),
        "the unlocked responsibility is optimised on evidence"
    );

    // A lock whose model can no longer serve the role is kept, and the reason is recorded.
    let mut blocked = candidates.clone();
    blocked
        .iter_mut()
        .find(|candidate| candidate.model_id == "pinned:8b")
        .unwrap()
        .enabled = false;
    let proposal =
        model_assignment::propose(&blocked, &[Responsibility::Summarization], &locks, NOON);
    let summarization = &proposal.assignments[0];
    assert!(summarization.locked);
    assert_eq!(
        summarization.locked_but_excluded,
        Some(Exclusion::Disabled),
        "a locked binding that can no longer run says so"
    );
}

#[test]
fn a_cancelled_proposal_changes_nothing_and_a_confirmed_one_records_exactly_what_was_reviewed() {
    // Cancelling is not using the proposal: the catalogue is untouched. Confirming writes routes through
    // the existing store, and those routes are ordinary `RoutingPreference`s with the responsibility's own
    // task key — the same kind of record a hand-edited route is.
    let mut catalog = catalogue(
        vec![connection("engine", "http://127.0.0.1:11434")],
        vec![
            model("chosen:8b", "engine", &[Capability::Text]),
            model("other:8b", "engine", &[Capability::Text]),
        ],
    );
    for profile in &mut catalog.models {
        profile.context_tokens = Some(32_768);
        profile.price_class = Some(1);
    }
    let original = catalog.clone();
    let candidates: Vec<Candidate> = catalog
        .models
        .iter()
        .map(|profile| Candidate::from_catalogue(&catalog, profile))
        .collect();
    let proposal = model_assignment::propose(&candidates, &Responsibility::ALL, &[], NOON);
    assert_eq!(catalog, original, "proposing is a read");

    let routes = proposal.routes();
    assert!(!routes.is_empty());
    let routine = routes
        .iter()
        .find(|route| route.task == Responsibility::Routine.code())
        .expect("routine is proposed")
        .clone();
    assert_eq!(
        routine.model_ids.first().map(String::as_str),
        assigned(&proposal, Responsibility::Routine).as_deref()
    );
    assert!(routine.model_ids.len() > 1, "alternatives are recorded");
    assert!(
        !routine.locked,
        "a proposal does not lock the owner's routes"
    );
    // Applying is the caller's explicit act, through the one store that already holds routes.
    catalog.routes = routes;
    assert_ne!(catalog, original, "confirmation is what changes anything");
    // Re-proposing with the recorded routes locked reproduces the same assignment, and the routes a
    // confirmed proposal wrote are stable under a second round trip.
    let mut locked = catalog.clone();
    for route in &mut locked.routes {
        route.locked = true;
    }
    let second = model_assignment::propose(
        &candidates,
        &[Responsibility::Routine],
        &model_assignment::locks_in(&locked),
        NOON,
    );
    assert_eq!(
        assigned(&second, Responsibility::Routine).as_deref(),
        routine.model_ids.first().map(String::as_str)
    );
    // An unlocked route writes no lock at all; a locked one writes it, and the whole record survives a
    // settings round trip with its lock and its reasoning setting.
    let text = toml::to_string(&catalog).unwrap();
    assert!(
        !text.contains("locked"),
        "an unlocked route carries no lock: {text}"
    );
    catalog.routes[0].locked = true;
    catalog.routes[0].reasoning = Some(ReasoningSetting::Effort("high".into()));
    let text = toml::to_string(&catalog).unwrap();
    assert!(text.contains("locked"), "{text}");
    assert_eq!(toml::from_str::<ModelCatalog>(&text).unwrap(), catalog);
}

#[test]
fn no_provider_receives_a_preference_bonus_for_its_name() {
    // Two candidates identical in every fact except their identity. They must score identically, and the
    // order between them must come from the catalogue id — never from a brand.
    let mut catalog = catalogue(
        vec![
            connection("aaa-hosted", "https://api.deepseek.test"),
            connection("zzz-hosted", "https://api.ollama.test"),
            connection("mmm-local", "http://127.0.0.1:11434"),
        ],
        vec![
            model("brand-a", "aaa-hosted", &[Capability::Text]),
            model("brand-z", "zzz-hosted", &[Capability::Text]),
            model("brand-local", "mmm-local", &[Capability::Text]),
        ],
    );
    for profile in &mut catalog.models {
        profile.context_tokens = Some(16_384);
        profile.price_class = Some(2);
    }
    let requirement = Requirement::of(Responsibility::Routine);
    let a = Candidate::from_catalogue(&catalog, &catalog.models[0]).with_quota(Some(10_000));
    let z = Candidate::from_catalogue(&catalog, &catalog.models[1]).with_quota(Some(10_000));
    let score = |candidate: &Candidate| match model_assignment::eligibility(candidate, &requirement)
    {
        Verdict::Eligible { fit } => {
            model_assignment::suitability(candidate, &requirement, &fit).score
        }
        Verdict::Excluded(exclusion) => panic!("{exclusion:?}"),
    };
    assert_eq!(
        score(&a),
        score(&z),
        "equal facts score equally, whatever the provider is called"
    );
    let proposal = model_assignment::propose(&[z, a], &[Responsibility::Routine], &[], NOON);
    assert_eq!(
        assigned(&proposal, Responsibility::Routine).as_deref(),
        Some("brand-a"),
        "the documented tie-break is the catalogue id"
    );
    // A local binding differs by locality, which is a fact about disclosure and latency rather than a
    // brand, and is reported as such.
    let local = Candidate::from_catalogue(&catalog, &catalog.models[2])
        .with_quota(Some(10_000))
        .with_quality(TaskQuality {
            score: 50,
            source: QualitySource::Benchmark,
            basis: "benchmark-v1".into(),
            samples: 3,
        });
    let mut same = local.clone();
    same.model_id = "brand-local-copy".into();
    assert_eq!(score(&local), score(&same));
    assert!(
        local
            .locality
            .is_on_device()
            .then_some(())
            .map(|_| true)
            .unwrap_or(false)
    );
}
