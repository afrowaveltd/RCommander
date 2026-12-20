use rc_core::generation::*;
use std::num::NonZeroU64;

fn tokens(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

fn routine() -> GenerationLimits {
    GenerationLimits {
        default_working_context: Some(tokens(PREFERRED_WORKING_CONTEXT)),
        unknown_context_budget: Some(tokens(4096)),
        default_max_generated: Some(tokens(768)),
        default_answer_reserve: Some(tokens(256)),
        direct_answers: true,
        ..GenerationLimits::default()
    }
}

fn model(capacity: u64, reasoning: ReasoningOptions) -> GenerationCapabilities {
    GenerationCapabilities {
        architecture_context: Some(tokens(128_000)),
        effective_context: Some(ContextCapacity {
            tokens: tokens(capacity),
            source: ContextSource::ProviderReported,
        }),
        reasoning: Support::Available(reasoning),
        ..GenerationCapabilities::default()
    }
}

fn choose(reasoning: ReasoningSetting) -> GenerationPreferences {
    GenerationPreferences {
        reasoning: Some(reasoning),
        ..GenerationPreferences::default()
    }
}

#[test]
fn routine_analysis_uses_boolean_off_and_an_explicit_turn_can_enable_it() {
    let capabilities = model(
        32_768,
        ReasoningOptions {
            off: true,
            on: true,
            default: Some(ReasoningControl::On),
            ..ReasoningOptions::default()
        },
    );
    let resolved = resolve_generation(&capabilities, &routine(), Preferences::default()).unwrap();
    assert_eq!(resolved.reasoning, Some(ReasoningControl::Off));
    assert_eq!(resolved.reasoning_source, ReasoningSource::TaskDefault);
    assert_eq!(resolved.working_context, Some(tokens(16_384)));
    assert_eq!(resolved.effective_context, capabilities.effective_context);

    let per_model = choose(ReasoningSetting::Off);
    let per_turn = choose(ReasoningSetting::On);
    let resolved = resolve_generation(
        &capabilities,
        &routine(),
        Preferences {
            request: Some(&per_turn),
            model: Some(&per_model),
            ..Preferences::default()
        },
    )
    .unwrap();
    assert_eq!(resolved.reasoning, Some(ReasoningControl::On));
    assert_eq!(resolved.reasoning_source, ReasoningSource::Request);
}

#[test]
fn named_levels_preserve_the_provider_spelling_and_the_declared_lowest_effort() {
    let capabilities = model(
        8192,
        ReasoningOptions {
            efforts: vec!["Brief".into(), "balanced".into(), "deep".into()],
            lowest_effort: Some("Brief".into()),
            default: Some(ReasoningControl::Effort("balanced".into())),
            ..ReasoningOptions::default()
        },
    );
    let resolved = resolve_generation(&capabilities, &routine(), Preferences::default()).unwrap();
    assert_eq!(
        resolved.reasoning,
        Some(ReasoningControl::Effort("Brief".into()))
    );
    let per_turn = choose(ReasoningSetting::Effort("deep".into()));
    let per_task = choose(ReasoningSetting::ProviderDefault);
    let preferences = Preferences {
        request: Some(&per_turn),
        model_task: Some(&per_task),
        ..Preferences::default()
    };
    let resolved = resolve_generation(&capabilities, &routine(), preferences).unwrap();
    assert_eq!(
        resolved.reasoning,
        Some(ReasoningControl::Effort("deep".into()))
    );
    let resolved = resolve_generation(
        &capabilities,
        &routine(),
        Preferences {
            request: None,
            ..preferences
        },
    )
    .unwrap();
    assert_eq!(resolved.reasoning, None);
    assert_eq!(resolved.reasoning_source, ReasoningSource::ModelTask);

    let off = choose(ReasoningSetting::Off);
    assert_eq!(
        resolve_generation(
            &capabilities,
            &routine(),
            Preferences {
                request: Some(&off),
                ..Preferences::default()
            }
        ),
        Err(GenerationError::UnsupportedReasoning),
    );
}

#[test]
fn absent_metadata_does_not_infer_controls_or_effective_context() {
    let capabilities = GenerationCapabilities {
        architecture_context: Some(tokens(128_000)),
        ..GenerationCapabilities::default()
    };
    let resolved = resolve_generation(&capabilities, &routine(), Preferences::default()).unwrap();
    assert_eq!(resolved.reasoning, None);
    assert_eq!(resolved.effective_context, None);
    assert_eq!(resolved.working_context, Some(tokens(4096)));
    assert_eq!(resolved.requested_runtime_context, None);

    let choice = choose(ReasoningSetting::On);
    let preferences = Preferences {
        model: Some(&choice),
        ..Preferences::default()
    };
    assert_eq!(
        resolve_generation(&capabilities, &routine(), preferences),
        Err(GenerationError::UnknownReasoning),
    );
    let no_thinking = GenerationCapabilities {
        reasoning: Support::Unavailable,
        ..capabilities
    };
    assert_eq!(
        resolve_generation(&no_thinking, &routine(), preferences),
        Err(GenerationError::UnsupportedReasoning),
    );
}

#[test]
fn the_working_window_and_output_obey_caps_and_can_be_tuned_independently() {
    let capabilities = model(32_768, ReasoningOptions::default());
    let limits = GenerationLimits {
        max_working_context: Some(tokens(24_576)),
        max_generated: Some(tokens(2048)),
        ..routine()
    };
    let choice = GenerationPreferences {
        working_context: Some(tokens(30_000)),
        max_generated: Some(tokens(3000)),
        ..GenerationPreferences::default()
    };
    let request = Preferences {
        request: Some(&choice),
        ..Preferences::default()
    };
    let resolved = resolve_generation(&capabilities, &limits, request).unwrap();
    assert_eq!(resolved.working_context, Some(tokens(24_576)));
    assert_eq!(resolved.max_generated, Some(tokens(2048)));
    assert_eq!(resolved.effective_context, capabilities.effective_context);

    let scarce = model(1024, ReasoningOptions::default());
    let resolved = resolve_generation(&scarce, &limits, request).unwrap();
    assert_eq!(resolved.working_context, Some(tokens(1024)));
    assert_eq!(resolved.max_generated, Some(tokens(1023)));
    let too_small = model(128, ReasoningOptions::default());
    assert_eq!(
        resolve_generation(&too_small, &limits, request),
        Err(GenerationError::AnswerReserveDoesNotFit),
    );
}

#[test]
fn runtime_context_is_an_explicit_supported_request_and_is_the_window_it_asks_for() {
    // A per-request allocation is a promise the request makes to itself: budgeting in the runner's
    // leftover window while asking for a bigger one is how a document was read in 2 KiB ranges on a
    // model that had 32,768 tokens available. `effective_context` still reports what the provider
    // said before this request, and is never fabricated from the request.
    let capabilities = GenerationCapabilities {
        runtime_context: Support::Available(tokens(1024)..=tokens(32_768)),
        ..model(4096, ReasoningOptions::default())
    };
    let value = GenerationPreferences {
        runtime_context: Some(tokens(8192)),
        ..GenerationPreferences::default()
    };
    let preferences = Preferences {
        model: Some(&value),
        ..Preferences::default()
    };
    let resolved = resolve_generation(&capabilities, &routine(), preferences).unwrap();
    assert_eq!(resolved.requested_runtime_context, Some(tokens(8192)));
    assert_eq!(resolved.working_context, Some(tokens(8192)));
    assert_eq!(
        resolved.working_context_source,
        Some(WorkingContextSource::RuntimeAllocation)
    );
    assert_eq!(resolved.effective_context, capabilities.effective_context);
    let fixed = GenerationCapabilities {
        runtime_context: Support::Unavailable,
        ..capabilities
    };
    assert_eq!(
        resolve_generation(&fixed, &routine(), preferences),
        Err(GenerationError::UnsupportedRuntimeContext),
    );
}

#[test]
fn an_explicit_reasoning_budget_keeps_final_answer_room_inside_the_output_limit() {
    let capabilities = model(
        8192,
        ReasoningOptions {
            budget: Some(tokens(1024)..=tokens(4096)),
            ..ReasoningOptions::default()
        },
    );
    let choice = GenerationPreferences {
        reasoning: Some(ReasoningSetting::Budget(tokens(1500))),
        max_generated: Some(tokens(1800)),
        ..GenerationPreferences::default()
    };
    let preferences = Preferences {
        request: Some(&choice),
        ..Preferences::default()
    };
    let resolved = resolve_generation(&capabilities, &routine(), preferences).unwrap();
    assert_eq!(
        resolved.reasoning,
        Some(ReasoningControl::Budget(tokens(1500)))
    );
    let limits = GenerationLimits {
        max_generated: Some(tokens(1755)),
        ..routine()
    };
    assert_eq!(
        resolve_generation(&capabilities, &limits, preferences),
        Err(GenerationError::ReasoningBudgetDoesNotFit),
    );
}

#[test]
fn ordinary_chat_without_preferences_uses_the_provider_default() {
    let capabilities = model(
        4096,
        ReasoningOptions {
            off: true,
            on: true,
            ..ReasoningOptions::default()
        },
    );
    let answer = resolve_generation(
        &capabilities,
        &GenerationLimits::default(),
        Preferences::default(),
    )
    .unwrap();
    assert_eq!(answer.reasoning, None);
    assert_eq!(answer.reasoning_source, ReasoningSource::ProviderDefault);
    assert_eq!(answer.max_generated, None);
    assert_eq!(answer.requested_runtime_context, None);
}

#[test]
fn generation_preferences_round_trip_and_old_settings_need_no_values() {
    let old: GenerationPreferences = toml::from_str("").unwrap();
    assert_eq!(old, GenerationPreferences::default());
    let configured = GenerationPreferences {
        working_context: Some(tokens(16_384)),
        max_generated: Some(tokens(2048)),
        reasoning: Some(ReasoningSetting::Effort("provider-level".into())),
        ..old
    };
    let saved = toml::to_string(&configured).unwrap();
    assert_eq!(
        toml::from_str::<GenerationPreferences>(&saved).unwrap(),
        configured
    );
    assert!(toml::from_str::<GenerationPreferences>("max_generated = 0").is_err());
}

#[test]
fn an_explicit_working_context_is_an_assumption_until_capacity_is_known() {
    let preference = GenerationPreferences {
        working_context: Some(tokens(524_288)),
        ..Default::default()
    };
    for (reported, working, source) in [
        (None, 524_288, WorkingContextSource::Owner),
        (Some(1_048_576), 524_288, WorkingContextSource::Owner),
        (Some(131_072), 131_072, WorkingContextSource::Provider),
    ] {
        let capabilities = GenerationCapabilities {
            effective_context: reported.map(|capacity| ContextCapacity {
                tokens: tokens(capacity),
                source: ContextSource::ProviderReported,
            }),
            ..Default::default()
        };
        let resolved = resolve_generation(
            &capabilities,
            &routine(),
            Preferences {
                model: Some(&preference),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(resolved.working_context, Some(tokens(working)));
        assert_eq!(resolved.working_context_source, Some(source));
        assert_eq!(resolved.effective_context, capabilities.effective_context);
        assert_eq!(resolved.requested_runtime_context, None);
    }
}

#[test]
fn a_preferred_window_requires_capacity_evidence_or_a_conservative_budget() {
    let capabilities = GenerationCapabilities {
        architecture_context: Some(tokens(8192)),
        ..GenerationCapabilities::default()
    };
    let limits = GenerationLimits {
        default_working_context: Some(tokens(PREFERRED_WORKING_CONTEXT)),
        ..GenerationLimits::default()
    };
    let resolved = resolve_generation(&capabilities, &limits, Preferences::default()).unwrap();
    assert_eq!(resolved.working_context, None);
    assert_eq!(resolved.effective_context, None);

    let configured = GenerationCapabilities {
        effective_context: Some(ContextCapacity {
            tokens: tokens(16_384),
            source: ContextSource::Configured,
        }),
        ..capabilities
    };
    let resolved = resolve_generation(&configured, &limits, Preferences::default()).unwrap();
    assert_eq!(resolved.working_context, Some(tokens(8192)));
    assert_eq!(resolved.effective_context, configured.effective_context);
}

#[test]
fn profiles_round_trip_in_regular_settings_and_keep_bindings_and_tasks_distinct() {
    use rc_core::config::Settings;

    let old: Settings = toml::from_str("[agent]\nmodel = 'fixture'").unwrap();
    assert!(old.agent.generation_profiles.is_empty());
    let mut settings = old;
    let connection = GenerationBinding::new(
        Some("primary"),
        "engine",
        "http://127.0.0.1:9000/",
        "fixture",
    )
    .unwrap();
    let other = GenerationBinding::new(
        Some("primary"),
        "engine",
        "http://127.0.0.1:9001",
        "fixture",
    )
    .unwrap();
    let model = choose(ReasoningSetting::On);
    let task = choose(ReasoningSetting::Off);
    settings
        .agent
        .generation_profiles
        .set(connection.clone(), None, model.clone());
    settings.agent.generation_profiles.set(
        connection.clone(),
        Some(GenerationTask::Original),
        task.clone(),
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.toml");
    settings.save(&path).unwrap();
    let loaded = Settings::load(&path).unwrap();
    let profiles = &loaded.agent.generation_profiles;
    assert_eq!(profiles.get(&connection, None), Some(&model));
    assert_eq!(
        profiles.get(&connection, Some(GenerationTask::Original)),
        Some(&task)
    );
    assert_eq!(profiles.get(&connection, Some(GenerationTask::Chat)), None);
    assert_eq!(profiles.get(&other, None), None);
    assert!(GenerationBinding::new(None, "engine", "http://secret@localhost", "fixture").is_err());
}

// ---------------------------------------------------------------------------------------------------
// The shared capacity decision for a local engine's own allocation (STAB.1).
//
// A runner allocates a context per request (`num_ctx` for Ollama). Inheriting whatever a previous
// request left behind made every document operation believe the model only had the runner's default,
// which is exactly the symptom this contract exists to prevent.
// ---------------------------------------------------------------------------------------------------

/// A local model that can be asked for any window up to its architecture.
fn local_model(architecture: u64, allocated: Option<u64>) -> GenerationCapabilities {
    GenerationCapabilities {
        architecture_context: Some(tokens(architecture)),
        effective_context: allocated.map(|tokens_at| ContextCapacity {
            tokens: tokens(tokens_at),
            source: ContextSource::ProviderReported,
        }),
        runtime_context: Support::Available(tokens(1)..=tokens(architecture)),
        ..GenerationCapabilities::default()
    }
}

/// A document operation: it may ask the engine for a window, and it answers directly.
fn document_limits() -> GenerationLimits {
    GenerationLimits {
        request_runtime_context: RuntimeContextRequest::Recommended,
        unknown_context_budget: Some(tokens(4096)),
        default_answer_reserve: Some(tokens(256)),
        direct_answers: true,
        ..GenerationLimits::default()
    }
}

fn owner_window(window: u64) -> GenerationPreferences {
    GenerationPreferences {
        working_context: Some(tokens(window)),
        ..GenerationPreferences::default()
    }
}

#[test]
fn a_document_operation_asks_the_engine_for_a_recommended_window() {
    // No owner setting, and nothing measured yet: the operation still decides how much window it
    // needs instead of accepting the runner's default. Without this the analysis saw 4,096 tokens.
    let capabilities = local_model(131_072, None);
    let resolved =
        resolve_generation(&capabilities, &document_limits(), Preferences::default()).unwrap();
    assert_eq!(
        resolved.requested_runtime_context,
        Some(tokens(RECOMMENDED_WORKING_CONTEXT)),
        "the request must carry the allocation it wants"
    );
    assert_eq!(
        resolved.working_context,
        Some(tokens(RECOMMENDED_WORKING_CONTEXT))
    );
    assert_eq!(
        resolved.working_context_source,
        Some(WorkingContextSource::RuntimeAllocation),
        "the window it asked for is the window it budgets in"
    );
}

#[test]
fn an_owner_window_is_requested_from_the_engine_and_is_not_overwritten() {
    // The owner's number has to reach the runtime, not only the internal budget: budgeting in 64K
    // while the runner holds 4K would be a promise the request cannot keep.
    let capabilities = local_model(131_072, Some(4_096));
    let preferences = owner_window(65_536);
    let resolved = resolve_generation(
        &capabilities,
        &document_limits(),
        Preferences {
            request: None,
            model_task: None,
            model: Some(&preferences),
        },
    )
    .unwrap();
    assert_eq!(resolved.requested_runtime_context, Some(tokens(65_536)));
    assert_eq!(resolved.working_context, Some(tokens(65_536)));
    assert_eq!(
        resolved.working_context_source,
        Some(WorkingContextSource::Owner)
    );
}

#[test]
fn a_window_the_engine_was_not_asked_for_does_not_shrink_the_budget() {
    // `/api/ps` reports what the last request left allocated. When this request asks for more, that
    // stale figure is not this request's capacity.
    let capabilities = local_model(131_072, Some(4_096));
    let resolved =
        resolve_generation(&capabilities, &document_limits(), Preferences::default()).unwrap();
    assert_eq!(
        resolved.working_context,
        Some(tokens(RECOMMENDED_WORKING_CONTEXT)),
        "a leftover 4,096-token allocation must not cap a request that asks for more"
    );
}

#[test]
fn a_window_above_the_architecture_is_clamped_and_the_source_says_so() {
    // The architecture maximum is a fact about the model; the owner's number is a wish. The smaller
    // one applies, and the source records which.
    let capabilities = local_model(8_192, None);
    let preferences = owner_window(262_144);
    let resolved = resolve_generation(
        &capabilities,
        &document_limits(),
        Preferences {
            request: None,
            model_task: None,
            model: Some(&preferences),
        },
    )
    .unwrap();
    assert_eq!(resolved.requested_runtime_context, Some(tokens(8_192)));
    assert_eq!(resolved.working_context, Some(tokens(8_192)));
    assert_eq!(
        resolved.working_context_source,
        Some(WorkingContextSource::Architecture)
    );
}

#[test]
fn a_model_whose_window_cannot_be_asked_for_stays_an_assumption() {
    // Nothing may present an unknown window as a measured one. A hosted or unknown engine gets the
    // conservative workload budget, marked as a fallback, and no allocation request.
    let capabilities = GenerationCapabilities {
        architecture_context: None,
        effective_context: None,
        runtime_context: Support::Unknown,
        ..GenerationCapabilities::default()
    };
    let resolved =
        resolve_generation(&capabilities, &document_limits(), Preferences::default()).unwrap();
    assert_eq!(resolved.requested_runtime_context, None);
    assert_eq!(resolved.working_context, Some(tokens(4_096)));
    assert_eq!(
        resolved.working_context_source,
        Some(WorkingContextSource::Fallback),
        "an unknown capacity has to read as an assumption"
    );
}

#[test]
fn a_conversation_does_not_ask_for_a_window_of_its_own() {
    // A chat turn that needs no document window keeps the conservative default; asking for a large
    // allocation on every message would cost memory for nothing.
    let capabilities = local_model(131_072, None);
    let limits = GenerationLimits {
        default_working_context: Some(tokens(PREFERRED_WORKING_CONTEXT)),
        unknown_context_budget: Some(tokens(4_096)),
        request_runtime_context: RuntimeContextRequest::Never,
        ..GenerationLimits::default()
    };
    let resolved = resolve_generation(&capabilities, &limits, Preferences::default()).unwrap();
    assert_eq!(resolved.requested_runtime_context, None);
    // No window was reported and none was asked for, so the preference must not be presented as one:
    // the conservative budget applies and says it is an assumption.
    assert_eq!(resolved.working_context, Some(tokens(4_096)));
    assert_eq!(
        resolved.working_context_source,
        Some(WorkingContextSource::Fallback)
    );
}

#[test]
fn the_answer_reserve_still_fits_inside_a_small_requested_window() {
    // Asking for a window does not license ignoring the output reserve: the prompt and the answer
    // share it, so a 1,024-token allocation with a 768-token reserve leaves 256 tokens of room.
    let capabilities = GenerationCapabilities {
        architecture_context: Some(tokens(1_024)),
        runtime_context: Support::Available(tokens(1)..=tokens(1_024)),
        ..GenerationCapabilities::default()
    };
    let limits = GenerationLimits {
        request_runtime_context: RuntimeContextRequest::Recommended,
        default_answer_reserve: Some(tokens(768)),
        ..GenerationLimits::default()
    };
    let resolved = resolve_generation(&capabilities, &limits, Preferences::default()).unwrap();
    assert_eq!(resolved.requested_runtime_context, Some(tokens(1_024)));
    assert_eq!(resolved.working_context, Some(tokens(1_024)));
    let generated = resolved.max_generated.map(NonZeroU64::get).unwrap_or(0);
    assert!(
        generated <= 1_024 - 768,
        "the answer must fit beside its reserve: {generated}"
    );
}

#[test]
fn a_recommended_allocation_is_not_shrunk_by_a_conversational_default() {
    // Measured on a real engine: the run asked the runner for 32,768 tokens and still budgeted in
    // the 16,384-token chat default, so every range was half the size it should have been. A window
    // this operation asked for is the window it works in.
    let capabilities = local_model(131_072, None);
    let limits = GenerationLimits {
        default_working_context: Some(tokens(PREFERRED_WORKING_CONTEXT)),
        request_runtime_context: RuntimeContextRequest::Recommended,
        unknown_context_budget: Some(tokens(4_096)),
        ..GenerationLimits::default()
    };
    let resolved = resolve_generation(&capabilities, &limits, Preferences::default()).unwrap();
    assert_eq!(
        resolved.requested_runtime_context,
        Some(tokens(RECOMMENDED_WORKING_CONTEXT))
    );
    assert_eq!(
        resolved.working_context,
        Some(tokens(RECOMMENDED_WORKING_CONTEXT)),
        "the allocation that was asked for is the budget"
    );
    assert_eq!(
        resolved.working_context_source,
        Some(WorkingContextSource::RuntimeAllocation)
    );
}

// ---------------------------------------------------------------------------------------------------
// Adaptive recommendation (STAB.1): how much window this machine can serve well for this operation.
//
// Not "the maximum": the recommendation combines the model's own cost per token, this machine's free
// memory in both tiers, and how much source the operation expects to read. Every degraded input is
// named instead of being smoothed over, and the result is only ever used when the owner stated
// nothing.
// ---------------------------------------------------------------------------------------------------

use rc_core::hardware::{DeviceMemoryFacts, MemoryFacts};

fn gigabyte(share: f64) -> u64 {
    (share * 1024.0 * 1024.0 * 1024.0) as u64
}

/// A model whose KV cache costs 160 KiB per token (granite 8B measured on this machine's tooling).
fn granite_memory() -> ModelMemory {
    ModelMemory {
        weights_bytes: Some(gigabyte(6.2)),
        kv_bytes_per_token: Some(160 * 1024),
    }
}

fn plenteous() -> (MemoryFacts, DeviceMemoryFacts) {
    (
        MemoryFacts::known(Some(gigabyte(100.0)), Some(gigabyte(125.0))),
        DeviceMemoryFacts::known(Some(gigabyte(8.0)), Some(gigabyte(7.0))),
    )
}

#[test]
fn a_small_document_does_not_buy_a_window_it_cannot_use() {
    // 15 KB of source needs about 8,000 tokens including reserves, so the shared recommendation stands
    // and a much bigger window would cost memory and prefill for nothing.
    let (system, device) = plenteous();
    let recommendation = recommend_window(RecommendationInput {
        architecture: Some(tokens(131_072)),
        memory: granite_memory(),
        system: &system,
        device: &device,
        data_bytes: Some(15_000),
        can_request: true,
    });
    assert_eq!(recommendation.tokens, tokens(RECOMMENDED_WORKING_CONTEXT));
    assert_eq!(recommendation.basis, RecommendationBasis::Measured);
    assert!(
        recommendation
            .reasons
            .contains(&RecommendationReason::DataVolume)
    );
    // The estimate is stated so a reader can compare it with what the runner then allocates.
    let estimate = recommendation.estimated_bytes.expect("an estimate");
    assert!(estimate > gigabyte(6.0), "weights alone: {estimate}");
    assert_eq!(recommendation.available_bytes, Some(gigabyte(107.0)));
}

#[test]
fn a_large_document_asks_for_more_and_still_fits_this_machine() {
    // 100 KB needs ~55,000 tokens for range, notes and answer, which rounds up to the next preset
    // 65,536. The fit term does not bind here, so the data decides.
    let (system, device) = plenteous();
    let recommendation = recommend_window(RecommendationInput {
        architecture: Some(tokens(131_072)),
        memory: granite_memory(),
        system: &system,
        device: &device,
        data_bytes: Some(102_400),
        can_request: true,
    });
    assert_eq!(recommendation.tokens, tokens(65_536));
    assert_eq!(recommendation.basis, RecommendationBasis::Measured);
}

#[test]
fn the_architecture_still_caps_a_large_document() {
    // A 4 MB source would like a much bigger window than the model can hold.
    let (system, device) = plenteous();
    let recommendation = recommend_window(RecommendationInput {
        architecture: Some(tokens(32_768)),
        memory: granite_memory(),
        system: &system,
        device: &device,
        data_bytes: Some(4 * 1024 * 1024),
        can_request: true,
    });
    assert_eq!(recommendation.tokens, tokens(32_768));
    assert!(
        recommendation
            .reasons
            .contains(&RecommendationReason::ArchitectureCeiling)
    );
}

#[test]
fn a_machine_without_room_recommends_less_and_says_why() {
    // 5 GB of system memory and no device: the estimates for 65,536 cost ~16 GB, so the fit term
    // binds. A recommendation smaller than the shared constant is still a recommendation, and the
    // basis says it was memory that decided.
    let system = MemoryFacts::known(Some(gigabyte(4.5)), Some(gigabyte(16.0)));
    let device = DeviceMemoryFacts::unavailable("no device counters");
    let recommendation = recommend_window(RecommendationInput {
        architecture: Some(tokens(131_072)),
        memory: granite_memory(),
        system: &system,
        device: &device,
        data_bytes: Some(102_400),
        can_request: true,
    });
    assert!(
        recommendation.tokens.get() < 65_536,
        "the window must shrink to what the machine can hold: {}",
        recommendation.tokens
    );
    assert!(recommendation.tokens.get() >= 4_096, "still usable");
    assert!(
        recommendation
            .reasons
            .contains(&RecommendationReason::MemoryFit),
        "{:?}",
        recommendation.reasons
    );
    assert!(
        matches!(
            recommendation.basis,
            RecommendationBasis::Measured | RecommendationBasis::Constrained
        ),
        "{:?}",
        recommendation.basis
    );
}

#[test]
fn a_machine_without_a_card_uses_its_memory_and_says_the_device_is_unknown() {
    // The no-dedicated-GPU case the owner asked about: the device figure is missing, the system
    // figure is not, and the answer must still be usable rather than refusing to recommend.
    let system = MemoryFacts::known(Some(gigabyte(30.0)), Some(gigabyte(32.0)));
    let device = DeviceMemoryFacts::unavailable("no device counters");
    let recommendation = recommend_window(RecommendationInput {
        architecture: Some(tokens(131_072)),
        memory: granite_memory(),
        system: &system,
        device: &device,
        data_bytes: Some(102_400),
        can_request: true,
    });
    assert_eq!(recommendation.tokens, tokens(65_536));
    assert_eq!(recommendation.basis, RecommendationBasis::Measured);
    assert_eq!(recommendation.available_bytes, Some(gigabyte(30.0)));
}

#[test]
fn a_model_whose_cost_is_unknown_gets_the_stated_conservative_value() {
    // No KV figure and no weight figure: nothing can be estimated, so the shared constant applies and
    // the reason names what was missing. No false precision.
    let (system, device) = plenteous();
    let recommendation = recommend_window(RecommendationInput {
        architecture: Some(tokens(131_072)),
        memory: ModelMemory::default(),
        system: &system,
        device: &device,
        data_bytes: Some(102_400),
        can_request: true,
    });
    assert_eq!(recommendation.tokens, tokens(RECOMMENDED_WORKING_CONTEXT));
    assert_eq!(recommendation.basis, RecommendationBasis::Assumed);
    assert!(
        recommendation
            .reasons
            .contains(&RecommendationReason::UnknownModelCost)
    );
    assert_eq!(recommendation.estimated_bytes, None);
}

#[test]
fn a_machine_whose_memory_cannot_be_read_gets_the_stated_conservative_value() {
    let system = MemoryFacts::unavailable("this build cannot read memory here");
    let device = DeviceMemoryFacts::unavailable("no device counters");
    let recommendation = recommend_window(RecommendationInput {
        architecture: Some(tokens(131_072)),
        memory: granite_memory(),
        system: &system,
        device: &device,
        data_bytes: Some(102_400),
        can_request: true,
    });
    assert_eq!(recommendation.tokens, tokens(RECOMMENDED_WORKING_CONTEXT));
    assert_eq!(recommendation.basis, RecommendationBasis::Assumed);
    assert!(
        recommendation
            .reasons
            .contains(&RecommendationReason::UnknownMachineMemory)
    );
    assert_eq!(recommendation.available_bytes, None);
}

#[test]
fn an_engine_without_a_per_request_control_is_not_recommended_one() {
    let (system, device) = plenteous();
    let recommendation = recommend_window(RecommendationInput {
        architecture: Some(tokens(131_072)),
        memory: granite_memory(),
        system: &system,
        device: &device,
        data_bytes: Some(102_400),
        can_request: false,
    });
    assert_eq!(recommendation.tokens, tokens(RECOMMENDED_WORKING_CONTEXT));
    assert_eq!(recommendation.basis, RecommendationBasis::Assumed);
    assert!(
        recommendation
            .reasons
            .contains(&RecommendationReason::NoRuntimeControl)
    );
}

#[test]
fn a_computed_recommendation_is_what_the_engine_is_asked_for() {
    // The recommendation travels through the same limits the resolver already honours, so a machine
    // that can serve 65,536 asks for 65,536 instead of the shared constant, and the architecture still
    // caps it. This is the only channel: no second mechanism.
    let capabilities = local_model(131_072, None);
    let limits = GenerationLimits {
        request_runtime_context: RuntimeContextRequest::Recommended,
        recommended_runtime_context: Some(tokens(65_536)),
        unknown_context_budget: Some(tokens(4_096)),
        ..GenerationLimits::default()
    };
    let resolved = resolve_generation(&capabilities, &limits, Preferences::default()).unwrap();
    assert_eq!(resolved.requested_runtime_context, Some(tokens(65_536)));
    assert_eq!(resolved.working_context, Some(tokens(65_536)));

    // A recommendation above the architecture is clamped, not promised.
    let limits = GenerationLimits {
        recommended_runtime_context: Some(tokens(262_144)),
        ..limits
    };
    let resolved = resolve_generation(&capabilities, &limits, Preferences::default()).unwrap();
    assert_eq!(resolved.requested_runtime_context, Some(tokens(131_072)));

    // The owner's own number still wins over any recommendation.
    let preferences = owner_window(131_072);
    let resolved = resolve_generation(
        &capabilities,
        &limits,
        Preferences {
            request: None,
            model_task: None,
            model: Some(&preferences),
        },
    )
    .unwrap();
    assert_eq!(resolved.requested_runtime_context, Some(tokens(131_072)));
    assert_eq!(
        resolved.working_context_source,
        Some(WorkingContextSource::Owner)
    );
}

#[test]
fn a_chat_aims_at_the_models_ceiling_when_memory_allows() {
    // 131,072 tokens at 160 KiB each is about 20 GiB; the 100 GiB machine can serve it, so an
    // ordinary chat should not be held at the engine's 4,096 default or even the 65,536 floor.
    let (system, device) = plenteous();
    let recommendation = recommend_chat_window(RecommendationInput {
        architecture: Some(tokens(131_072)),
        memory: granite_memory(),
        system: &system,
        device: &device,
        data_bytes: None,
        can_request: true,
    });
    assert_eq!(recommendation.tokens, tokens(131_072));
    assert_eq!(recommendation.basis, RecommendationBasis::Measured);
}

#[test]
fn a_chat_on_a_32k_model_uses_its_own_ceiling_not_4096() {
    let (system, device) = plenteous();
    let recommendation = recommend_chat_window(RecommendationInput {
        architecture: Some(tokens(32_768)),
        memory: granite_memory(),
        system: &system,
        device: &device,
        data_bytes: None,
        can_request: true,
    });
    assert_eq!(recommendation.tokens, tokens(32_768));
    assert_ne!(recommendation.tokens, tokens(4_096));
}

#[test]
fn a_chat_on_a_machine_without_room_shrinks_safely() {
    let system = MemoryFacts::known(Some(gigabyte(4.5)), Some(gigabyte(16.0)));
    let device = DeviceMemoryFacts::unavailable("no device counters");
    let recommendation = recommend_chat_window(RecommendationInput {
        architecture: Some(tokens(131_072)),
        memory: granite_memory(),
        system: &system,
        device: &device,
        data_bytes: None,
        can_request: true,
    });
    assert!(recommendation.tokens.get() < 65_536);
    assert!(recommendation.tokens.get() >= 4_096);
    assert!(
        recommendation
            .reasons
            .contains(&RecommendationReason::MemoryFit),
        "{:?}",
        recommendation.reasons
    );
}

#[test]
fn a_chat_shrinks_when_other_local_models_leave_less_memory() {
    // Two models loaded at once reduce MemAvailable for this one. The fit term already sees that
    // reduced memory; a recommendation must not promise the empty-machine window.
    let (plenty_system, plenty_device) = plenteous();
    let roomy = recommend_chat_window(RecommendationInput {
        architecture: Some(tokens(131_072)),
        memory: granite_memory(),
        system: &plenty_system,
        device: &plenty_device,
        data_bytes: None,
        can_request: true,
    });
    let busy_system = MemoryFacts::known(Some(gigabyte(8.0)), Some(gigabyte(16.0)));
    let busy_device = DeviceMemoryFacts::unavailable("shared with the other loaded model");
    let busy = recommend_chat_window(RecommendationInput {
        architecture: Some(tokens(131_072)),
        memory: granite_memory(),
        system: &busy_system,
        device: &busy_device,
        data_bytes: None,
        can_request: true,
    });
    assert_eq!(roomy.tokens, tokens(131_072));
    assert!(
        busy.tokens < roomy.tokens,
        "the second model's memory must cap this one: {}",
        busy.tokens
    );
    assert!(busy.tokens.get() >= 4_096);
}
