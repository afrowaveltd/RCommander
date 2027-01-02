//! The background transfer manager window (CORE.UX.2 durable queue).
//!
//! Running, paused, stopped and partial jobs are listed with their state, progress and grouped
//! exceptions. Completed results stay available for review until dismissed. All actions go
//! through the durable queue service; the window never touches the filesystem itself.

use crate::model::Model;
use crate::theme::Palette;
use egui::{Context, RichText};
use rc_runtime::file_transfers::{
    FileTransferJobSummary, TransferBulkAction, TransferItemState, TransferJobState,
};

/// One row of the manager, snapshotted so the model is not borrowed while the window draws.
#[derive(Clone, Debug, PartialEq)]
pub struct TransferRow {
    pub id: u64,
    pub kind: String,
    pub fraction: f32,
    pub current_file: String,
    pub files_done: u64,
    pub state_label: String,
}

/// Snapshot the active/attention jobs for display. Completed jobs are shown separately as
/// reviewable history in the window; the legacy row snapshot keeps completed simple jobs out.
pub fn rows(model: &Model) -> Vec<TransferRow> {
    let mut rows: Vec<TransferRow> = model
        .transfers
        .iter()
        .map(|handle| TransferRow {
            id: handle.id,
            kind: handle.kind_title().to_string(),
            fraction: handle.progress.fraction(),
            current_file: handle.progress.current_file.clone(),
            files_done: handle.progress.files_done,
            state_label: "transfer.state.running".to_string(),
        })
        .collect();
    for summary in &model.file_transfer_summaries {
        if summary.record.state == TransferJobState::Completed {
            continue;
        }
        rows.push(TransferRow {
            id: summary.record.id,
            kind: summary.record.kind.label_key().to_string(),
            fraction: summary.fraction(),
            current_file: model
                .file_transfer_service
                .as_ref()
                .and_then(|service| service.live_progress(summary.record.id))
                .map(|(_, current)| current)
                .unwrap_or_default(),
            files_done: summary.succeeded_items + summary.skipped_items + summary.failed_items,
            state_label: summary.record.state.label_key().to_string(),
        });
    }
    rows
}

#[derive(Default)]
struct Actions {
    cancel: Option<u64>,
    cancel_all: bool,
    cancel_plan: Option<u64>,
    pause: Option<u64>,
    resume: Option<u64>,
    stop: Option<u64>,
    dismiss: Option<u64>,
    priority: Option<(u64, u8)>,
    rate: Option<(u64, Option<u64>)>,
    bulk: Option<(u64, TransferBulkAction)>,
    toggle_detail: Option<u64>,
}

fn actions_for(
    ui: &mut egui::Ui,
    model: &Model,
    job_id: u64,
    state: TransferJobState,
    actions: &mut Actions,
) {
    if matches!(state, TransferJobState::Queued | TransferJobState::Running) {
        if ui.small_button(model.t("transfer.control.pause")).clicked() {
            actions.pause = Some(job_id);
        }
        if ui.small_button(model.t("transfer.control.stop")).clicked() {
            actions.stop = Some(job_id);
        }
    } else if matches!(state, TransferJobState::Stopping) {
        ui.label(RichText::new(model.t("transfer.state.stopping")).small());
    } else if matches!(
        state,
        TransferJobState::Paused | TransferJobState::Partial | TransferJobState::Stopped
    ) {
        if ui
            .small_button(model.t("transfer.control.resume"))
            .clicked()
        {
            actions.resume = Some(job_id);
        }
        if ui.small_button(model.t("transfer.control.stop")).clicked() {
            actions.stop = Some(job_id);
        }
        if ui
            .small_button(model.t("transfer.control.dismiss"))
            .clicked()
        {
            actions.dismiss = Some(job_id);
        }
    } else if state.is_terminal()
        && ui
            .small_button(model.t("transfer.control.dismiss"))
            .clicked()
    {
        actions.dismiss = Some(job_id);
    }
}

fn queue_reason_text(model: &Model, reason: &str) -> Option<String> {
    if reason == "planned" {
        return Some(model.t("transfer.queue.planned").to_string());
    }
    if reason == "waiting_retry" {
        return Some(model.t("transfer.queue.waiting_retry").to_string());
    }
    if reason == "waiting_higher_priority" {
        return Some(
            model
                .t("transfer.queue.waiting_higher_priority")
                .to_string(),
        );
    }
    if reason == "waiting_capacity" {
        return Some(model.t("transfer.queue.waiting_capacity").to_string());
    }
    if let Some(resource) = reason.strip_prefix("waiting_bottleneck:") {
        return Some(format!(
            "{} {}",
            model.t("transfer.queue.waiting_bottleneck"),
            resource
        ));
    }
    if let Some(bytes) = reason
        .strip_prefix("waiting_large_file:")
        .and_then(|value| value.parse::<u64>().ok())
    {
        return Some(format!(
            "{} {}",
            model.t("transfer.queue.waiting_large_file"),
            rc_core::format::format_size_bytes(bytes)
        ));
    }
    None
}

fn rate_label(model: &Model, limit: Option<u64>) -> String {
    match limit {
        Some(bytes) => format!("{}/s", rc_core::format::format_size_bytes(bytes)),
        None => model.t("transfer.rate.unlimited").to_string(),
    }
}

fn job_detail(ui: &mut egui::Ui, model: &Model, job: &FileTransferJobSummary, palette: &Palette) {
    ui.label(
        RichText::new(format!(
            "#{} {} — {}",
            job.record.id,
            model.t(job.record.kind.label_key()),
            model.t(job.record.state.label_key())
        ))
        .strong(),
    );
    ui.label(format!(
        "{} {} / {} · {} {} · {} {}",
        model.t("transfer.count.bytes"),
        rc_core::format::format_size_bytes(job.bytes_done),
        rc_core::format::format_size_bytes(job.record.total_bytes),
        model.t("transfer.count.succeeded"),
        job.succeeded_items,
        model.t("transfer.count.failed"),
        job.failed_items
    ));
    let requested_priority = job.record.options.priority;
    let effective_priority = job.record.effective.priority;
    let requested_rate = job.record.options.rate_limit_bytes_per_sec;
    let effective_rate = job.record.effective.rate_limit();
    ui.label(
        RichText::new(format!(
            "{}: {} · {}: {} · {}: {} · {}: {}",
            model.t("transfer.field.requested_priority"),
            requested_priority,
            model.t("transfer.field.effective_priority"),
            effective_priority
                .map(|value| value.to_string())
                .unwrap_or_else(|| model.t("transfer.field.not_applied").to_string()),
            model.t("transfer.field.requested_rate"),
            rate_label(model, requested_rate),
            model.t("transfer.field.effective_rate"),
            effective_rate
                .map(|limit| rate_label(model, limit))
                .unwrap_or_else(|| model.t("transfer.field.not_applied").to_string()),
        ))
        .small()
        .color(palette.hidden),
    );
    if let Some(reason) = &job.queue_reason
        && let Some(text) = queue_reason_text(model, reason)
    {
        ui.label(RichText::new(text).small().color(palette.warning));
    }
    if job.running_file_bytes >= rc_runtime::file_transfers::LARGE_FILE_BOUNDARY_NOTICE_BYTES {
        ui.label(
            RichText::new(format!(
                "{} ({})",
                model.t("transfer.note.large_file"),
                rc_core::format::format_size_bytes(job.running_file_bytes)
            ))
            .small()
            .color(palette.warning),
        );
    }
    if let Some(reason) = &job.record.reason {
        let text = if let Some(key) = transfer_reason_key(reason) {
            model.t(key).to_string()
        } else {
            reason.clone()
        };
        ui.label(RichText::new(text).small().color(palette.hidden));
    }
}

fn transfer_reason_key(reason: &str) -> Option<&'static str> {
    match reason {
        "paused" => Some("transfer.reason.paused"),
        "interrupted" => Some("transfer.reason.interrupted"),
        "stopped" => Some("transfer.reason.stopped"),
        "partial" => Some("transfer.reason.partial"),
        "stop_on_error" => Some("transfer.reason.stop_on_error"),
        "destination_lost" => Some("transfer.reason.destination_lost"),
        "destination_changed" => Some("transfer.reason.destination_changed"),
        "insufficient_space" => Some("transfer.reason.insufficient_space"),
        "media_error" => Some("transfer.reason.media_error"),
        "bulk_action_review" => Some("transfer.reason.bulk_action_review"),
        _ => None,
    }
}

fn error_label(model: &Model, code: &str, message: &str) -> String {
    let key = format!("transfer.error.{code}");
    let localized = model.t(&key);
    if localized == key {
        if message.is_empty() {
            code.to_string()
        } else {
            format!("{code}: {message}")
        }
    } else if message.is_empty() {
        localized
    } else {
        format!("{localized}: {message}")
    }
}

fn exception_panel(
    ui: &mut egui::Ui,
    model: &Model,
    job: &rc_runtime::file_transfers::FileTransferJob,
    palette: &Palette,
    actions: &mut Actions,
) {
    let groups = job.grouped_exceptions();
    if groups.is_empty() {
        return;
    }
    ui.separator();
    ui.label(RichText::new(model.t("transfer.exceptions.title")).strong());
    let mut has_file_failure = false;
    let mut has_replace_approval = false;
    for item in job
        .items
        .iter()
        .filter(|item| item.state == TransferItemState::Failed)
    {
        if item.kind == "file" || item.kind == "symlink" {
            has_file_failure = true;
        }
        if matches!(
            item.error_code.as_deref(),
            Some("target_changed") | Some("collision_changed")
        ) || item.collision_decision.as_deref() == Some("replace")
        {
            has_replace_approval = true;
        }
    }
    egui::ScrollArea::vertical()
        .id_salt(("transfer_exceptions", job.record.id))
        .max_height(180.0)
        .show(ui, |ui| {
            for group in &groups {
                ui.label(
                    RichText::new(format!(
                        "{} — {} ({})",
                        error_label(model, &group.error_code, ""),
                        model.t("transfer.exceptions.affected"),
                        group.items.len()
                    ))
                    .strong(),
                );
                for item in group.items.iter().take(60) {
                    let mut taken = format!(
                        "{} · {}: {} · {} {}",
                        item.source_path.display(),
                        model.t("transfer.exceptions.attempts"),
                        item.attempts,
                        model.t("transfer.exceptions.taken"),
                        if item.source_removed {
                            model.t("transfer.exceptions.source_removed")
                        } else if item.published {
                            model.t("transfer.exceptions.published")
                        } else {
                            model.t("transfer.exceptions.not_published")
                        }
                    );
                    if item.stage_path.is_some() || item.backup_path.is_some() {
                        taken
                            .push_str(&format!(" · {}", model.t("transfer.exceptions.temp_owned")));
                    }
                    ui.label(RichText::new(taken).small());
                    if let Some(message) = &item.error_message {
                        ui.label(
                            RichText::new(error_label(
                                model,
                                item.error_code.as_deref().unwrap_or("failed"),
                                message,
                            ))
                            .small()
                            .color(palette.warning),
                        );
                    }
                }
                if group.items.len() > 60 {
                    ui.label(
                        RichText::new(format!(
                            "{} {}",
                            model.t("transfer.exceptions.more"),
                            group.items.len() - 60
                        ))
                        .small(),
                    );
                }
            }
        });
    ui.horizontal_wrapped(|ui| {
        if ui
            .button(model.t("transfer.bulk.retry"))
            .on_hover_text(model.t("transfer.bulk.retry_hint"))
            .clicked()
        {
            actions.bulk = Some((job.record.id, TransferBulkAction::RetryFailed));
        }
        if ui.button(model.t("transfer.bulk.skip")).clicked() {
            actions.bulk = Some((job.record.id, TransferBulkAction::SkipFailed));
        }
        if has_file_failure && ui.button(model.t("transfer.bulk.rename")).clicked() {
            actions.bulk = Some((job.record.id, TransferBulkAction::RenameFailed));
        }
        if has_replace_approval && ui.button(model.t("transfer.bulk.approve")).clicked() {
            actions.bulk = Some((job.record.id, TransferBulkAction::ApproveReplacements));
        }
    });
}

fn item_state_key(state: TransferItemState) -> &'static str {
    match state {
        TransferItemState::Queued => "transfer.item_state.queued",
        TransferItemState::Running => "transfer.item_state.running",
        TransferItemState::Succeeded => "transfer.item_state.succeeded",
        TransferItemState::Skipped => "transfer.item_state.skipped",
        TransferItemState::Failed => "transfer.item_state.failed",
        TransferItemState::Published => "transfer.item_state.published",
        TransferItemState::NotRun => "transfer.item_state.not_run",
    }
}

/// Full item rows loaded on demand by the user's Details toggle (bounded preview).
fn transfer_detail_panel(
    ui: &mut egui::Ui,
    model: &Model,
    job: &rc_runtime::file_transfers::FileTransferJob,
    palette: &Palette,
) {
    ui.label(RichText::new(model.t("transfer.details.title")).strong());
    let shown = job.items.iter().take(40);
    for item in shown {
        ui.label(
            RichText::new(format!(
                "#{} {} · {} · {}",
                item.item_id,
                model.t(item_state_key(item.state)),
                rc_core::format::format_size_bytes(item.size_bytes),
                item.source_path.display()
            ))
            .small(),
        );
        if let Some(message) = &item.error_message {
            ui.label(
                RichText::new(error_label(
                    model,
                    item.error_code.as_deref().unwrap_or("failed"),
                    message,
                ))
                .small()
                .color(palette.warning),
            );
        }
    }
    if job.items.len() > 40 {
        ui.label(
            RichText::new(format!(
                "{} {}",
                model.t("transfer.exceptions.more"),
                job.items.len().saturating_sub(40)
            ))
            .small(),
        );
    }
}

/// Draw the transfer manager; returns true when the window should close.
pub fn show(ctx: &Context, model: &mut Model, palette: &Palette) -> bool {
    let rows_snapshot = rows(model);
    let summaries_snapshot = model.file_transfer_summaries.clone();
    let pending_plans = model.pending_transfer_plan_ids();
    let mut open = true;
    let mut actions = Actions::default();
    egui::Window::new(model.t("dialog.copy.background"))
        .open(&mut open)
        .resizable(true)
        .default_size([760.0, 480.0])
        .show(ctx, |ui| {
            let active_jobs: Vec<&FileTransferJobSummary> = summaries_snapshot
                .iter()
                .filter(|job| job.record.state != TransferJobState::Completed)
                .collect();
            let completed_jobs: Vec<&FileTransferJobSummary> = summaries_snapshot
                .iter()
                .filter(|job| job.record.state == TransferJobState::Completed)
                .collect();
            if rows_snapshot.is_empty() && summaries_snapshot.is_empty() && pending_plans.is_empty()
            {
                ui.label(RichText::new(model.t("panel.empty")).color(palette.hidden));
                ui.label(
                    RichText::new(model.t("status.ready"))
                        .small()
                        .color(palette.hidden),
                );
                return;
            }
            ui.horizontal(|ui| {
                ui.label(RichText::new(model.t("dialog.copy.background")).strong());
                if ui.small_button(model.t("dialog.cancel")).clicked() {
                    actions.cancel_all = true;
                }
            });
            ui.separator();
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if !pending_plans.is_empty() {
                        for plan_id in &pending_plans {
                            ui.horizontal_wrapped(|ui| {
                                ui.spinner();
                                ui.label(
                                    RichText::new(model.t("transfer.state.planning")).strong(),
                                );
                                if ui
                                    .small_button(model.t("transfer.control.cancel_plan"))
                                    .clicked()
                                {
                                    actions.cancel_plan = Some(*plan_id);
                                }
                            });
                        }
                        ui.separator();
                    }
                    if !active_jobs.is_empty() {
                        for job in &active_jobs {
                            let fraction = job.fraction();
                            ui.horizontal_wrapped(|ui| {
                                ui.add(
                                    egui::ProgressBar::new(fraction)
                                        .desired_width(160.0)
                                        .text(format!("{}%", (fraction * 100.0).round() as u32)),
                                );
                                job_detail(ui, model, job, palette);
                            });
                            let mut priority = job.record.options.priority;
                            ui.horizontal_wrapped(|ui| {
                                actions_for(
                                    ui,
                                    model,
                                    job.record.id,
                                    job.record.state,
                                    &mut actions,
                                );
                                if ui
                                    .small_button(model.t("transfer.control.details"))
                                    .clicked()
                                {
                                    actions.toggle_detail = Some(job.record.id);
                                }
                                ui.label(model.t("dialog.copy.priority"));
                                if ui
                                    .add(egui::DragValue::new(&mut priority).range(0..=9))
                                    .changed()
                                {
                                    actions.priority = Some((job.record.id, priority));
                                }
                                ui.label(model.t("dialog.copy.rate_limit"));
                                let current_limit = job.record.options.rate_limit_bytes_per_sec;
                                for (label_mib, value) in [
                                    (model.t("transfer.rate.unlimited"), None),
                                    ("1".to_string(), Some(1024 * 1024)),
                                    ("8".to_string(), Some(8 * 1024 * 1024)),
                                    ("32".to_string(), Some(32 * 1024 * 1024)),
                                ] {
                                    let selected = current_limit == value;
                                    if ui.selectable_label(selected, label_mib).clicked()
                                        && !selected
                                    {
                                        actions.rate = Some((job.record.id, value));
                                    }
                                }
                            });
                            ui.label(
                                RichText::new(format!(
                                    "{}: {} · {}: {} · {}",
                                    model.t("transfer.field.stop_on_error"),
                                    if job.record.options.stop_on_error {
                                        model.t("transfer.yes")
                                    } else {
                                        model.t("transfer.no")
                                    },
                                    model.t("dialog.copy.verify"),
                                    if job.record.options.verify {
                                        model.t("transfer.yes")
                                    } else {
                                        model.t("transfer.no")
                                    },
                                    model.t("dialog.copy.options"),
                                ))
                                .small()
                                .color(palette.hidden),
                            );
                            if job.needs_detail()
                                && let Some(detail) = model.file_transfer_job(job.record.id)
                            {
                                exception_panel(ui, model, detail, palette, &mut actions);
                            }
                            if model.transfer_detail_expanded(job.record.id)
                                && let Some(detail) = model.file_transfer_job(job.record.id)
                            {
                                transfer_detail_panel(ui, model, detail, palette);
                            }
                            ui.separator();
                        }
                    }
                    if !completed_jobs.is_empty() {
                        ui.label(RichText::new(model.t("transfer.history.title")).strong());
                        for job in &completed_jobs {
                            ui.horizontal_wrapped(|ui| {
                                job_detail(ui, model, job, palette);
                                actions_for(
                                    ui,
                                    model,
                                    job.record.id,
                                    job.record.state,
                                    &mut actions,
                                );
                                if ui
                                    .small_button(model.t("transfer.control.details"))
                                    .clicked()
                                {
                                    actions.toggle_detail = Some(job.record.id);
                                }
                            });
                            if model.transfer_detail_expanded(job.record.id)
                                && let Some(detail) = model.file_transfer_job(job.record.id)
                            {
                                transfer_detail_panel(ui, model, detail, palette);
                            }
                            ui.separator();
                        }
                    }
                    // Legacy OpHandle rows (background delete) not represented as durable jobs.
                    for row in rows_snapshot
                        .iter()
                        .filter(|row| !summaries_snapshot.iter().any(|job| job.record.id == row.id))
                    {
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::ProgressBar::new(row.fraction)
                                    .desired_width(180.0)
                                    .text(format!("{}%", (row.fraction * 100.0).round() as u32)),
                            );
                            ui.label(RichText::new(format!("#{} {}", row.id, row.kind)).strong());
                            ui.label(
                                RichText::new(&row.current_file)
                                    .small()
                                    .color(palette.hidden),
                            );
                            ui.label(RichText::new(format!("{} file(s)", row.files_done)).small());
                            if ui.small_button("×").clicked() {
                                actions.cancel = Some(row.id);
                            }
                        });
                    }
                });
        });
    if actions.cancel_all {
        model.cancel_transfers();
    }
    if let Some(id) = actions.cancel_plan {
        model.cancel_pending_transfer_plan(id);
    }
    if let Some(id) = actions.cancel {
        model.cancel_transfer(id);
    }
    if let Some(id) = actions.pause {
        model.transfer_pause(id);
    }
    if let Some(id) = actions.resume {
        model.transfer_resume(id);
    }
    if let Some(id) = actions.stop {
        model.transfer_request_stop(id);
    }
    if let Some(id) = actions.dismiss {
        model.transfer_dismiss(id);
    }
    if let Some((id, priority)) = actions.priority {
        model.transfer_set_priority(id, priority);
    }
    if let Some((id, limit)) = actions.rate {
        model.transfer_set_rate_limit(id, limit);
    }
    if let Some((id, action)) = actions.bulk {
        model.transfer_bulk_action(id, action);
    }
    if let Some(id) = actions.toggle_detail {
        model.transfer_toggle_details(id);
    }
    !open
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Model;
    use crate::model::dialogs::TransferDialogState;
    use rc_core::config::Settings;
    use rc_core::location::Location;

    fn model_with_tree() -> (tempfile::TempDir, tempfile::TempDir, Model) {
        let left = tempfile::tempdir().unwrap();
        let right = tempfile::tempdir().unwrap();
        std::fs::write(left.path().join("a.bin"), vec![7u8; 300_000]).unwrap();
        let model = Model::for_test(
            Settings::default(),
            Location::local(left.path()),
            Location::local(right.path()),
        );
        (left, right, model)
    }

    #[test]
    fn rows_are_empty_without_jobs() {
        let (_l, _r, model) = model_with_tree();
        assert!(rows(&model).is_empty());
    }

    #[test]
    fn a_started_job_shows_up_as_a_row() {
        let (_l, right, mut model) = model_with_tree();
        model.left.selection.set(["a.bin"]);
        let state = TransferDialogState {
            ask_overwrite: false,
            ..TransferDialogState::new(
                false,
                model.selected_paths(),
                right.path().to_string_lossy().to_string(),
            )
        };
        model.start_transfer(&state).expect("job");
        let snapshot = rows(&model);
        assert_eq!(snapshot.len(), 1);
        assert_eq!(snapshot[0].id, 1);
        assert!(!snapshot[0].kind.is_empty());
        assert!((0.0..=1.0).contains(&snapshot[0].fraction));
        let mut guard = 0;
        while model.poll_transfers() {
            guard += 1;
            assert!(guard < 3000);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(
            rows(&model).is_empty(),
            "finished jobs leave the active manager list"
        );
    }

    #[test]
    fn a_single_job_can_be_cancelled_by_id() {
        let (_l, right, mut model) = model_with_tree();
        model.left.selection.set(["a.bin"]);
        let state = TransferDialogState {
            ask_overwrite: false,
            ..TransferDialogState::new(
                false,
                model.selected_paths(),
                right.path().to_string_lossy().to_string(),
            )
        };
        let id = model.start_transfer(&state).expect("job");
        model.cancel_transfer(id);
        let mut guard = 0;
        while model.poll_transfers() {
            guard += 1;
            assert!(guard < 3000);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(!model.is_busy());
    }
}
