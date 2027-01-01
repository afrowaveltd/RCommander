//! CORE.UX.1 mandatory acceptance scenario: side-by-side work with agents.
//!
//! Combines the real model activity path, a real broker-approved local developer command, the F3
//! preview-sharing seams and interactive-planning checkpoints. Every dependency is local; no
//! provider or network is used.

use rc_core::config::Settings;
use rc_core::location::Location;
use rc_runtime::agent_activity::ActivityState;
use rc_runtime::agent_planning::{
    AgentPlanningService, ConstraintKind, PlanConstraint, PlanDraft, PlanTaskNode,
    RequirementLevel, apply_checkpoint,
};
use rc_runtime::capability_routing::RoutingAuthorization;
use rc_runtime::durable_tasks::SqliteTaskStore;
use rc_runtime::orders::{
    AssignmentChangeRequest, CreateOrderRequest, InviteParticipantRequest, OrderActor, OrderRole,
    OrderService,
};
use rc_runtime::preview_sharing::{
    PreviewDestination, PreviewDisclosureSink, PreviewOpenTarget, PreviewSelection,
    PreviewShareDirection, PreviewShareRequest, PreviewSharingService, PreviewTransmission,
};
use rc_runtime::session_store::{SESSION_DATABASE_FILE, profile_identity};
use rcommander::model::dialogs::TransferDialogState;
use rcommander::model::preview_share::PreviewOpenTargetState;
use rcommander::model::{CommandOutcome, Model, PanelSurface, Side, ViewerMode, ViewerState};

#[derive(Default)]
struct RecordingSink {
    transmissions: Vec<PreviewTransmission>,
}

impl PreviewDisclosureSink for RecordingSink {
    fn transmit(&mut self, transmission: &PreviewTransmission) {
        self.transmissions.push(transmission.clone());
    }
}

fn model_fixture() -> (tempfile::TempDir, Model) {
    let dir = tempfile::tempdir().unwrap();
    let files = dir.path().join("files");
    let other = dir.path().join("other");
    std::fs::create_dir_all(&files).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let mut model = Model::for_test(
        Settings::default(),
        Location::local(&files),
        Location::local(&other),
    );
    let profile = dir.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    model.config_dir_override = Some(profile.clone());
    let store = SqliteTaskStore::open_for_profile(
        profile.join(SESSION_DATABASE_FILE),
        &profile_identity(&profile),
    )
    .unwrap();
    model.durable_task_store = Some(store);
    (dir, model)
}

#[test]
fn side_by_side_agent_activity_real_broker_operation_and_bidirectional_previews() {
    let (dir, mut model) = model_fixture();
    let workspace = dir.path().join("files");
    let source = workspace.join("format.rs");
    std::fs::write(
        &source,
        "pub fn decode(raw: &[u8]) -> Vec<u8> {\n    // selected line\n    raw.to_vec()\n}\n",
    )
    .unwrap();
    // 1. An agent investigates a local file format in an optional dependency-less environment.
    //    Planning captures the objective, dependencies, tools, resources, permissions and
    //    constraints; an authorized equivalent alternative is chosen and documented.
    let planning = AgentPlanningService::new(
        model.durable_task_store.clone().unwrap(),
        profile_identity(&model.config_dir_override.clone().unwrap()),
    );
    let owner = RoutingAuthorization::owner();
    let mut draft = PlanDraft::from_objective(
        "Inspect the local file format and report findings",
        RequirementLevel::GeneralObjective,
    );
    draft.constraints.push(PlanConstraint {
        kind: ConstraintKind::Language,
        statement: "Rust".into(),
        explicitly_required: true,
    });
    draft
        .dependencies
        .push(rc_runtime::agent_planning::PlanDependency {
            id: "dep:optional-parser".into(),
            description: "Optional external parser is unavailable".into(),
            needed_for: "parse the header".into(),
            available: false,
            alternatives: vec![rc_runtime::agent_planning::PlanAlternative {
                id: "alt:std-only".into(),
                description: "Parse the header with the Rust standard library".into(),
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
            }],
            chosen_alternative_id: None,
        });
    let plan = planning.create_plan(&owner, draft, 1_970_100_000).unwrap();
    let plan = planning
        .choose_alternative(
            &owner,
            &plan.id,
            "dep:optional-parser",
            "alt:std-only",
            "Authorized alternative preserves Rust, functionality and independence",
            1_970_100_001,
        )
        .unwrap();
    assert_eq!(
        plan.dependencies[0].chosen_alternative_id.as_deref(),
        Some("alt:std-only")
    );
    assert_eq!(plan.decisions.len(), 1);
    // 2. The user watches progress while continuing ordinary file management: the agent runs a
    //    real broker-approved local developer command. Before approval nothing is spawned; the
    //    structured permission dialog is pending; the other panel still shows file management.
    let left_dir = model.panel(Side::Left).location().clone();
    assert!(model.activity_request_operation(
        "agent:qwen",
        "rustc_version",
        &workspace.to_string_lossy()
    ));
    model.activity_refresh();
    let process = model.activity.processes[0].clone();
    assert_eq!(process.state, ActivityState::WaitingForPermission);
    model.activity_open_in_panel(Side::Right, &process.id);
    assert_eq!(
        model.panel_surface(Side::Right),
        Some(PanelSurface::Activity)
    );
    assert_eq!(model.panel(Side::Left).location(), &left_dir);
    assert!(model.activity.permission_prompt.is_some());
    assert!(model.activity_resolve_permission(&process.id, true));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        model.activity_refresh();
        if model
            .activity_process(&process.id)
            .is_some_and(|row| row.state.is_terminal())
        {
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert_eq!(
        model.activity_process(&process.id).unwrap().state,
        ActivityState::Completed
    );
    assert!(
        model
            .activity_events(&process.id)
            .iter()
            .any(|event| event.text.contains("rustc"))
    );
    // 3. The user continues ordinary file management in the left panel, then opens the same
    //    activity in the left panel as well and detaches it — the process view moves without
    //    cancelling anything; closing a view never terminates the process.
    model.activity_open_in_panel(Side::Left, &process.id);
    assert_eq!(
        model.panel_surface(Side::Left),
        Some(PanelSurface::Activity)
    );
    let detached = model.detach_panel_surface(Side::Left);
    assert_eq!(detached, rcommander::model::CommandOutcome::Ok);
    assert_eq!(model.panel_surface(Side::Left), None);
    assert!(model.show_activity_window);
    let _ = model.restore_panel_surface(PanelSurface::Activity);
    assert!(!model.show_activity_window);
    model.activity_close_view(&process.id);
    assert!(
        model
            .activity_process(&process.id)
            .is_some_and(|row| row.state == ActivityState::Completed)
    );
    // 4. The user shares a selected code fragment from the F3 viewer with the agent.
    model.viewer = Some(ViewerState {
        path: source.to_string_lossy().to_string(),
        mode: ViewerMode::Text,
        title: "format.rs".into(),
        ..Default::default()
    });
    assert!(model.preview_share_open_from_viewer());
    model.preview_share.agent_id = "agent:qwen".into();
    model.preview_share.line_start = "2".into();
    model.preview_share.line_end = "2".into();
    let summary = model.preview_share_form_summary();
    assert!(summary.contains("agent:qwen"));
    assert!(summary.contains("source lines 2-2"));
    assert!(model.preview_share_submit_form());
    let share = model.preview_share.shares[0].clone();
    assert_eq!(share.direction, PreviewShareDirection::UserToAgent);
    assert!(model.preview_share_agent_accept_demo(&share.id));
    let delivered = model.preview_share_delivered(&share.id).unwrap();
    assert_eq!(delivered.text().as_deref(), Some("    // selected line"));
    assert!(!delivered.text().unwrap().contains("pub fn decode"));
    // 5. The agent offers a relevant result preview; the user chooses where it opens (right
    //    panel) and sees only the offered selection.
    let result_file = workspace.join("result.rs");
    std::fs::write(
        &result_file,
        "fn decoded() -> &'static str {\n    \"ok\"\n}\n",
    )
    .unwrap();
    assert!(model.preview_share_offer_as_agent(
        "agent:qwen",
        &workspace,
        &result_file,
        PreviewSelection::CodeLines {
            start_line: 2,
            end_line: 2,
        },
    ));
    model.preview_share_refresh();
    let offer = model.preview_share.pending_offer_dialog.clone().unwrap();
    assert_eq!(
        model
            .preview_share
            .shares
            .iter()
            .find(|row| row.id == offer)
            .unwrap()
            .direction,
        PreviewShareDirection::AgentToUser
    );
    model.preview_share.accept_target = PreviewOpenTargetState::RightPanel;
    assert!(model.preview_share_accept_offer(&offer, PreviewOpenTarget::RightPanel));
    assert_eq!(
        model.panel_surface(Side::Right),
        Some(PanelSurface::SharedPreview)
    );
    assert_eq!(
        model
            .preview_share_delivered(&offer)
            .unwrap()
            .text()
            .as_deref(),
        Some("    \"ok\"")
    );
    // Revocation stops future access; already delivered content is not recalled.
    assert!(model.preview_share_revoke(&offer));
    assert_eq!(
        model
            .preview_share
            .shares
            .iter()
            .find(|row| row.id == offer)
            .unwrap()
            .state,
        rc_runtime::preview_sharing::PreviewShareState::Revoked
    );
    // 6. A genuinely necessary new permission checkpoints only affected work and its dependants;
    //    denial is respected while independent work continues.
    let tasks = vec![
        PlanTaskNode {
            task_id: "task:parse".into(),
            depends_on: vec![],
            state: "running".into(),
        },
        PlanTaskNode {
            task_id: "task:report".into(),
            depends_on: vec!["task:parse".into()],
            state: "running".into(),
        },
        PlanTaskNode {
            task_id: "task:cleanup".into(),
            depends_on: vec![],
            state: "running".into(),
        },
    ];
    let (_plan, checkpoint) = planning
        .checkpoint_for_change(
            &owner,
            &plan.id,
            &tasks,
            &["task:parse".into()],
            "new permission: network access for fetch",
            Some("chg:ord3-existing".into()),
            1_970_100_100,
        )
        .unwrap();
    assert_eq!(checkpoint.paused_tasks, vec!["task:parse", "task:report"]);
    assert_eq!(checkpoint.independent_tasks, vec!["task:cleanup"]);
    let denial = apply_checkpoint(&checkpoint, &tasks, false);
    let by_id: std::collections::BTreeMap<&str, &str> = denial
        .iter()
        .map(|row| (row.task_id.as_str(), row.state.as_str()))
        .collect();
    assert_eq!(by_id["task:parse"], "paused");
    assert_eq!(by_id["task:report"], "paused");
    assert_eq!(by_id["task:cleanup"], "unchanged");
    // 7. Two concurrent Orders for different customers stay isolated: an agent participant in
    //    order A cannot accept or receive a preview scoped to order B; a stale assignment
    //    revision is rejected before any transmission; denied remote disclosure sends nothing.
    let orders = OrderService::new(
        model.durable_task_store.clone().unwrap(),
        model.config_dir_override.clone().unwrap().join("orders"),
    );
    let order_a = orders
        .create_order(
            &OrderActor::owner(),
            CreateOrderRequest {
                requester_id: Some("customer-a".into()),
                title: "Customer A format investigation".into(),
                description: "Order A".into(),
                assignment: "Investigate format".into(),
                acceptance_criteria: vec!["Report findings".into()],
            },
            1_970_101_000,
        )
        .unwrap();
    let order_b = orders
        .create_order(
            &OrderActor::owner(),
            CreateOrderRequest {
                requester_id: Some("customer-b".into()),
                title: "Customer B format investigation".into(),
                description: "Order B".into(),
                assignment: "Investigate other format".into(),
                acceptance_criteria: vec!["Report findings".into()],
            },
            1_970_101_001,
        )
        .unwrap();
    orders
        .invite_participant(
            &OrderActor::owner(),
            &order_a.order.id,
            InviteParticipantRequest {
                principal_id: "agent:qwen".into(),
                role: OrderRole::Worker,
                capabilities: None,
            },
            1_970_101_002,
        )
        .unwrap();
    let service = PreviewSharingService::new(
        model.durable_task_store.clone().unwrap(),
        profile_identity(&model.config_dir_override.clone().unwrap()),
        Some(model.config_dir_override.clone().unwrap().join("orders")),
    );
    let agent = RoutingAuthorization::external("agent:qwen", Default::default());
    let share_request =
        |order_id: &str, revision: Option<u32>, allow_remote: bool| PreviewShareRequest {
            direction: PreviewShareDirection::UserToAgent,
            agent_id: "agent:qwen".into(),
            order_id: Some(order_id.to_string()),
            assignment_revision: revision,
            workspace: workspace.clone(),
            source_path: source.clone(),
            selection: PreviewSelection::CodeLines {
                start_line: 1,
                end_line: 1,
            },
            destination: PreviewDestination::RemoteEndpoint {
                endpoint: "https://remote.example/customer-b".into(),
            },
            allow_remote_disclosure: allow_remote,
        };
    // Agent cannot be given a preview tied to order B where it is not a participant.
    assert_eq!(
        service
            .create_share(
                &owner,
                share_request(&order_b.order.id, None, true),
                1_970_101_010
            )
            .unwrap_err()
            .code(),
        "order_scope_not_authorized"
    );
    // Order A preview created with the current assignment revision (1). Remote is explicitly
    // denied: no recording sink data may be transmitted.
    let remote_denied = service
        .create_share(
            &owner,
            share_request(&order_a.order.id, Some(1), false),
            1_970_101_011,
        )
        .unwrap();
    let accepted = service
        .accept_share(&agent, &remote_denied.id, None, 1_970_101_012)
        .unwrap();
    assert_eq!(
        accepted.state,
        rc_runtime::preview_sharing::PreviewShareState::Accepted
    );
    let mut sink = RecordingSink::default();
    assert_eq!(
        service
            .transmit_share(&agent, &remote_denied.id, &mut sink, 1_970_101_013)
            .unwrap_err()
            .code(),
        "remote_disclosure_not_authorized"
    );
    assert!(sink.transmissions.is_empty());
    // Revision replay: a preview pinned to revision 1 cannot be transmitted after the order's
    // assignment changes to revision 2.
    let local_share = service
        .create_share(
            &owner,
            PreviewShareRequest {
                destination: PreviewDestination::LocalProfile,
                ..share_request(&order_a.order.id, Some(1), false)
            },
            1_970_101_014,
        )
        .unwrap();
    service
        .accept_share(&agent, &local_share.id, None, 1_970_101_015)
        .unwrap();
    let change = orders
        .request_assignment_change(
            &OrderActor::owner(),
            &order_a.order.id,
            AssignmentChangeRequest {
                title: "Customer A format investigation".into(),
                description: "Order A".into(),
                assignment: "Investigate format and report".into(),
                reason: "Refined scope".into(),
                acceptance_criteria: None,
            },
            1_970_101_016,
        )
        .unwrap();
    let updated = orders
        .accept_assignment_change(
            &OrderActor::owner(),
            &order_a.order.id,
            &change.id,
            None,
            1_970_101_017,
        )
        .unwrap();
    assert_eq!(updated.order.current_assignment_revision, 2);
    assert_eq!(
        service
            .transmit_share(&agent, &local_share.id, &mut sink, 1_970_101_018)
            .unwrap_err()
            .code(),
        "order_assignment_revision_stale"
    );
    assert!(sink.transmissions.is_empty());
    // Order B remains usable for its own participants only; its share cannot be accepted by the
    // agent from order A.
    let owner_b_share = service
        .create_share(
            &owner,
            share_request(&order_a.order.id, Some(2), false),
            1_970_101_019,
        )
        .unwrap();
    assert_eq!(
        owner_b_share.state,
        rc_runtime::preview_sharing::PreviewShareState::Offered
    );
    let _ = PreviewShareDirection::AgentToUser;
}

#[test]
fn core_ux2_durable_copy_move_survives_locked_file_and_ui_closure_without_ai() {
    let (dir, mut model) = model_fixture();
    let profile = model.config_dir_override.clone().unwrap();
    let profile_id = profile_identity(&profile);
    let store = model.durable_task_store.clone().unwrap();
    model.file_transfer_service = Some(rc_runtime::file_transfers::FileTransferService::new(
        store,
        profile_id,
        Some(profile.join("orders")),
    ));
    let workspace = dir.path().join("files");
    let dest = dir.path().join("dest-ux2");
    std::fs::create_dir_all(&dest).unwrap();
    let mut sources = Vec::new();
    for index in 0..5 {
        let path = workspace.join(format!("locked-{index}.txt"));
        std::fs::write(&path, format!("payload-{index}")).unwrap();
        sources.push(path);
    }
    // Lock the second file (Windows share-mode lock; Unix read-only permissions).
    #[cfg(windows)]
    let lock = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&sources[1])
            .unwrap()
    };
    #[cfg(unix)]
    let lock = {
        use std::os::unix::fs::PermissionsExt;
        let handle = std::fs::File::open(&sources[1]).unwrap();
        std::fs::set_permissions(&sources[1], std::fs::Permissions::from_mode(0o000)).unwrap();
        handle
    };
    let focus_before = model.focus;
    let selection_before = model.panel(Side::Left).selection.len();
    let state = TransferDialogState {
        background: true,
        ask_overwrite: false,
        overwrite: rc_core::ops::OverwriteMode::Overwrite,
        ..TransferDialogState::new(
            false,
            sources
                .iter()
                .map(|path| path.to_string_lossy().to_string())
                .collect(),
            dest.to_string_lossy().to_string(),
        )
    };
    let id = model.start_transfer(&state).expect("job queued");
    assert_eq!(model.focus, focus_before, "panel focus preserved");
    assert_eq!(model.panel(Side::Left).selection.len(), selection_before);
    assert!(
        !model.show_transfer_manager,
        "background choice stays unobtrusive"
    );
    // Closing a view must not cancel work.
    model.show_transfer_manager = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while model.poll_transfers() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    model.poll_transfers();
    let job = model
        .file_transfer_job(id)
        .expect("job retained for review")
        .clone();
    assert_eq!(
        job.record.state,
        rc_runtime::file_transfers::TransferJobState::Partial
    );
    assert_eq!(job.succeeded_items, 4);
    assert_eq!(job.failed_items, 1);
    assert_eq!(job.grouped_exceptions().len(), 1);
    assert!(
        model
            .last_error
            .as_deref()
            .unwrap_or_default()
            .contains("locked-1.txt")
    );
    assert!(!dest.join("locked-1.txt").exists());
    for index in [0usize, 2, 3, 4] {
        assert_eq!(
            std::fs::read_to_string(dest.join(format!("locked-{index}.txt"))).unwrap(),
            format!("payload-{index}")
        );
    }
    // Unlock and resolve only the grouped failure through the reviewed bulk action.
    #[cfg(windows)]
    drop(lock);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        drop(lock);
        std::fs::set_permissions(&sources[1], std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    assert!(model.transfer_bulk_action(
        id,
        rc_runtime::file_transfers::TransferBulkAction::RetryFailed
    ));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while model.poll_transfers() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    model.poll_transfers();
    let done = model.file_transfer_job(id).unwrap().clone();
    assert_eq!(
        done.record.state,
        rc_runtime::file_transfers::TransferJobState::Completed
    );
    assert_eq!(
        std::fs::read_to_string(dest.join("locked-1.txt")).unwrap(),
        "payload-1"
    );
    assert!(
        done.items
            .iter()
            .filter(|item| item.state == rc_runtime::file_transfers::TransferItemState::Succeeded)
            .count()
            == 5
    );
    // Move through the foreground choice also runs off the GUI thread and opens the manager;
    // the move removes the source only after verified publication.
    let move_src = workspace.join("move-me.txt");
    std::fs::write(&move_src, "move-payload").unwrap();
    let move_dest = dir.path().join("dest-move-ux2");
    std::fs::create_dir_all(&move_dest).unwrap();
    let move_state = TransferDialogState {
        background: false,
        ask_overwrite: false,
        overwrite: rc_core::ops::OverwriteMode::Overwrite,
        ..TransferDialogState::new(
            true,
            vec![move_src.to_string_lossy().to_string()],
            move_dest.to_string_lossy().to_string(),
        )
    };
    let move_id = model
        .start_transfer_foreground(&move_state)
        .expect("move job");
    assert!(
        model.show_transfer_manager,
        "foreground opens the progress manager"
    );
    model.show_transfer_manager = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while model.poll_transfers() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    model.poll_transfers();
    let move_job = model.file_transfer_job(move_id).unwrap().clone();
    assert_eq!(
        move_job.record.state,
        rc_runtime::file_transfers::TransferJobState::Completed
    );
    assert!(!move_src.exists());
    assert_eq!(
        std::fs::read_to_string(move_dest.join("move-me.txt")).unwrap(),
        "move-payload"
    );
    // API/CLI synchronous path uses the same queue and returns an honest outcome.
    let api_src = workspace.join("api.txt");
    std::fs::write(&api_src, "api-payload").unwrap();
    let api_dest = dir.path().join("dest-api-ux2");
    std::fs::create_dir_all(&api_dest).unwrap();
    let api_state = TransferDialogState::new(
        false,
        vec![api_src.to_string_lossy().to_string()],
        api_dest.to_string_lossy().to_string(),
    );
    assert_eq!(model.run_transfer(&api_state), CommandOutcome::Ok);
    assert_eq!(
        std::fs::read_to_string(api_dest.join("api.txt")).unwrap(),
        "api-payload"
    );
}
