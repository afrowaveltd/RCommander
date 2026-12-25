//! Bootstrap Agent wizard view: read-only inventory, plain-language
//! recommendation, reviewed proposal, approval and honest verification.

use crate::model::Model;
use crate::theme::Palette;
use egui::RichText;
use rc_runtime::bootstrap::{
    PlannedChange, RecommendationOutcome, SetupMode, VerificationResult, WizardStep, Workload,
};
use rc_runtime::bootstrap_run::{RunOutcome, RunStep};

enum BootstrapAction {
    Inventory,
    Mode(SetupMode),
    Workload(Workload),
    SelectCandidate(String),
    BuildProposal,
    BrowseStorage(std::path::PathBuf),
    Approve,
    OpenBrowser,
    Verify,
    Skip,
    StartRun,
    CancelRun,
    ResumeRun,
    CpuFallback,
    ChooseStorage(String),
    RollbackRun,
    RuntimeRefresh,
    RuntimeInstallOffered,
    RuntimeBrowsePackage,
    RuntimeInstallSelected,
    RuntimeRollback,
    RuntimeRemoveAsk(String),
    RuntimeRemoveConfirm,
    RuntimeRemoveCancel,
}

pub fn show(ui: &mut egui::Ui, model: &mut Model, palette: &Palette) {
    let mut actions = Vec::new();
    model.route_directory_picker_outcome();
    let checking_folder = model.hf_bootstrap_poll_folder();
    if checking_folder {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(80));
    }
    if !model.runtime_manager.loaded {
        model.bootstrap_runtime_refresh();
    }
    ui.group(|ui| {
        ui.label(RichText::new(model.t("bootstrap.title")).strong());
        ui.label(
            RichText::new(model.t("bootstrap.explain"))
                .small()
                .color(palette.hidden),
        );
        ui.horizontal_wrapped(|ui| {
            if ui.button(model.t("bootstrap.inventory")).clicked() {
                actions.push(BootstrapAction::Inventory);
            }
            let mode = model.hf_bootstrap.wizard.mode;
            if ui
                .selectable_label(mode == SetupMode::Simple, model.t("hf.storage.simple"))
                .clicked()
            {
                actions.push(BootstrapAction::Mode(SetupMode::Simple));
            }
            if ui
                .selectable_label(mode == SetupMode::Advanced, model.t("hf.storage.advanced"))
                .clicked()
            {
                actions.push(BootstrapAction::Mode(SetupMode::Advanced));
            }
            if ui.button(model.t("bootstrap.skip")).clicked() {
                actions.push(BootstrapAction::Skip);
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label(model.t("bootstrap.workload"));
            for workload in [
                Workload::General,
                Workload::Programming,
                Workload::Documents,
                Workload::Vision,
            ] {
                if ui
                    .selectable_label(
                        model.hf_bootstrap.wizard.workload == workload,
                        model.t(workload.label_key()),
                    )
                    .clicked()
                {
                    actions.push(BootstrapAction::Workload(workload));
                }
            }
        });
        if let Some(message) = &model.hf_bootstrap.message {
            ui.label(
                RichText::new(model.t(message))
                    .small()
                    .color(palette.accent),
            );
        }
        if let Some(error) = &model.hf_bootstrap.error {
            ui.label(RichText::new(model.t(error)).color(ui.visuals().error_fg_color));
        }
        show_runtime(ui, model, palette, &mut actions);
        if let Some(inventory) = model.hf_bootstrap.wizard.inventory.clone() {
            show_inventory(ui, model, palette, &inventory);
        }
        if let Some(outcome) = model.hf_bootstrap.wizard.outcome.clone() {
            match outcome {
                RecommendationOutcome::Ready(recommendation) => {
                    show_recommendation(ui, model, palette, &recommendation, &mut actions);
                }
                RecommendationOutcome::NeedsMoreMemory {
                    candidate,
                    needed_bytes,
                    available_bytes,
                } => {
                    ui.label(
                        RichText::new(model.t("bootstrap.err.low_memory"))
                            .color(ui.visuals().warn_fg_color),
                    );
                    ui.label(
                        RichText::new(model.tf(
                            "bootstrap.memory_detail",
                            &[
                                ("model", &candidate.display_name),
                                ("needed", &bytes(needed_bytes.unwrap_or(0))),
                                ("available", &bytes(available_bytes.unwrap_or(0))),
                            ],
                        ))
                        .small()
                        .color(palette.hidden),
                    );
                }
                RecommendationOutcome::NeedsStorage { .. } => {
                    ui.label(
                        RichText::new(model.t("bootstrap.err.storage"))
                            .color(ui.visuals().warn_fg_color),
                    );
                }
                RecommendationOutcome::UnsupportedPlatform { arch } => {
                    ui.label(
                        RichText::new(model.tf("bootstrap.err.platform", &[("arch", &arch)]))
                            .color(ui.visuals().warn_fg_color),
                    );
                }
            }
        }
        if let Some(proposal) = model
            .hf_bootstrap
            .approved_proposal
            .clone()
            .or_else(|| model.hf_bootstrap.wizard.proposal.clone())
        {
            ui.add_enabled_ui(!checking_folder, |ui| {
                show_proposal(ui, model, palette, &proposal, &mut actions);
            });
            if checking_folder {
                ui.spinner();
            }
        }
        if let Some(verification) = model.hf_bootstrap.wizard.verification.clone() {
            show_verification(ui, model, palette, &verification);
        }
        show_qualification(ui, model, palette);
        show_run(ui, model, palette, &mut actions);
    });
    apply(model, actions);
}

fn show_runtime(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    actions: &mut Vec<BootstrapAction>,
) {
    let runtime = &model.runtime_manager;
    ui.separator();
    egui::CollapsingHeader::new(RichText::new(model.t("bootstrap.runtime.title")).strong())
        .default_open(true)
        .show(ui, |ui| {
            ui.label(
                RichText::new(model.t("bootstrap.runtime.explain"))
                    .small()
                    .color(palette.hidden),
            );
            if ui.button(model.t("bootstrap.runtime.refresh")).clicked() {
                actions.push(BootstrapAction::RuntimeRefresh);
            }
            if let Some(status) = &runtime.status {
                if status.ready {
                    ui.label(
                        RichText::new(model.tf(
                            "bootstrap.runtime.ready",
                            &[
                                ("version", status.version.as_deref().unwrap_or("?")),
                                ("program", status.program.as_deref().unwrap_or("?")),
                            ],
                        ))
                        .color(palette.accent),
                    );
                    if let Some(gpu) = &status.gpu_backend {
                        ui.label(RichText::new(
                            model.tf("bootstrap.runtime.ready_gpu", &[("gpu", gpu)]),
                        ));
                    }
                    if status.cpu_fallback {
                        ui.label(
                            RichText::new(model.t("bootstrap.runtime.cpu_fallback"))
                                .small()
                                .color(palette.hidden),
                        );
                    }
                    if !status.devices.is_empty() {
                        ui.label(RichText::new(model.tf(
                            "bootstrap.runtime.devices",
                            &[("devices", &status.devices.join(", "))],
                        )));
                    }
                } else {
                    ui.label(
                        RichText::new(model.tf(
                            "bootstrap.runtime.missing",
                            &[(
                                "detail",
                                &model.t(status.detail.as_deref().unwrap_or("bootstrap.unknown")),
                            )],
                        ))
                        .color(ui.visuals().warn_fg_color),
                    );
                }
            }
            if let Some(recommended) = &runtime.recommended {
                ui.label(model.tf(
                    "bootstrap.runtime.recommended",
                    &[
                        ("version", &recommended.runtime_version),
                        ("backend", &recommended.backend),
                        ("license", &recommended.license),
                    ],
                ));
                ui.label(
                    RichText::new(model.tf(
                        "bootstrap.runtime.target",
                        &[
                            ("os", &recommended.target_os),
                            ("arch", &recommended.target_arch),
                        ],
                    ))
                    .small()
                    .color(palette.hidden),
                );
                ui.label(
                    RichText::new(model.tf(
                        "bootstrap.runtime.source",
                        &[
                            ("url", &recommended.source_url),
                            ("revision", &recommended.source_revision),
                        ],
                    ))
                    .small()
                    .color(palette.hidden),
                );
            } else {
                ui.label(
                    RichText::new(model.t("bootstrap.runtime.recommended_missing"))
                        .small()
                        .color(palette.hidden),
                );
            }
            ui.horizontal_wrapped(|ui| {
                if ui
                    .button(model.t("bootstrap.runtime.install_offered"))
                    .clicked()
                {
                    actions.push(BootstrapAction::RuntimeInstallOffered);
                }
                if ui
                    .button(model.t("bootstrap.runtime.choose_package"))
                    .clicked()
                {
                    actions.push(BootstrapAction::RuntimeBrowsePackage);
                }
            });
            ui.label(
                RichText::new(model.t("bootstrap.runtime.package_trust_note"))
                    .small()
                    .color(palette.hidden),
            );
            if let Some(path) = &runtime.package_input {
                ui.label(model.tf("bootstrap.runtime.selected_package", &[("path", path)]));
                if ui
                    .button(model.t("bootstrap.runtime.install_selected"))
                    .clicked()
                {
                    actions.push(BootstrapAction::RuntimeInstallSelected);
                }
            }
            ui.label(RichText::new(model.t("bootstrap.runtime.versions")).strong());
            if runtime.versions.is_empty() {
                ui.label(
                    RichText::new(model.t("bootstrap.runtime.no_versions"))
                        .small()
                        .color(palette.hidden),
                );
            }
            let mut has_previous = false;
            for version in &runtime.versions {
                has_previous |= version.previous;
                ui.horizontal_wrapped(|ui| {
                    let state_key = if version.active {
                        "bootstrap.runtime.version_active"
                    } else if version.previous {
                        "bootstrap.runtime.version_previous"
                    } else {
                        "bootstrap.runtime.version_inactive"
                    };
                    ui.label(model.tf(
                        "bootstrap.runtime.version_line",
                        &[
                            ("version", &version.runtime_version),
                            ("backend", &version.backend),
                            ("state", &model.t(state_key)),
                        ],
                    ));
                    if !version.active {
                        if runtime.pending_remove.as_deref() == Some(version.version_id.as_str()) {
                            ui.label(model.tf(
                                "bootstrap.runtime.remove_confirm",
                                &[("id", &version.version_id)],
                            ));
                            if ui.button(model.t("bootstrap.runtime.remove")).clicked() {
                                actions.push(BootstrapAction::RuntimeRemoveConfirm);
                            }
                            if ui
                                .button(model.t("bootstrap.runtime.remove_cancel"))
                                .clicked()
                            {
                                actions.push(BootstrapAction::RuntimeRemoveCancel);
                            }
                        } else if ui.button(model.t("bootstrap.runtime.remove")).clicked() {
                            actions.push(BootstrapAction::RuntimeRemoveAsk(
                                version.version_id.clone(),
                            ));
                        }
                    }
                });
            }
            if has_previous && ui.button(model.t("bootstrap.runtime.rollback")).clicked() {
                actions.push(BootstrapAction::RuntimeRollback);
            }
            if let Some(message) = &runtime.message {
                ui.label(
                    RichText::new(model.t(message))
                        .small()
                        .color(palette.accent),
                );
            }
            if let Some(error) = &runtime.error {
                ui.label(RichText::new(model.t(error)).color(ui.visuals().error_fg_color));
            }
        });
}

fn show_qualification(ui: &mut egui::Ui, model: &Model, palette: &Palette) {
    let Some(report) = &model.hf_bootstrap.qualification else {
        return;
    };
    ui.separator();
    ui.label(
        RichText::new(model.tf(
            "bootstrap.qualification.summary",
            &[
                ("passed", &report.passed().to_string()),
                ("total", &report.total().to_string()),
            ],
        ))
        .strong(),
    );
    for result in &report.results {
        let text = format!(
            "{}: {}",
            model.t(result.capability.label_key()),
            model.t(if result.passed {
                "bootstrap.qualification.pass"
            } else {
                "bootstrap.qualification.fail"
            })
        );
        ui.label(RichText::new(text).small().color(if result.passed {
            palette.accent
        } else {
            ui.visuals().warn_fg_color
        }));
    }
    if report.all_passed() {
        ui.label(
            RichText::new(model.t("bootstrap.qualification.all_passed"))
                .small()
                .color(palette.accent),
        );
    } else {
        ui.label(
            RichText::new(model.t("bootstrap.qualification.unqualified"))
                .small()
                .color(ui.visuals().warn_fg_color),
        );
    }
}

fn show_run(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    actions: &mut Vec<BootstrapAction>,
) {
    let bootstrap = &model.hf_bootstrap;
    let can_start = bootstrap.approved
        && bootstrap.approved_proposal.is_some()
        && !bootstrap.run_running
        && bootstrap.run.is_none();
    if can_start {
        ui.separator();
        if ui.button(model.t("bootstrap.run.start")).clicked() {
            actions.push(BootstrapAction::StartRun);
        }
        return;
    }
    let Some(run) = &bootstrap.run else {
        return;
    };
    ui.separator();
    ui.label(RichText::new(model.t("bootstrap.run.title")).strong());
    let step_key = match run.step {
        RunStep::Runtime => "bootstrap.run.step.runtime",
        RunStep::Model => "bootstrap.run.step.model",
        RunStep::Storage => "bootstrap.run.step.storage",
        RunStep::Download => "bootstrap.run.step.download",
        RunStep::Register => "bootstrap.run.step.register",
        RunStep::Load => "bootstrap.run.step.load",
        RunStep::Verify => "bootstrap.run.step.verify",
        RunStep::Done => "bootstrap.run.step.done",
        RunStep::RolledBack => "bootstrap.run.step.rolled_back",
        RunStep::NeedsAttention => "bootstrap.run.step.attention",
    };
    ui.label(model.tf(
        "bootstrap.run.step_line",
        &[
            ("step", &model.t(step_key)),
            (
                "mode",
                &model.t(if run.options.mode == SetupMode::Simple {
                    "hf.storage.simple"
                } else {
                    "hf.storage.advanced"
                }),
            ),
        ],
    ));
    if let Some((done, total)) = bootstrap.run_progress {
        let fraction = if total > 0 {
            done as f32 / total as f32
        } else {
            0.0
        };
        ui.add(egui::ProgressBar::new(fraction.clamp(0.0, 1.0)).show_percentage());
        ui.label(
            RichText::new(model.tf(
                "bootstrap.run.progress",
                &[("done", &bytes(done)), ("total", &bytes(total))],
            ))
            .small()
            .color(palette.hidden),
        );
    }
    if bootstrap.run_running {
        if ui.button(model.t("bootstrap.run.cancel")).clicked() {
            actions.push(BootstrapAction::CancelRun);
        }
        return;
    }
    if let Some(verification) = run.verification.clone() {
        show_verification(ui, model, palette, &verification);
    }
    match &bootstrap.run_outcome {
        Some(RunOutcome::AccelerationFallback { notice }) => {
            ui.label(
                RichText::new(model.tf(
                    "bootstrap.run.acceleration_detail",
                    &[
                        ("requested", &notice.requested),
                        ("detected", &notice.detected),
                    ],
                ))
                .color(ui.visuals().warn_fg_color),
            );
            if ui.button(model.t("bootstrap.run.use_cpu")).clicked() {
                actions.push(BootstrapAction::CpuFallback);
            }
        }
        Some(RunOutcome::NeedsStorageChoice {
            mount,
            needed_bytes,
            ..
        }) => {
            ui.label(
                RichText::new(model.tf(
                    "bootstrap.run.storage_detail",
                    &[("mount", mount), ("needed", &bytes(*needed_bytes))],
                ))
                .color(ui.visuals().warn_fg_color),
            );
            if let Some(inventory) = &model.hf_bootstrap.wizard.inventory {
                for disk in &inventory.disks {
                    if disk.removable || &disk.mount == mount {
                        continue;
                    }
                    let free = disk
                        .available
                        .map(bytes)
                        .unwrap_or_else(|| model.t("bootstrap.unknown"));
                    if ui
                        .button(model.tf(
                            "bootstrap.run.choose_storage",
                            &[("mount", &disk.mount), ("free", &free)],
                        ))
                        .clicked()
                    {
                        actions.push(BootstrapAction::ChooseStorage(disk.mount.clone()));
                    }
                }
            }
        }
        Some(RunOutcome::NeedsAttention { detail }) => {
            ui.label(
                RichText::new(model.tf("bootstrap.run.failed", &[("detail", &model.t(detail))]))
                    .color(ui.visuals().error_fg_color),
            );
        }
        Some(RunOutcome::NeedsRuntimeHelper { detail, .. }) => {
            ui.label(
                RichText::new(model.tf(
                    "bootstrap.run.helper_needed",
                    &[("detail", &model.t(detail))],
                ))
                .color(ui.visuals().warn_fg_color),
            );
            ui.label(
                RichText::new(model.t("bootstrap.run.helper_note"))
                    .small()
                    .color(palette.hidden),
            );
        }
        Some(RunOutcome::Completed { handoff }) => {
            ui.label(
                RichText::new(model.tf("bootstrap.run.completed", &[("alias", &handoff.alias)]))
                    .color(palette.accent),
            );
        }
        Some(RunOutcome::Cancelled) => {
            ui.label(
                RichText::new(model.t("bootstrap.run.cancelled")).color(ui.visuals().warn_fg_color),
            );
        }
        Some(RunOutcome::RolledBack { .. }) => {
            ui.label(RichText::new(model.t("bootstrap.run.rolled_back")).color(palette.accent));
        }
        None => {}
    }
    let finished = matches!(
        bootstrap.run_outcome,
        Some(RunOutcome::Completed { .. }) | Some(RunOutcome::RolledBack { .. })
    );
    if !finished {
        ui.horizontal_wrapped(|ui| {
            if !matches!(
                bootstrap.run_outcome,
                Some(RunOutcome::AccelerationFallback { .. })
                    | Some(RunOutcome::NeedsStorageChoice { .. })
            ) && ui.button(model.t("bootstrap.run.resume")).clicked()
            {
                actions.push(BootstrapAction::ResumeRun);
            }
            if ui.button(model.t("bootstrap.run.rollback")).clicked() {
                actions.push(BootstrapAction::RollbackRun);
            }
        });
    }
}

fn show_inventory(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    inventory: &rc_runtime::bootstrap::SystemInventory,
) {
    ui.separator();
    ui.label(RichText::new(model.t("bootstrap.inventory_title")).strong());
    ui.label(
        RichText::new(rc_runtime::bootstrap::inventory_summary(inventory))
            .small()
            .color(palette.hidden),
    );
    let cpu_model = inventory
        .cpu
        .model
        .clone()
        .unwrap_or_else(|| model.t("bootstrap.unknown"));
    ui.label(
        model.tf(
            "bootstrap.cpu_line",
            &[
                ("model", &cpu_model),
                (
                    "physical",
                    &inventory
                        .cpu
                        .physical_cores
                        .map(|value| value.to_string())
                        .unwrap_or_else(|| "?".into()),
                ),
                (
                    "logical",
                    &inventory
                        .cpu
                        .logical_cores
                        .map(|value| value.to_string())
                        .unwrap_or_else(|| "?".into()),
                ),
                (
                    "features",
                    &if inventory.cpu.features.is_empty() {
                        model.t("bootstrap.unknown")
                    } else {
                        inventory.cpu.features.join(", ")
                    },
                ),
            ],
        ),
    );
    let ram_total = inventory
        .ram_total
        .map(bytes)
        .unwrap_or_else(|| model.t("bootstrap.unknown"));
    let ram_available = inventory
        .ram_available
        .map(bytes)
        .unwrap_or_else(|| model.t("bootstrap.unknown"));
    ui.label(model.tf(
        "bootstrap.ram_line",
        &[("total", &ram_total), ("available", &ram_available)],
    ));
    if inventory.gpus.is_empty() {
        ui.label(
            RichText::new(model.t("bootstrap.gpu_none"))
                .small()
                .color(palette.hidden),
        );
    }
    for gpu in &inventory.gpus {
        ui.label(
            model.tf(
                "bootstrap.gpu_line",
                &[
                    (
                        "name",
                        gpu.name.as_deref().unwrap_or(&model.t("bootstrap.unknown")),
                    ),
                    (
                        "driver",
                        gpu.driver
                            .as_deref()
                            .unwrap_or(&model.t("bootstrap.unknown")),
                    ),
                    (
                        "vram",
                        &gpu.vram_total
                            .map(bytes)
                            .unwrap_or_else(|| model.t("bootstrap.unknown")),
                    ),
                    (
                        "vram_free",
                        &gpu.vram_available
                            .map(bytes)
                            .unwrap_or_else(|| model.t("bootstrap.unknown")),
                    ),
                ],
            ),
        );
    }
    for disk in &inventory.disks {
        ui.label(
            model.tf(
                "bootstrap.disk_line",
                &[
                    ("label", &disk.label),
                    ("mount", &disk.mount),
                    (
                        "available",
                        &disk
                            .available
                            .map(bytes)
                            .unwrap_or_else(|| model.t("bootstrap.unknown")),
                    ),
                    (
                        "total",
                        &disk
                            .total
                            .map(bytes)
                            .unwrap_or_else(|| model.t("bootstrap.unknown")),
                    ),
                ],
            ),
        );
    }
    for runtime in &inventory.runtimes {
        ui.label(
            model.tf(
                "bootstrap.runtime_line",
                &[
                    ("runtime", runtime.runtime.label()),
                    (
                        "state",
                        &model.t(if runtime.present {
                            "bootstrap.runtime_present"
                        } else {
                            "bootstrap.runtime_missing"
                        }),
                    ),
                    (
                        "path",
                        runtime
                            .path
                            .as_deref()
                            .unwrap_or(&model.t("bootstrap.unknown")),
                    ),
                ],
            ),
        );
    }
    if !inventory.existing_models.is_empty() {
        let names: Vec<String> = inventory
            .existing_models
            .iter()
            .map(|model| model.name.clone())
            .collect();
        ui.label(
            RichText::new(model.tf(
                "bootstrap.existing_models",
                &[
                    ("count", &names.len().to_string()),
                    ("names", &names.join(", ")),
                ],
            ))
            .small()
            .color(palette.hidden),
        );
    }
    if !inventory.unknowns.is_empty() {
        ui.label(
            RichText::new(model.tf(
                "bootstrap.unknowns",
                &[("list", &inventory.unknowns.join(", "))],
            ))
            .small()
            .color(palette.hidden),
        );
    }
}

fn show_recommendation(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    recommendation: &rc_runtime::bootstrap::Recommendation,
    actions: &mut Vec<BootstrapAction>,
) {
    ui.separator();
    ui.label(RichText::new(model.t("bootstrap.recommendation_title")).strong());
    let candidate = &recommendation.candidate;
    ui.label(
        RichText::new(model.tf(
            "bootstrap.candidate_line",
            &[
                ("name", &candidate.display_name),
                ("params", &format!("{}M", candidate.parameters_millions)),
                ("quant", &candidate.quantization),
                ("size", &bytes(candidate.size_bytes)),
                ("license", &candidate.license),
            ],
        ))
        .strong(),
    );
    ui.label(
        RichText::new(model.t(&candidate.description_key))
            .small()
            .color(palette.hidden),
    );
    ui.label(
        RichText::new(format!("{} · {}", candidate.repo_id, candidate.source_url))
            .small()
            .color(palette.hidden),
    );
    ui.label(model.tf(
        "bootstrap.runtime_choice",
        &[
            ("runtime", recommendation.runtime.label()),
            (
                "install",
                &model.t(if recommendation.needs_runtime_install {
                    "bootstrap.install_needed"
                } else {
                    "bootstrap.install_not_needed"
                }),
            ),
        ],
    ));
    ui.label(
        model.tf(
            "bootstrap.config_choice",
            &[
                ("backend", &recommendation.backend),
                ("threads", &recommendation.threads.to_string()),
                ("context", &recommendation.context_tokens.to_string()),
                (
                    "need",
                    &recommendation
                        .estimated_need_bytes
                        .map(bytes)
                        .unwrap_or_else(|| model.t("bootstrap.unknown")),
                ),
            ],
        ),
    );
    if let Some(storage) = &recommendation.storage {
        ui.label(
            model.tf(
                "bootstrap.storage_choice",
                &[
                    ("mount", &storage.mount),
                    (
                        "available",
                        &storage
                            .available_bytes
                            .map(bytes)
                            .unwrap_or_else(|| model.t("bootstrap.unknown")),
                    ),
                ],
            ),
        );
    }
    if recommendation.copy_required {
        ui.label(
            RichText::new(model.tf(
                "bootstrap.copy_note",
                &[("extra", &bytes(recommendation.extra_copy_bytes))],
            ))
            .small()
            .color(ui.visuals().warn_fg_color),
        );
    } else {
        ui.label(
            RichText::new(model.t("bootstrap.no_copy_note"))
                .small()
                .color(palette.accent),
        );
    }
    for reason in &recommendation.reasons {
        ui.label(RichText::new(model.t(reason)).small().color(palette.hidden));
    }
    for warning in &recommendation.warnings {
        ui.label(
            RichText::new(model.t(warning))
                .small()
                .color(ui.visuals().warn_fg_color),
        );
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(model.t("bootstrap.alternatives")).small());
        for alternative in model.hf_bootstrap_candidates() {
            if ui
                .selectable_label(
                    alternative.id == candidate.id,
                    format!(
                        "{} ({})",
                        alternative.display_name,
                        bytes(alternative.size_bytes)
                    ),
                )
                .clicked()
            {
                actions.push(BootstrapAction::SelectCandidate(alternative.id));
            }
        }
    });
    if ui.button(model.t("bootstrap.review")).clicked() {
        actions.push(BootstrapAction::BuildProposal);
    }
}

fn show_proposal(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    proposal: &rc_runtime::bootstrap::SetupProposal,
    actions: &mut Vec<BootstrapAction>,
) {
    ui.separator();
    ui.label(RichText::new(model.t("bootstrap.proposal_title")).strong());
    ui.label(model.tf(
        "bootstrap.proposal_summary",
        &[
            ("name", &proposal.candidate.display_name),
            ("size", &bytes(proposal.download_bytes)),
            ("runtime", proposal.runtime.label()),
            ("threads", &proposal.threads.to_string()),
            ("context", &proposal.context_tokens.to_string()),
        ],
    ));
    if model.hf_bootstrap.run.is_none() {
        ui.horizontal_wrapped(|ui| {
            let mut start = std::path::PathBuf::new();
            if let Some(storage) = &proposal.storage {
                start = std::path::PathBuf::from(&storage.mount);
                let label = match &storage.exact {
                    Some(identity) if identity.library_id.is_none() => "bootstrap.folder_create",
                    Some(_) => "bootstrap.folder_reuse",
                    None => "bootstrap.folder_auto",
                };
                let path = rc_core::dir_picker::display_path(&start);
                ui.label(model.tf(label, &[("path", &path)]));
            }
            if ui.button(model.t("hf.storage.browse")).clicked() {
                actions.push(BootstrapAction::BrowseStorage(start));
            }
        });
    }
    for change in &proposal.changes {
        let key = match change {
            PlannedChange::InstallRuntimePackage { .. } => "bootstrap.change.install_runtime",
            PlannedChange::DownloadModel { .. } => "bootstrap.change.download_model",
            PlannedChange::RegisterModel { .. } => "bootstrap.change.register_model",
            PlannedChange::AddCatalogueProfile { .. } => "bootstrap.change.catalogue",
        };
        ui.label(RichText::new(format!("• {}", model.t(key))).small());
    }
    ui.label(
        RichText::new(model.t("bootstrap.proposal_note"))
            .small()
            .color(palette.hidden),
    );
    if model.hf_bootstrap.approved {
        ui.label(
            RichText::new(model.t("bootstrap.approved_note"))
                .small()
                .color(palette.accent),
        );
        ui.horizontal_wrapped(|ui| {
            if ui.button(model.t("bootstrap.open_browser")).clicked() {
                actions.push(BootstrapAction::OpenBrowser);
            }
            if ui.button(model.t("bootstrap.verify")).clicked() {
                actions.push(BootstrapAction::Verify);
            }
        });
    } else if ui.button(model.t("bootstrap.approve")).clicked() {
        actions.push(BootstrapAction::Approve);
    }
}

fn show_verification(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    verification: &VerificationResult,
) {
    ui.separator();
    ui.label(RichText::new(model.t("bootstrap.verification_title")).strong());
    ui.label(
        RichText::new(model.t(&verification.detail_key)).color(if verification.ok {
            palette.accent
        } else {
            ui.visuals().warn_fg_color
        }),
    );
    if verification.ok && verification.model.is_some() {
        ui.label(
            model.tf(
                "bootstrap.verification_detail",
                &[
                    ("runtime", verification.runtime.label()),
                    ("model", verification.model.as_deref().unwrap_or("?")),
                    ("backend", &verification.backend),
                    (
                        "tps",
                        &verification
                            .tokens_per_second_tenths
                            .map(|tenths| format!("{:.1}", tenths as f64 / 10.0))
                            .unwrap_or_else(|| "?".into()),
                    ),
                    (
                        "first",
                        &verification
                            .first_token_ms
                            .map(|value| value.to_string())
                            .unwrap_or_else(|| "?".into()),
                    ),
                ],
            ),
        );
    }
}

fn apply(model: &mut Model, actions: Vec<BootstrapAction>) {
    for action in actions {
        match action {
            BootstrapAction::Inventory => {
                model.hf_bootstrap_inventory();
                model.hf_bootstrap.message = Some("bootstrap.status.inventoried".into());
            }
            BootstrapAction::Mode(mode) => model.hf_bootstrap_set_mode(mode),
            BootstrapAction::Workload(workload) => model.hf_bootstrap_set_workload(workload),
            BootstrapAction::SelectCandidate(id) => {
                let _ = model.hf_bootstrap_select_candidate(&id);
            }
            BootstrapAction::BrowseStorage(start) => {
                use crate::model::dir_picker::DirPickerTarget;
                model.dir_picker_open(&start, DirPickerTarget::BootstrapStorage);
            }
            BootstrapAction::BuildProposal => {
                let _ = model.hf_bootstrap_build_proposal();
            }
            BootstrapAction::Approve => {
                let _ = model.hf_bootstrap_approve();
            }
            BootstrapAction::OpenBrowser => {
                if let Err(key) = model.hf_bootstrap_open_in_browser() {
                    model.hf_bootstrap.error = Some(key);
                }
            }
            BootstrapAction::Verify => {
                if let Err(key) = model.hf_bootstrap_verify() {
                    model.hf_bootstrap.error = Some(key);
                }
            }
            BootstrapAction::Skip => model.hf_bootstrap_skip(),
            BootstrapAction::StartRun => {
                if let Err(key) = model.hf_bootstrap_run_start() {
                    model.hf_bootstrap.error = Some(key);
                }
            }
            BootstrapAction::CancelRun => model.hf_bootstrap_run_cancel(),
            BootstrapAction::ResumeRun => {
                if let Err(key) = model.hf_bootstrap_run_start() {
                    model.hf_bootstrap.error = Some(key);
                }
            }
            BootstrapAction::CpuFallback => {
                if let Err(key) = model.hf_bootstrap_run_cpu_fallback() {
                    model.hf_bootstrap.error = Some(key);
                }
            }
            BootstrapAction::ChooseStorage(mount) => {
                if let Err(key) = model.hf_bootstrap_run_choose_storage(&mount) {
                    model.hf_bootstrap.error = Some(key);
                }
            }
            BootstrapAction::RollbackRun => {
                if let Err(key) = model.hf_bootstrap_run_rollback() {
                    model.hf_bootstrap.error = Some(key);
                }
            }
            BootstrapAction::RuntimeRefresh => model.bootstrap_runtime_refresh(),
            BootstrapAction::RuntimeInstallOffered => model.bootstrap_runtime_install_offered(),
            BootstrapAction::RuntimeBrowsePackage => model.bootstrap_runtime_browse(),
            BootstrapAction::RuntimeInstallSelected => model.bootstrap_runtime_install_selected(),
            BootstrapAction::RuntimeRollback => model.bootstrap_runtime_rollback(),
            BootstrapAction::RuntimeRemoveAsk(id) => {
                model.runtime_manager.pending_remove = Some(id)
            }
            BootstrapAction::RuntimeRemoveConfirm => {
                if let Some(id) = model.runtime_manager.pending_remove.take() {
                    model.bootstrap_runtime_remove(&id);
                }
            }
            BootstrapAction::RuntimeRemoveCancel => model.runtime_manager.pending_remove = None,
        }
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

/// Test hook for the wizard step key.
pub fn step_label(step: &WizardStep) -> &'static str {
    match step {
        WizardStep::Welcome => "bootstrap.step.welcome",
        WizardStep::Inventory => "bootstrap.step.inventory",
        WizardStep::Recommendation => "bootstrap.step.recommendation",
        WizardStep::Proposal => "bootstrap.step.proposal",
        WizardStep::Verified => "bootstrap.step.verified",
        WizardStep::NeedsAttention => "bootstrap.step.attention",
    }
}
