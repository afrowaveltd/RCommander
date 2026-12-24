//! Desktop Download Manager view (HF.3): review, background progress, controls,
//! recovery and portability repair actions.

use crate::model::Model;
use crate::model::hf_download::{HfDownloadJob, HfRecoveredJob};
use crate::model::hf_storage::HfStorageMode;
use crate::theme::Palette;
use egui::RichText;
use rc_huggingface::download::{DownloadState, RecoveryState, TargetLockState};
use std::path::PathBuf;

enum DownloadAction {
    Start,
    PauseJob(u64),
    ResumeJob(u64),
    CancelJob(u64),
    SetConcurrency(u8),
    ResumeAll,
    Scan,
    OpenStorage,
    Reveal(PathBuf),
    ResumeRecovered(String),
    PublishRecovered(String),
    Discard(String, PathBuf),
    ClearLock(String, PathBuf),
    ToggleHelp,
}

pub fn show_review_and_jobs(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    mode: HfStorageMode,
) {
    if model.hf_download.review.is_none()
        && model.hf_browser.info.is_some()
        && model.hf_browser.selected_variant.is_some()
        && model.hf_browser.selected_target.is_some()
        && !model.hf_browser.busy
    {
        let _ = model.hf_review_download();
    }
    let mut actions = Vec::new();
    if let Some(review) = model.hf_download.review.clone() {
        ui.separator();
        ui.label(RichText::new(model.t("hf.download.review_title")).strong());
        let commit_short: String = review.commit.chars().take(12).collect();
        ui.label(
            RichText::new(model.tf(
                "hf.download.review_identity",
                &[
                    ("repo", &review.repo_id),
                    ("commit", &commit_short),
                    ("variant", &review.variant),
                ],
            ))
            .small()
            .color(palette.hidden),
        );
        ui.label(model.tf(
            "hf.download.review_files",
            &[
                ("count", &review.files.len().to_string()),
                ("size", &bytes(review.required_bytes)),
            ],
        ));
        if review.existing_bytes > 0 {
            ui.label(
                RichText::new(model.tf(
                    "hf.download.review_existing",
                    &[("size", &bytes(review.existing_bytes))],
                ))
                .small()
                .color(palette.hidden),
            );
        }
        match (review.free_bytes, review.free_after) {
            (Some(free), Some(after)) => {
                ui.label(model.tf(
                    "hf.download.review_free",
                    &[("free", &bytes(free)), ("after", &bytes(after))],
                ));
            }
            _ => {
                ui.label(
                    RichText::new(model.t("hf.download.review_unknown_free"))
                        .small()
                        .color(palette.hidden),
                );
            }
        }
        ui.label(model.tf(
            "hf.download.review_target",
            &[("target", &review.target_name)],
        ));
        if review.unverified_files > 0 {
            ui.label(
                RichText::new(model.tf(
                    "hf.download.review_unverified",
                    &[("count", &review.unverified_files.to_string())],
                ))
                .color(ui.visuals().warn_fg_color),
            );
        }
        if let Some(license) = &review.license {
            ui.label(if review.license_acknowledged {
                model.tf("hf.download.review_license_ok", &[("license", license)])
            } else {
                model.tf(
                    "hf.download.review_license_pending",
                    &[("license", license)],
                )
            });
        } else {
            ui.label(
                RichText::new(model.t("hf.download.review_license_none"))
                    .small()
                    .color(palette.hidden),
            );
        }
        if mode == HfStorageMode::Advanced {
            for file in &review.files {
                let hash_label = if file.sha256.is_some() {
                    model.t("hf.download.hash_known")
                } else {
                    model.t("hf.download.hash_unknown")
                };
                ui.label(
                    RichText::new(model.tf(
                        "hf.download.review_file_row",
                        &[
                            ("path", &file.path),
                            ("size", &bytes(file.size)),
                            ("hash", &hash_label),
                        ],
                    ))
                    .small()
                    .color(palette.hidden),
                );
            }
        }
        if let Some(blocker) = &review.blocker {
            ui.label(RichText::new(model.t(blocker)).color(ui.visuals().warn_fg_color));
            if (blocker == "hf.download.block.target" || blocker == "hf.storage.err.space")
                && ui.button(model.t("hf.download.storage_reattach")).clicked()
            {
                actions.push(DownloadAction::OpenStorage);
            }
        } else if !model
            .hf_download
            .jobs
            .iter()
            .any(|job| job.receipt_id == review.receipt_id && !job.state.is_terminal())
            && ui.button(model.t("hf.download.start")).clicked()
        {
            actions.push(DownloadAction::Start);
        }
        if ui.button(model.t("hf.help.more")).clicked() {
            actions.push(DownloadAction::ToggleHelp);
        }
    }
    if model.hf_download.show_help {
        show_help(ui, model, palette);
    }
    if let Some(message) = &model.hf_download.message {
        ui.label(
            RichText::new(model.t(message))
                .small()
                .color(palette.accent),
        );
    }
    if let Some(error) = &model.hf_download.error {
        ui.label(RichText::new(model.t(error)).color(ui.visuals().error_fg_color));
    }
    show_queue(ui, model, palette, mode, &mut actions);
    show_recovery(ui, model, palette, &mut actions);
    crate::ui::hf_register_view::show(ui, model, palette, mode);
    apply_actions(model, actions);
}

fn show_help(ui: &mut egui::Ui, model: &Model, palette: &Palette) {
    ui.group(|ui| {
        ui.label(RichText::new(model.t("hf.help.title")).strong());
        for key in [
            "hf.help.gguf",
            "hf.help.quant",
            "hf.help.shards",
            "hf.help.gated",
            "hf.help.lifecycle",
            "hf.help.simple",
        ] {
            ui.label(RichText::new(model.t(key)).small().color(palette.hidden));
        }
    });
}

fn show_queue(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    mode: HfStorageMode,
    actions: &mut Vec<DownloadAction>,
) {
    if model.hf_download.jobs.is_empty() {
        return;
    }
    ui.separator();
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(model.t("hf.download.queue_title")).strong());
        let concurrency = model.hf_download.concurrency();
        let active = model.hf_download.active_jobs();
        let queued = model.hf_download.queued_jobs();
        ui.label(
            RichText::new(model.tf(
                "hf.download.queue_summary",
                &[
                    ("active", &active.to_string()),
                    ("queued", &queued.to_string()),
                    ("limit", &concurrency.to_string()),
                ],
            ))
            .small()
            .color(palette.hidden),
        );
        if mode == HfStorageMode::Advanced {
            if ui.button("-").clicked() && concurrency > 1 {
                actions.push(DownloadAction::SetConcurrency((concurrency - 1) as u8));
            }
            if ui.button("+").clicked() && concurrency < 4 {
                actions.push(DownloadAction::SetConcurrency((concurrency + 1) as u8));
            }
            ui.label(
                RichText::new(model.t("hf.download.queue_concurrency_hint"))
                    .small()
                    .color(palette.hidden),
            );
        }
    });
    for job in model.hf_download.jobs.clone() {
        show_job(ui, model, palette, &job, actions);
    }
}

fn show_job(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    job: &HfDownloadJob,
    actions: &mut Vec<DownloadAction>,
) {
    ui.separator();
    ui.label(RichText::new(model.t("hf.download.job_title")).strong());
    ui.label(
        RichText::new(model.tf(
            "hf.download.job_identity",
            &[
                ("repo", &job.repo_id),
                ("variant", &job.variant),
                ("target", &job.library_name),
            ],
        ))
        .small()
        .color(palette.hidden),
    );
    ui.label(model.tf(
        "hf.download.state",
        &[("state", &model.t(state_key(job.state)))],
    ));
    let fraction = if job.total_bytes > 0 {
        (job.transferred as f32 / job.total_bytes as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };
    ui.add(egui::ProgressBar::new(fraction).show_percentage());
    let percent = (fraction * 100.0).round() as u32;
    ui.label(model.tf(
        "hf.download.progress",
        &[
            ("done", &bytes(job.transferred)),
            ("total", &bytes(job.total_bytes)),
            ("percent", &percent.to_string()),
        ],
    ));
    if !job.file_path.is_empty() {
        ui.label(
            RichText::new(model.tf(
                "hf.download.files",
                &[
                    ("current", &(job.file_index + 1).to_string()),
                    ("count", &job.file_count.to_string()),
                    ("path", &job.file_path),
                ],
            ))
            .small()
            .color(palette.hidden),
        );
    }
    if let Some(speed) = job.bytes_per_second {
        let eta = job
            .eta_seconds
            .map(format_duration)
            .unwrap_or_else(|| "?".to_string());
        ui.label(
            RichText::new(model.tf(
                "hf.download.speed",
                &[
                    ("speed", &format!("{}/s", bytes(speed.max(0.0) as u64))),
                    ("eta", &eta),
                ],
            ))
            .small()
            .color(palette.hidden),
        );
    }
    if let Some(detail) = &job.detail {
        let text = if detail.starts_with("hf.") {
            model.t(detail)
        } else {
            detail.clone()
        };
        ui.label(
            RichText::new(text)
                .small()
                .color(ui.visuals().warn_fg_color),
        );
    }
    if (matches!(
        job.state,
        DownloadState::WaitingForStorage
            | DownloadState::WaitingForNetwork
            | DownloadState::WaitingForAuthorization
    ) || job
        .detail
        .as_deref()
        .is_some_and(|detail| detail.starts_with("hf.download.err.")))
        && ui.button(model.t("hf.download.storage_reattach")).clicked()
    {
        actions.push(DownloadAction::OpenStorage);
    }
    ui.horizontal_wrapped(|ui| {
        let active_state = matches!(
            job.state,
            DownloadState::Preparing
                | DownloadState::Downloading
                | DownloadState::Verifying
                | DownloadState::Publishing
        ) && model.hf_download.active_jobs() > 0
            && model.hf_download_running();
        if active_state && ui.button(model.t("hf.download.pause")).clicked() {
            actions.push(DownloadAction::PauseJob(job.job_id));
        }
        if matches!(
            job.state,
            DownloadState::Paused
                | DownloadState::WaitingForNetwork
                | DownloadState::WaitingForStorage
                | DownloadState::WaitingForAuthorization
        ) && ui.button(model.t("hf.download.resume")).clicked()
        {
            actions.push(DownloadAction::ResumeJob(job.job_id));
        }
        if !job.state.is_terminal() && ui.button(model.t("hf.download.cancel")).clicked() {
            actions.push(DownloadAction::CancelJob(job.job_id));
        }
        if job.state == DownloadState::Completed
            && let Some(path) = &job.completed_path
        {
            if job.published {
                ui.label(
                    RichText::new(model.t("hf.download.published"))
                        .small()
                        .color(palette.accent),
                );
            }
            if ui.button(model.t("hf.download.open_location")).clicked() {
                actions.push(DownloadAction::Reveal(path.clone()));
            }
        }
    });
}

fn show_recovery(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    actions: &mut Vec<DownloadAction>,
) {
    let unavailable: Vec<String> = model
        .hf_storage
        .views
        .iter()
        .filter(|view| !view.available)
        .map(|view| view.name.clone())
        .collect();
    if !unavailable.is_empty() {
        ui.separator();
        ui.label(
            RichText::new(model.t("hf.download.library_unavailable"))
                .color(ui.visuals().warn_fg_color),
        );
        ui.label(
            RichText::new(unavailable.join(", "))
                .small()
                .color(palette.hidden),
        );
        if ui.button(model.t("hf.download.storage_reattach")).clicked() {
            actions.push(DownloadAction::OpenStorage);
        }
    }
    ui.separator();
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(model.t("hf.download.recovered_title")).strong());
        if ui.button(model.t("hf.download.refresh")).clicked() {
            actions.push(DownloadAction::Scan);
        }
        if model.hf_download.recovered.iter().any(|job| {
            matches!(
                job.recovery,
                RecoveryState::Resumable | RecoveryState::PublishPending
            )
        }) && ui.button(model.t("hf.download.resume_all")).clicked()
        {
            actions.push(DownloadAction::ResumeAll);
        }
        if model.hf_download.scanning {
            ui.spinner();
            ui.label(
                RichText::new(model.t("hf.download.scanning"))
                    .small()
                    .color(palette.hidden),
            );
        }
    });
    if !model.hf_download.scanning && model.hf_download.recovered.is_empty() {
        ui.label(
            RichText::new(model.t("hf.download.recovered_empty"))
                .small()
                .color(palette.hidden),
        );
    }
    for job in model.hf_download.recovered.clone() {
        show_recovered_row(ui, model, palette, &job, actions);
    }
}

fn show_recovered_row(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    job: &HfRecoveredJob,
    actions: &mut Vec<DownloadAction>,
) {
    ui.group(|ui| {
        ui.label(
            RichText::new(format!(
                "{} — {} ({})",
                job.repo_id, job.variant, job.library_name
            ))
            .strong(),
        );
        ui.label(model.tf(
            "hf.download.recovery_summary",
            &[
                ("state", &model.t(recovery_key(job.recovery))),
                ("verified", &job.files_verified.to_string()),
                ("expected", &job.files_expected.to_string()),
                ("staging", &bytes(job.staging_bytes)),
            ],
        ));
        if let Some(detail) = &job.detail {
            ui.label(
                RichText::new(detail)
                    .small()
                    .color(ui.visuals().warn_fg_color),
            );
        }
        match &job.lock {
            TargetLockState::Absent | TargetLockState::StaleReclaimable => {}
            TargetLockState::OwnOrLive => {
                ui.label(
                    RichText::new(model.t("hf.download.lock_live"))
                        .small()
                        .color(ui.visuals().warn_fg_color),
                );
            }
            TargetLockState::Foreign { host, os, pid } => {
                ui.label(
                    RichText::new(model.tf(
                        "hf.download.lock_foreign",
                        &[("host", host), ("os", os), ("pid", &pid.to_string())],
                    ))
                    .small()
                    .color(ui.visuals().warn_fg_color),
                );
            }
            TargetLockState::LegacyOrMalformed => {
                ui.label(
                    RichText::new(model.t("hf.download.lock_malformed"))
                        .small()
                        .color(ui.visuals().warn_fg_color),
                );
            }
        }
        let clearable = matches!(
            job.lock,
            TargetLockState::Foreign { .. } | TargetLockState::LegacyOrMalformed
        );
        if clearable {
            let mut confirmed = model
                .hf_download
                .confirmed_locks
                .iter()
                .any(|id| id == &job.receipt_id);
            if ui
                .checkbox(&mut confirmed, model.t("hf.download.confirm_foreign_lock"))
                .changed()
            {
                if confirmed {
                    model
                        .hf_download
                        .confirmed_locks
                        .push(job.receipt_id.clone());
                } else {
                    model
                        .hf_download
                        .confirmed_locks
                        .retain(|id| id != &job.receipt_id);
                }
            }
            if ui
                .add_enabled(
                    confirmed,
                    egui::Button::new(model.t("hf.download.clear_lock")),
                )
                .clicked()
            {
                actions.push(DownloadAction::ClearLock(
                    job.receipt_id.clone(),
                    job.library_root.clone(),
                ));
            }
        }
        ui.horizontal_wrapped(|ui| {
            match job.recovery {
                RecoveryState::Resumable => {
                    if ui.button(model.t("hf.download.resume_recovered")).clicked() {
                        actions.push(DownloadAction::ResumeRecovered(job.receipt_id.clone()));
                    }
                }
                RecoveryState::PublishPending => {
                    if ui.button(model.t("hf.download.finish_publish")).clicked() {
                        actions.push(DownloadAction::PublishRecovered(job.receipt_id.clone()));
                    }
                }
                RecoveryState::Complete => {
                    if ui.button(model.t("hf.download.open_location")).clicked() {
                        actions.push(DownloadAction::Reveal(job.destination.clone()));
                    }
                }
                RecoveryState::NeedsUserDecision => {}
            }
            if job.recovery != RecoveryState::Complete {
                if model.hf_download.pending_discard.as_deref() == Some(job.receipt_id.as_str()) {
                    if ui.button(model.t("hf.download.discard_confirm")).clicked() {
                        actions.push(DownloadAction::Discard(
                            job.receipt_id.clone(),
                            job.library_root.clone(),
                        ));
                    }
                } else if ui.button(model.t("hf.download.discard")).clicked() {
                    model.hf_download.pending_discard = Some(job.receipt_id.clone());
                }
            }
        });
        if model.hf_download.pending_discard.is_some() {
            ui.label(
                RichText::new(model.t("hf.download.discard_explain"))
                    .small()
                    .color(palette.hidden),
            );
        }
    });
}

fn apply_actions(model: &mut Model, actions: Vec<DownloadAction>) {
    for action in actions {
        match action {
            DownloadAction::Start => {
                if let Err(key) = model.hf_download_start() {
                    model.hf_download.error = Some(key);
                }
            }
            DownloadAction::PauseJob(id) => {
                model.hf_download_pause_job(id);
            }
            DownloadAction::ResumeJob(id) => {
                if let Err(key) = model.hf_download_resume_job(id) {
                    model.hf_download.error = Some(key);
                }
            }
            DownloadAction::CancelJob(id) => {
                model.hf_download_cancel_job(id);
                model.hf_download.pending_discard = None;
            }
            DownloadAction::SetConcurrency(value) => {
                if let Err(key) = model.hf_download_set_concurrency(value) {
                    model.hf_download.error = Some(key);
                }
            }
            DownloadAction::ResumeAll => {
                if let Err(key) = model.hf_download_resume_all_recovered() {
                    model.hf_download.error = Some(key);
                }
            }
            DownloadAction::Scan => model.hf_download_scan(),
            DownloadAction::OpenStorage => model.open_hf_storage(),
            DownloadAction::Reveal(path) => {
                if !model.hf_download_reveal(&path) {
                    model.hf_download.error = Some("hf.download.err.reveal".into());
                }
            }
            DownloadAction::ResumeRecovered(id) => {
                if let Err(key) = model.hf_download_resume_recovered(&id) {
                    model.hf_download.error = Some(key);
                }
            }
            DownloadAction::PublishRecovered(id) => {
                if let Err(key) = model.hf_download_resume_publish(&id) {
                    model.hf_download.error = Some(key);
                }
            }
            DownloadAction::Discard(id, root) => {
                model.hf_download_discard(&id, &root);
                model.hf_download.pending_discard = None;
                model.hf_download_scan();
            }
            DownloadAction::ClearLock(id, root) => {
                if let Err(key) = model.hf_download_clear_lock(&id, &root) {
                    model.hf_download.error = Some(key);
                }
                model.hf_download_scan();
            }
            DownloadAction::ToggleHelp => {
                model.hf_download.show_help = !model.hf_download.show_help;
            }
        }
    }
}

pub fn state_key(state: DownloadState) -> &'static str {
    match state {
        DownloadState::Queued => "hf.download.state.queued",
        DownloadState::Preparing => "hf.download.state.preparing",
        DownloadState::Downloading => "hf.download.state.downloading",
        DownloadState::Paused => "hf.download.state.paused",
        DownloadState::WaitingForNetwork => "hf.download.state.waiting_network",
        DownloadState::WaitingForStorage => "hf.download.state.waiting_storage",
        DownloadState::WaitingForAuthorization => "hf.download.state.waiting_auth",
        DownloadState::Verifying => "hf.download.state.verifying",
        DownloadState::Publishing => "hf.download.state.publishing",
        DownloadState::PublishPending => "hf.download.state.publish_pending",
        DownloadState::Completed => "hf.download.state.completed",
        DownloadState::Cancelled => "hf.download.state.cancelled",
        DownloadState::Failed => "hf.download.state.failed",
    }
}

pub fn recovery_key(state: RecoveryState) -> &'static str {
    match state {
        RecoveryState::Complete => "hf.download.recovery.complete",
        RecoveryState::PublishPending => "hf.download.recovery.publish_pending",
        RecoveryState::Resumable => "hf.download.recovery.resumable",
        RecoveryState::NeedsUserDecision => "hf.download.recovery.needs_decision",
    }
}

fn bytes(value: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut size = value as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit + 1 < UNITS.len() {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{value} B")
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}

fn format_duration(seconds: u64) -> String {
    let minutes = seconds / 60;
    let rest = seconds % 60;
    if minutes >= 60 {
        format!("{}h {:02}m", minutes / 60, minutes % 60)
    } else {
        format!("{minutes}m {rest:02}s")
    }
}
