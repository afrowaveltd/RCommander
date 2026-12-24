//! HF.4 desktop registration view: verified runtimes, recommendation, review,
//! local prompt test and safe unregistration.

use crate::model::Model;
use crate::model::hf_storage::HfStorageMode;
use crate::theme::Palette;
use egui::RichText;
use rc_core::hardware::Fit;
use rc_huggingface::gguf::RuntimeKind;

enum RegisterAction {
    Probe,
    Select(RuntimeKind),
    Preview,
    Apply,
    TestPrompt(String),
    Benchmark(String),
    CancelBenchmark,
    Unregister(String),
    RefreshBindings,
}

pub fn show(ui: &mut egui::Ui, model: &mut Model, palette: &Palette, mode: HfStorageMode) {
    let mut actions = Vec::new();
    ui.separator();
    ui.label(RichText::new(model.t("hf.register.title")).strong());
    ui.label(
        RichText::new(model.t("hf.register.explain"))
            .small()
            .color(palette.hidden),
    );
    ui.horizontal_wrapped(|ui| {
        if ui.button(model.t("hf.register.probe")).clicked() {
            actions.push(RegisterAction::Probe);
        }
        if model.hf_register.probing || model.hf_register.busy {
            ui.spinner();
        }
    });
    if let Some(message) = &model.hf_register.message {
        ui.label(
            RichText::new(model.t(message))
                .small()
                .color(palette.accent),
        );
    }
    if let Some(error) = &model.hf_register.error {
        ui.label(RichText::new(model.t(error)).color(ui.visuals().error_fg_color));
    }
    if !model.hf_register.evidence.is_empty() {
        show_evidence(ui, model, palette, mode, &mut actions);
    }
    if let Some(source) = model.hf_register_source_label() {
        ui.label(RichText::new(model.tf("hf.register.source", &[("model", &source)])).small());
        let hint = model.t("hf.register.name_hint");
        ui.horizontal_wrapped(|ui| {
            ui.label(model.t("hf.register.name"));
            ui.add(
                egui::TextEdit::singleline(&mut model.hf_register.model_name)
                    .desired_width(260.0)
                    .hint_text(hint),
            );
            if ui.button(model.t("hf.register.review")).clicked() {
                actions.push(RegisterAction::Preview);
            }
        });
        if let Some(preview) = model.hf_register.preview.clone() {
            show_preview(ui, model, palette, &preview, mode, &mut actions);
        }
    } else {
        ui.label(
            RichText::new(model.t("hf.register.no_model"))
                .small()
                .color(palette.hidden),
        );
    }
    show_bindings(ui, model, palette, mode, &mut actions);
    crate::ui::hf_llama_view::show(ui, model, palette);
    if mode == HfStorageMode::Simple {
        ui.label(
            RichText::new(model.t("hf.register.simple_note"))
                .small()
                .color(palette.hidden),
        );
    }
    apply(model, actions);
}

fn show_evidence(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    mode: HfStorageMode,
    actions: &mut Vec<RegisterAction>,
) {
    let selected = model.hf_register.selected_runtime;
    for item in model.hf_register.evidence.clone() {
        let advice = model
            .hf_register
            .advice
            .iter()
            .find(|advice| advice.kind == item.kind);
        let is_recommended = advice.is_some_and(|advice| advice.recommended);
        if mode == HfStorageMode::Simple
            && !item.present
            && !is_recommended
            && selected != Some(item.kind)
        {
            continue;
        }
        ui.group(|ui| {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .selectable_label(selected == Some(item.kind), model.t(item.kind.label_key()))
                    .clicked()
                {
                    actions.push(RegisterAction::Select(item.kind));
                }
                let state_key = if item.present && item.can_register_gguf {
                    "hf.register.present"
                } else if item.present {
                    "hf.register.unsupported"
                } else {
                    "hf.register.missing"
                };
                ui.label(RichText::new(model.t(state_key)).small().color(
                    if item.present && item.can_register_gguf {
                        palette.accent
                    } else {
                        palette.hidden
                    },
                ));
                if is_recommended {
                    ui.label(
                        RichText::new(model.t("hf.register.recommended"))
                            .small()
                            .color(palette.accent),
                    );
                }
                if item.can_register_gguf && item.copies_bytes {
                    ui.label(
                        RichText::new(model.t("hf.register.copies"))
                            .small()
                            .color(ui.visuals().warn_fg_color),
                    );
                }
            });
            if mode == HfStorageMode::Advanced {
                if let Some(version) = &item.version {
                    ui.label(
                        RichText::new(model.tf("hf.register.version", &[("version", version)]))
                            .small()
                            .color(palette.hidden),
                    );
                }
                if let Some(detail) = &item.detail {
                    let text = if detail.starts_with("hf.") {
                        model.t(detail)
                    } else {
                        detail.clone()
                    };
                    ui.label(RichText::new(text).small().color(palette.hidden));
                }
            } else if let Some(detail) = &item.detail
                && selected == Some(item.kind)
            {
                let text = if detail.starts_with("hf.") {
                    model.t(detail)
                } else {
                    detail.clone()
                };
                ui.label(RichText::new(text).small().color(palette.hidden));
            }
        });
    }
}

fn show_preview(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    preview: &crate::model::hf_register::HfRegisterPreview,
    mode: HfStorageMode,
    actions: &mut Vec<RegisterAction>,
) {
    ui.group(|ui| {
        ui.label(RichText::new(model.t("hf.register.preview_title")).strong());
        ui.label(
            model.tf(
                "hf.register.preview_format",
                &[
                    ("version", &preview.gguf_version.to_string()),
                    (
                        "architecture",
                        preview
                            .architecture
                            .as_deref()
                            .unwrap_or(&model.t("hf.detail.unknown")),
                    ),
                    ("files", &preview.files.len().to_string()),
                ],
            ),
        );
        ui.label(model.tf(
            "hf.register.preview_runtime",
            &[
                ("runtime", &model.t(preview.runtime.label_key())),
                ("name", &preview.model_name),
            ],
        ));
        if preview.copy_required {
            ui.label(
                RichText::new(model.tf(
                    "hf.register.preview_copy",
                    &[("extra", &bytes(preview.extra_copy_bytes))],
                ))
                .color(ui.visuals().warn_fg_color),
            );
        } else {
            ui.label(
                RichText::new(model.t("hf.register.preview_no_copy"))
                    .small()
                    .color(palette.accent),
            );
        }
        if let Some(need) = preview.estimated_need_bytes {
            ui.label(
                RichText::new(model.tf(
                    "hf.register.preview_need",
                    &[("need", &bytes(need)), ("context", "4096")],
                ))
                .small()
                .color(palette.hidden),
            );
        }
        let ram_text = model.t(fit_key(preview.ram_fit));
        let vram_text = model.t(fit_key(preview.vram_fit));
        ui.label(model.tf(
            "hf.register.preview_memory",
            &[("ram", &ram_text), ("vram", &vram_text)],
        ));
        ui.label(
            RichText::new(model.t(preview.reason_key.as_str()))
                .small()
                .color(if preview.recommended {
                    palette.accent
                } else {
                    palette.hidden
                }),
        );
        if mode == HfStorageMode::Advanced
            && let Some(command) = &preview.command_preview
        {
            ui.label(
                RichText::new(command.join(" "))
                    .small()
                    .monospace()
                    .color(palette.hidden),
            );
        }
        if let Some(blocker) = &preview.blocker {
            ui.label(RichText::new(model.t(blocker)).color(ui.visuals().warn_fg_color));
        } else if ui.button(model.t("hf.register.apply")).clicked() {
            actions.push(RegisterAction::Apply);
        }
        ui.label(
            RichText::new(model.t("hf.register.preview_files_note"))
                .small()
                .color(palette.hidden),
        );
    });
}

fn show_bindings(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    mode: HfStorageMode,
    actions: &mut Vec<RegisterAction>,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(model.t("hf.register.bindings_title")).strong());
        if ui.button(model.t("hf.register.refresh")).clicked() {
            actions.push(RegisterAction::RefreshBindings);
        }
    });
    if model.hf_register.bindings.is_empty() {
        ui.label(
            RichText::new(model.t("hf.register.bindings_empty"))
                .small()
                .color(palette.hidden),
        );
        return;
    }
    let prompt_hint = model.t("hf.register.prompt_hint");
    ui.add(
        egui::TextEdit::singleline(&mut model.hf_register.prompt_input)
            .desired_width(360.0)
            .hint_text(prompt_hint),
    );
    for binding in model.hf_register.bindings.clone() {
        ui.group(|ui| {
            ui.label(
                RichText::new(model.tf(
                    "hf.register.binding_row",
                    &[
                        ("runtime", &model.t(binding.runtime.label_key())),
                        ("name", &binding.registered_model),
                        ("repo", &binding.repo_id),
                    ],
                ))
                .strong(),
            );
            if binding.copy_required {
                ui.label(
                    RichText::new(model.t("hf.register.binding_copy"))
                        .small()
                        .color(ui.visuals().warn_fg_color),
                );
            } else {
                ui.label(
                    RichText::new(model.t("hf.register.binding_reference"))
                        .small()
                        .color(palette.hidden),
                );
            }
            if let Some(probe) = &binding.last_benchmark {
                let speed = probe.tokens_per_second().map(|value| format!("{value:.1}"));
                let measured = match speed {
                    Some(speed) => model.tf(
                        "hf.register.benchmark_measured",
                        &[
                            ("speed", &speed),
                            ("samples", &probe.samples.len().to_string()),
                        ],
                    ),
                    None => model.tf(
                        "hf.register.benchmark_wall",
                        &[
                            ("ms", &probe.total_ms.to_string()),
                            ("samples", &probe.samples.len().to_string()),
                        ],
                    ),
                };
                let cancelled = if probe.cancelled {
                    format!(" {}", model.t("hf.register.benchmark_cancelled"))
                } else {
                    String::new()
                };
                ui.label(
                    RichText::new(format!("{measured}{cancelled}"))
                        .small()
                        .color(palette.accent),
                );
                if mode == HfStorageMode::Advanced {
                    ui.label(
                        RichText::new(model.tf(
                            "hf.register.benchmark_advanced",
                            &[("ms", &probe.total_ms.to_string())],
                        ))
                        .small()
                        .color(palette.hidden),
                    );
                }
                ui.label(
                    RichText::new(model.t("hf.register.benchmark_note"))
                        .small()
                        .color(palette.hidden),
                );
            }
            if let Some(test) = &binding.last_test {
                let text = if test.ok {
                    model.tf("hf.register.test_ok", &[("reply", &test.detail)])
                } else {
                    model.tf("hf.register.test_failed", &[("detail", &test.detail)])
                };
                ui.label(RichText::new(text).small().color(if test.ok {
                    palette.accent
                } else {
                    ui.visuals().error_fg_color
                }));
            }
            ui.horizontal_wrapped(|ui| {
                if ui.button(model.t("hf.register.test_prompt")).clicked() {
                    actions.push(RegisterAction::TestPrompt(binding.id.clone()));
                }
                if model.hf_register.benchmarking {
                    if ui.button(model.t("hf.register.benchmark_cancel")).clicked() {
                        actions.push(RegisterAction::CancelBenchmark);
                    }
                    ui.spinner();
                } else if ui.button(model.t("hf.register.benchmark")).clicked() {
                    actions.push(RegisterAction::Benchmark(binding.id.clone()));
                }
                if ui.button(model.t("hf.register.unregister")).clicked() {
                    actions.push(RegisterAction::Unregister(binding.id.clone()));
                }
            });
            ui.label(
                RichText::new(model.t("hf.register.unregister_note"))
                    .small()
                    .color(palette.hidden),
            );
        });
    }
}

fn apply(model: &mut Model, actions: Vec<RegisterAction>) {
    for action in actions {
        match action {
            RegisterAction::Probe => {
                if let Err(key) = model.hf_register_probe() {
                    model.hf_register.error = Some(key);
                }
            }
            RegisterAction::Select(kind) => model.hf_register_select_runtime(kind),
            RegisterAction::Preview => {
                if let Err(key) = model.hf_register_preview() {
                    model.hf_register.error = Some(key);
                }
            }
            RegisterAction::Apply => {
                if let Err(key) = model.hf_register_apply() {
                    model.hf_register.error = Some(key);
                }
            }
            RegisterAction::TestPrompt(id) => {
                if let Err(key) = model.hf_register_test_prompt(&id) {
                    model.hf_register.error = Some(key);
                }
            }
            RegisterAction::Benchmark(id) => {
                if let Err(key) = model.hf_register_benchmark(&id) {
                    model.hf_register.error = Some(key);
                }
            }
            RegisterAction::CancelBenchmark => {
                model.hf_register_cancel_benchmark();
            }
            RegisterAction::Unregister(id) => {
                if let Err(key) = model.hf_register_unregister(&id) {
                    model.hf_register.error = Some(key);
                }
            }
            RegisterAction::RefreshBindings => {
                if let Err(key) = model.hf_register_load_bindings() {
                    model.hf_register.error = Some(key);
                }
            }
        }
    }
}

fn fit_key(fit: Fit) -> &'static str {
    match fit {
        Fit::Fits => "hf.register.fit.fits",
        Fit::Exceeds { .. } => "hf.register.fit.exceeds",
        Fit::Unknown => "hf.register.fit.unknown",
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
