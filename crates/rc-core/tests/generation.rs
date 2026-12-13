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
fn runtime_context_is_an_explicit_supported_request_and_is_not_reported_as_capacity() {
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
    assert_eq!(resolved.working_context, Some(tokens(4096)));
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
