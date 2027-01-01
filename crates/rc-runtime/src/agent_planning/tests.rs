use super::*;
use crate::durable_tasks::SqliteTaskStore;
use crate::session_store::{SESSION_DATABASE_FILE, profile_identity};

fn fixture() -> (
    tempfile::TempDir,
    AgentPlanningService,
    RoutingAuthorization,
) {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    let profile_id = profile_identity(&profile);
    let store = SqliteTaskStore::open_for_profile(profile.join(SESSION_DATABASE_FILE), &profile_id)
        .unwrap();
    let service = AgentPlanningService::new(store, profile_id);
    (dir, service, RoutingAuthorization::owner())
}

fn alternative(id: &str, language: Option<&str>) -> PlanAlternative {
    PlanAlternative {
        id: id.into(),
        description: format!("Alternative {id}"),
        language: language.map(str::to_string),
        authorized: true,
        preserves_functionality: true,
        preserves_language: true,
        preserves_performance: true,
        preserves_hardware: true,
        preserves_compatibility: true,
        preserves_cost: true,
        preserves_maintainability: true,
        preserves_independence: true,
    }
}

#[test]
fn planning_captures_dependencies_tools_resources_permissions_and_persists_decisions() {
    let (_dir, service, auth) = fixture();
    let now = 1_970_000_000;
    let mut draft = PlanDraft::from_objective(
        "Build a local report generator for the project",
        RequirementLevel::GeneralObjective,
    );
    draft.dependencies.push(PlanDependency {
        id: "dep:git".into(),
        description: "Git binary for repository metadata".into(),
        needed_for: "collect commit context".into(),
        available: false,
        alternatives: vec![alternative("alt:git-cli", None)],
        chosen_alternative_id: None,
    });
    draft
        .tools_required
        .push("file_manager_mcp__read_text_file".into());
    draft.resources_required.push("bounded CPU and disk".into());
    draft
        .permissions_required
        .push("project.workspace.read".into());
    draft.constraints.push(PlanConstraint {
        kind: ConstraintKind::Language,
        statement: "Implementation must remain in Rust".into(),
        explicitly_required: true,
    });
    draft.constraints.push(PlanConstraint {
        kind: ConstraintKind::Cost,
        statement: "No paid inference".into(),
        explicitly_required: true,
    });
    let plan = service.create_plan(&auth, draft, now).unwrap();
    assert_eq!(plan.requirement_level, RequirementLevel::GeneralObjective);
    assert_eq!(plan.dependencies.len(), 1);
    assert_eq!(plan.tools_required.len(), 1);
    assert_eq!(plan.resources_required.len(), 1);
    assert_eq!(plan.permissions_required.len(), 1);
    assert_eq!(plan.constraints.len(), 2);
    assert!(plan.verify_digest());
    // Authorized equivalent alternative is chosen and documented as a decision/deviation.
    let updated = service
        .choose_alternative(
            &auth,
            &plan.id,
            "dep:git",
            "alt:git-cli",
            "Git CLI is available locally and preserves functionality and language.",
            now + 1,
        )
        .unwrap();
    let dependency = &updated.dependencies[0];
    assert!(dependency.available);
    assert_eq!(
        dependency.chosen_alternative_id.as_deref(),
        Some("alt:git-cli")
    );
    assert_eq!(updated.decisions.len(), 1);
    assert_eq!(
        updated.decisions[0].alternatives_considered,
        vec!["alt:git-cli"]
    );
    assert!(updated.decisions[0].deviation.is_some());
    assert!(updated.verify_digest());
    let reloaded = service.load_plan(&plan.id).unwrap().unwrap();
    assert_eq!(reloaded.decisions.len(), 1);
    assert_eq!(service.list_plans().unwrap().len(), 1);
    assert!(service.load_plan("plan:missing").unwrap().is_none());
}

#[test]
fn explicit_rust_requirement_cannot_be_silently_replaced_by_python_or_non_equivalent_alternative() {
    let (_dir, service, auth) = fixture();
    let now = 1_970_001_000;
    let mut draft = PlanDraft::from_objective(
        "Write the file format parser in Rust",
        RequirementLevel::DetailedRequirements,
    );
    draft.constraints.push(PlanConstraint {
        kind: ConstraintKind::Language,
        statement: "Rust".into(),
        explicitly_required: true,
    });
    draft.dependencies.push(PlanDependency {
        id: "dep:parser".into(),
        description: "Parser implementation language".into(),
        needed_for: "parse the binary format".into(),
        available: false,
        alternatives: vec![
            PlanAlternative {
                id: "alt:python".into(),
                description: "Use Python instead because it is quicker to write".into(),
                language: Some("Python".into()),
                authorized: true,
                preserves_functionality: true,
                preserves_language: false,
                preserves_performance: false,
                preserves_hardware: true,
                preserves_compatibility: true,
                preserves_cost: true,
                preserves_maintainability: true,
                preserves_independence: true,
            },
            PlanAlternative {
                id: "alt:rust-std-only".into(),
                description: "Stay in Rust with the standard library only".into(),
                language: Some("Rust".into()),
                authorized: true,
                preserves_functionality: true,
                preserves_language: true,
                preserves_performance: true,
                preserves_hardware: true,
                preserves_compatibility: true,
                preserves_cost: true,
                preserves_maintainability: true,
                preserves_independence: true,
            },
        ],
        chosen_alternative_id: None,
    });
    let plan = service.create_plan(&auth, draft.clone(), now).unwrap();
    let refused = service
        .choose_alternative(
            &auth,
            &plan.id,
            "dep:parser",
            "alt:python",
            "Python would be faster to prototype",
            now + 1,
        )
        .unwrap_err();
    assert_eq!(refused.code(), "required_language_replacement_refused");
    // Even if preserves_language were claimed true, an explicitly required Rust constraint still
    // refuses an alternative in another language.
    let mut sneaky = draft;
    sneaky.dependencies[0].alternatives[0].preserves_language = true;
    let plan2 = service.create_plan(&auth, sneaky, now + 2).unwrap();
    let refused = service
        .choose_alternative(
            &auth,
            &plan2.id,
            "dep:parser",
            "alt:python",
            "Use Python",
            now + 3,
        )
        .unwrap_err();
    assert_eq!(refused.code(), "required_language_replacement_refused");
    let accepted = service
        .choose_alternative(
            &auth,
            &plan.id,
            "dep:parser",
            "alt:rust-std-only",
            "Keeps the explicitly required Rust implementation",
            now + 4,
        )
        .unwrap();
    assert_eq!(
        accepted.dependencies[0].chosen_alternative_id.as_deref(),
        Some("alt:rust-std-only")
    );
    assert!(accepted.decisions[0].rationale.contains("Rust"));
}

#[test]
fn new_permission_checkpoint_pauses_only_affected_tasks_and_their_dependants() {
    let (_dir, service, auth) = fixture();
    let now = 1_970_002_000;
    let draft = PlanDraft::from_objective(
        "Two independent workstreams",
        RequirementLevel::GeneralObjective,
    );
    let plan = service.create_plan(&auth, draft, now).unwrap();
    let tasks = vec![
        PlanTaskNode {
            task_id: "task:a".into(),
            depends_on: vec![],
            state: "running".into(),
        },
        PlanTaskNode {
            task_id: "task:b".into(),
            depends_on: vec!["task:a".into()],
            state: "running".into(),
        },
        PlanTaskNode {
            task_id: "task:c".into(),
            depends_on: vec![],
            state: "running".into(),
        },
        PlanTaskNode {
            task_id: "task:d".into(),
            depends_on: vec!["task:c".into()],
            state: "running".into(),
        },
    ];
    let (updated, checkpoint) = service
        .checkpoint_for_change(
            &auth,
            &plan.id,
            &tasks,
            &["task:a".into()],
            "new permission required: network access for task:a",
            Some("chg:ord3-existing".into()),
            now + 1,
        )
        .unwrap();
    assert!(updated.awaiting_planning_decision);
    assert_eq!(
        updated.change_request_id.as_deref(),
        Some("chg:ord3-existing")
    );
    assert_eq!(checkpoint.paused_tasks, vec!["task:a", "task:b"]);
    assert_eq!(checkpoint.independent_tasks, vec!["task:c", "task:d"]);
    assert_eq!(
        checkpoint.change_request_id.as_deref(),
        Some("chg:ord3-existing")
    );
    // When permission is denied, affected work stays paused/checkpointed and independent work
    // continues unchanged.
    let denied = apply_checkpoint(&checkpoint, &tasks, false);
    let by_id: BTreeMap<&str, &PlanTaskStateUpdate> = denied
        .iter()
        .map(|row| (row.task_id.as_str(), row))
        .collect();
    assert_eq!(by_id["task:a"].state, "paused");
    assert_eq!(by_id["task:b"].state, "paused");
    assert!(
        by_id["task:a"]
            .reason
            .as_deref()
            .unwrap()
            .contains("permission_denied")
    );
    assert_eq!(by_id["task:c"].state, "unchanged");
    assert_eq!(by_id["task:d"].state, "unchanged");
    assert!(by_id["task:c"].reason.is_none());
    // When permission is granted, affected work still returns to the planning step first.
    let granted = apply_checkpoint(&checkpoint, &tasks, true);
    let by_id: BTreeMap<&str, &PlanTaskStateUpdate> = granted
        .iter()
        .map(|row| (row.task_id.as_str(), row))
        .collect();
    assert_eq!(by_id["task:a"].state, "paused");
    assert!(
        by_id["task:a"]
            .reason
            .as_deref()
            .unwrap()
            .contains("returned_to_planning")
    );
    assert_eq!(by_id["task:c"].state, "unchanged");
    // Unknown directly-affected ids are not invented as tasks; nothing independent is paused.
    let checkpoint = checkpoint_change(
        &updated,
        &tasks,
        &["task:missing".into()],
        "unrelated",
        None,
        now + 2,
    );
    assert!(checkpoint.paused_tasks.is_empty());
    assert_eq!(checkpoint.independent_tasks.len(), 4);
}

#[test]
fn explanation_adapts_detail_to_experience_level_with_identical_safety_warnings() {
    let explanation = PlanExplanation {
        headline: "A new permission is required before the parser task can continue.".into(),
        required_changes: vec![
            "Pause task:a and its dependant task:b".into(),
            "Return to the planning step for approval".into(),
        ],
        safety_warnings: vec![
            "Sharing the input file with a remote service discloses its contents.".into(),
            "Independent tasks continue unchanged.".into(),
        ],
        technical_details: vec![
            "change_request_id=chg:ord3-existing".into(),
            "permission=network.http".into(),
        ],
        alternatives_note: Some(
            "std-only Rust alternative preserves language and independence".into(),
        ),
    };
    let simple = adapt_explanation(ExperienceLevel::Simple, &explanation);
    let advanced = adapt_explanation(ExperienceLevel::Advanced, &explanation);
    let full = adapt_explanation(ExperienceLevel::Full, &explanation);
    // Same quality standard: headline, every required action and every safety warning are present
    // at every level.
    for rendered in [&simple, &advanced, &full] {
        assert!(rendered.contains(&explanation.headline));
        for change in &explanation.required_changes {
            assert!(rendered.contains(change));
        }
        for warning in &explanation.safety_warnings {
            assert!(rendered.contains(warning), "missing warning in {rendered}");
            assert!(rendered.contains("Warning:"));
        }
    }
    // Only the amount of technical detail changes.
    assert!(!simple.contains("change_request_id="));
    assert!(!advanced.contains("change_request_id="));
    assert!(full.contains("change_request_id="));
    assert!(full.len() > advanced.len());
    assert!(advanced.contains("Alternatives:"));
    assert_eq!(
        ExperienceLevel::parse("simple"),
        Some(ExperienceLevel::Simple)
    );
    assert_eq!(ExperienceLevel::parse("FULL"), Some(ExperienceLevel::Full));
    assert_eq!(ExperienceLevel::parse("other"), None);
}
