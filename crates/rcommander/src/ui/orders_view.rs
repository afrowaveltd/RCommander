//! ORD.1 shared Order workspace presentation inside the native Workplace.
//!
//! The view is a technical, read-mostly representation of the live order (assignment, revision,
//! participants, shared drawer, tasks, decisions, verification evidence and event timeline).
//! The owner is the trusted local administrator here; external participants use MCP sessions.
//! All durable effects go through `model.orders_*` -> `rc_runtime::orders`.

use crate::model::Model;
use crate::theme::Palette;

enum OrderUiAction {
    ToggleCreate,
    Create,
    Refresh,
    Activate,
    Pause,
    Resume,
    Complete,
    Cancel,
    Invite,
    Remove(String),
    SaveArtifact,
    ReadArtifact(String),
    AddComment,
    AddDecision,
    SubmitTask,
    ExportPreview,
    Handoff,
    Takeover,
    Checkpoint,
    AcceptChange(String),
    RejectChange(String),
}

pub(crate) fn draw_strip(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    actions: &mut Vec<crate::ui::workplace_view::WorkplaceAction>,
) {
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new(model.t("workplace.order.section")).strong());
        if ui.button(model.t("workplace.order.new")).clicked() {
            actions.push(crate::ui::workplace_view::WorkplaceAction::ToggleOrderCreate);
        }
        if ui.button(model.t("workplace.order.refresh")).clicked() {
            actions.push(crate::ui::workplace_view::WorkplaceAction::RefreshOrders);
        }
        if model.orders_ui.orders.is_empty() {
            ui.label(
                egui::RichText::new(model.t("workplace.order.empty"))
                    .color(palette.hidden)
                    .small(),
            );
        }
        for order in &model.orders_ui.orders {
            let selected = matches!(
                &model.workplace.selection,
                crate::model::workplace::WorkplaceSelection::Order(id) if id == &order.id
            );
            let label = format!(
                "● {} · {} · r{}",
                clip(&order.title, 32),
                model.t(&format!("workplace.order.state.{}", order.state.code())),
                order.current_assignment_revision
            );
            let mut button = egui::Button::new(label);
            if selected {
                button = button.fill(palette.selected_background);
            }
            if ui.add(button).on_hover_text(&order.id).clicked() {
                actions.push(crate::ui::workplace_view::WorkplaceAction::SelectOrder(
                    order.id.clone(),
                ));
            }
        }
    });
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

pub fn draw_detail(ui: &mut egui::Ui, model: &mut Model, palette: &Palette) {
    let mut actions: Vec<OrderUiAction> = Vec::new();
    if model.orders_ui.error.is_some() || model.orders_ui.status.is_some() {
        if let Some((code, message)) = model.orders_ui.error.clone() {
            ui.label(egui::RichText::new(format!("{code}: {message}")).color(palette.warning));
        }
        if let Some(status) = model.orders_ui.status.clone() {
            ui.label(egui::RichText::new(status).color(palette.accent));
        }
        ui.separator();
    }
    if model.orders_ui.create_open {
        draw_create_form(ui, model, palette, &mut actions);
    }
    let Some(detail) = model.orders_ui.selected_detail.clone() else {
        ui.label(egui::RichText::new(model.t("workplace.order.select")).color(palette.hidden));
        apply(model, actions);
        return;
    };
    let order = &detail.order;
    ui.heading(model.t("workplace.order.detail.title"));
    ui.label(egui::RichText::new(format!("{}  ·  {}", order.title, order.id)).strong());
    ui.label(model.tf(
        "workplace.order.summary",
        &[
            (
                "state",
                &model.t(&format!("workplace.order.state.{}", order.state.code())),
            ),
            ("revision", &order.current_assignment_revision.to_string()),
            ("requester", &order.requester_id),
            ("worker", order.assigned_worker_id.as_deref().unwrap_or("—")),
        ],
    ));
    if let Some(worker) = &order.assigned_worker_id {
        ui.label(model.tf("workplace.order.assigned", &[("worker", worker)]));
    }
    if let Some(outcome) = order.outcome {
        ui.label(model.tf(
            "workplace.order.outcome_label",
            &[(
                "outcome",
                &model.t(&format!("workplace.order.outcome.{}", outcome.code())),
            )],
        ));
    }
    if let Some(failure) = &order.technical_failure {
        ui.label(
            egui::RichText::new(
                model.tf("workplace.order.technical_failure", &[("summary", failure)]),
            )
            .color(palette.warning),
        );
    }
    if let Some(reason) = &order.cancellation_reason {
        ui.label(
            egui::RichText::new(model.tf("workplace.order.cancel_reason", &[("reason", reason)]))
                .color(palette.warning),
        );
    }
    ui.horizontal_wrapped(|ui| {
        if ui.button(model.t("workplace.order.refresh")).clicked() {
            actions.push(OrderUiAction::Refresh);
        }
        if ui.button(model.t("workplace.order.export")).clicked() {
            actions.push(OrderUiAction::ExportPreview);
        }
        if order.state == rc_runtime::orders::OrderState::Created
            && ui.button(model.t("workplace.order.activate")).clicked()
        {
            actions.push(OrderUiAction::Activate);
        }
        if matches!(
            order.state,
            rc_runtime::orders::OrderState::Created | rc_runtime::orders::OrderState::Active
        ) && ui.button(model.t("workplace.order.pause")).clicked()
        {
            actions.push(OrderUiAction::Pause);
        }
        if order.state == rc_runtime::orders::OrderState::Paused
            && ui.button(model.t("workplace.order.resume")).clicked()
        {
            actions.push(OrderUiAction::Resume);
        }
        if matches!(
            order.state,
            rc_runtime::orders::OrderState::Active | rc_runtime::orders::OrderState::Paused
        ) && ui.button(model.t("workplace.order.complete")).clicked()
        {
            actions.push(OrderUiAction::Complete);
        }
        if !matches!(
            order.state,
            rc_runtime::orders::OrderState::Completed | rc_runtime::orders::OrderState::Cancelled
        ) && ui.button(model.t("workplace.order.cancel")).clicked()
        {
            actions.push(OrderUiAction::Cancel);
        }
    });
    ui.horizontal(|ui| {
        ui.label(model.t("workplace.order.outcome"));
        ui.text_edit_singleline(&mut model.orders_ui.outcome);
        ui.label(model.t("workplace.order.cancel_reason"));
        ui.text_edit_singleline(&mut model.orders_ui.cancel_reason);
    });
    ui.horizontal(|ui| {
        ui.label(model.t("workplace.order.note"));
        ui.text_edit_singleline(&mut model.orders_ui.note);
        if ui.button(model.t("workplace.order.checkpoint")).clicked() {
            actions.push(OrderUiAction::Checkpoint);
        }
        if ui.button(model.t("workplace.order.handoff")).clicked() {
            actions.push(OrderUiAction::Handoff);
        }
        if ui.button(model.t("workplace.order.takeover")).clicked() {
            actions.push(OrderUiAction::Takeover);
        }
    });
    ui.separator();
    ui.label(egui::RichText::new(model.t("workplace.order.assignment")).strong());
    ui.label(model.tf(
        "workplace.order.assignment_meta",
        &[
            ("revision", &detail.assignment.revision.to_string()),
            ("author", &detail.assignment.created_by),
        ],
    ));
    ui.label(model.tf(
        "workplace.order.original",
        &[("assignment", &order.original_assignment)],
    ));
    ui.label(model.tf(
        "workplace.order.current",
        &[("assignment", &detail.assignment.assignment)],
    ));
    for revision in &detail.revisions {
        ui.label(
            egui::RichText::new(format!(
                "r{} · {} · {} · {}",
                revision.revision, revision.title, revision.created_by, revision.created_at
            ))
            .small()
            .color(palette.hidden),
        );
    }
    if !detail.change_requests.is_empty() {
        ui.separator();
        ui.label(egui::RichText::new(model.t("workplace.order.changes")).strong());
        for change in &detail.change_requests {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.label(
                    egui::RichText::new(format!("{} · {}", change.title, change.status.code()))
                        .strong(),
                );
                ui.label(format!(
                    "{}: {}",
                    model.t("workplace.order.reason"),
                    change.reason
                ));
                if change.status == rc_runtime::orders::ChangeRequestStatus::Requested {
                    ui.horizontal(|ui| {
                        if ui.button(model.t("workplace.order.accept")).clicked() {
                            actions.push(OrderUiAction::AcceptChange(change.id.clone()));
                        }
                        if ui.button(model.t("workplace.order.reject")).clicked() {
                            actions.push(OrderUiAction::RejectChange(change.id.clone()));
                        }
                    });
                }
            });
        }
    }
    ui.separator();
    ui.label(egui::RichText::new(model.t("workplace.order.participants")).strong());
    for participant in &detail.participants {
        ui.horizontal_wrapped(|ui| {
            ui.label(format!(
                "{} · {} · {}",
                participant.principal_id,
                participant.role.code(),
                participant.state.code()
            ));
            if participant.state == rc_runtime::orders::ParticipantState::Active
                && participant.principal_id != order.requester_id
                && ui.button(model.t("workplace.order.remove")).clicked()
            {
                actions.push(OrderUiAction::Remove(participant.principal_id.clone()));
            }
        });
    }
    ui.horizontal(|ui| {
        ui.label(model.t("workplace.order.principal"));
        ui.text_edit_singleline(&mut model.orders_ui.invite_principal);
        ui.label(model.t("workplace.order.role"));
        ui.text_edit_singleline(&mut model.orders_ui.invite_role);
        if ui.button(model.t("workplace.order.invite")).clicked() {
            actions.push(OrderUiAction::Invite);
        }
    });
    ui.separator();
    ui.label(egui::RichText::new(model.t("workplace.order.drawer")).strong());
    if detail.artifacts.is_empty() {
        ui.label(
            egui::RichText::new(model.t("workplace.order.artifacts.empty")).color(palette.hidden),
        );
    }
    for artifact in &detail.artifacts {
        ui.horizontal_wrapped(|ui| {
            ui.label(format!(
                "{} · r{} · {} bytes · {}",
                artifact.path,
                artifact.current_revision,
                artifact.size_bytes,
                artifact.current_sha256.chars().take(12).collect::<String>()
            ));
            if ui
                .button(model.t("workplace.order.artifact.read"))
                .clicked()
            {
                actions.push(OrderUiAction::ReadArtifact(artifact.id.clone()));
            }
            if ui
                .button(model.t("workplace.order.artifact.edit"))
                .clicked()
            {
                actions.push(OrderUiAction::ReadArtifact(artifact.id.clone()));
            }
        });
    }
    ui.horizontal(|ui| {
        ui.label(model.t("workplace.order.artifact.path"));
        ui.text_edit_singleline(&mut model.orders_ui.artifact_path);
        ui.label(model.t("workplace.order.artifact.revision"));
        ui.text_edit_singleline(&mut model.orders_ui.artifact_expected_revision);
    });
    ui.label(model.t("workplace.order.artifact.summary"));
    ui.text_edit_singleline(&mut model.orders_ui.artifact_summary);
    ui.label(model.t("workplace.order.artifact.content"));
    ui.add(
        egui::TextEdit::multiline(&mut model.orders_ui.artifact_content)
            .desired_rows(5)
            .code_editor(),
    );
    ui.horizontal(|ui| {
        if ui
            .button(model.t("workplace.order.artifact.save"))
            .clicked()
        {
            actions.push(OrderUiAction::SaveArtifact);
        }
        if let Some(view) = &model.orders_ui.artifact_view {
            ui.label(
                egui::RichText::new(format!(
                    "{} r{} · {}",
                    view.path,
                    view.revision,
                    if view.is_current {
                        model.t("workplace.order.artifact.current")
                    } else {
                        model.t("workplace.order.artifact.historical")
                    }
                ))
                .small()
                .color(palette.hidden),
            );
        }
    });
    ui.separator();
    ui.label(egui::RichText::new(model.t("workplace.order.comments")).strong());
    for comment in &detail.comments {
        ui.label(format!(
            "{} · {} · {}{}",
            comment.comment.author_id,
            comment.comment.body,
            comment.location_status.code(),
            if comment.stale { " (stale)" } else { "" }
        ));
    }
    ui.horizontal(|ui| {
        ui.label(model.t("workplace.order.comment.artifact"));
        ui.text_edit_singleline(&mut model.orders_ui.comment_artifact);
        ui.label(model.t("workplace.order.comment.line"));
        ui.text_edit_singleline(&mut model.orders_ui.comment_line);
    });
    ui.horizontal(|ui| {
        ui.label(model.t("workplace.order.comment.body"));
        ui.text_edit_singleline(&mut model.orders_ui.comment_body);
        if ui.button(model.t("workplace.order.comment.add")).clicked() {
            actions.push(OrderUiAction::AddComment);
        }
    });
    ui.separator();
    ui.label(egui::RichText::new(model.t("workplace.order.decisions")).strong());
    for decision in &detail.decisions {
        ui.label(format!(
            "{} · {} — {}",
            decision.author_id, decision.title, decision.body
        ));
    }
    ui.horizontal(|ui| {
        ui.label(model.t("workplace.order.decision.title"));
        ui.text_edit_singleline(&mut model.orders_ui.decision_title);
        ui.label(model.t("workplace.order.decision.body"));
        ui.text_edit_singleline(&mut model.orders_ui.decision_body);
        if ui.button(model.t("workplace.order.decision.add")).clicked() {
            actions.push(OrderUiAction::AddDecision);
        }
    });
    ui.separator();
    ui.label(egui::RichText::new(model.t("workplace.order.tasks")).strong());
    for task in &detail.tasks {
        if let Some(record) = &task.task {
            ui.label(format!(
                "{} · {} · r{} · assignment r{}",
                record.title,
                record.state.code(),
                record.current_revision,
                task.link.assignment_revision
            ));
        }
    }
    ui.horizontal(|ui| {
        ui.label(model.t("workplace.order.task.title"));
        ui.text_edit_singleline(&mut model.orders_ui.task_title);
        ui.label(model.t("workplace.order.task.objective"));
        ui.text_edit_singleline(&mut model.orders_ui.task_objective);
        if ui.button(model.t("workplace.order.task.submit")).clicked() {
            actions.push(OrderUiAction::SubmitTask);
        }
    });
    ui.separator();
    ui.label(egui::RichText::new(model.t("workplace.order.events")).strong());
    for event in &model.orders_ui.events {
        ui.label(format!(
            "#{} · {} · {}: {}",
            event.seq, event.kind, event.actor_id, event.summary
        ));
    }
    if let Some(preview) = model.orders_ui.export_preview.clone() {
        egui::CollapsingHeader::new(model.t("workplace.order.export_preview"))
            .default_open(false)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .max_height(200.0)
                    .show(ui, |ui| {
                        ui.monospace(preview);
                    });
            });
    }
    apply(model, actions);
}

fn draw_create_form(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    actions: &mut Vec<OrderUiAction>,
) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.label(
            egui::RichText::new(model.t("workplace.order.create.title"))
                .strong()
                .color(palette.accent),
        );
        ui.label(model.t("workplace.order.create.requester"));
        ui.text_edit_singleline(&mut model.orders_ui.create_requester);
        ui.label(model.t("workplace.order.create.order_title"));
        ui.text_edit_singleline(&mut model.orders_ui.create_title);
        ui.label(model.t("workplace.order.create.description"));
        ui.text_edit_singleline(&mut model.orders_ui.create_description);
        ui.label(model.t("workplace.order.create.assignment"));
        ui.add(egui::TextEdit::multiline(&mut model.orders_ui.create_assignment).desired_rows(3));
        ui.horizontal(|ui| {
            if ui
                .button(model.t("workplace.order.create.submit"))
                .clicked()
            {
                actions.push(OrderUiAction::Create);
            }
            if ui
                .button(model.t("workplace.order.create.cancel"))
                .clicked()
            {
                actions.push(OrderUiAction::ToggleCreate);
            }
        });
    });
    ui.separator();
}

fn apply(model: &mut Model, actions: Vec<OrderUiAction>) {
    for action in actions {
        match action {
            OrderUiAction::ToggleCreate => model.orders_toggle_create(),
            OrderUiAction::Create => model.create_order_from_form(),
            OrderUiAction::Refresh => model.orders_refresh(),
            OrderUiAction::Activate => model.order_activate(),
            OrderUiAction::Pause => model.order_pause(),
            OrderUiAction::Resume => model.order_resume(),
            OrderUiAction::Complete => model.order_complete(),
            OrderUiAction::Cancel => model.order_cancel(),
            OrderUiAction::Invite => model.order_invite_participant(),
            OrderUiAction::Remove(id) => model.order_remove_participant(&id),
            OrderUiAction::SaveArtifact => model.order_save_artifact(),
            OrderUiAction::ReadArtifact(reference) => model.order_read_artifact(&reference, None),
            OrderUiAction::AddComment => model.order_add_comment(),
            OrderUiAction::AddDecision => model.order_add_decision(),
            OrderUiAction::SubmitTask => model.order_submit_task(),
            OrderUiAction::ExportPreview => model.order_refresh_export(),
            OrderUiAction::Handoff => model.order_handoff(),
            OrderUiAction::Takeover => model.order_takeover(),
            OrderUiAction::Checkpoint => model.order_checkpoint(),
            OrderUiAction::AcceptChange(id) => model.order_accept_change(&id),
            OrderUiAction::RejectChange(id) => model.order_reject_change(&id),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_runtime::durable_tasks::SqliteTaskStore;
    use rc_runtime::session_store::{SESSION_DATABASE_FILE, profile_identity};

    #[test]
    fn order_view_labels_exist_and_empty_state_renders() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        std::fs::create_dir_all(&profile).unwrap();
        let profile_id = profile_identity(&profile);
        let store =
            SqliteTaskStore::open_for_profile(profile.join(SESSION_DATABASE_FILE), &profile_id)
                .unwrap();
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(dir.path()),
            Location::local(dir.path()),
        );
        model.durable_task_store = Some(store);
        model.config_dir_override = Some(profile);
        model.task_evidence_root = Some(dir.path().join("task-evidence"));
        model.orders_toggle_create();
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let palette = Palette::dark();
            draw_detail(ui, &mut model, &palette);
        });
        output.textures_delta.clear();
        assert!(model.orders_ui.create_open);
        let translator = rc_i18n::Translator::new(rc_i18n::english(), Vec::new());
        for key in [
            "workplace.order.section",
            "workplace.order.new",
            "workplace.order.create.title",
            "workplace.order.drawer",
            "workplace.order.events",
        ] {
            assert_ne!(translator.t(key), key, "missing {key}");
        }
    }
}
