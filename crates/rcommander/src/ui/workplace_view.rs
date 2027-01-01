//! Native read-only Workplace view (Milestone 2E.2 section 9).
//!
//! Three hosts share the same drawing code: left panel, right panel and the detached window.
//! Every displayed fact comes from [`rc_runtime::workplace_tasks`] or the existing 2E.1 proposal
//! read model; this module adds presentation only. It never starts an operation, grants a
//! permission, approves a proposal or injects instructions into an agent.

use crate::model::workplace::WorkplaceSelection;
use crate::model::{Model, PanelSurface, Side};
use crate::theme::Palette;
use crate::ui::panel_bar;
use egui::RichText;
use rc_runtime::workplace_tasks::{WorkplaceAgentSummary, WorkplaceTaskCard};
use rc_runtime::workplace_view::WorkplaceProposalItem;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WorkplaceAction {
    Refresh,
    SelectOrder(String),
    ToggleOrderCreate,
    RefreshOrders,
    SelectAgent(String),
    SelectTask(String),
    SelectProposal(String),
    SelectBackground(String),
    ClearBackgroundSelection,
    ToggleFilter(String),
    ClearFilter,
    LoadMoreTasks,
    LoadOlderActivity,
    OpenSetupGuide,
    Copy(String),
    AcknowledgeEvent(String),
    DismissEvent(String),
    StopObservation(String),
    ReviewContinuation(String),
    ApproveContinuation(String),
    DeclineContinuation(String),
    DeferContinuation(String),
    PreviewEvidence(String),
    PreviewMoreEvidence,
    ClearNotice,
    SelectExternal(String),
    ApproveExternal(String),
    RejectExternal(String),
    RevokeExternal(String),
    CloseExternal(String),
    SelectConversation(String),
    AcceptWorkResult(String),
    CancelConversation(String),
    SelectRound(String),
    ToggleRoundCreate,
    CreateRound,
    DiscloseRound(String),
    CancelRound(String),
    CloseRound(String, String),
    SubmitRoundOpinion(String),
    PostRoundMessage(String),
    SelectSeries(String),
    ToggleSeriesCreate,
    CreateSeries,
    DiscloseSeriesRound(String, String),
    StartNextSeriesRound(String),
    CompleteSeries(String),
    CancelSeries(String),
    SelectMailbox(String),
    SelectMailboxFolder(String),
    RefreshMailbox,
    SelectMailboxMessage(String),
    MailboxMarkRead(String, bool),
    MailboxFlag(String, bool),
    MailboxFolderAction(String, String),
    BeginMailboxCompose,
    BeginMailboxReply(String),
    BeginMailboxForward(String),
    SendMailboxCompose,
    SaveMailboxDraft,
    CancelMailboxCompose,
    EditMailboxDraft(String),
    DiscardMailboxDraft(String),
}

pub fn show(ctx: &egui::Context, model: &mut Model, palette: &Palette) -> bool {
    let mut open = true;
    let mut restored = false;
    egui::Window::new(model.t("workplace.title"))
        .open(&mut open)
        .resizable(true)
        .default_size([1040.0, 660.0])
        .show(ctx, |ui| {
            restored = body(ui, model, palette, None);
        });
    !open || restored
}

pub fn embedded(ui: &mut egui::Ui, model: &mut Model, palette: &Palette, side: Side) {
    egui::Frame::new()
        .fill(palette.background)
        .stroke(egui::Stroke::new(1.0, palette.panel_border))
        .inner_margin(egui::Margin::same(4))
        .show(ui, |ui| {
            let _ = body(ui, model, palette, Some(side));
        });
}

/// Returns true when a detached window asked to be restored into a panel.
fn body(ui: &mut egui::Ui, model: &mut Model, palette: &Palette, place: Option<Side>) -> bool {
    let bar = panel_bar::surface_header(ui, model, palette, place, PanelSurface::Workplace);
    if panel_bar::apply(model, place, PanelSurface::Workplace, bar) {
        return place.is_none();
    }
    ui.separator();
    ui.horizontal(|ui| {
        if ui.button(model.t("toolkit.open")).clicked() {
            model.toolkit.open = true;
            model.toolkit_refresh();
        }
        if ui.button(model.t("workplace.capability")).clicked() {
            model.capability.open = true;
            model.capability_providers();
        }
    });
    if let Some(failure) = model.workplace.storage_failure.clone() {
        wrapped(
            ui,
            RichText::new(model.tf("workplace.storage.unavailable", &[("code", &failure.code)]))
                .color(palette.warning),
        );
        return false;
    }
    if model.workplace.overview.is_none() {
        model.refresh_workplace();
    }
    let mut actions: Vec<WorkplaceAction> = Vec::new();
    draw_overview(ui, model, palette, &mut actions);
    ui.separator();
    let available = ui.available_size();
    if available.x >= 720.0 {
        let left_width = (available.x * 0.56).clamp(320.0, 720.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(left_width, available.y.max(120.0)),
                egui::Layout::top_down(egui::Align::Min),
                |ui| draw_left_column(ui, model, palette, &mut actions),
            );
            ui.separator();
            ui.allocate_ui_with_layout(
                egui::vec2(
                    (available.x - left_width - 16.0).max(220.0),
                    available.y.max(120.0),
                ),
                egui::Layout::top_down(egui::Align::Min),
                |ui| draw_detail(ui, model, palette, &mut actions),
            );
        });
    } else {
        egui::ScrollArea::vertical()
            .id_salt("workplace_narrow")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                draw_left_column(ui, model, palette, &mut actions);
                ui.separator();
                draw_detail(ui, model, palette, &mut actions);
            });
    }
    apply_actions(ui.ctx(), model, actions);
    let ctx = ui.ctx().clone();
    crate::ui::toolkit_view::window(&ctx, model, palette);
    crate::ui::capability_view::window(&ctx, model, palette);
    false
}

fn apply_actions(ctx: &egui::Context, model: &mut Model, actions: Vec<WorkplaceAction>) {
    for action in actions {
        match action {
            WorkplaceAction::Refresh => model.refresh_workplace(),
            WorkplaceAction::SelectOrder(id) => model.select_workplace_order(&id),
            WorkplaceAction::ToggleOrderCreate => {
                model.orders_toggle_create();
                if model.orders_ui.create_open
                    && !matches!(model.workplace.selection, WorkplaceSelection::Order(_))
                {
                    model.workplace.selection = WorkplaceSelection::Order(String::new());
                }
            }
            WorkplaceAction::RefreshOrders => model.orders_refresh(),
            WorkplaceAction::SelectAgent(id) => model.select_workplace_agent(&id),
            WorkplaceAction::SelectTask(id) => model.select_workplace_task(&id),
            WorkplaceAction::SelectProposal(id) => model.select_workplace_proposal(&id),
            WorkplaceAction::SelectBackground(id) => model.select_workplace_background(&id),
            WorkplaceAction::ClearBackgroundSelection => {
                if matches!(model.workplace.selection, WorkplaceSelection::Background(_)) {
                    model.clear_workplace_selection();
                }
            }
            WorkplaceAction::ToggleFilter(id) => model.toggle_workplace_agent_filter(&id),
            WorkplaceAction::ClearFilter => model.clear_workplace_agent_filter(),
            WorkplaceAction::LoadMoreTasks => model.load_more_workplace_tasks(),
            WorkplaceAction::LoadOlderActivity => model.load_older_workplace_activity(),
            WorkplaceAction::OpenSetupGuide => {
                let _ = model.execute("cm_setupguide");
            }
            WorkplaceAction::Copy(text) => ctx.copy_text(text),
            WorkplaceAction::AcknowledgeEvent(event_id) => {
                let _ = model.owner_acknowledge_continuation_event(&event_id);
            }
            WorkplaceAction::DismissEvent(event_id) => {
                let _ = model.owner_dismiss_continuation_event(&event_id);
            }
            WorkplaceAction::StopObservation(wait_id) => {
                let _ = model.owner_stop_wait_observation(&wait_id);
            }
            WorkplaceAction::ReviewContinuation(event_id) => {
                if let Err(error) = model.refresh_continuation_review(&event_id) {
                    model.workplace.continuation_notice = Some(blocked_notice(
                        error
                            .blocks()
                            .first()
                            .map(|block| block.code().to_string())
                            .unwrap_or_else(|| error.primary_code()),
                    ));
                }
            }
            WorkplaceAction::ApproveContinuation(event_id) => {
                if let Err(error) = model.approve_continuation_from_review(&event_id, None)
                    && model.workplace.continuation_notice.is_none()
                {
                    model.workplace.continuation_notice = Some(blocked_notice(
                        error
                            .blocks()
                            .first()
                            .map(|block| block.code().to_string())
                            .unwrap_or_else(|| error.primary_code()),
                    ));
                }
            }
            WorkplaceAction::DeclineContinuation(event_id) => {
                if let Err(error) = model.owner_decline_continuation(&event_id, None) {
                    model.workplace.continuation_notice = Some(blocked_notice(
                        error
                            .blocks()
                            .first()
                            .map(|block| block.code().to_string())
                            .unwrap_or_else(|| error.primary_code()),
                    ));
                }
            }
            WorkplaceAction::DeferContinuation(event_id) => {
                if let Err(error) = model.owner_defer_continuation(&event_id, None) {
                    model.workplace.continuation_notice = Some(blocked_notice(
                        error
                            .blocks()
                            .first()
                            .map(|block| block.code().to_string())
                            .unwrap_or_else(|| error.primary_code()),
                    ));
                }
            }
            WorkplaceAction::PreviewEvidence(evidence_id) => {
                if let Err(code) = model.owner_preview_evidence(
                    &evidence_id,
                    0,
                    rc_runtime::evidence_preview::DEFAULT_PREVIEW_BYTES,
                ) {
                    model.workplace.evidence_preview_error = Some(code);
                    model.workplace.evidence_preview = None;
                }
            }
            WorkplaceAction::PreviewMoreEvidence => {
                if let Err(code) = model.owner_preview_more_evidence() {
                    model.workplace.evidence_preview_error = Some(code);
                }
            }
            WorkplaceAction::ClearNotice => {
                model.workplace.continuation_notice = None;
            }
            WorkplaceAction::SelectExternal(id) => {
                model.select_workplace_external_session(&id);
            }
            WorkplaceAction::ApproveExternal(id) => {
                model.approve_workplace_external_session(&id);
            }
            WorkplaceAction::RejectExternal(id) => {
                model.reject_workplace_external_session(&id);
            }
            WorkplaceAction::RevokeExternal(id) => {
                model.revoke_workplace_external_session(&id);
            }
            WorkplaceAction::CloseExternal(id) => {
                model.close_workplace_external_session(&id);
            }
            WorkplaceAction::SelectConversation(id) => {
                model.select_workplace_conversation(&id);
            }
            WorkplaceAction::AcceptWorkResult(id) => {
                model.accept_workplace_work_result(&id);
            }
            WorkplaceAction::CancelConversation(id) => {
                model.cancel_workplace_conversation(&id);
            }
            WorkplaceAction::SelectRound(id) => {
                model.select_workplace_round(&id);
            }
            WorkplaceAction::ToggleRoundCreate => {
                model.workplace.round_create_open = !model.workplace.round_create_open;
                model.workplace.round_notice = None;
            }
            WorkplaceAction::CreateRound => {
                model.create_workplace_round();
            }
            WorkplaceAction::DiscloseRound(id) => {
                model.disclose_workplace_round(&id);
            }
            WorkplaceAction::CancelRound(id) => {
                model.cancel_workplace_round(&id);
            }
            WorkplaceAction::CloseRound(id, outcome) => {
                model.close_workplace_round(&id, &outcome);
            }
            WorkplaceAction::SubmitRoundOpinion(id) => {
                model.submit_workplace_round_opinion(&id);
            }
            WorkplaceAction::PostRoundMessage(id) => {
                model.post_workplace_round_message(&id);
            }
            WorkplaceAction::SelectSeries(id) => {
                model.select_workplace_series(&id);
            }
            WorkplaceAction::ToggleSeriesCreate => {
                model.workplace.series_create_open = !model.workplace.series_create_open;
                model.workplace.series_notice = None;
            }
            WorkplaceAction::CreateSeries => {
                model.create_workplace_series();
            }
            WorkplaceAction::DiscloseSeriesRound(series_id, round_id) => {
                model.disclose_workplace_series_round(&series_id, &round_id);
            }
            WorkplaceAction::StartNextSeriesRound(series_id) => {
                model.start_next_workplace_series_round(&series_id);
            }
            WorkplaceAction::CompleteSeries(series_id) => {
                model.complete_workplace_series(&series_id);
            }
            WorkplaceAction::CancelSeries(series_id) => {
                model.cancel_workplace_series(&series_id);
            }
            WorkplaceAction::SelectMailbox(id) => {
                model.select_workplace_mailbox(&id);
            }
            WorkplaceAction::SelectMailboxFolder(folder) => {
                if let Some(folder) = rc_runtime::mailbox::MailboxFolder::parse(&folder) {
                    model.set_workplace_mailbox_folder(folder);
                }
            }
            WorkplaceAction::RefreshMailbox => {
                model.refresh_workplace_mailbox();
            }
            WorkplaceAction::SelectMailboxMessage(id) => {
                model.select_workplace_mailbox_message(&id);
            }
            WorkplaceAction::MailboxMarkRead(id, read) => {
                model.workplace_mailbox_mark_read(&id, read);
            }
            WorkplaceAction::MailboxFlag(id, starred) => {
                model.workplace_mailbox_flag(&id, starred);
            }
            WorkplaceAction::MailboxFolderAction(id, action) => {
                model.workplace_mailbox_folder_action(&id, &action);
            }
            WorkplaceAction::BeginMailboxCompose => {
                model.begin_workplace_mailbox_compose();
            }
            WorkplaceAction::BeginMailboxReply(id) => {
                model.begin_workplace_mailbox_reply(&id);
            }
            WorkplaceAction::BeginMailboxForward(id) => {
                model.begin_workplace_mailbox_forward(&id);
            }
            WorkplaceAction::SendMailboxCompose => {
                model.send_workplace_mailbox_message();
            }
            WorkplaceAction::SaveMailboxDraft => {
                model.save_workplace_mailbox_draft();
            }
            WorkplaceAction::CancelMailboxCompose => {
                model.cancel_workplace_mailbox_compose();
            }
            WorkplaceAction::EditMailboxDraft(id) => {
                model.edit_workplace_mailbox_draft(&id);
            }
            WorkplaceAction::DiscardMailboxDraft(id) => {
                model.workplace_mailbox_discard_draft(&id);
            }
        }
    }
}

fn blocked_notice(code: String) -> crate::model::continuation::ContinuationNotice {
    crate::model::continuation::ContinuationNotice {
        outcome: "blocked".into(),
        block_codes: vec![code],
        ..Default::default()
    }
}

fn lifecycle_icon(state: rc_runtime::workplace_tasks::WorkplaceLifecycleState) -> &'static str {
    use rc_runtime::workplace_tasks::WorkplaceLifecycleState as S;
    match state {
        S::Waiting => "◌",
        S::ObservationActive => "◉",
        S::ObservationUnavailable => "⚠",
        S::ResultAvailable => "◆",
        S::AwaitingAcknowledgement => "!",
        S::AwaitingOwnerDecision => "?",
        S::ReadyForContinuation => "▸",
        S::ContinuationBlocked => "⛔",
        S::ReconciliationRequired => "⚠",
        S::Continued => "✔",
        S::Superseded => "✕",
    }
}

fn draw_overview(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    actions: &mut Vec<WorkplaceAction>,
) {
    let state = &model.workplace;
    let Some(overview) = &state.overview else {
        ui.label(RichText::new(model.t("workplace.empty.agents")).color(palette.hidden));
        return;
    };
    let now = chrono::Local::now().timestamp();
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(model.t("workplace.section.agents")).strong());
        ui.label(
            RichText::new(model.tf(
                "workplace.header.summary",
                &[
                    ("agents", &overview.agents.len().to_string()),
                    ("tasks", &overview.statistics.total.to_string()),
                    ("background", &overview.background.len().to_string()),
                ],
            ))
            .small()
            .color(palette.hidden),
        );
        if ui.button(model.t("workplace.refresh")).clicked() {
            actions.push(WorkplaceAction::Refresh);
        }
        if let Some(status) = model.durable_proposal_recovery_status()
            && !status.is_complete()
        {
            ui.label(
                RichText::new(model.tf(
                    "workplace.recovery.in_progress",
                    &[
                        ("processed", &status.processed.to_string()),
                        ("total", &status.total_eligible.to_string()),
                    ],
                ))
                .small()
                .color(palette.directory),
            );
        }
        if let Some(report) = model.durable_task_reconciliation_report()
            && (report.tasks_interrupted > 0 || report.waits_observation_unavailable > 0)
        {
            ui.label(
                RichText::new(model.tf(
                    "workplace.recovery.reconciled",
                    &[
                        ("tasks", &report.tasks_interrupted.to_string()),
                        ("waits", &report.waits_observation_unavailable.to_string()),
                    ],
                ))
                .small()
                .color(palette.warning),
            );
        }
    });
    // Agent strip: horizontal scrolling wrapper for larger agent groups.
    egui::ScrollArea::horizontal()
        .id_salt("workplace_agents")
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                if overview.agents.is_empty() {
                    ui.label(
                        RichText::new(model.t("workplace.empty.agents")).color(palette.hidden),
                    );
                }
                for agent in &overview.agents {
                    draw_agent_card(ui, model, palette, agent, state, actions);
                }
            });
        });
    ui.add_space(4.0);
    // Background-operation tabs.
    ui.horizontal_wrapped(|ui| {
        let mut tab = egui::Button::new(model.t("workplace.activity.all"));
        if !matches!(state.selection, WorkplaceSelection::Background(_)) {
            tab = tab.fill(palette.selected_background);
        }
        if ui.add(tab).clicked() {
            actions.push(WorkplaceAction::ClearBackgroundSelection);
        }
        if overview.background.is_empty() {
            ui.label(
                RichText::new(model.t("workplace.empty.background"))
                    .color(palette.hidden)
                    .small(),
            );
        }
        for operation in &overview.background {
            let selected = matches!(
                &state.selection,
                WorkplaceSelection::Background(id) if id == &operation.id
            );
            let label = format!(
                "{}{} · {} · {}",
                if operation.attention_required {
                    "⚠ "
                } else {
                    ""
                },
                clip(&operation.title, 42),
                model.t(&operation.state_key),
                format_duration(operation.elapsed_seconds)
            );
            let mut button = egui::Button::new(label);
            if selected {
                button = button.fill(palette.selected_background);
            }
            if ui
                .add(button)
                .on_hover_text(model.t("workplace.detail.background"))
                .clicked()
            {
                actions.push(WorkplaceAction::SelectBackground(operation.id.clone()));
            }
        }
    });
    if !state.external_sessions.is_empty() {
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(model.t("workplace.external.section")).strong());
            for session in &state.external_sessions {
                let selected = matches!(
                    &state.selection,
                    WorkplaceSelection::ExternalSession(id) if id == &session.id
                );
                let label = format!(
                    "{} {} · {} · {}",
                    if session.waiting_for_owner {
                        "?"
                    } else {
                        "•"
                    },
                    clip(&session.client_display_name, 28),
                    short_agent(&session.logical_agent_id),
                    model.t(&session.state_key),
                );
                let mut button = egui::Button::new(label);
                if selected {
                    button = button.fill(palette.selected_background);
                }
                if ui
                    .add(button)
                    .on_hover_text(model.t("workplace.external.detail"))
                    .clicked()
                {
                    actions.push(WorkplaceAction::SelectExternal(session.id.clone()));
                }
            }
        });
    }
    if !state.rounds.is_empty() || state.round_create_open {
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(model.t("workplace.round.section")).strong());
            if ui.button(model.t("workplace.round.new")).clicked() {
                actions.push(WorkplaceAction::ToggleRoundCreate);
            }
            for round in &state.rounds {
                let selected = matches!(
                    &state.selection,
                    WorkplaceSelection::Round(id) if id == &round.id
                );
                let label = format!(
                    "{} {} · {} · {}/{}",
                    if round.needs_owner { "⚠" } else { "•" },
                    clip(&round.title, 32),
                    model.t(&round.state_key),
                    round.responses_submitted,
                    round.participants_total,
                );
                let mut button = egui::Button::new(label);
                if selected {
                    button = button.fill(palette.selected_background);
                }
                if ui
                    .add(button)
                    .on_hover_text(model.t("workplace.round.detail"))
                    .clicked()
                {
                    actions.push(WorkplaceAction::SelectRound(round.id.clone()));
                }
            }
        });
    }
    if !state.mailboxes.is_empty() {
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(model.t("workplace.mailbox.section")).strong());
            for mailbox in &state.mailboxes {
                let selected = matches!(
                    &state.selection,
                    WorkplaceSelection::Mailbox(id) if id == &mailbox.mailbox_id
                );
                let label = format!(
                    "✉ {} · {}",
                    clip(&mailbox.display_name, 24),
                    mailbox.address
                );
                let mut button = egui::Button::new(label);
                if selected {
                    button = button.fill(palette.selected_background);
                }
                if ui
                    .add(button)
                    .on_hover_text(model.t("workplace.mailbox.detail"))
                    .clicked()
                {
                    actions.push(WorkplaceAction::SelectMailbox(mailbox.mailbox_id.clone()));
                }
            }
        });
    }
    if !state.series.is_empty() || state.series_create_open {
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(model.t("workplace.series.section")).strong());
            if ui.button(model.t("workplace.series.new")).clicked() {
                actions.push(WorkplaceAction::ToggleSeriesCreate);
            }
            for series in &state.series {
                let selected = matches!(
                    &state.selection,
                    WorkplaceSelection::Series(id) if id == &series.series_id
                );
                let label = format!(
                    "{} {} · {} · {}/{} · {}",
                    if series.state_code == "active" {
                        "•"
                    } else {
                        "✓"
                    },
                    clip(&series.title, 32),
                    model.t(&series.state_key),
                    series.rounds_completed,
                    series.rounds_total,
                    series.findings_active,
                );
                let mut button = egui::Button::new(label);
                if selected {
                    button = button.fill(palette.selected_background);
                }
                if ui
                    .add(button)
                    .on_hover_text(model.t("workplace.series.detail"))
                    .clicked()
                {
                    actions.push(WorkplaceAction::SelectSeries(series.series_id.clone()));
                }
            }
        });
    }
    if !state.conversations.is_empty() {
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(model.t("workplace.conversation.section")).strong());
            for conversation in &state.conversations {
                let selected = matches!(
                    &state.selection,
                    WorkplaceSelection::Conversation(id) if id == &conversation.id
                );
                let label = format!(
                    "{} {} · {} · {}",
                    if conversation.needs_owner {
                        "⚠"
                    } else {
                        "•"
                    },
                    clip(&conversation.title, 32),
                    model.t(&conversation.kind_key),
                    model.t(&conversation.state_key),
                );
                let mut button = egui::Button::new(label);
                if selected {
                    button = button.fill(palette.selected_background);
                }
                if ui
                    .add(button)
                    .on_hover_text(model.t("workplace.conversation.detail"))
                    .clicked()
                {
                    actions.push(WorkplaceAction::SelectConversation(conversation.id.clone()));
                }
            }
        });
    }
    let mut order_actions: Vec<WorkplaceAction> = Vec::new();
    crate::ui::orders_view::draw_strip(ui, model, palette, &mut order_actions);
    actions.extend(order_actions);
    let _ = now;
}

fn draw_agent_card(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    agent: &WorkplaceAgentSummary,
    state: &crate::model::workplace::WorkplaceState,
    actions: &mut Vec<WorkplaceAction>,
) {
    let selected = matches!(
        &state.selection,
        WorkplaceSelection::Agent(id) if id == &agent.agent_id
    );
    let accent = agent_color(palette, agent.avatar_seed);
    let frame = egui::Frame::new()
        .fill(if selected {
            palette.selected_background
        } else {
            palette.header_background
        })
        .stroke(egui::Stroke::new(
            if selected { 2.0 } else { 1.0 },
            if selected {
                accent
            } else {
                palette.panel_border
            },
        ))
        .inner_margin(egui::Margin::same(8))
        .corner_radius(egui::CornerRadius::same(8));
    frame.show(ui, |ui| {
        ui.set_width(188.0);
        let response = ui
            .vertical(|ui| {
                ui.horizontal(|ui| {
                    let initial = agent
                        .display_name
                        .chars()
                        .next()
                        .map(|c| c.to_uppercase().collect::<String>())
                        .unwrap_or_else(|| "?".into());
                    let avatar = egui::Button::new(RichText::new(initial).strong().color(accent))
                        .min_size(egui::vec2(30.0, 30.0))
                        .fill(palette.background);
                    let avatar_response = ui.add(avatar);
                    if avatar_response.clicked() {
                        actions.push(WorkplaceAction::SelectAgent(agent.agent_id.clone()));
                    }
                    if ui
                        .vertical(|ui| {
                            ui.label(RichText::new(&agent.display_name).strong());
                            ui.label(
                                RichText::new(format!("● {}", model.t(&agent.state_key)))
                                    .small()
                                    .color(agent_state_color(palette, &agent.state_code)),
                            );
                        })
                        .response
                        .interact(egui::Sense::click())
                        .clicked()
                    {
                        actions.push(WorkplaceAction::SelectAgent(agent.agent_id.clone()));
                    }
                });
                ui.label(
                    RichText::new(model.tf(
                        "workplace.agent.tasks.counts",
                        &[
                            ("active", &agent.active_task_count.to_string()),
                            ("waiting", &agent.waiting_task_count.to_string()),
                        ],
                    ))
                    .small()
                    .color(palette.hidden),
                );
                let activity_text = match agent.last_confirmed_activity_at {
                    Some(at) => format!(
                        "{} · {}",
                        model.t("workplace.agent.last_activity"),
                        format_timestamp(at, now_seconds())
                    ),
                    None => model.t("workplace.agent.activity.none"),
                };
                ui.label(RichText::new(activity_text).small().color(palette.hidden))
                    .on_hover_text(model.t("workplace.detail.last_activity"));
            })
            .response;
        if response.interact(egui::Sense::click()).clicked() {
            actions.push(WorkplaceAction::SelectAgent(agent.agent_id.clone()));
        }
    });
    let _ = selected;
}

fn draw_left_column(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    actions: &mut Vec<WorkplaceAction>,
) {
    let state = &model.workplace;
    let now = now_seconds();
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(model.t("workplace.section.activity")).strong());
        if let Some(filter) = &state.agent_filter
            && ui
                .button(model.tf(
                    "workplace.activity.filter.all_by",
                    &[("agent", &crate::ui::workplace_view::short_agent(filter))],
                ))
                .clicked()
        {
            actions.push(WorkplaceAction::ClearFilter);
        }
    });
    ui.horizontal_wrapped(|ui| {
        if let Some(agent) = selected_agent_identity(state) {
            let label = if state.agent_filter.as_deref() == Some(agent.as_str()) {
                model.tf(
                    "workplace.activity.filter.all_by",
                    &[("agent", &short_agent(&agent))],
                )
            } else {
                model.tf(
                    "workplace.activity.filter.only",
                    &[("agent", &short_agent(&agent))],
                )
            };
            if ui.button(label).clicked() {
                actions.push(WorkplaceAction::ToggleFilter(agent));
            }
        }
    });
    ui.separator();
    egui::ScrollArea::vertical()
        .id_salt("workplace_activity_feed")
        .auto_shrink([false, false])
        .max_height(ui.available_height().max(160.0))
        .show(ui, |ui| {
            if state.activity.is_empty() {
                ui.label(RichText::new(model.t("workplace.empty.activity")).color(palette.hidden));
            }
            for item in &state.activity {
                let selected = matches!(
                    (&state.selection, &item.task_id, &item.agent_id),
                    (WorkplaceSelection::Task(id), Some(task), _) if id == task
                );
                let frame = egui::Frame::new()
                    .fill(if selected {
                        palette.selected_background
                    } else {
                        palette.background
                    })
                    .inner_margin(egui::Margin::symmetric(4, 3));
                frame.show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(format_timestamp(item.at, now))
                                .monospace()
                                .small()
                                .color(palette.hidden),
                        );
                        if let Some(agent) = &item.agent_id {
                            let seed = rc_runtime::workplace_tasks::avatar_seed(agent);
                            if ui
                                .button(
                                    RichText::new(short_agent(agent))
                                        .small()
                                        .color(agent_color(palette, seed)),
                                )
                                .clicked()
                            {
                                actions.push(WorkplaceAction::SelectAgent(agent.clone()));
                            }
                        }
                        let badge_key = if item.confirmed {
                            "workplace.activity.confirmed"
                        } else {
                            "workplace.activity.descriptive"
                        };
                        ui.label(RichText::new(model.t(badge_key)).small().color(
                            if item.confirmed {
                                palette.accent
                            } else {
                                palette.hidden
                            },
                        ));
                        let summary = model.t(&item.summary_key);
                        let text = if summary == item.summary_key {
                            item.kind.clone()
                        } else {
                            summary
                        };
                        if ui
                            .button(RichText::new(text).strong())
                            .on_hover_text(item.detail.clone())
                            .clicked()
                            && let Some(task) = &item.task_id
                        {
                            actions.push(WorkplaceAction::SelectTask(task.clone()));
                        }
                    });
                    if !item.detail.is_empty() {
                        ui.label(RichText::new(&item.detail).small().color(palette.hidden));
                    }
                });
            }
            if state.activity_has_more && ui.button(model.t("workplace.activity.older")).clicked() {
                actions.push(WorkplaceAction::LoadOlderActivity);
            }
        });
}

fn draw_detail(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    actions: &mut Vec<WorkplaceAction>,
) {
    if model.workplace.series_create_open {
        egui::ScrollArea::vertical()
            .id_salt("workplace_series_create_pane")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                draw_series_create_form(ui, model, palette, actions)
            });
        return;
    }
    if matches!(model.workplace.selection, WorkplaceSelection::Series(_)) {
        let detail = model.workplace.detail_series.clone();
        egui::ScrollArea::vertical()
            .id_salt("workplace_detail_pane")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if let Some(detail) = &detail {
                    draw_series_detail(ui, model, palette, detail, actions);
                } else {
                    draw_missing(ui, &*model, palette);
                }
            });
        return;
    }
    if matches!(model.workplace.selection, WorkplaceSelection::Mailbox(_)) {
        egui::ScrollArea::vertical()
            .id_salt("workplace_mailbox_pane")
            .auto_shrink([false, false])
            .show(ui, |ui| draw_mailbox_view(ui, model, palette, actions));
        return;
    }
    if model.workplace.round_create_open {
        egui::ScrollArea::vertical()
            .id_salt("workplace_round_create_pane")
            .auto_shrink([false, false])
            .show(ui, |ui| draw_round_create_form(ui, model, palette, actions));
        return;
    }
    if matches!(model.workplace.selection, WorkplaceSelection::Round(_)) {
        let detail = model.workplace.detail_round.clone();
        egui::ScrollArea::vertical()
            .id_salt("workplace_detail_pane")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if let Some(detail) = &detail {
                    draw_round_detail(ui, model, palette, detail, actions);
                } else {
                    draw_missing(ui, &*model, palette);
                }
            });
        return;
    }
    if matches!(model.workplace.selection, WorkplaceSelection::Order(_)) {
        egui::ScrollArea::vertical()
            .id_salt("workplace_detail_pane")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                crate::ui::orders_view::draw_detail(ui, model, palette);
            });
        return;
    }
    let state = &model.workplace;
    egui::ScrollArea::vertical()
        .id_salt("workplace_detail_pane")
        .auto_shrink([false, false])
        .show(ui, |ui| match &state.selection {
            WorkplaceSelection::None => draw_unselected(ui, model, palette, actions),
            WorkplaceSelection::Agent(_) => {
                if let Some(detail) = &state.detail_agent {
                    draw_agent_detail(ui, model, palette, detail, actions)
                } else {
                    draw_missing(ui, model, palette);
                }
            }
            WorkplaceSelection::Task(_) => {
                if let Some(detail) = &state.detail_task {
                    draw_task_detail(ui, model, palette, detail, actions)
                } else {
                    draw_missing(ui, model, palette);
                }
            }
            WorkplaceSelection::Proposal(_) => {
                if let Some(detail) = &state.detail_proposal {
                    draw_proposal_detail(ui, model, palette, &detail.item, detail, actions)
                } else {
                    draw_missing(ui, model, palette);
                }
            }
            WorkplaceSelection::Background(_) => {
                if let Some(detail) = &state.detail_background {
                    draw_background_detail(ui, model, palette, detail, actions)
                } else {
                    draw_missing(ui, model, palette);
                }
            }
            WorkplaceSelection::ExternalSession(_) => {
                if let Some(detail) = &state.detail_external {
                    draw_external_detail(ui, model, palette, detail, actions)
                } else {
                    draw_missing(ui, model, palette);
                }
            }
            WorkplaceSelection::Conversation(_) => {
                if let Some(detail) = &state.detail_conversation {
                    draw_conversation_detail(ui, model, palette, detail, actions)
                } else {
                    draw_missing(ui, model, palette);
                }
            }
            WorkplaceSelection::Round(_)
            | WorkplaceSelection::Series(_)
            | WorkplaceSelection::Mailbox(_)
            | WorkplaceSelection::Order(_) => draw_missing(ui, model, palette),
        });
}

fn permission_label(model: &Model, code: &str) -> String {
    rc_core::agent_tools::AgentToolPermission::parse_code(code)
        .map(|permission| model.t(permission.label_key()))
        .unwrap_or_else(|| code.to_string())
}

fn draw_external_detail(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    detail: &rc_runtime::external_sessions::ExternalSessionDetail,
    actions: &mut Vec<WorkplaceAction>,
) {
    let session = &detail.session;
    ui.label(
        RichText::new(model.tf(
            "workplace.external.detail",
            &[("client", &session.client_display_name)],
        ))
        .strong(),
    );
    field(ui, model, "workplace.external.client", &session.client_id);
    field(
        ui,
        model,
        "workplace.external.agent",
        &session.logical_agent_id,
    );
    field(
        ui,
        model,
        "workplace.external.state",
        &model.t(&session.state_key),
    );
    field(ui, model, "workplace.external.origin", &detail.origin_kind);
    field(
        ui,
        model,
        "workplace.external.origin_verified",
        &detail.origin_verified_by,
    );
    field(ui, model, "workplace.external.transport", &detail.transport);
    field(
        ui,
        model,
        "workplace.external.instance",
        &detail.client_instance_id,
    );
    if let Some(model_id) = &detail.serving_model_id {
        field(ui, model, "workplace.external.model", model_id);
    }
    if let Some(provider) = &detail.serving_provider_id {
        field(ui, model, "workplace.external.provider", provider);
    }
    let requested: Vec<String> = session
        .requested_permissions
        .iter()
        .map(|code| permission_label(model, code))
        .collect();
    let granted: Vec<String> = session
        .granted_permissions
        .iter()
        .map(|code| permission_label(model, code))
        .collect();
    field(
        ui,
        model,
        "workplace.external.requested_permissions",
        &requested.join(", "),
    );
    let granted_text = if granted.is_empty() {
        model.t("workplace.external.none_granted")
    } else {
        granted.join(", ")
    };
    field(
        ui,
        model,
        "workplace.external.granted_permissions",
        &granted_text,
    );
    let task_types: Vec<String> = session.requested_task_types.clone();
    field(
        ui,
        model,
        "workplace.external.task_types",
        &task_types.join(", "),
    );
    if let Some(project) = &session.project_ref {
        field(ui, model, "workplace.external.project", project);
    }
    if let Some(workspace) = &session.workspace_ref {
        field(ui, model, "workplace.external.workspace", workspace);
    }
    let now = now_seconds();
    let expiry = session
        .expires_at
        .map(|at| {
            if at <= now {
                model.t("workplace.external.expired")
            } else {
                format_duration(at.saturating_sub(now))
            }
        })
        .unwrap_or_else(|| "—".into());
    field(ui, model, "workplace.external.expiry", &expiry);
    if let Some(note) = &detail.note {
        field(ui, model, "workplace.external.note", note);
    }
    if let Some(reason) = &detail.state_reason {
        field(ui, model, "workplace.external.reason", reason);
    }
    field(
        ui,
        model,
        "workplace.external.tasks",
        &detail.tasks.len().to_string(),
    );
    field(
        ui,
        model,
        "workplace.external.watching",
        &detail.watching.len().to_string(),
    );
    field(
        ui,
        model,
        "workplace.external.pending_results",
        &detail.pending_results.len().to_string(),
    );
    field(
        ui,
        model,
        "workplace.external.pending_events",
        &detail.pending_event_count.to_string(),
    );
    if !detail.tasks.is_empty() {
        ui.label(RichText::new(model.t("workplace.external.task_list")).strong());
        for task in detail.tasks.iter().take(12) {
            field(
                ui,
                model,
                "workplace.external.task_row",
                &format!(
                    "{} · {} · {}",
                    clip(&task.title, 48),
                    task.task_type,
                    task.external_state
                ),
            );
        }
    }
    if !detail.watching.is_empty() {
        ui.label(RichText::new(model.t("workplace.external.watch_list")).strong());
        for watch in detail.watching.iter().take(8) {
            field(
                ui,
                model,
                "workplace.external.watch_row",
                &format!("{} · {} · {}", watch.kind, watch.state, watch.wait_id),
            );
        }
    }
    ui.horizontal_wrapped(|ui| {
        if session.waiting_for_owner {
            if ui
                .button(model.t("workplace.external.action.approve"))
                .clicked()
            {
                actions.push(WorkplaceAction::ApproveExternal(session.id.clone()));
            }
            if ui
                .button(model.t("workplace.external.action.reject"))
                .clicked()
            {
                actions.push(WorkplaceAction::RejectExternal(session.id.clone()));
            }
        }
        if !session.state.is_terminal() && session.approved_at.is_some() {
            if ui
                .button(model.t("workplace.external.action.revoke"))
                .clicked()
            {
                actions.push(WorkplaceAction::RevokeExternal(session.id.clone()));
            }
            if ui
                .button(model.t("workplace.external.action.close"))
                .clicked()
            {
                actions.push(WorkplaceAction::CloseExternal(session.id.clone()));
            }
        }
    });
    if let Some(notice) = &model.workplace.external_notice {
        let key = match notice.as_str() {
            "approved" => "workplace.external.notice.approved",
            "rejected" => "workplace.external.notice.rejected",
            "revoked" => "workplace.external.notice.revoked",
            "closed" => "workplace.external.notice.closed",
            _ => "workplace.external.notice.blocked",
        };
        ui.label(
            RichText::new(model.tf(key, &[("code", notice)]))
                .small()
                .color(palette.warning),
        );
    }
}

fn draw_conversation_detail(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    detail: &rc_runtime::agent_consultation::ConversationDetail,
    actions: &mut Vec<WorkplaceAction>,
) {
    let conversation = &detail.conversation;
    ui.label(RichText::new(&conversation.title).strong().size(18.0));
    ui.label(
        RichText::new(format!(
            "{} · {}",
            model.t(&conversation.kind_key),
            model.t(&conversation.state_key)
        ))
        .small()
        .color(palette.hidden),
    );
    field(
        ui,
        model,
        "workplace.conversation.requester",
        &conversation.requester_agent_id,
    );
    field(
        ui,
        model,
        "workplace.conversation.responder",
        &format!(
            "{} ({})",
            conversation.responder_agent_id,
            conversation
                .responder_session_state
                .as_deref()
                .unwrap_or("unknown")
        ),
    );
    field(
        ui,
        model,
        "workplace.conversation.tasks",
        &format!(
            "{} · {}",
            conversation.request_task_state, conversation.reply_task_state
        ),
    );
    field(
        ui,
        model,
        "workplace.conversation.turns",
        &format!("{}/{}", conversation.turns_used, conversation.max_turns),
    );
    if conversation.response_expected {
        ui.label(
            RichText::new(model.t("workplace.conversation.waiting_response"))
                .small()
                .color(palette.warning),
        );
    }
    if conversation.delivery_waits_for_recipient {
        ui.label(
            RichText::new(model.t("workplace.conversation.delivery_waiting"))
                .small()
                .color(palette.warning),
        );
    }
    if conversation.needs_owner {
        ui.label(
            RichText::new(model.t("workplace.conversation.needs_owner"))
                .strong()
                .color(palette.warning),
        );
        for reason in &detail.needs_owner_reasons {
            ui.label(format!("  • {reason}"));
        }
    }
    if let Some(result) = &detail.result_summary {
        ui.add_space(4.0);
        ui.label(RichText::new(model.t("workplace.conversation.result")).strong());
        ui.label(RichText::new(result));
        if detail.result_verified {
            ui.label(
                RichText::new(model.t("workplace.conversation.result_verified"))
                    .small()
                    .color(palette.hidden),
            );
        }
    }
    if !detail.evidence_refs.is_empty() {
        ui.add_space(4.0);
        ui.label(RichText::new(model.t("workplace.conversation.evidence")).strong());
        for reference in &detail.evidence_refs {
            ui.label(RichText::new(reference).small());
        }
    }
    ui.add_space(6.0);
    ui.label(RichText::new(model.t("workplace.conversation.messages")).strong());
    egui::ScrollArea::vertical()
        .id_salt("workplace_conversation_messages")
        .max_height(220.0)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for message in &detail.messages {
                ui.group(|ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "{} → {}",
                                message.sender_agent_id, message.recipient_agent_id
                            ))
                            .strong()
                            .small(),
                        );
                        ui.label(
                            RichText::new(format!(
                                "{} · {}",
                                model.t(&message.kind_key),
                                model.t(&message.delivery_key)
                            ))
                            .small()
                            .color(palette.hidden),
                        );
                        if message.content_trust == "data_only" {
                            ui.label(
                                RichText::new(model.t("workplace.conversation.data_only"))
                                    .small()
                                    .color(palette.warning),
                            );
                        }
                    });
                    if !message.body.is_empty() {
                        ui.label(RichText::new(&message.body));
                    }
                    if !message.evidence_refs.is_empty() {
                        ui.label(
                            RichText::new(format!(
                                "{}: {}",
                                model.t("workplace.conversation.evidence"),
                                message.evidence_refs.join(", ")
                            ))
                            .small(),
                        );
                    }
                });
            }
        });
    ui.horizontal_wrapped(|ui| {
        if conversation.state_code == "result_received"
            && ui
                .button(model.t("workplace.conversation.action.accept_result"))
                .clicked()
        {
            actions.push(WorkplaceAction::AcceptWorkResult(conversation.id.clone()));
        }
        if !matches!(
            conversation.state_code.as_str(),
            "completed" | "declined" | "failed" | "expired" | "cancelled"
        ) && ui
            .button(model.t("workplace.conversation.action.cancel"))
            .clicked()
        {
            actions.push(WorkplaceAction::CancelConversation(conversation.id.clone()));
        }
    });
    if let Some(notice) = &model.workplace.conversation_notice {
        let key = match notice.as_str() {
            "accepted" => "workplace.conversation.notice.accepted",
            "cancelled" => "workplace.conversation.notice.cancelled",
            _ => "workplace.conversation.notice.blocked",
        };
        ui.label(
            RichText::new(model.tf(key, &[("code", notice)]))
                .small()
                .color(palette.warning),
        );
    }
    ui.collapsing(model.t("workplace.conversation.technical"), |ui| {
        field(ui, model, "workplace.conversation.id", &conversation.id);
        field(
            ui,
            model,
            "workplace.conversation.expiry",
            &conversation.expires_at.to_string(),
        );
        if let Some(task) = &conversation.originating_task_id {
            field(ui, model, "workplace.conversation.origin_task", task);
        }
        for note in &detail.owner_notes {
            ui.label(RichText::new(note).small());
        }
    });
}

fn mailbox_folder_label(model: &Model, folder: &str) -> String {
    match folder {
        "inbox" => model.t("workplace.mailbox.folder.inbox").to_string(),
        "sent" => model.t("workplace.mailbox.folder.sent").to_string(),
        "drafts" => model.t("workplace.mailbox.folder.drafts").to_string(),
        "archive" => model.t("workplace.mailbox.folder.archive").to_string(),
        "trash" => model.t("workplace.mailbox.folder.trash").to_string(),
        other => other.to_string(),
    }
}

fn mailbox_notice_key(notice: &str) -> &'static str {
    match notice {
        "sent" => "workplace.mailbox.notice.sent",
        "draft_saved" => "workplace.mailbox.notice.draft_saved",
        "marked_read" => "workplace.mailbox.notice.marked_read",
        "marked_unread" => "workplace.mailbox.notice.marked_unread",
        "starred" => "workplace.mailbox.notice.starred",
        "unstarred" => "workplace.mailbox.notice.unstarred",
        "archive" => "workplace.mailbox.notice.archive",
        "trash" => "workplace.mailbox.notice.trash",
        "restore" => "workplace.mailbox.notice.restore",
        "delete" => "workplace.mailbox.notice.delete",
        "draft_discarded" => "workplace.mailbox.notice.draft_discarded",
        _ => "workplace.mailbox.notice.blocked",
    }
}

fn draw_mailbox_view(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    actions: &mut Vec<WorkplaceAction>,
) {
    let mailbox_id = match &model.workplace.selection {
        WorkplaceSelection::Mailbox(id) => id.clone(),
        _ => return,
    };
    let Some(mailbox) = model
        .workplace
        .mailboxes
        .iter()
        .find(|mailbox| mailbox.mailbox_id == mailbox_id)
        .cloned()
    else {
        draw_missing(ui, model, palette);
        return;
    };
    ui.label(RichText::new(&mailbox.display_name).strong().size(18.0));
    ui.label(
        RichText::new(format!("{} · {}", mailbox.address, mailbox.mailbox_id))
            .small()
            .color(palette.hidden),
    );
    if let Some(status) = &model.workplace.mailbox_status {
        ui.label(
            RichText::new(format!(
                "{}: {} · {}: {}",
                model.t("workplace.mailbox.unread"),
                status.unread_count,
                model.t("workplace.mailbox.total"),
                status.total_messages
            ))
            .small(),
        );
    }
    if let Some(storage) = &model.workplace.mailbox_storage {
        ui.label(
            RichText::new(format!(
                "{}: {} / {} B · {}: {}",
                model.t("workplace.mailbox.storage"),
                storage.used_bytes,
                storage.capacity_bytes,
                model.t("workplace.mailbox.drafts_count"),
                storage.draft_count
            ))
            .small()
            .color(palette.hidden),
        );
    }
    ui.horizontal_wrapped(|ui| {
        if ui.button(model.t("workplace.mailbox.refresh")).clicked() {
            actions.push(WorkplaceAction::RefreshMailbox);
        }
        if ui.button(model.t("workplace.mailbox.compose")).clicked() {
            actions.push(WorkplaceAction::BeginMailboxCompose);
        }
    });
    ui.horizontal_wrapped(|ui| {
        for folder in model.workplace.mailbox_folders.clone() {
            let code = folder.folder.code().to_string();
            let unread = if folder.unread > 0 {
                format!(" ({})", folder.unread)
            } else {
                String::new()
            };
            let label = format!(
                "{}{} · {}",
                mailbox_folder_label(model, &code),
                unread,
                folder.total
            );
            let selected = model.workplace.mailbox_folder.code() == code;
            let mut button = egui::Button::new(label);
            if selected {
                button = button.fill(palette.selected_background);
            }
            if ui.add(button).clicked() {
                actions.push(WorkplaceAction::SelectMailboxFolder(code));
            }
        }
    });
    ui.horizontal_wrapped(|ui| {
        let search_hint = model.t("workplace.mailbox.search_hint").to_string();
        ui.add(
            egui::TextEdit::singleline(&mut model.workplace.mailbox_search)
                .hint_text(search_hint)
                .desired_width(240.0),
        );
        if ui.button(model.t("workplace.mailbox.search")).clicked() {
            actions.push(WorkplaceAction::RefreshMailbox);
        }
    });
    if let Some(notice) = &model.workplace.mailbox_notice {
        let key = mailbox_notice_key(notice);
        ui.label(
            RichText::new(model.tf(key, &[("code", notice.as_str())]))
                .small()
                .color(palette.warning),
        );
    }
    ui.separator();
    if model.workplace.mailbox_compose_open {
        ui.label(
            RichText::new(model.t("workplace.mailbox.compose.heading"))
                .strong()
                .size(16.0),
        );
        ui.label(model.t("workplace.mailbox.compose.to"));
        ui.add(
            egui::TextEdit::singleline(&mut model.workplace.mailbox_compose_to)
                .desired_width(f32::INFINITY),
        );
        ui.horizontal_wrapped(|ui| {
            ui.label(model.t("workplace.mailbox.compose.cc"));
            ui.add(
                egui::TextEdit::singleline(&mut model.workplace.mailbox_compose_cc)
                    .desired_width(180.0),
            );
            ui.label(model.t("workplace.mailbox.compose.bcc"));
            ui.add(
                egui::TextEdit::singleline(&mut model.workplace.mailbox_compose_bcc)
                    .desired_width(180.0),
            );
            ui.label(model.t("workplace.mailbox.compose.priority"));
            ui.add(
                egui::TextEdit::singleline(&mut model.workplace.mailbox_compose_priority)
                    .desired_width(80.0),
            );
        });
        ui.label(model.t("workplace.mailbox.compose.subject"));
        ui.add(
            egui::TextEdit::singleline(&mut model.workplace.mailbox_compose_subject)
                .desired_width(f32::INFINITY),
        );
        ui.label(model.t("workplace.mailbox.compose.body"));
        ui.add(
            egui::TextEdit::multiline(&mut model.workplace.mailbox_compose_body)
                .desired_rows(5)
                .desired_width(f32::INFINITY),
        );
        ui.horizontal_wrapped(|ui| {
            if ui
                .button(model.t("workplace.mailbox.compose.send"))
                .clicked()
            {
                actions.push(WorkplaceAction::SendMailboxCompose);
            }
            if ui
                .button(model.t("workplace.mailbox.compose.save_draft"))
                .clicked()
            {
                actions.push(WorkplaceAction::SaveMailboxDraft);
            }
            if ui
                .button(model.t("workplace.mailbox.compose.cancel"))
                .clicked()
            {
                actions.push(WorkplaceAction::CancelMailboxCompose);
            }
        });
        ui.separator();
    }
    let current_folder = model.workplace.mailbox_folder;
    if current_folder == rc_runtime::mailbox::MailboxFolder::Drafts {
        ui.label(RichText::new(model.t("workplace.mailbox.drafts")).strong());
        if model.workplace.mailbox_drafts.is_empty() {
            ui.label(
                RichText::new(model.t("workplace.mailbox.empty"))
                    .small()
                    .color(palette.hidden),
            );
        }
        for draft in model.workplace.mailbox_drafts.clone() {
            ui.group(|ui| {
                ui.horizontal_wrapped(|ui| {
                    let draft_id = draft["draft_id"].as_str().unwrap_or_default();
                    let subject = draft["subject"].as_str().unwrap_or("—");
                    if ui
                        .button(RichText::new(format!("✎ {}", clip(subject, 60))).strong())
                        .clicked()
                    {
                        actions.push(WorkplaceAction::EditMailboxDraft(draft_id.to_string()));
                    }
                    if ui
                        .button(model.t("workplace.mailbox.draft.discard"))
                        .clicked()
                    {
                        actions.push(WorkplaceAction::DiscardMailboxDraft(draft_id.to_string()));
                    }
                });
                let to = draft["to"]
                    .as_array()
                    .map(|list| {
                        list.iter()
                            .filter_map(|entry| entry.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                ui.label(
                    RichText::new(format!(
                        "{}: {} · rev {}",
                        model.t("workplace.mailbox.compose.to"),
                        to,
                        draft["record_revision"]
                    ))
                    .small()
                    .color(palette.hidden),
                );
            });
        }
        return;
    }
    ui.label(RichText::new(model.t("workplace.mailbox.messages")).strong());
    if model.workplace.mailbox_messages.is_empty() {
        ui.label(
            RichText::new(model.t("workplace.mailbox.empty"))
                .small()
                .color(palette.hidden),
        );
    }
    let now = chrono::Local::now().timestamp();
    for header in model.workplace.mailbox_messages.clone() {
        let message_id = header["message_id"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let read = header["read"].as_bool().unwrap_or(true);
        let starred = header["starred"].as_bool().unwrap_or(false);
        let subject = header["subject"].as_str().unwrap_or("—");
        let sender = header["sender_display_name"].as_str().unwrap_or("—");
        let created_at = header["created_at"].as_i64().unwrap_or(now);
        let selected = model
            .workplace
            .mailbox_selected_message
            .as_ref()
            .and_then(|detail| detail["message_id"].as_str())
            .is_some_and(|id| id == message_id);
        let label = format!(
            "{} {}{} {} — {} · {}",
            if read { " " } else { "●" },
            if starred { "★ " } else { "" },
            clip(subject, 56),
            sender,
            format_timestamp(created_at, now),
            header["folder"].as_str().unwrap_or("")
        );
        let mut button = egui::Button::new(label);
        if selected {
            button = button.fill(palette.selected_background);
        }
        if ui.add(button).clicked() {
            actions.push(WorkplaceAction::SelectMailboxMessage(message_id));
        }
    }
    if let Some(detail) = model.workplace.mailbox_selected_message.clone() {
        ui.separator();
        let message_id = detail["message_id"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        ui.label(
            RichText::new(detail["subject"].as_str().unwrap_or("—"))
                .strong()
                .size(16.0),
        );
        ui.label(
            RichText::new(format!(
                "{}: {} <{}> · {}",
                model.t("workplace.mailbox.compose.to"),
                detail["sender_display_name"].as_str().unwrap_or("—"),
                detail["sender_address"].as_str().unwrap_or("—"),
                format_timestamp(detail["created_at"].as_i64().unwrap_or(now), now)
            ))
            .small()
            .color(palette.hidden),
        );
        ui.label(
            RichText::new(format!(
                "{} · {}: {}",
                model.t("workplace.mailbox.content_trust"),
                model.t("workplace.mailbox.priority"),
                detail["priority"].as_str().unwrap_or("normal")
            ))
            .small()
            .color(palette.hidden),
        );
        ui.add(
            egui::Label::new(RichText::new(detail["body"].as_str().unwrap_or(""))).selectable(true),
        );
        if let Some(references) = detail["references"].as_array()
            && !references.is_empty()
        {
            ui.label(
                RichText::new(format!(
                    "{} ({}): {}",
                    model.t("workplace.mailbox.references"),
                    model.t("workplace.mailbox.metadata_only"),
                    references
                        .iter()
                        .map(|reference| format!(
                            "{}:{}",
                            reference["kind"].as_str().unwrap_or("?"),
                            reference["id"].as_str().unwrap_or("?")
                        ))
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
                .small(),
            );
        }
        if let Some(attachments) = detail["attachments"].as_array()
            && !attachments.is_empty()
        {
            ui.label(
                RichText::new(format!(
                    "{} ({}): {}",
                    model.t("workplace.mailbox.attachments"),
                    model.t("workplace.mailbox.metadata_only"),
                    attachments
                        .iter()
                        .map(|attachment| format!(
                            "{} [{}]",
                            attachment["name"].as_str().unwrap_or("?"),
                            attachment["size_bytes"]
                        ))
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
                .small(),
            );
        }
        let read = detail["read"].as_bool().unwrap_or(false);
        let starred = detail["starred"].as_bool().unwrap_or(false);
        let folder = detail["folder"].as_str().unwrap_or("inbox").to_string();
        ui.horizontal_wrapped(|ui| {
            let read_label = if read {
                model.t("workplace.mailbox.action.mark_unread")
            } else {
                model.t("workplace.mailbox.action.mark_read")
            };
            if ui.button(read_label).clicked() {
                actions.push(WorkplaceAction::MailboxMarkRead(message_id.clone(), !read));
            }
            let star_label = if starred {
                model.t("workplace.mailbox.action.unstar")
            } else {
                model.t("workplace.mailbox.action.star")
            };
            if ui.button(star_label).clicked() {
                actions.push(WorkplaceAction::MailboxFlag(message_id.clone(), !starred));
            }
            if folder != "trash"
                && ui
                    .button(model.t("workplace.mailbox.action.archive"))
                    .clicked()
            {
                actions.push(WorkplaceAction::MailboxFolderAction(
                    message_id.clone(),
                    "archive".into(),
                ));
            }
            if folder == "trash" {
                if ui
                    .button(model.t("workplace.mailbox.action.restore"))
                    .clicked()
                {
                    actions.push(WorkplaceAction::MailboxFolderAction(
                        message_id.clone(),
                        "restore".into(),
                    ));
                }
                if ui
                    .button(model.t("workplace.mailbox.action.delete"))
                    .clicked()
                {
                    actions.push(WorkplaceAction::MailboxFolderAction(
                        message_id.clone(),
                        "delete".into(),
                    ));
                }
            } else if ui
                .button(model.t("workplace.mailbox.action.trash"))
                .clicked()
            {
                actions.push(WorkplaceAction::MailboxFolderAction(
                    message_id.clone(),
                    "trash".into(),
                ));
            }
            if folder != "sent" {
                if ui
                    .button(model.t("workplace.mailbox.action.reply"))
                    .clicked()
                {
                    actions.push(WorkplaceAction::BeginMailboxReply(message_id.clone()));
                }
                if ui
                    .button(model.t("workplace.mailbox.action.forward"))
                    .clicked()
                {
                    actions.push(WorkplaceAction::BeginMailboxForward(message_id.clone()));
                }
            }
        });
        if let Some(thread) = model.workplace.mailbox_thread.clone()
            && thread.total > 1
        {
            ui.label(RichText::new(model.t("workplace.mailbox.thread")).strong());
            for entry in thread.entries {
                ui.label(
                    RichText::new(format!(
                        "• {} — {} · {}",
                        entry["subject"].as_str().unwrap_or("—"),
                        entry["sender_display_name"].as_str().unwrap_or("—"),
                        format_timestamp(entry["created_at"].as_i64().unwrap_or(now), now)
                    ))
                    .small(),
                );
            }
        }
    }
}

fn draw_series_create_form(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    actions: &mut Vec<WorkplaceAction>,
) {
    ui.label(
        RichText::new(model.t("workplace.series.create.heading"))
            .strong()
            .size(18.0),
    );
    ui.label(model.t("workplace.series.create.title_label"));
    ui.add(egui::TextEdit::singleline(
        &mut model.workplace.series_create_title,
    ));
    ui.label(model.t("workplace.series.create.question_label"));
    ui.add(
        egui::TextEdit::multiline(&mut model.workplace.series_create_question)
            .desired_rows(3)
            .desired_width(f32::INFINITY),
    );
    let owner_label = model
        .t("workplace.series.create.owner_participates")
        .to_string();
    ui.checkbox(
        &mut model.workplace.series_create_owner_participates,
        owner_label,
    );
    let independent_label = model.t("workplace.series.create.independent").to_string();
    ui.checkbox(
        &mut model.workplace.series_create_independent,
        independent_label,
    );
    ui.label(model.t("workplace.series.create.participants_label"));
    let sessions: Vec<_> = model
        .workplace
        .external_sessions
        .iter()
        .filter(|session| {
            session
                .granted_permissions
                .iter()
                .any(|permission| permission == "external.consultation.receive")
                && matches!(session.state_code.as_str(), "active" | "disconnected")
        })
        .cloned()
        .collect();
    if sessions.is_empty() {
        ui.label(
            RichText::new(model.t("workplace.series.create.no_sessions"))
                .small()
                .color(palette.warning),
        );
    }
    for session in sessions {
        let mut selected = model.workplace.series_create_sessions.contains(&session.id);
        let label = format!(
            "{} · {} ({})",
            session.client_display_name, session.logical_agent_id, session.state_code
        );
        if ui.checkbox(&mut selected, label).changed() {
            if selected {
                model
                    .workplace
                    .series_create_sessions
                    .push(session.id.clone());
            } else {
                model
                    .workplace
                    .series_create_sessions
                    .retain(|id| id != &session.id);
            }
        }
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(model.t("workplace.series.create.deadline_label"));
        ui.add(
            egui::TextEdit::singleline(&mut model.workplace.series_create_deadline_seconds)
                .desired_width(90.0),
        );
        ui.label(model.t("workplace.series.create.max_rounds_label"));
        ui.add(
            egui::TextEdit::singleline(&mut model.workplace.series_create_max_rounds)
                .desired_width(60.0),
        );
        ui.label(model.t("workplace.series.create.max_findings_label"));
        ui.add(
            egui::TextEdit::singleline(&mut model.workplace.series_create_max_findings)
                .desired_width(60.0),
        );
    });
    ui.label(model.t("workplace.series.create.context_refs_label"));
    ui.add(
        egui::TextEdit::singleline(&mut model.workplace.series_create_context_refs)
            .desired_width(f32::INFINITY),
    );
    ui.horizontal_wrapped(|ui| {
        if ui
            .button(model.t("workplace.series.create.submit"))
            .clicked()
        {
            actions.push(WorkplaceAction::CreateSeries);
        }
        if ui
            .button(model.t("workplace.series.create.cancel"))
            .clicked()
        {
            actions.push(WorkplaceAction::ToggleSeriesCreate);
        }
    });
    if let Some(notice) = &model.workplace.series_notice {
        ui.label(
            RichText::new(model.tf(
                "workplace.series.notice.blocked",
                &[("code", notice.as_str())],
            ))
            .small()
            .color(palette.warning),
        );
    }
}

fn draw_series_detail(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    detail: &rc_runtime::agent_consultation::SeriesDetail,
    actions: &mut Vec<WorkplaceAction>,
) {
    let summary = &detail.summary;
    ui.label(RichText::new(&summary.title).strong().size(18.0));
    ui.label(
        RichText::new(format!(
            "{} · {} · {}",
            summary.series_id,
            model.t(&summary.state_key),
            model.t(&summary.mode_key)
        ))
        .small()
        .color(palette.hidden),
    );
    field(ui, model, "workplace.series.question", &detail.question);
    if !detail.context_refs.is_empty() {
        field(
            ui,
            model,
            "workplace.series.context",
            &detail.context_refs.join(", "),
        );
    }
    ui.add_space(4.0);
    ui.label(RichText::new(model.t("workplace.series.participants")).strong());
    for participant in &detail.participants {
        let mut line = format!(
            "{} · {}",
            participant.participant_agent_id,
            model.t(&participant.state_key)
        );
        if participant.unavailable {
            line.push_str(&format!(
                " · {}",
                model.t("workplace.series.participant_unavailable")
            ));
        }
        ui.label(RichText::new(line).small());
    }

    ui.add_space(4.0);
    ui.label(RichText::new(model.t("workplace.series.timeline")).strong());
    for round in &detail.rounds {
        ui.group(|ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(format!("#{} {}", round.round_number, round.summary.title))
                        .strong()
                        .small(),
                );
                ui.label(
                    RichText::new(model.t(&round.summary.state_key))
                        .small()
                        .color(palette.hidden),
                );
                if let Some(outcome) = &round.summary.outcome_key {
                    ui.label(
                        RichText::new(format!(
                            "{}: {}",
                            model.t("workplace.series.outcome"),
                            model.t(outcome)
                        ))
                        .small(),
                    );
                }
                if let Some(snapshot) = &round.snapshot_id {
                    ui.label(
                        RichText::new(format!(
                            "{}: {}",
                            model.t("workplace.series.snapshot"),
                            snapshot
                        ))
                        .small()
                        .color(palette.hidden),
                    );
                }
            });
            if !round.summary.disclosed
                && round.summary.state_code == "open"
                && ui
                    .button(model.t("workplace.series.action.disclose"))
                    .clicked()
            {
                actions.push(WorkplaceAction::DiscloseSeriesRound(
                    summary.series_id.clone(),
                    round.round_id.clone(),
                ));
            }
        });
    }

    ui.add_space(4.0);
    ui.label(RichText::new(model.t("workplace.series.findings")).strong());
    if detail.findings.is_empty() {
        ui.label(
            RichText::new(model.t("workplace.series.no_findings"))
                .small()
                .color(palette.hidden),
        );
    }
    for finding in &detail.findings {
        ui.group(|ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(format!(
                        "{} · {}",
                        model.t(&finding.category_key),
                        finding.origin_participant_id
                    ))
                    .strong()
                    .small(),
                );
                ui.label(
                    RichText::new(format!(
                        "{}: {}",
                        model.t("workplace.series.review_state"),
                        finding.review_state
                    ))
                    .small()
                    .color(palette.hidden),
                );
                if finding.revision > 1 {
                    ui.label(
                        RichText::new(format!("rev {}", finding.revision))
                            .small()
                            .color(palette.hidden),
                    );
                }
            });
            ui.label(RichText::new(&finding.description).small());
            if !finding.evidence_refs.is_empty() {
                ui.label(
                    RichText::new(format!(
                        "{}: {}",
                        model.t("workplace.series.evidence"),
                        finding.evidence_refs.join(", ")
                    ))
                    .small(),
                );
            }
            if let Some(row) = detail
                .review_matrix
                .iter()
                .find(|row| row.finding_id == finding.id)
            {
                let cells: Vec<String> = row
                    .cells
                    .iter()
                    .map(|cell| format!("{}: {}", cell.participant_id, cell.outcome_code))
                    .collect();
                ui.label(
                    RichText::new(format!(
                        "{}: {}",
                        model.t("workplace.series.review_matrix"),
                        cells.join(" · ")
                    ))
                    .small()
                    .color(palette.hidden),
                );
            }
        });
    }

    if !detail.positions.is_empty() {
        ui.add_space(4.0);
        ui.label(RichText::new(model.t("workplace.series.positions")).strong());
        for position in &detail.positions {
            let mut line = format!(
                "{} · {} · {}",
                position.participant_id,
                model.t(&position.evolution_key),
                position.current_position.as_deref().unwrap_or("—")
            );
            if let Some(explanation) = &position.explanation {
                line.push_str(&format!(" — {explanation}"));
            }
            ui.label(RichText::new(line).small());
        }
    }

    ui.add_space(4.0);
    ui.label(RichText::new(model.t("workplace.series.summary")).strong());
    ui.label(
        RichText::new(model.t("workplace.series.deterministic_note"))
            .small()
            .color(palette.hidden),
    );
    ui.label(RichText::new(&summary.summary_text).small());
    for (label, count) in [
        (
            "workplace.series.outstanding.contradictions",
            summary.unresolved_contradictions.len(),
        ),
        (
            "workplace.series.outstanding.missing_evidence",
            summary.missing_evidence.len(),
        ),
        (
            "workplace.series.outstanding.questions",
            summary.outstanding_questions.len(),
        ),
        (
            "workplace.series.outstanding.changed",
            summary.changed_conclusions.len(),
        ),
        (
            "workplace.series.outstanding.failures",
            summary.technical_failures.len(),
        ),
    ] {
        if count > 0 {
            ui.label(
                RichText::new(format!("{}: {}", model.t(label), count))
                    .small()
                    .color(palette.warning),
            );
        }
    }
    for item in summary
        .unresolved_contradictions
        .iter()
        .chain(summary.missing_evidence.iter())
        .chain(summary.outstanding_questions.iter())
        .take(12)
    {
        ui.label(RichText::new(format!("  • {}", item.text)).small());
    }
    if !summary.explicit_disagreements.is_empty() {
        ui.label(
            RichText::new(format!(
                "{}: {}",
                model.t("workplace.series.explicit_disagreements"),
                summary.explicit_disagreements.len()
            ))
            .small(),
        );
    }

    ui.add_space(4.0);
    if summary.state_code == "active" {
        ui.horizontal_wrapped(|ui| {
            ui.label(model.t("workplace.series.next_focus"));
            ui.add(
                egui::TextEdit::singleline(&mut model.workplace.series_next_focus)
                    .desired_width(240.0),
            );
        });
        ui.horizontal_wrapped(|ui| {
            if ui
                .button(model.t("workplace.series.action.start_next"))
                .clicked()
            {
                actions.push(WorkplaceAction::StartNextSeriesRound(
                    summary.series_id.clone(),
                ));
            }
            if ui
                .button(model.t("workplace.series.action.complete"))
                .clicked()
            {
                actions.push(WorkplaceAction::CompleteSeries(summary.series_id.clone()));
            }
            if ui
                .button(model.t("workplace.series.action.cancel"))
                .clicked()
            {
                actions.push(WorkplaceAction::CancelSeries(summary.series_id.clone()));
            }
        });
    }
    if let Some(notice) = &model.workplace.series_notice {
        let key = match notice.as_str() {
            "created" => "workplace.series.notice.created",
            "disclosed" => "workplace.series.notice.disclosed",
            "round_started" => "workplace.series.notice.round_started",
            "completed" => "workplace.series.notice.completed",
            "cancelled" => "workplace.series.notice.cancelled",
            _ => "workplace.series.notice.blocked",
        };
        ui.label(
            RichText::new(model.tf(key, &[("code", notice.as_str())]))
                .small()
                .color(palette.warning),
        );
    }
}

fn draw_round_create_form(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    actions: &mut Vec<WorkplaceAction>,
) {
    ui.label(
        RichText::new(model.t("workplace.round.create.heading"))
            .strong()
            .size(18.0),
    );
    ui.label(
        RichText::new(model.t("workplace.round.create.title"))
            .small()
            .color(palette.hidden),
    );
    ui.label(model.t("workplace.round.create.title_label"));
    ui.add(egui::TextEdit::singleline(
        &mut model.workplace.round_create_title,
    ));
    ui.label(model.t("workplace.round.create.question_label"));
    ui.add(
        egui::TextEdit::multiline(&mut model.workplace.round_create_question)
            .desired_rows(3)
            .desired_width(f32::INFINITY),
    );
    let owner_participates_label = model
        .t("workplace.round.create.owner_participates")
        .to_string();
    ui.checkbox(
        &mut model.workplace.round_create_owner_participates,
        owner_participates_label,
    );
    let independent_label = model.t("workplace.round.create.independent").to_string();
    ui.checkbox(
        &mut model.workplace.round_create_independent,
        independent_label,
    );
    ui.label(model.t("workplace.round.create.participants_label"));
    let sessions: Vec<_> = model
        .workplace
        .external_sessions
        .iter()
        .filter(|session| {
            session
                .granted_permissions
                .iter()
                .any(|permission| permission == "external.consultation.receive")
                && matches!(session.state_code.as_str(), "active" | "disconnected")
        })
        .cloned()
        .collect();
    if sessions.is_empty() {
        ui.label(
            RichText::new(model.t("workplace.round.create.no_sessions"))
                .small()
                .color(palette.warning),
        );
    }
    for session in sessions {
        let mut selected = model.workplace.round_create_sessions.contains(&session.id);
        let label = format!(
            "{} · {} ({})",
            session.client_display_name, session.logical_agent_id, session.state_code
        );
        if ui.checkbox(&mut selected, label).changed() {
            if selected {
                model
                    .workplace
                    .round_create_sessions
                    .push(session.id.clone());
            } else {
                model
                    .workplace
                    .round_create_sessions
                    .retain(|id| id != &session.id);
            }
        }
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(model.t("workplace.round.create.deadline_label"));
        ui.add(
            egui::TextEdit::singleline(&mut model.workplace.round_create_deadline_seconds)
                .desired_width(90.0),
        );
    });
    ui.horizontal_wrapped(|ui| {
        ui.label(model.t("workplace.round.create.max_discussion_label"));
        ui.add(
            egui::TextEdit::singleline(&mut model.workplace.round_create_max_discussion)
                .desired_width(60.0),
        );
        ui.label(model.t("workplace.round.create.max_revisions_label"));
        ui.add(
            egui::TextEdit::singleline(&mut model.workplace.round_create_max_revisions)
                .desired_width(60.0),
        );
    });
    ui.label(model.t("workplace.round.create.context_refs_label"));
    ui.add(
        egui::TextEdit::singleline(&mut model.workplace.round_create_context_refs)
            .desired_width(f32::INFINITY),
    );
    ui.horizontal_wrapped(|ui| {
        if ui
            .button(model.t("workplace.round.create.submit"))
            .clicked()
        {
            actions.push(WorkplaceAction::CreateRound);
        }
        if ui
            .button(model.t("workplace.round.create.cancel"))
            .clicked()
        {
            actions.push(WorkplaceAction::ToggleRoundCreate);
        }
    });
    if let Some(notice) = &model.workplace.round_notice {
        ui.label(
            RichText::new(model.tf(
                "workplace.round.notice.blocked",
                &[("code", notice.as_str())],
            ))
            .small()
            .color(palette.warning),
        );
    }
}

fn draw_round_detail(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    detail: &rc_runtime::agent_consultation::RoundDetail,
    actions: &mut Vec<WorkplaceAction>,
) {
    let summary = &detail.summary;
    ui.label(RichText::new(&summary.title).strong().size(18.0));
    ui.label(
        RichText::new(format!(
            "{} · {}",
            model.t(&summary.state_key),
            model.t(&summary.mode_key)
        ))
        .small()
        .color(palette.hidden),
    );
    field(
        ui,
        model,
        "workplace.round.initiator",
        &summary.initiator_agent_id,
    );
    if let Some(deadline) = summary.deadline_at {
        field(ui, model, "workplace.round.deadline", &deadline.to_string());
    } else {
        field(
            ui,
            model,
            "workplace.round.deadline",
            &model.t("workplace.round.no_deadline"),
        );
    }
    field(
        ui,
        model,
        "workplace.round.limits",
        &model.tf(
            "workplace.round.limits.value",
            &[
                (
                    "discussion",
                    &detail.limits.max_discussion_messages.to_string(),
                ),
                (
                    "revisions",
                    &detail.limits.max_revisions_per_participant.to_string(),
                ),
            ],
        ),
    );
    ui.add_space(4.0);
    ui.label(RichText::new(model.t("workplace.round.question")).strong());
    ui.label(RichText::new(&detail.question));
    if !detail.context_refs.is_empty() {
        ui.label(RichText::new(model.t("workplace.round.context")).strong());
        for reference in &detail.context_refs {
            ui.label(RichText::new(reference).small());
        }
    }
    if !detail.evidence_refs.is_empty() {
        ui.label(RichText::new(model.t("workplace.round.evidence")).strong());
        for reference in &detail.evidence_refs {
            ui.label(RichText::new(reference).small());
        }
    }

    ui.add_space(4.0);
    ui.label(RichText::new(model.t("workplace.round.participants")).strong());
    for participant in &detail.participants {
        let name = if participant.participant_agent_id == "owner" {
            model.t("workplace.round.owner_participant")
        } else {
            participant.participant_agent_id.clone()
        };
        let mut line = format!("{name} · {}", model.t(&participant.state_key));
        if participant.revised {
            line.push_str(" · ✓");
        }
        if participant.unavailable {
            line.push_str(&format!(
                " · {}",
                model.t("workplace.round.participant_unavailable")
            ));
        }
        ui.label(RichText::new(line).small());
    }
    if detail.responses_sealed {
        ui.label(
            RichText::new(model.tf(
                "workplace.round.sealed_notice",
                &[("count", &detail.sealed_response_count.to_string())],
            ))
            .small()
            .color(palette.warning),
        );
    }

    ui.add_space(4.0);
    ui.label(RichText::new(model.t("workplace.round.responses")).strong());
    if detail.responses.is_empty() {
        ui.label(
            RichText::new(model.t("workplace.round.no_responses"))
                .small()
                .color(palette.hidden),
        );
    }
    for response in &detail.responses {
        ui.group(|ui| {
            ui.horizontal_wrapped(|ui| {
                let author = if response.participant_agent_id == "owner" {
                    model.t("workplace.round.owner_participant")
                } else {
                    response.participant_agent_id.clone()
                };
                ui.label(RichText::new(author).strong().small());
                ui.label(
                    RichText::new(format!(
                        "{} · {} · {}",
                        model.t(&response.stance_key),
                        response.position.as_deref().unwrap_or("—"),
                        model.tf(
                            "workplace.round.revision",
                            &[("revision", &response.revision.to_string())],
                        )
                    ))
                    .small()
                    .color(palette.hidden),
                );
                ui.label(
                    RichText::new(model.t("workplace.round.data_only"))
                        .small()
                        .color(palette.warning),
                );
            });
            if !response.body.is_empty() {
                ui.label(RichText::new(&response.body));
            }
            if !response.evidence_refs.is_empty() {
                ui.label(
                    RichText::new(format!(
                        "{}: {}",
                        model.t("workplace.round.evidence"),
                        response.evidence_refs.join(", ")
                    ))
                    .small(),
                );
            }
        });
    }

    if let Some(analysis) = &detail.analysis {
        ui.add_space(4.0);
        ui.label(RichText::new(model.t("workplace.round.analysis")).strong());
        ui.label(
            RichText::new(model.t("workplace.round.deterministic_note"))
                .small()
                .color(palette.hidden),
        );
        ui.label(
            RichText::new(model.tf(
                "workplace.round.counts",
                &[
                    ("answered", &analysis.answered.to_string()),
                    ("uncertain", &analysis.uncertain.to_string()),
                    ("insufficient", &analysis.insufficient_info.to_string()),
                    ("declined", &analysis.declined.to_string()),
                    ("deferred", &analysis.deferred.to_string()),
                    ("withdrawn", &analysis.withdrawn.to_string()),
                    ("not_responded", &analysis.not_responded.to_string()),
                ],
            ))
            .small(),
        );
        if let Some(key) = &analysis.suggested_outcome_key {
            ui.label(
                RichText::new(format!(
                    "{}: {}",
                    model.t("workplace.round.suggested_outcome"),
                    model.t(key)
                ))
                .small(),
            );
        }
        if !analysis.positions.is_empty() {
            ui.label(
                RichText::new(model.t("workplace.round.positions"))
                    .strong()
                    .small(),
            );
            for group in &analysis.positions {
                let position = group
                    .position
                    .clone()
                    .unwrap_or_else(|| model.t("workplace.round.unpositioned"));
                ui.label(
                    RichText::new(format!("  {}: {}", position, group.participants.join(", ")))
                        .small(),
                );
            }
        }
        if !analysis.minority_positions.is_empty() {
            ui.label(
                RichText::new(model.t("workplace.round.minority"))
                    .strong()
                    .small(),
            );
            for group in &analysis.minority_positions {
                let position = group
                    .position
                    .clone()
                    .unwrap_or_else(|| model.t("workplace.round.unpositioned"));
                ui.label(
                    RichText::new(format!("  {}: {}", position, group.participants.join(", ")))
                        .small(),
                );
            }
        }
        if !analysis.unresolved_objections.is_empty() {
            ui.label(
                RichText::new(model.t("workplace.round.objections"))
                    .strong()
                    .small(),
            );
            for objection in &analysis.unresolved_objections {
                ui.label(
                    RichText::new(format!(
                        "  {}: {}",
                        objection.participant_id, objection.body
                    ))
                    .small(),
                );
            }
        }
    }

    if let Some(outcome) = &summary.outcome_key {
        ui.add_space(4.0);
        ui.label(
            RichText::new(format!(
                "{}: {}",
                model.t("workplace.round.outcome"),
                model.t(outcome)
            ))
            .strong(),
        );
        if let Some(note) = &detail.outcome_note {
            ui.label(RichText::new(note).small());
        }
    }
    if let Some(reason) = &detail.cancel_reason {
        ui.label(
            RichText::new(format!(
                "{}: {}",
                model.t("workplace.round.cancel_reason"),
                reason
            ))
            .small()
            .color(palette.warning),
        );
    }

    if !detail.discussion.is_empty() {
        ui.add_space(4.0);
        ui.label(RichText::new(model.t("workplace.round.discussion")).strong());
        egui::ScrollArea::vertical()
            .id_salt("workplace_round_discussion")
            .max_height(180.0)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for message in &detail.discussion {
                    ui.group(|ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(&message.sender_id).strong().small());
                            ui.label(
                                RichText::new(model.t(&message.kind_key))
                                    .small()
                                    .color(palette.hidden),
                            );
                            ui.label(
                                RichText::new(model.t("workplace.round.data_only"))
                                    .small()
                                    .color(palette.warning),
                            );
                        });
                        ui.label(RichText::new(&message.body).small());
                        if let Some(target) = &message.in_reply_to {
                            ui.label(
                                RichText::new(format!("↳ {target}"))
                                    .small()
                                    .color(palette.hidden),
                            );
                        }
                    });
                }
            });
    }

    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        if detail.can_disclose
            && ui
                .button(model.t("workplace.round.action.disclose"))
                .clicked()
        {
            actions.push(WorkplaceAction::DiscloseRound(summary.id.clone()));
        }
        if detail.can_cancel
            && ui
                .button(model.t("workplace.round.action.cancel"))
                .clicked()
        {
            actions.push(WorkplaceAction::CancelRound(summary.id.clone()));
        }
    });
    if detail.can_close {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(model.t("workplace.round.action.close")).small());
            for (outcome, key) in [
                ("converged", "workplace.round.action.close_converged"),
                (
                    "partial_disagreement",
                    "workplace.round.action.close_partial_disagreement",
                ),
                ("unresolved", "workplace.round.action.close_unresolved"),
                (
                    "insufficient_evidence",
                    "workplace.round.action.close_insufficient_evidence",
                ),
            ] {
                if ui.button(model.t(key)).clicked() {
                    actions.push(WorkplaceAction::CloseRound(
                        summary.id.clone(),
                        outcome.to_string(),
                    ));
                }
            }
        });
    }
    if detail.can_owner_opinion {
        ui.add_space(4.0);
        ui.label(RichText::new(model.t("workplace.round.opinion_heading")).strong());
        let answer_label = model.t("workplace.round.stance.answer").to_string();
        let uncertain_label = model.t("workplace.round.stance.uncertain").to_string();
        let insufficient_label = model
            .t("workplace.round.stance.insufficient_info")
            .to_string();
        ui.horizontal_wrapped(|ui| {
            egui::ComboBox::from_label(model.t("workplace.round.opinion_stance"))
                .selected_text(match model.workplace.round_opinion_stance.as_str() {
                    "uncertain" => uncertain_label.as_str(),
                    "insufficient_info" => insufficient_label.as_str(),
                    _ => answer_label.as_str(),
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(
                        &mut model.workplace.round_opinion_stance,
                        "answer".into(),
                        answer_label.as_str(),
                    );
                    ui.selectable_value(
                        &mut model.workplace.round_opinion_stance,
                        "uncertain".into(),
                        uncertain_label.as_str(),
                    );
                    ui.selectable_value(
                        &mut model.workplace.round_opinion_stance,
                        "insufficient_info".into(),
                        insufficient_label.as_str(),
                    );
                });
            ui.label(model.t("workplace.round.opinion_position"));
            ui.add(
                egui::TextEdit::singleline(&mut model.workplace.round_opinion_position)
                    .desired_width(120.0),
            );
        });
        ui.add(
            egui::TextEdit::multiline(&mut model.workplace.round_opinion_text)
                .desired_rows(2)
                .desired_width(f32::INFINITY),
        );
        if ui
            .button(model.t("workplace.round.action.submit_opinion"))
            .clicked()
        {
            actions.push(WorkplaceAction::SubmitRoundOpinion(summary.id.clone()));
        }
    }
    if detail.can_owner_message {
        ui.add_space(4.0);
        ui.label(RichText::new(model.t("workplace.round.message_heading")).strong());
        let kind_options: Vec<(&str, String)> = [
            ("clarify", "workplace.round.message_kind.clarify"),
            (
                "clarify_reply",
                "workplace.round.message_kind.clarify_reply",
            ),
            ("challenge", "workplace.round.message_kind.challenge"),
            ("evidence", "workplace.round.message_kind.evidence"),
            ("agree", "workplace.round.message_kind.agree"),
            ("disagree", "workplace.round.message_kind.disagree"),
        ]
        .into_iter()
        .map(|(code, key)| (code, model.t(key).to_string()))
        .collect();
        egui::ComboBox::from_label(model.t("workplace.round.message_kind_label")).show_ui(
            ui,
            |ui| {
                for (code, label) in &kind_options {
                    ui.selectable_value(
                        &mut model.workplace.round_message_kind,
                        code.to_string(),
                        label.as_str(),
                    );
                }
            },
        );
        ui.add(
            egui::TextEdit::multiline(&mut model.workplace.round_message_text)
                .desired_rows(2)
                .desired_width(f32::INFINITY),
        );
        if ui
            .button(model.t("workplace.round.action.send_message"))
            .clicked()
        {
            actions.push(WorkplaceAction::PostRoundMessage(summary.id.clone()));
        }
    }
    if let Some(notice) = &model.workplace.round_notice {
        let key = match notice.as_str() {
            "created" => Some("workplace.round.notice.created"),
            "disclosed" => Some("workplace.round.notice.disclosed"),
            "closed" => Some("workplace.round.notice.closed"),
            "cancelled" => Some("workplace.round.notice.cancelled"),
            "opinion_saved" => Some("workplace.round.notice.opinion_saved"),
            "message_sent" => Some("workplace.round.notice.message_sent"),
            _ => None,
        };
        let text = match key {
            Some(key) => model.t(key).to_string(),
            None => model.tf(
                "workplace.round.notice.blocked",
                &[("code", notice.as_str())],
            ),
        };
        ui.label(RichText::new(text).small().color(palette.warning));
    }
}

fn draw_missing(ui: &mut egui::Ui, model: &Model, palette: &Palette) {
    ui.label(RichText::new(model.t("workplace.detail.none")).color(palette.hidden));
}

fn draw_unselected(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    actions: &mut Vec<WorkplaceAction>,
) {
    wrapped(
        ui,
        RichText::new(model.t("workplace.detail.select_hint")).color(palette.hidden),
    );
    ui.add_space(8.0);
    ui.label(RichText::new(model.t("workplace.section.proposals")).strong());
    match model.workplace_proposals(&rc_runtime::workplace_view::WorkplaceProposalFilter {
        limit: 5,
        awaiting_my_decision: true,
        ..Default::default()
    }) {
        Ok(page) if !page.items.is_empty() => {
            for item in &page.items {
                if proposal_row(ui, model, palette, item) {
                    actions.push(WorkplaceAction::SelectProposal(item.id.clone()));
                }
            }
        }
        Ok(_) => {
            ui.label(
                RichText::new(model.t("workplace.detail.none_recorded")).color(palette.hidden),
            );
        }
        Err(failure) => {
            ui.label(
                RichText::new(
                    model.tf("workplace.storage.unavailable", &[("code", &failure.code)]),
                )
                .color(palette.warning),
            );
        }
    }
    ui.add_space(8.0);
    ui.label(RichText::new(model.t("workplace.section.tasks")).strong());
    if model.workplace.task_items.is_empty() {
        ui.label(RichText::new(model.t("workplace.empty.tasks")).color(palette.hidden));
    }
    for task in model.workplace.task_items.iter().take(12) {
        if task_row(ui, model, palette, task) {
            actions.push(WorkplaceAction::SelectTask(task.id.clone()));
        }
    }
    if model.workplace.task_has_more && ui.button(model.t("workplace.detail.more_tasks")).clicked()
    {
        actions.push(WorkplaceAction::LoadMoreTasks);
    }
}

fn proposal_row(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    item: &WorkplaceProposalItem,
) -> bool {
    let mut clicked = false;
    ui.horizontal_wrapped(|ui| {
        let title = model.t(&item.title_key);
        let response = ui.button(RichText::new(title).strong().color(
            if item.requires_reconciliation {
                palette.warning
            } else {
                palette.foreground
            },
        ));
        if response.clicked() {
            clicked = true;
        }
        ui.label(
            RichText::new(model.t(owner_action_key(item.required_owner_action)))
                .small()
                .color(palette.directory),
        );
    });
    clicked
}

fn draw_agent_detail(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    detail: &rc_runtime::workplace_tasks::WorkplaceAgentDetail,
    actions: &mut Vec<WorkplaceAction>,
) {
    let summary = &detail.summary;
    ui.label(
        RichText::new(model.t("workplace.detail.agent"))
            .small()
            .color(palette.hidden),
    );
    ui.heading(RichText::new(&summary.display_name));
    field(
        ui,
        model,
        "workplace.detail.state",
        &model.t(&summary.state_key),
    );
    field(ui, model, "workplace.detail.identity", &summary.agent_id);
    field(
        ui,
        model,
        "workplace.detail.task_counts",
        &model.tf(
            "workplace.agent.tasks.counts",
            &[
                ("active", &summary.active_task_count.to_string()),
                ("waiting", &summary.waiting_task_count.to_string()),
            ],
        ),
    );
    if let Some(model_id) = &summary.serving_model_id {
        field(ui, model, "workplace.detail.serving_model", model_id);
    }
    if let Some(provider) = &summary.provider_id {
        field(ui, model, "workplace.detail.provider", provider);
    }
    match summary.last_confirmed_activity_at {
        Some(at) => field(
            ui,
            model,
            "workplace.detail.last_activity",
            &format_timestamp(at, now_seconds()),
        ),
        None => field(
            ui,
            model,
            "workplace.detail.last_activity",
            &model.t("workplace.agent.activity.none"),
        ),
    }
    if let Some(detail_text) = &summary.last_confirmed_activity_detail {
        wrapped(ui, RichText::new(detail_text).small().color(palette.hidden));
    }
    ui.separator();
    ui.label(RichText::new(model.t("workplace.detail.current_assignments")).strong());
    if detail.tasks.is_empty() {
        ui.label(RichText::new(model.t("workplace.detail.none_recorded")).color(palette.hidden));
    }
    for task in &detail.tasks {
        if task_row(ui, model, palette, task) {
            actions.push(WorkplaceAction::SelectTask(task.id.clone()));
        }
    }
    if !detail.waiting_conditions.is_empty() {
        ui.separator();
        ui.label(RichText::new(model.t("workplace.detail.waiting_conditions")).strong());
        for wait in &detail.waiting_conditions {
            wait_row(ui, model, palette, wait);
        }
    }
    if let Some(result) = &detail.latest_result_summary {
        ui.separator();
        ui.label(RichText::new(model.t("workplace.detail.related_results")).strong());
        wrapped(ui, RichText::new(result));
    }
    ui.separator();
    if let Some(agent_id) = selected_agent_identity(&model.workplace) {
        let filtered = model.workplace.agent_filter.as_deref() == Some(agent_id.as_str());
        let label = if filtered {
            model.tf(
                "workplace.activity.filter.all_by",
                &[("agent", &short_agent(&agent_id))],
            )
        } else {
            model.tf(
                "workplace.activity.filter.only",
                &[("agent", &short_agent(&agent_id))],
            )
        };
        if ui.button(label).clicked() {
            actions.push(WorkplaceAction::ToggleFilter(agent_id));
        }
    }
}

fn draw_task_detail(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    detail: &rc_runtime::workplace_tasks::WorkplaceTaskDetail,
    actions: &mut Vec<WorkplaceAction>,
) {
    let task = &detail.task;
    ui.label(
        RichText::new(model.t("workplace.detail.task"))
            .small()
            .color(palette.hidden),
    );
    ui.heading(RichText::new(&task.title).strong());
    ui.label(
        RichText::new(format!("● {}", model.t(&task.state_key)))
            .color(task_state_color(palette, task.state))
            .strong(),
    );
    wrapped(ui, RichText::new(&task.objective));
    field(
        ui,
        model,
        "workplace.detail.state",
        &model.t(&task.state_key),
    );
    field(
        ui,
        model,
        "workplace.detail.requester",
        task.requester_id
            .as_deref()
            .unwrap_or(&model.t("workplace.detail.requester_unknown")),
    );
    if let Some(agent) = &task.responsible_agent_id
        && ui.link(RichText::new(short_agent(agent))).clicked()
    {
        actions.push(WorkplaceAction::SelectAgent(agent.clone()));
    }
    field(
        ui,
        model,
        "workplace.detail.revision",
        &task.current_revision.to_string(),
    );
    if let Some(parent) = &task.parent_task_id {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(model.t("workplace.detail.parent"))
                    .small()
                    .color(palette.hidden),
            );
            if ui.link(RichText::new(clip(parent, 60))).clicked() {
                actions.push(WorkplaceAction::SelectTask(parent.clone()));
            }
        });
    }
    if !detail.children.is_empty() {
        ui.label(RichText::new(model.t("workplace.detail.children")).strong());
        for child in &detail.children {
            ui.horizontal_wrapped(|ui| {
                if ui.link(RichText::new(clip(&child.title, 48))).clicked() {
                    actions.push(WorkplaceAction::SelectTask(child.id.clone()));
                }
                ui.label(
                    RichText::new(format!("· {}", model.t(&child.state_key)))
                        .small()
                        .color(palette.hidden),
                );
            });
        }
    }
    if let Some(attempt_id) = &task.current_attempt_id {
        field(
            ui,
            model,
            "workplace.detail.current_attempt",
            &clip(attempt_id, 80),
        );
    }
    if let Some(checkpoint) = &detail.latest_checkpoint_summary {
        field(ui, model, "workplace.detail.last_checkpoint", checkpoint);
    }
    match &detail.latest_result_summary {
        Some(result) => {
            let verified = detail.latest_result_verified.unwrap_or(false);
            field(
                ui,
                model,
                "workplace.detail.latest_result",
                &format!(
                    "{} ({})",
                    clip(result, 200),
                    if verified {
                        model.t("workplace.detail.verified")
                    } else {
                        model.t("workplace.detail.unverified")
                    }
                ),
            );
        }
        None => field(
            ui,
            model,
            "workplace.detail.latest_result",
            &model.t("workplace.detail.no_verified_result"),
        ),
    }
    if let Some(reason) = &task.waiting_reason_code {
        field(ui, model, "workplace.detail.waiting_reason", reason);
    }
    if let Some(next) = &task.required_next_action {
        field(ui, model, "workplace.detail.next_action", next);
    }
    if !detail.evidence.is_empty() {
        ui.separator();
        ui.label(RichText::new(model.t("workplace.detail.evidence")).strong());
        for item in &detail.evidence {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(clip(&item.label, 60)).strong());
                if let Some(size) = item.size_bytes {
                    ui.label(
                        RichText::new(model.tf(
                            "workplace.detail.evidence_size",
                            &[("bytes", &size.to_string())],
                        ))
                        .small()
                        .color(palette.hidden),
                    );
                }
                ui.label(
                    RichText::new(clip(&item.id, 48))
                        .monospace()
                        .small()
                        .color(palette.hidden),
                );
            });
            if let Some(summary) = &item.summary {
                wrapped(ui, RichText::new(summary).small().color(palette.hidden));
            }
        }
    }
    if !detail.waits.is_empty() {
        ui.separator();
        ui.label(RichText::new(model.t("workplace.detail.waiting_conditions")).strong());
        for wait in &detail.waits {
            wait_row(ui, model, palette, wait);
        }
    }
    if !detail.proposals.is_empty() {
        ui.separator();
        ui.label(RichText::new(model.t("workplace.detail.related_proposals")).strong());
        for item in &detail.proposals {
            if proposal_row(ui, model, palette, item) {
                actions.push(WorkplaceAction::SelectProposal(item.id.clone()));
            }
        }
    }
    ui.separator();
    ui.label(RichText::new(model.t("workplace.detail.attempts")).strong());
    if detail.attempts.is_empty() {
        ui.label(RichText::new(model.t("workplace.detail.none_recorded")).color(palette.hidden));
    }
    for attempt in &detail.attempts {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(clip(&attempt.id, 48)).monospace().strong());
            ui.label(
                RichText::new(format!(
                    "{} · {} rev {}",
                    model.t(&attempt.state_key),
                    short_agent(&attempt.responsible_agent_id),
                    attempt.task_revision
                ))
                .small()
                .color(palette.hidden),
            );
            if let Some(model_id) = &attempt.model_id {
                ui.label(RichText::new(model_id).small().color(palette.directory));
            }
        });
        if let Some(reason) = &attempt.termination_reason {
            ui.label(
                RichText::new(model.tf("workplace.detail.termination", &[("reason", reason)]))
                    .small()
                    .color(palette.warning),
            );
        }
    }
    // Compact continuation package.
    ui.separator();
    ui.label(RichText::new(model.t("workplace.detail.continuation")).strong());
    let package = &detail.continuation;
    ui.label(
        RichText::new(model.tf(
            "workplace.detail.continuation.size",
            &[("bytes", &package.serialized_size_bytes().to_string())],
        ))
        .small()
        .color(palette.hidden),
    );
    wrapped(
        ui,
        RichText::new(model.t("workplace.detail.continuation_hint"))
            .small()
            .color(palette.hidden),
    );
    egui::Frame::new()
        .fill(palette.header_background)
        .stroke(egui::Stroke::new(1.0, palette.panel_border))
        .inner_margin(egui::Margin::same(6))
        .show(ui, |ui| {
            if !package.current_scope.is_empty() {
                field(ui, model, "workplace.detail.scope", &package.current_scope);
            }
            if !package.exclusions.is_empty() {
                field(
                    ui,
                    model,
                    "workplace.detail.exclusions",
                    &package.exclusions.join("; "),
                );
            }
            if !package.remaining_work.is_empty() {
                field(
                    ui,
                    model,
                    "workplace.detail.remaining",
                    &package.remaining_work.join("; "),
                );
            }
            if !package.blockers.is_empty() {
                field(
                    ui,
                    model,
                    "workplace.detail.blockers",
                    &package.blockers.join("; "),
                );
            }
            if !package.pending_owner_decisions.is_empty() {
                field(
                    ui,
                    model,
                    "workplace.detail.owner_decisions",
                    &package.pending_owner_decisions.join("; "),
                );
            }
            if let Some(next) = &package.recommended_next_action {
                field(ui, model, "workplace.detail.next_action", next);
            }
        });
    if let Ok(json) = package.to_json()
        && ui
            .button(model.t("workplace.detail.copy_continuation"))
            .clicked()
    {
        actions.push(WorkplaceAction::Copy(json));
    }
}

fn draw_proposal_detail(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    item: &WorkplaceProposalItem,
    detail: &rc_runtime::workplace_view::WorkplaceProposalDetail,
    actions: &mut Vec<WorkplaceAction>,
) {
    ui.label(
        RichText::new(model.t("workplace.detail.proposal"))
            .small()
            .color(palette.hidden),
    );
    ui.heading(RichText::new(model.t(&item.title_key)).strong());
    wrapped(
        ui,
        RichText::new(model.t("workplace.detail.proposal_note"))
            .small()
            .color(palette.hidden),
    );
    field(
        ui,
        model,
        "workplace.detail.proposal_state",
        item.status.code(),
    );
    field(
        ui,
        model,
        "workplace.detail.recovery_state",
        item.recovery_state.code(),
    );
    field(
        ui,
        model,
        "workplace.detail.owner_action",
        &model.t(owner_action_key(item.required_owner_action)),
    );
    if let Some(technical) = &detail.technical {
        if let Some(summary) = &technical.proposed_summary {
            field(ui, model, "workplace.detail.objective", summary);
        }
        if !technical.affected_settings.is_empty() {
            field(
                ui,
                model,
                "workplace.detail.scope",
                &technical.affected_settings.join(", "),
            );
        }
        if let Some(connection) = &item.connection_id {
            field(ui, model, "workplace.detail.identity", connection);
        }
        if let Some(reason) = &technical.recovery_reason {
            field(ui, model, "workplace.detail.waiting_reason", reason);
        }
    }
    ui.add_space(6.0);
    if ui
        .button(model.t("workplace.detail.open_setup_guide"))
        .clicked()
    {
        actions.push(WorkplaceAction::OpenSetupGuide);
    }
}

fn draw_background_detail(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    detail: &rc_runtime::workplace_tasks::WorkplaceBackgroundDetail,
    actions: &mut Vec<WorkplaceAction>,
) {
    let operation = &detail.operation;
    ui.label(
        RichText::new(model.t("workplace.detail.background"))
            .small()
            .color(palette.hidden),
    );
    ui.heading(RichText::new(clip(&operation.title, 120)).strong());
    if let Some(notice) = &model.workplace.continuation_notice {
        ui.horizontal_wrapped(|ui| {
            let color = if notice.outcome == "blocked" {
                palette.warning
            } else {
                palette.directory
            };
            ui.label(RichText::new(model.t(&notice.message_key())).color(color));
            if ui
                .small_button(model.t("workplace.continuation.action.clear"))
                .clicked()
            {
                actions.push(WorkplaceAction::ClearNotice);
            }
        });
        if let Some(reply) = &notice.reply_summary {
            wrapped(
                ui,
                RichText::new(format!(
                    "{}: {}",
                    model.t("workplace.continuation.reply_summary"),
                    clip(reply, 240)
                ))
                .small()
                .color(palette.hidden),
            );
        }
    }
    field(
        ui,
        model,
        "workplace.detail.state",
        &format!(
            "{} · {}",
            model.t(&operation.kind_key),
            model.t(&operation.state_key)
        ),
    );
    field(
        ui,
        model,
        "workplace.background.lifecycle",
        &format!(
            "{} {}",
            lifecycle_icon(detail.lifecycle),
            model.t(&detail.lifecycle_key)
        ),
    );
    if let Some(decision_state) = &detail.latest_decision_state {
        let key = rc_runtime::task_continuation_flow::ContinuationDecisionState::from_code(
            decision_state,
        )
        .map(|state| state.label_key().to_string())
        .unwrap_or_else(|| format!("workplace.continuation.state.{decision_state}"));
        field(
            ui,
            model,
            "workplace.background.decision_state",
            &model.t(&key),
        );
    }
    if let Some(agent) = &operation.initiator_agent_id {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(model.t("workplace.background.initiated_by"))
                    .small()
                    .color(palette.hidden),
            );
            if ui.link(RichText::new(short_agent(agent))).clicked() {
                actions.push(WorkplaceAction::SelectAgent(agent.clone()));
            }
        });
    }
    if let (Some(task_id), Some(task_title)) = (&operation.task_id, &operation.task_title) {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(model.t("workplace.background.task"))
                    .small()
                    .color(palette.hidden),
            );
            if ui.link(RichText::new(clip(task_title, 60))).clicked() {
                actions.push(WorkplaceAction::SelectTask(task_id.clone()));
            }
        });
    }
    if let Some(environment) = &detail.environment {
        field(ui, model, "workplace.background.environment", environment);
    }
    if let Some(model_id) = &detail.model_id {
        field(ui, model, "workplace.background.model", model_id);
    }
    if let Some(provider) = &detail.provider_id {
        field(ui, model, "workplace.background.provider", provider);
    }
    if operation.attention_required {
        ui.label(
            RichText::new(format!("⚠ {}", model.t("workplace.background.attention")))
                .color(palette.warning)
                .strong(),
        );
    }
    if operation.owner_intervention_required {
        ui.label(
            RichText::new(format!(
                "⚠ {}",
                model.t("workplace.background.owner_intervention")
            ))
            .color(palette.warning),
        );
    }
    if operation.requires_reconciliation {
        ui.label(
            RichText::new(format!(
                "⚠ {}",
                model.t("workplace.background.reconciliation_required")
            ))
            .color(palette.warning),
        );
    }
    field(
        ui,
        model,
        "workplace.background.elapsed",
        &format_duration(operation.elapsed_seconds),
    );
    field(
        ui,
        model,
        "workplace.background.automatic_observation",
        &if operation.automatic_observation {
            model.t("workplace.background.automatic_on")
        } else {
            model.t("workplace.background.automatic_off")
        },
    );
    field(
        ui,
        model,
        "workplace.background.next_check",
        &operation
            .next_check_at
            .map(|at| format_timestamp(at, now_seconds()))
            .unwrap_or_else(|| model.t("workplace.background.none")),
    );
    field(
        ui,
        model,
        "workplace.background.deadline",
        &operation
            .deadline_at
            .map(|at| format_timestamp(at, now_seconds()))
            .unwrap_or_else(|| model.t("workplace.background.none")),
    );
    if let Some(note_key) = &operation.observation_note_key {
        wrapped(ui, RichText::new(model.t(note_key)).color(palette.warning));
    }
    ui.separator();
    ui.label(RichText::new(model.t("workplace.background.output")).strong());
    match &operation.bounded_output {
        Some(output) => {
            egui::Frame::new()
                .fill(palette.header_background)
                .stroke(egui::Stroke::new(1.0, palette.panel_border))
                .inner_margin(egui::Margin::same(6))
                .show(ui, |ui| {
                    wrapped(ui, RichText::new(output).monospace());
                });
        }
        None => {
            ui.label(
                RichText::new(model.t("workplace.background.no_output")).color(palette.hidden),
            );
        }
    }
    if let Some(last) = operation.last_observed_at {
        field(
            ui,
            model,
            "workplace.detail.last_activity",
            &format_timestamp(last, now_seconds()),
        );
    }
    let result_text = if operation.result_available {
        format!(
            "{} · {}",
            model.t("workplace.background.result_available"),
            if operation.result_acknowledged {
                model.t("workplace.background.result_acknowledged")
            } else {
                model.t("workplace.background.result_unacknowledged")
            }
        )
    } else {
        model.t("workplace.background.result_none")
    };
    field(ui, model, "workplace.background.result", &result_text);
    if !detail.continuation_blockers.is_empty() {
        for block in &detail.continuation_blockers {
            wrapped(
                ui,
                RichText::new(format!("⚠ {}", model.t(&block.message_key())))
                    .small()
                    .color(palette.warning),
            );
        }
    }
    ui.separator();
    wrapped(
        ui,
        RichText::new(model.t("workplace.background.action_semantics"))
            .small()
            .color(palette.hidden),
    );
    ui.horizontal_wrapped(|ui| {
        if let Some(event_id) = &detail.latest_event_id {
            if detail.can_acknowledge_event
                && ui
                    .button(model.t("workplace.continuation.action.acknowledge"))
                    .clicked()
            {
                actions.push(WorkplaceAction::AcknowledgeEvent(event_id.clone()));
            }
            if detail.can_dismiss_event
                && ui
                    .button(model.t("workplace.continuation.action.dismiss"))
                    .clicked()
            {
                actions.push(WorkplaceAction::DismissEvent(event_id.clone()));
            }
            if ui
                .button(model.t("workplace.continuation.action.review"))
                .clicked()
            {
                actions.push(WorkplaceAction::ReviewContinuation(event_id.clone()));
            }
        }
        if operation.can_stop_observation
            && ui
                .button(model.t("workplace.continuation.action.stop_observation"))
                .clicked()
        {
            actions.push(WorkplaceAction::StopObservation(operation.id.clone()));
        }
    });
    if operation.can_stop_observation {
        wrapped(
            ui,
            RichText::new(model.t("workplace.background.stop_observation_hint"))
                .small()
                .color(palette.hidden),
        );
    }
    if let Some(event_id) = &detail.latest_event_id
        && let Some(review) = &model.workplace.continuation_review
        && &review.event_id == event_id
    {
        draw_continuation_review(ui, model, palette, review, actions);
    }
    wrapped(
        ui,
        RichText::new(model.t("workplace.background.can_stop_observation"))
            .small()
            .color(palette.hidden),
    );
    wrapped(
        ui,
        RichText::new(model.t("workplace.background.cannot_terminate"))
            .small()
            .color(palette.hidden),
    );
}

fn draw_continuation_review(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    review: &rc_runtime::task_continuation_flow::ContinuationReview,
    actions: &mut Vec<WorkplaceAction>,
) {
    ui.separator();
    ui.label(
        RichText::new(model.t("workplace.continuation.review_title"))
            .strong()
            .color(palette.foreground),
    );
    wrapped(
        ui,
        RichText::new(model.t("workplace.continuation.ack_notice"))
            .small()
            .color(palette.hidden),
    );
    if let Some(agent) = &review.responsible_agent_id {
        field(ui, model, "workplace.continuation.agent", agent);
    }
    field(
        ui,
        model,
        "workplace.continuation.objective",
        &clip(&review.objective, 240),
    );
    field(
        ui,
        model,
        "workplace.continuation.revision",
        &format!(
            "{} (current: {})",
            review.task_revision,
            review
                .current_task_revision
                .map(|r| r.to_string())
                .unwrap_or_else(|| "-".into())
        ),
    );
    if let Some(attempt) = &review.previous_attempt_id {
        field(
            ui,
            model,
            "workplace.continuation.previous_attempt",
            attempt,
        );
    }
    field(
        ui,
        model,
        "workplace.continuation.confirmed_outcome",
        &format!("{} · {}", review.category, clip(&review.outcome, 100)),
    );
    if let Some(outcome) = &review.confirmed_wait_outcome {
        field(
            ui,
            model,
            "workplace.continuation.wait_observation",
            &clip(outcome, 160),
        );
    }
    if let Some(checkpoint) = &review.last_accepted_checkpoint {
        field(
            ui,
            model,
            "workplace.continuation.checkpoint",
            &clip(checkpoint, 180),
        );
    }
    if let Some(next) = &review.proposed_next_action {
        field(
            ui,
            model,
            "workplace.continuation.proposed_next_action",
            &clip(next, 160),
        );
    }
    if let Some(plan) = &review.provider_plan {
        field(
            ui,
            model,
            "workplace.continuation.provider_model",
            &format!(
                "{} / {} ({})",
                plan.provider_id,
                plan.model_id,
                if plan.local {
                    model.t("workplace.continuation.local")
                } else {
                    model.t("workplace.continuation.remote")
                }
            ),
        );
        field(
            ui,
            model,
            "workplace.continuation.resources",
            &format!("~{} tokens", plan.estimated_reservation_tokens),
        );
        field(
            ui,
            model,
            "workplace.continuation.privacy",
            &plan.privacy_summary,
        );
        field(ui, model, "workplace.continuation.cost", &plan.cost_summary);
        field(
            ui,
            model,
            "workplace.continuation.credentials",
            &plan.credential_status,
        );
    } else {
        wrapped(
            ui,
            RichText::new(model.t("workplace.continuation.no_provider_plan"))
                .small()
                .color(palette.warning),
        );
    }
    if review.eligible {
        ui.label(
            RichText::new(model.t("workplace.continuation.eligible")).color(palette.directory),
        );
    } else {
        for block in &review.blockers {
            wrapped(
                ui,
                RichText::new(format!("⚠ {}", model.t(&block.message_key())))
                    .small()
                    .color(palette.warning),
            );
        }
    }
    for omission in &review.omissions {
        wrapped(
            ui,
            RichText::new(format!(
                "{}: {} / {} · {} · {}",
                omission.category,
                model.t("workplace.continuation.returned"),
                omission.returned,
                omission.retrieval_ref,
                if omission.safety_critical {
                    model.t("workplace.continuation.safety_critical")
                } else {
                    model.t("workplace.continuation.supplementary")
                }
            ))
            .small()
            .color(if omission.safety_critical {
                palette.warning
            } else {
                palette.hidden
            }),
        );
    }
    if !review.evidence_previews.is_empty() {
        ui.label(RichText::new(model.t("workplace.continuation.evidence")).strong());
        for preview in &review.evidence_previews {
            wrapped(
                ui,
                RichText::new(format!(
                    "{} · {} · {} · {}",
                    preview.evidence_id,
                    preview.kind,
                    preview.verification_status,
                    preview.integrity_status
                ))
                .small()
                .color(if preview.is_verified() {
                    palette.directory
                } else {
                    palette.warning
                }),
            );
            egui::Frame::new()
                .fill(palette.header_background)
                .stroke(egui::Stroke::new(1.0, palette.panel_border))
                .inner_margin(egui::Margin::same(6))
                .show(ui, |ui| {
                    wrapped(ui, RichText::new(clip(&preview.excerpt, 480)).monospace());
                });
            if ui
                .small_button(model.t("workplace.continuation.action.inspect_evidence"))
                .clicked()
            {
                actions.push(WorkplaceAction::PreviewEvidence(
                    preview.evidence_id.clone(),
                ));
            }
        }
    }
    if let Some(preview) = &model.workplace.evidence_preview {
        ui.label(RichText::new(model.t("workplace.continuation.bounded_preview")).strong());
        field(
            ui,
            model,
            "workplace.continuation.preview_meta",
            &format!(
                "{} · {}/{} bytes · {} · {}",
                preview.evidence_id,
                preview.returned_bytes,
                preview
                    .size_bytes
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "?".into()),
                preview.verification_status,
                preview.integrity_status
            ),
        );
        if let Some(exit) = preview.reported_exit_status {
            field(
                ui,
                model,
                "workplace.continuation.exit_status",
                &exit.to_string(),
            );
        }
        egui::Frame::new()
            .fill(palette.header_background)
            .stroke(egui::Stroke::new(1.0, palette.panel_border))
            .inner_margin(egui::Margin::same(6))
            .show(ui, |ui| {
                wrapped(ui, RichText::new(clip(&preview.excerpt, 800)).monospace());
            });
        wrapped(
            ui,
            RichText::new(model.t("workplace.continuation.untrusted_excerpt"))
                .small()
                .color(palette.hidden),
        );
        if preview.further_content_available
            && ui
                .button(model.t("workplace.continuation.action.more_evidence"))
                .clicked()
        {
            actions.push(WorkplaceAction::PreviewMoreEvidence);
        }
    }
    if let Some(error) = &model.workplace.evidence_preview_error {
        wrapped(
            ui,
            RichText::new(model.tf("workplace.continuation.preview_error", &[("code", error)]))
                .small()
                .color(palette.warning),
        );
    }
    ui.horizontal_wrapped(|ui| {
        let approve = ui.add_enabled(
            review.eligible && review.provider_plan.is_some(),
            egui::Button::new(model.t("workplace.continuation.action.approve")),
        );
        if approve.clicked() {
            actions.push(WorkplaceAction::ApproveContinuation(
                review.event_id.clone(),
            ));
        }
        if ui
            .button(model.t("workplace.continuation.action.decline"))
            .clicked()
        {
            actions.push(WorkplaceAction::DeclineContinuation(
                review.event_id.clone(),
            ));
        }
        if ui
            .button(model.t("workplace.continuation.action.defer"))
            .clicked()
        {
            actions.push(WorkplaceAction::DeferContinuation(review.event_id.clone()));
        }
    });
    wrapped(
        ui,
        RichText::new(model.t("workplace.continuation.approve_semantics"))
            .small()
            .color(palette.hidden),
    );
}

fn task_row(ui: &mut egui::Ui, model: &Model, palette: &Palette, task: &WorkplaceTaskCard) -> bool {
    let mut clicked = false;
    ui.horizontal_wrapped(|ui| {
        let button = ui.button(RichText::new(clip(&task.title, 56)).strong().color(
            if task.requires_attention {
                palette.warning
            } else {
                palette.foreground
            },
        ));
        if button.clicked() {
            clicked = true;
        }
        ui.label(
            RichText::new(format!("· {}", model.t(&task.state_key)))
                .small()
                .color(palette.hidden),
        );
        if let Some(agent) = &task.responsible_agent_id {
            ui.label(
                RichText::new(short_agent(agent))
                    .small()
                    .color(palette.directory),
            );
        }
    });
    clicked
}

fn wait_row(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    wait: &rc_runtime::workplace_tasks::WorkplaceWaitItem,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(format!(
                "{} · {}",
                model.t(&wait.kind_key),
                model.t(&wait.state_key)
            ))
            .small()
            .color(
                if wait.state == rc_runtime::durable_tasks::WaitingConditionState::Active {
                    palette.directory
                } else {
                    palette.hidden
                },
            ),
        );
        ui.label(RichText::new(clip(&wait.awaited, 80)).small());
    });
}

fn field(ui: &mut egui::Ui, model: &Model, label_key: &str, value: &str) {
    wrapped(
        ui,
        RichText::new(format!("{}: {}", model.t(label_key), value)).small(),
    );
}

fn owner_action_key(action: rc_runtime::workplace_view::WorkplaceOwnerAction) -> &'static str {
    match action {
        rc_runtime::workplace_view::WorkplaceOwnerAction::None => "workplace.owner_action.none",
        rc_runtime::workplace_view::WorkplaceOwnerAction::ReviewDecision => {
            "workplace.owner_action.review_decision"
        }
        rc_runtime::workplace_view::WorkplaceOwnerAction::Reconcile => {
            "workplace.owner_action.reconcile"
        }
        rc_runtime::workplace_view::WorkplaceOwnerAction::FreshDiagnosis => {
            "workplace.owner_action.fresh_diagnosis"
        }
        rc_runtime::workplace_view::WorkplaceOwnerAction::VerifyResult => {
            "workplace.owner_action.verify_result"
        }
    }
}

fn selected_agent_identity(state: &crate::model::workplace::WorkplaceState) -> Option<String> {
    match &state.selection {
        WorkplaceSelection::Agent(id) => Some(id.clone()),
        _ => state.agent_filter.clone(),
    }
}

fn agent_color(palette: &Palette, seed: u8) -> egui::Color32 {
    match seed % 6 {
        0 => palette.directory,
        1 => palette.symlink,
        2 => palette.archive,
        3 => palette.accent,
        4 => palette.code_keyword,
        _ => palette.code_function,
    }
}

fn agent_state_color(palette: &Palette, state_code: &str) -> egui::Color32 {
    match state_code {
        "working" => palette.accent,
        "waiting" => palette.directory,
        "needs_owner" => palette.warning,
        _ => palette.hidden,
    }
}

fn task_state_color(
    palette: &Palette,
    state: rc_runtime::durable_tasks::TaskState,
) -> egui::Color32 {
    use rc_runtime::durable_tasks::TaskState;
    match state {
        TaskState::Running => palette.accent,
        TaskState::Waiting | TaskState::Ready => palette.directory,
        TaskState::AwaitingOwner
        | TaskState::Blocked
        | TaskState::Interrupted
        | TaskState::Reconciling
        | TaskState::Unknown
        | TaskState::Failed => palette.warning,
        TaskState::Completed => palette.accent,
        _ => palette.hidden,
    }
}

fn now_seconds() -> i64 {
    chrono::Local::now().timestamp()
}

fn format_timestamp(at: i64, now: i64) -> String {
    let Some(time) = chrono::DateTime::from_timestamp(at, 0) else {
        return "—".into();
    };
    let local = time.with_timezone(&chrono::Local);
    if now.saturating_sub(at) > 24 * 60 * 60 {
        local.format("%m-%d %H:%M").to_string()
    } else {
        local.format("%H:%M:%S").to_string()
    }
}

fn format_duration(seconds: i64) -> String {
    let total = seconds.max(0);
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let secs = total % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes}:{secs:02}")
    }
}

pub(crate) fn short_agent(agent_id: &str) -> String {
    let name = rc_runtime::workplace_tasks::display_name(agent_id);
    if name.is_empty() {
        clip(agent_id, 20)
    } else {
        name
    }
}

fn clip(value: &str, limit: usize) -> String {
    value.chars().take(limit).collect()
}

fn wrapped(ui: &mut egui::Ui, text: RichText) {
    ui.add(egui::Label::new(text).wrap());
}
