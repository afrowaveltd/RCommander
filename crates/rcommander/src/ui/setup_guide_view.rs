//! Two-panel Setup Guide view (POL.0c.2). The file panels behind it keep their state; this view
//! paints over the central workspace only while the guide is open.

use crate::model::Model;
use crate::model::setup_guide::{SetupGuideChoice, SetupGuideState};
use crate::theme::Palette;
use rc_runtime::configuration::{
    self, AssistanceMode, ConfigLevel, ConfigValue, SettingDescriptor, StepStatus,
};

enum GuideAction {
    Language(String),
    Welcome(SetupGuideChoice),
    Select(String),
    Back,
    Next,
    Skip,
    Save,
    Cancel,
    ReturnFiles,
    SetLevel(ConfigLevel),
    SetAssistance(AssistanceMode),
    Preview,
    Apply,
    Revert,
    OpenDestination(String),
    DetectLocalMaxxer,
    DiscoverLocalMaxxer,
    BrowseModels,
    UseLocalMaxxerModel,
    EditLocalMaxxer(&'static str, String),
    ResetAiFont(&'static str),
    RunDiagnostics,
}

fn value_text(model: &Model, value: &ConfigValue) -> String {
    match value {
        ConfigValue::Text { value } => value.clone(),
        ConfigValue::Bool { value } => {
            if *value {
                model.t("setup.yes")
            } else {
                model.t("setup.no")
            }
        }
        ConfigValue::Number { value } => {
            if value.fract() == 0.0 {
                format!("{}", *value as i64)
            } else {
                format!("{value:.1}")
            }
        }
        ConfigValue::Choice { value } => match value.as_str() {
            "en" => "English".into(),
            "cs" => "Čeština".into(),
            "ar" => "العربية".into(),
            "light" => model.t("setup.theme.light"),
            "dark" => model.t("setup.theme.dark"),
            "high-contrast" => model.t("setup.theme.high_contrast"),
            other => other.to_string(),
        },
        ConfigValue::FontStyle { family, size } => {
            let name = if family.trim().is_empty() {
                model.t("fonts.ai.inherit")
            } else {
                family.clone()
            };
            match size {
                Some(size) => format!("{name} · {size:.0} pt"),
                None => format!("{name} · {}", model.t("fonts.ai.inherit_size")),
            }
        }
        ConfigValue::SecretStatus { configured, .. } => {
            if *configured {
                model.t("setup.secret.configured")
            } else {
                model.t("setup.secret.missing")
            }
        }
        ConfigValue::ActionOnly => model.t("setup.value.action"),
    }
}

fn status_text(model: &Model, status: StepStatus) -> String {
    model.t(status.key())
}

/// Paint the Guide across the two-panel workspace. Actions are applied after the local draft copy
/// is written back, so model methods can safely change settings/translators for the next frame.
pub fn show(ui: &mut egui::Ui, model: &mut Model, palette: &Palette) {
    let mut guide = model.setup_guide.clone();
    let mut actions: Vec<GuideAction> = Vec::new();
    let rtl = model.direction().is_rtl();

    ui.vertical(|ui| {
        ui.horizontal_wrapped(|ui| {
            ui.heading(model.t("setup.title"));
            ui.label(
                egui::RichText::new(model.tf(
                    "setup.profile",
                    &[("profile", &model.config_dir().display().to_string())],
                ))
                .small()
                .color(palette.hidden),
            );
            if !guide.welcome {
                ui.separator();
                for level in ConfigLevel::ALL {
                    if ui
                        .selectable_label(guide.level == level, model.t(level.label_key()))
                        .clicked()
                    {
                        actions.push(GuideAction::SetLevel(level));
                    }
                }
                ui.separator();
                for assistance in AssistanceMode::ALL {
                    if ui
                        .selectable_label(
                            guide.assistance == assistance,
                            model.t(assistance.label_key()),
                        )
                        .clicked()
                    {
                        actions.push(GuideAction::SetAssistance(assistance));
                    }
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(model.t("setup.return_files")).clicked() {
                    actions.push(GuideAction::ReturnFiles);
                }
                if ui.button(model.t("setup.save_later")).clicked() {
                    actions.push(GuideAction::Save);
                }
            });
        });
        ui.separator();

        if guide.welcome {
            welcome(ui, model, palette, &mut guide, &mut actions);
        } else {
            guide_body(ui, model, palette, &mut guide, rtl, &mut actions);
        }

        if !guide.message.is_empty() {
            ui.separator();
            ui.label(
                egui::RichText::new(&guide.message)
                    .small()
                    .color(palette.warning),
            );
        }
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new(model.t("setup.footer"))
                    .small()
                    .color(palette.hidden),
            );
            if ui.button(model.t("setup.cancel")).clicked() {
                actions.push(GuideAction::Cancel);
            }
        });
    });

    model.setup_guide = guide;
    for action in actions {
        apply_action(model, action);
    }
}

fn welcome(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    guide: &mut SetupGuideState,
    actions: &mut Vec<GuideAction>,
) {
    ui.label(egui::RichText::new(model.t("setup.welcome.title")).heading());
    ui.label(model.t("setup.welcome.body"));
    ui.add_space(6.0);
    // Language is the first configuration control, with names in their own scripts.
    ui.label(egui::RichText::new(model.t("setup.welcome.language")).strong());
    ui.horizontal_wrapped(|ui| {
        for (code, name) in [("en", "English"), ("cs", "Čeština"), ("ar", "العربية")] {
            if ui
                .selectable_label(
                    guide.edit_value.as_str() == Some(code) || model.settings.language == code,
                    name,
                )
                .clicked()
            {
                actions.push(GuideAction::Language(code.to_string()));
            }
        }
    });
    ui.add_space(8.0);
    ui.label(egui::RichText::new(model.t("setup.welcome.choices")).strong());
    if ui.button(model.t("setup.welcome.first_setup")).clicked() {
        actions.push(GuideAction::Welcome(SetupGuideChoice::FirstSetup));
    }
    if ui.button(model.t("setup.welcome.guide")).clicked() {
        actions.push(GuideAction::Welcome(SetupGuideChoice::FullGuide));
    }
    if ui.button(model.t("setup.welcome.continue")).clicked() {
        actions.push(GuideAction::Welcome(SetupGuideChoice::Continue));
    }
    if ui.button(model.t("setup.welcome.open_files")).clicked() {
        actions.push(GuideAction::Welcome(SetupGuideChoice::OpenFiles));
    }
    ui.add_space(8.0);
    ui.label(
        egui::RichText::new(model.t("setup.welcome.offline_note"))
            .small()
            .color(palette.hidden),
    );
}

fn guide_body(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    guide: &mut SetupGuideState,
    rtl: bool,
    actions: &mut Vec<GuideAction>,
) {
    ui.horizontal_wrapped(|ui| {
        if ui
            .add_enabled(
                !guide.history.is_empty(),
                egui::Button::new(model.t("setup.back")),
            )
            .clicked()
        {
            actions.push(GuideAction::Back);
        }
        if ui.button(model.t("setup.next")).clicked() {
            actions.push(GuideAction::Next);
        }
        if ui.button(model.t("setup.skip")).clicked() {
            actions.push(GuideAction::Skip);
        }
        ui.label(model.t("setup.search"));
        ui.add(
            egui::TextEdit::singleline(&mut guide.search)
                .hint_text(model.t("setup.search.hint"))
                .desired_width(220.0),
        );
    });
    ui.separator();

    let available = ui.available_size();
    let tree_width = (available.x * 0.30).clamp(220.0, 360.0);
    let detail_width = (available.x - tree_width - 8.0).max(260.0);
    let draw_tree = |ui: &mut egui::Ui,
                     guide: &mut SetupGuideState,
                     actions: &mut Vec<GuideAction>| {
        egui::ScrollArea::vertical()
            .id_salt("setup_tree")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let query = guide.search.trim().to_lowercase();
                for category in configuration::categories() {
                    let steps: Vec<&SettingDescriptor> =
                        configuration::steps_for_category(category.id, guide.level)
                            .into_iter()
                            .filter(|step| {
                                query.is_empty()
                                    || configuration::search(&query, guide.level)
                                        .iter()
                                        .any(|found| found.id == step.id)
                            })
                            .collect();
                    if steps.is_empty() {
                        continue;
                    }
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(model.t(category.title_key))
                            .strong()
                            .color(palette.accent),
                    );
                    let mut last_sub = "";
                    for step in steps {
                        if step.subcategory != last_sub && !step.subcategory.is_empty() {
                            let sub_key = format!("setup.sub.{}", step.subcategory);
                            ui.label(
                                egui::RichText::new(model.t(&sub_key))
                                    .small()
                                    .color(palette.hidden),
                            );
                            last_sub = step.subcategory;
                        }
                        let state =
                            configuration::inspect(&model.settings, step.id, None, &guide.skipped)
                                .ok();
                        let status = state.as_ref().map(|state| state.status);
                        let marker = if guide.completed.contains(&step.id.to_string()) {
                            "✓"
                        } else if status == Some(StepStatus::NeedsInput) {
                            "!"
                        } else if status == Some(StepStatus::Warning) {
                            "⚠"
                        } else if status == Some(StepStatus::Skipped) {
                            "–"
                        } else {
                            "·"
                        };
                        let label = format!("{marker} {}", model.t(step.title_key));
                        if ui
                            .selectable_label(guide.step_id == step.id, label)
                            .clicked()
                        {
                            actions.push(GuideAction::Select(step.id.to_string()));
                        }
                    }
                }
            });
    };
    let draw_detail =
        |ui: &mut egui::Ui, guide: &mut SetupGuideState, actions: &mut Vec<GuideAction>| {
            egui::ScrollArea::vertical()
                .id_salt("setup_detail")
                .auto_shrink([false, false])
                .show(ui, |ui| right_panel(ui, model, palette, guide, actions));
        };
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(
            egui::vec2(tree_width, available.y),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                ui.set_width(tree_width);
                if rtl {
                    draw_detail(ui, guide, actions)
                } else {
                    draw_tree(ui, guide, actions)
                }
            },
        );
        ui.separator();
        ui.allocate_ui_with_layout(
            egui::vec2(detail_width, available.y),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                ui.set_width(detail_width);
                if rtl {
                    draw_tree(ui, guide, actions)
                } else {
                    draw_detail(ui, guide, actions)
                }
            },
        );
    });
}

fn right_panel(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    guide: &mut SetupGuideState,
    actions: &mut Vec<GuideAction>,
) {
    let Some(descriptor) = configuration::find_step(&guide.step_id) else {
        ui.label(model.t("setup.step.unknown"));
        return;
    };
    let state = configuration::inspect(
        &model.settings,
        descriptor.id,
        guide.target.as_deref(),
        &guide.skipped,
    );
    let state = match state {
        Ok(state) => state,
        Err(error) => {
            ui.label(error.to_string());
            return;
        }
    };
    let category_title = configuration::categories()
        .iter()
        .find(|category| category.id == descriptor.category)
        .map(|category| model.t(category.title_key))
        .unwrap_or_default();
    ui.label(
        egui::RichText::new(format!(
            "{category_title} › {} › {}",
            model.t(&format!("setup.sub.{}", descriptor.subcategory)),
            model.t(descriptor.title_key)
        ))
        .small()
        .color(palette.hidden),
    );
    ui.heading(model.t(descriptor.title_key));
    ui.add(egui::Label::new(model.t(descriptor.help_key)).wrap());
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new(model.t("setup.status")).strong());
        ui.label(status_text(model, state.status));
        ui.separator();
        ui.label(egui::RichText::new(model.t("setup.source")).strong());
        ui.label(model.t(state.source.key()));
        if state.agent_access {
            ui.separator();
            ui.label(
                egui::RichText::new(model.t("setup.agent_accessible"))
                    .small()
                    .color(palette.hidden),
            );
        }
    });
    ui.separator();

    ui.label(egui::RichText::new(model.t("setup.current")).strong());
    ui.label(value_text(model, &state.current));
    ui.label(egui::RichText::new(model.t("setup.effective")).strong());
    ui.label(value_text(model, &state.effective));
    if !state.prerequisites.is_empty() {
        ui.label(egui::RichText::new(model.t("setup.prerequisites")).strong());
        for id in &state.prerequisites {
            if let Some(step) = configuration::find_step(id) {
                ui.label(format!("• {}", model.t(step.title_key)));
            }
        }
    }
    if !state.evidence.is_empty() {
        ui.separator();
        ui.label(egui::RichText::new(model.t("setup.evidence")).strong());
        for line in &state.evidence {
            ui.add(egui::Label::new(egui::RichText::new(format!("• {line}")).small()).wrap());
        }
    }
    if matches!(descriptor.id, "system.resources") {
        ui.separator();
        ui.label(egui::RichText::new(model.t("setup.resources.overview")).strong());
        for line in model.guide_resource_lines() {
            ui.add(egui::Label::new(egui::RichText::new(format!("• {line}")).small()).wrap());
        }
    }
    if matches!(descriptor.id, "ai.diagnostics" | "system.resources")
        && !guide.diagnostic_report.is_empty()
    {
        ui.separator();
        ui.label(egui::RichText::new(model.t("setup.diagnostics.report")).strong());
        for line in &guide.diagnostic_report {
            ui.add(egui::Label::new(egui::RichText::new(format!("• {line}")).small()).wrap());
        }
    }
    ui.separator();

    // Editable controls for typed scalar steps.
    if state.can_edit {
        match descriptor.kind {
            rc_runtime::configuration::ConfigValueKind::Choice(choices) => {
                let current = guide.edit_value.as_str().unwrap_or_default().to_string();
                let shown = match current.as_str() {
                    "en" => "English".to_string(),
                    "cs" => "Čeština".to_string(),
                    "ar" => "العربية".to_string(),
                    "light" => model.t("setup.theme.light"),
                    "dark" => model.t("setup.theme.dark"),
                    "high-contrast" => model.t("setup.theme.high_contrast"),
                    other => other.to_string(),
                };
                egui::ComboBox::from_id_salt("setup_choice")
                    .selected_text(shown)
                    .show_ui(ui, |ui| {
                        for choice in choices {
                            let label = match *choice {
                                "en" => "English".to_string(),
                                "cs" => "Čeština".to_string(),
                                "ar" => "العربية".to_string(),
                                "light" => model.t("setup.theme.light"),
                                "dark" => model.t("setup.theme.dark"),
                                "high-contrast" => model.t("setup.theme.high_contrast"),
                                other => other.to_string(),
                            };
                            if ui.selectable_label(current == *choice, label).clicked() {
                                guide.edit_value = ConfigValue::choice(*choice);
                                guide.proposal = None;
                            }
                        }
                    });
            }
            rc_runtime::configuration::ConfigValueKind::Bool => {
                let mut value = guide.edit_value.as_bool().unwrap_or(false);
                if ui.checkbox(&mut value, model.t("setup.toggle")).changed() {
                    guide.edit_value = ConfigValue::bool(value);
                    guide.proposal = None;
                }
            }
            rc_runtime::configuration::ConfigValueKind::Number { min, max } => {
                let mut value = guide.edit_value.as_number().unwrap_or(min);
                if ui
                    .add(egui::DragValue::new(&mut value).range(min..=max))
                    .changed()
                {
                    guide.edit_value = ConfigValue::number(value);
                    guide.proposal = None;
                }
            }
            rc_runtime::configuration::ConfigValueKind::Text => {
                let mut value = guide.edit_value.as_str().unwrap_or_default().to_string();
                if ui.text_edit_singleline(&mut value).changed() {
                    guide.edit_value = ConfigValue::text(value);
                    guide.proposal = None;
                }
            }
            rc_runtime::configuration::ConfigValueKind::FontStyle => {
                let role = match descriptor.id {
                    "appearance.fonts.ai.code" => "code",
                    "appearance.fonts.ai.activity" => "activity",
                    _ => "text",
                };
                let (mut family, mut size) = match &guide.edit_value {
                    ConfigValue::FontStyle { family, size } => (family.clone(), *size),
                    _ => (String::new(), None),
                };
                let choices: Vec<String> = if role == "text" {
                    model
                        .settings
                        .fonts
                        .families()
                        .into_iter()
                        .map(str::to_string)
                        .collect()
                } else {
                    Vec::new()
                };
                egui::ComboBox::from_id_salt(("setup_ai_font", role))
                    .selected_text(if family.trim().is_empty() {
                        model.t("fonts.ai.inherit")
                    } else {
                        family.clone()
                    })
                    .show_ui(ui, |ui| {
                        if ui
                            .selectable_label(family.trim().is_empty(), model.t("fonts.ai.inherit"))
                            .clicked()
                        {
                            family.clear();
                            guide.edit_value = ConfigValue::font(family.clone(), size);
                            guide.proposal = None;
                        }
                        for choice in &choices {
                            if ui
                                .selectable_label(family == *choice, choice.clone())
                                .clicked()
                            {
                                family = choice.clone();
                                guide.edit_value = ConfigValue::font(family.clone(), size);
                                guide.proposal = None;
                            }
                        }
                    });
                let mut inherit = size.is_none();
                if ui
                    .checkbox(&mut inherit, model.t("fonts.ai.inherit_size"))
                    .changed()
                {
                    size = if inherit { None } else { Some(16.0) };
                    guide.edit_value = ConfigValue::font(family.clone(), size);
                    guide.proposal = None;
                }
                if let Some(value) = size.as_mut()
                    && ui
                        .add(egui::DragValue::new(value).range(8.0..=48.0).suffix(" pt"))
                        .changed()
                {
                    guide.edit_value = ConfigValue::font(family.clone(), Some(*value));
                    guide.proposal = None;
                }
                if ui.small_button(model.t("fonts.ai.reset")).clicked() {
                    actions.push(GuideAction::ResetAiFont(role));
                }
                // Live preview inside the Guide with the draft size.
                let inherited_size = |effective: &ConfigValue| match effective {
                    ConfigValue::FontStyle {
                        size: Some(value), ..
                    } => *value,
                    _ => model.settings.display.font_size,
                };
                let preview_size = match role {
                    "text" => size.unwrap_or(inherited_size(&state.effective)),
                    _ => {
                        let inherited_activity = match &state.effective {
                            ConfigValue::FontStyle {
                                size: Some(value), ..
                            } => *value,
                            _ => model.settings.fonts.mono_size,
                        };
                        size.unwrap_or(inherited_activity)
                    }
                };
                ui.separator();
                ui.label(
                    egui::RichText::new(model.t("fonts.sample.ai"))
                        .small()
                        .color(palette.hidden),
                );
                ui.label(
                    egui::RichText::new(
                        "Příliš žluťoučký kůň úpěl ďábelské ódy. مرحبًا — RTL preview.",
                    )
                    .size(preview_size.clamp(8.0, 48.0)),
                );
                let code_size = match role {
                    "code" | "activity" => preview_size,
                    _ => match &state.effective {
                        ConfigValue::FontStyle {
                            size: Some(value), ..
                        } => *value,
                        _ => model.settings.fonts.mono_size,
                    },
                };
                ui.label(
                    egui::RichText::new("fn main() { println!(\"Ahoj\\n\"); }")
                        .monospace()
                        .size(code_size.clamp(8.0, 48.0)),
                );
                ui.label(
                    egui::RichText::new(model.t("fonts.ai.note"))
                        .small()
                        .italics()
                        .color(palette.hidden),
                );
            }
            rc_runtime::configuration::ConfigValueKind::ActionOnly
            | rc_runtime::configuration::ConfigValueKind::SecretStatus => {}
        }
        // For choices, preview/apply is the shared change path.
        ui.horizontal_wrapped(|ui| {
            if ui.button(model.t("setup.preview")).clicked() {
                actions.push(GuideAction::Preview);
            }
            let can_apply = guide.proposal.is_some();
            if ui
                .add_enabled(can_apply, egui::Button::new(model.t("setup.apply")))
                .clicked()
            {
                actions.push(GuideAction::Apply);
            }
            if ui
                .add_enabled(
                    guide.receipt.is_some(),
                    egui::Button::new(model.t("setup.revert")),
                )
                .clicked()
            {
                actions.push(GuideAction::Revert);
            }
        });
    }

    if let Some(proposal) = &guide.proposal {
        ui.separator();
        ui.label(egui::RichText::new(model.t("setup.proposal")).strong());
        for change in &proposal.changes {
            let target = change
                .target
                .as_deref()
                .map(|t| format!(" [{t}]"))
                .unwrap_or_default();
            ui.label(format!(
                "• {}{target}: {} → {} ({})",
                change.step_id,
                value_text(model, &change.before),
                value_text(model, &change.after),
                model.t(&change.reason)
            ));
        }
        for warning in &proposal.warnings {
            ui.label(
                egui::RichText::new(format!("⚠ {}", model.t(&warning.code)))
                    .small()
                    .color(palette.warning),
            );
        }
        for key in &proposal.verification {
            ui.label(egui::RichText::new(format!("✓ {}", model.t(key))).small());
        }
    }

    // Step-specific action panel (reuses the existing settings owners).
    if descriptor.id == "ai.localmaxxer" {
        ui.separator();
        ui.label(egui::RichText::new(model.t("setup.localmaxxer.controls")).strong());
        let (connection_id, executable, models_dir) = (
            model
                .settings
                .agent
                .model_catalog
                .connections
                .iter()
                .find(|connection| connection.kind == rc_core::providers::ProviderKind::LocalMaxxer)
                .map(|connection| connection.id.clone())
                .unwrap_or_else(|| model.t("setup.localmaxxer.not_yet")),
            model
                .settings
                .agent
                .model_catalog
                .connections
                .iter()
                .find(|connection| connection.kind == rc_core::providers::ProviderKind::LocalMaxxer)
                .and_then(|connection| connection.executable.clone())
                .unwrap_or_default(),
            model
                .settings
                .agent
                .model_catalog
                .connections
                .iter()
                .find(|connection| connection.kind == rc_core::providers::ProviderKind::LocalMaxxer)
                .and_then(|connection| connection.models_dir.clone())
                .unwrap_or_default(),
        );
        ui.label(format!(
            "{}: {connection_id}",
            model.t("setup.localmaxxer.connection")
        ));
        ui.horizontal(|ui| {
            ui.label(model.t("ai.localmaxxer.executable"));
            let mut text = executable.clone();
            if ui
                .add(egui::TextEdit::singleline(&mut text).desired_width(260.0))
                .changed()
            {
                actions.push(GuideAction::EditLocalMaxxer("executable", text));
            }
        });
        ui.horizontal(|ui| {
            ui.label(model.t("ai.localmaxxer.models_dir"));
            let mut text = models_dir.clone();
            if ui
                .add(egui::TextEdit::singleline(&mut text).desired_width(260.0))
                .changed()
            {
                actions.push(GuideAction::EditLocalMaxxer("models_dir", text));
            }
            if ui.button(model.t("setup.localmaxxer.browse_dir")).clicked() {
                actions.push(GuideAction::BrowseModels);
            }
        });
        ui.horizontal_wrapped(|ui| {
            if ui.button(model.t("ai.localmaxxer.detect")).clicked() {
                actions.push(GuideAction::DetectLocalMaxxer);
            }
            if ui.button(model.t("setup.localmaxxer.discover")).clicked() {
                actions.push(GuideAction::DiscoverLocalMaxxer);
            }
            if ui.button(model.t("setup.localmaxxer.use")).clicked() {
                actions.push(GuideAction::UseLocalMaxxerModel);
            }
        });
        ui.label(
            egui::RichText::new(model.tf(
                "setup.localmaxxer.owned_count",
                &[(
                    "count",
                    &rc_llm::localmaxxer::owned_engines().len().to_string(),
                )],
            ))
            .small()
            .color(palette.hidden),
        );
        ui.label(
            egui::RichText::new(model.t("setup.localmaxxer.ownership"))
                .small()
                .color(palette.hidden),
        );
        ui.label(
            egui::RichText::new(model.t("setup.localmaxxer.browse_exe_note"))
                .small()
                .color(palette.hidden),
        );
    }
    if matches!(
        descriptor.kind,
        rc_runtime::configuration::ConfigValueKind::ActionOnly
            | rc_runtime::configuration::ConfigValueKind::SecretStatus
    ) || !state.destination.is_empty()
    {
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            if matches!(descriptor.id, "ai.diagnostics" | "system.resources")
                && ui.button(model.t("setup.diagnostics.run")).clicked()
            {
                actions.push(GuideAction::RunDiagnostics);
            }
            if !state.destination.is_empty() && !matches!(descriptor.id, "ai.localmaxxer") {
                let label = match descriptor.destination {
                    rc_runtime::configuration::ConfigDestination::OptionsTab(_) => {
                        model.t("setup.open_settings")
                    }
                    rc_runtime::configuration::ConfigDestination::Native("wallet") => {
                        model.t("agent.security.wallet_open")
                    }
                    _ => model.t("setup.open_step"),
                };
                if ui.button(label).clicked() {
                    actions.push(GuideAction::OpenDestination(state.destination.clone()));
                }
            }
        });
    }
}

fn apply_action(model: &mut Model, action: GuideAction) {
    match action {
        GuideAction::Language(code) => {
            let _ = model.setup_guide_set_language(&code);
        }
        GuideAction::Welcome(choice) => model.setup_guide_welcome_choice(choice),
        GuideAction::Select(id) => model.setup_guide_select(&id),
        GuideAction::Back => model.setup_guide_back(),
        GuideAction::Next => model.setup_guide_next(),
        GuideAction::Skip => model.setup_guide_skip(),
        GuideAction::Save => model.setup_guide_save_for_later(),
        GuideAction::Cancel => model.setup_guide_cancel(),
        GuideAction::ReturnFiles => model.setup_guide_return_to_files(),
        GuideAction::SetLevel(level) => model.setup_guide_set_level(level),
        GuideAction::SetAssistance(assistance) => model.setup_guide_set_assistance(assistance),
        GuideAction::Preview => {
            let _ = model.setup_guide_preview();
        }
        GuideAction::Apply => {
            let _ = model.setup_guide_apply();
        }
        GuideAction::Revert => {
            let _ = model.setup_guide_revert_last();
        }
        GuideAction::OpenDestination(destination) => {
            model.setup_guide_open_destination(&destination)
        }
        GuideAction::DetectLocalMaxxer => model.setup_guide_localmaxxer_detect(),
        GuideAction::DiscoverLocalMaxxer => model.setup_guide_localmaxxer_discover(),
        GuideAction::BrowseModels => model.setup_guide_localmaxxer_browse_models(),
        GuideAction::UseLocalMaxxerModel => model.setup_guide_localmaxxer_use_first_model(),
        GuideAction::EditLocalMaxxer(field, value) => {
            model.setup_guide_localmaxxer_edit(field, value)
        }
        GuideAction::ResetAiFont(role) => {
            let _ = role;
            model.setup_guide.edit_value = ConfigValue::font("", None);
            model.setup_guide.proposal = None;
        }
        GuideAction::RunDiagnostics => model.setup_guide_run_diagnostics(),
    }
}
