//! Desktop llama.cpp runtime panel: verified probe, load/unload lifecycle,
//! streaming prompt, telemetry and performance probe for direct GGUF bindings.

use crate::model::Model;
use crate::theme::Palette;
use egui::RichText;
use rc_huggingface::gguf::RuntimeKind;

enum LlamaAction {
    Probe,
    ToggleGpu(bool),
    SavePrefs,
    Load(String),
    Unload,
    Prompt,
    Cancel,
    Benchmark(String),
}

pub fn show(ui: &mut egui::Ui, model: &mut Model, palette: &Palette) {
    model.hf_llama_reload_prefs();
    let mut actions = Vec::new();
    ui.separator();
    ui.label(RichText::new(model.t("hf.llama.title")).strong());
    ui.label(
        RichText::new(model.t("hf.llama.explain"))
            .small()
            .color(palette.hidden),
    );
    ui.horizontal_wrapped(|ui| {
        ui.label(model.t("hf.llama.program"));
        let hint = model.t("hf.llama.program_hint");
        ui.add(
            egui::TextEdit::singleline(&mut model.hf_llama.program_input)
                .desired_width(320.0)
                .hint_text(hint),
        );
        if ui.button(model.t("hf.llama.probe")).clicked() {
            actions.push(LlamaAction::Probe);
        }
        if model.hf_llama.probing {
            ui.spinner();
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.label(model.t("hf.llama.context"));
        ui.add(egui::TextEdit::singleline(&mut model.hf_llama.context_input).desired_width(90.0));
        let mut gpu = model.hf_llama.gpu_auto;
        if ui
            .checkbox(&mut gpu, model.t("hf.llama.gpu_auto"))
            .changed()
        {
            actions.push(LlamaAction::ToggleGpu(gpu));
        }
        if ui.button(model.t("hf.llama.save")).clicked() {
            actions.push(LlamaAction::SavePrefs);
        }
    });
    if let Some(capabilities) = model.hf_llama.capabilities.clone() {
        ui.group(|ui| {
            ui.label(
                RichText::new(model.tf("hf.llama.version", &[("version", &capabilities.version)]))
                    .small(),
            );
            if capabilities.devices.is_empty() {
                ui.label(
                    RichText::new(model.t("hf.llama.no_devices"))
                        .small()
                        .color(palette.hidden),
                );
            } else {
                for device in &capabilities.devices {
                    ui.label(
                        RichText::new(model.tf(
                            "hf.llama.device_row",
                            &[
                                ("id", &device.id),
                                ("backend", device.backend.label()),
                                ("name", &device.name),
                            ],
                        ))
                        .small()
                        .color(palette.accent),
                    );
                }
            }
            ui.label(
                RichText::new(model.t("hf.llama.cpu_fallback"))
                    .small()
                    .color(palette.hidden),
            );
        });
    }
    if let Some(message) = &model.hf_llama.message {
        ui.label(
            RichText::new(model.t(message))
                .small()
                .color(palette.accent),
        );
    }
    if let Some(error) = &model.hf_llama.error {
        ui.label(RichText::new(model.t(error)).color(ui.visuals().error_fg_color));
    }

    let llama_bindings: Vec<_> = model
        .hf_register
        .bindings
        .iter()
        .filter(|binding| binding.runtime == RuntimeKind::LlamaCpp)
        .cloned()
        .collect();
    if llama_bindings.is_empty() {
        ui.label(
            RichText::new(model.t("hf.llama.no_bindings"))
                .small()
                .color(palette.hidden),
        );
    }
    for binding in llama_bindings {
        let loaded = model
            .hf_llama
            .loaded
            .as_ref()
            .filter(|loaded| loaded.binding_id == binding.id)
            .cloned();
        ui.group(|ui| {
            ui.label(
                RichText::new(model.tf(
                    "hf.llama.binding_row",
                    &[
                        ("name", &binding.registered_model),
                        ("repo", &binding.repo_id),
                    ],
                ))
                .strong(),
            );
            if let Some(loaded) = &loaded {
                ui.label(
                    RichText::new(model.tf(
                        "hf.llama.loaded_row",
                        &[
                            ("url", &loaded.base_url),
                            ("context", &loaded.context_tokens.to_string()),
                            ("version", &loaded.version),
                        ],
                    ))
                    .small()
                    .color(palette.hidden),
                );
                let backend = match (
                    &loaded.gpu_inference_verified,
                    &loaded.gpu_used,
                    &loaded.gpu_requested,
                ) {
                    (Some(verified), _, _) => {
                        model.tf("hf.llama.backend_gpu_verified", &[("backend", verified)])
                    }
                    (None, Some(reported), _) => {
                        model.tf("hf.llama.backend_gpu_unverified", &[("backend", reported)])
                    }
                    (None, None, Some(requested)) => {
                        model.tf("hf.llama.backend_cpu_requested", &[("backend", requested)])
                    }
                    (None, None, None) => model.t("hf.llama.backend_cpu").to_string(),
                };
                ui.label(RichText::new(backend).small().color(palette.accent));
                let prompt_hint = model.t("hf.llama.prompt_hint");
                ui.horizontal_wrapped(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut model.hf_llama.prompt_input)
                            .desired_width(360.0)
                            .hint_text(prompt_hint),
                    );
                    if model.hf_llama.streaming {
                        if ui.button(model.t("hf.llama.cancel")).clicked() {
                            actions.push(LlamaAction::Cancel);
                        }
                        ui.spinner();
                    } else if ui.button(model.t("hf.llama.send")).clicked() {
                        actions.push(LlamaAction::Prompt);
                    }
                });
                if !model.hf_llama.streaming_text.is_empty()
                    || (model.hf_llama.streaming && !model.hf_llama.streaming_text.is_empty())
                {
                    ui.label(
                        RichText::new(model.tf(
                            "hf.llama.reply",
                            &[("reply", &model.hf_llama.streaming_text)],
                        ))
                        .small(),
                    );
                }
                if let Some(telemetry) = &model.hf_llama.telemetry {
                    let tps = telemetry
                        .tokens_per_second
                        .map(|value| format!("{value:.1}"))
                        .unwrap_or_else(|| "?".to_string());
                    ui.label(
                        RichText::new(
                            model.tf(
                                "hf.llama.telemetry",
                                &[
                                    ("first", &telemetry.first_token_ms.unwrap_or(0).to_string()),
                                    ("total", &telemetry.total_ms.unwrap_or(0).to_string()),
                                    ("tps", &tps),
                                    (
                                        "prompt",
                                        &telemetry
                                            .prompt_tokens
                                            .map(|value| value.to_string())
                                            .unwrap_or_else(|| "?".into()),
                                    ),
                                    (
                                        "answer",
                                        &telemetry
                                            .answer_tokens
                                            .map(|value| value.to_string())
                                            .unwrap_or_else(|| "?".into()),
                                    ),
                                    ("backend", &telemetry.backend),
                                    ("context", &telemetry.context_tokens.to_string()),
                                ],
                            ),
                        )
                        .small()
                        .color(palette.hidden),
                    );
                }
                ui.horizontal_wrapped(|ui| {
                    if model.hf_llama.benchmarking {
                        ui.spinner();
                        ui.label(
                            RichText::new(model.t("hf.register.status.benchmarking"))
                                .small()
                                .color(palette.hidden),
                        );
                    } else if ui.button(model.t("hf.register.benchmark")).clicked() {
                        actions.push(LlamaAction::Benchmark(binding.id.clone()));
                    }
                    if ui.button(model.t("hf.llama.unload")).clicked() {
                        actions.push(LlamaAction::Unload);
                    }
                });
            } else {
                ui.label(
                    RichText::new(model.t("hf.llama.load_hint"))
                        .small()
                        .color(palette.hidden),
                );
                ui.horizontal_wrapped(|ui| {
                    let ready = model.hf_llama.capabilities.is_some();
                    if ui
                        .add_enabled(
                            ready && !model.hf_llama.loading,
                            egui::Button::new(model.t("hf.llama.load")),
                        )
                        .clicked()
                    {
                        actions.push(LlamaAction::Load(binding.id.clone()));
                    }
                    if model.hf_llama.loading {
                        ui.spinner();
                    }
                    if let Some(probe) = &binding.last_benchmark
                        && let Some(speed) = probe.tokens_per_second()
                    {
                        ui.label(
                            RichText::new(
                                model.tf(
                                    "hf.llama.last_probe",
                                    &[("speed", &format!("{speed:.1}"))],
                                ),
                            )
                            .small()
                            .color(palette.hidden),
                        );
                    }
                });
            }
        });
    }
    apply(model, actions);
}

fn apply(model: &mut Model, actions: Vec<LlamaAction>) {
    for action in actions {
        match action {
            LlamaAction::Probe => {
                if let Err(key) = model.hf_llama_probe() {
                    model.hf_llama.error = Some(key);
                }
            }
            LlamaAction::ToggleGpu(value) => {
                model.hf_llama.gpu_auto = value;
                let _ = model.hf_llama_save_prefs();
            }
            LlamaAction::SavePrefs => {
                if let Err(key) = model.hf_llama_save_prefs() {
                    model.hf_llama.error = Some(key);
                } else {
                    model.hf_llama.message = Some("hf.llama.status.saved".into());
                }
            }
            LlamaAction::Load(id) => {
                if let Err(key) = model.hf_llama_load(&id) {
                    model.hf_llama.error = Some(key);
                }
            }
            LlamaAction::Unload => {
                if let Err(key) = model.hf_llama_unload() {
                    model.hf_llama.error = Some(key);
                }
            }
            LlamaAction::Prompt => {
                if let Err(key) = model.hf_llama_prompt() {
                    model.hf_llama.error = Some(key);
                }
            }
            LlamaAction::Cancel => {
                model.hf_llama_cancel();
            }
            LlamaAction::Benchmark(id) => {
                if let Err(key) = model.hf_llama_benchmark(&id) {
                    model.hf_llama.error = Some(key);
                }
            }
        }
    }
}
