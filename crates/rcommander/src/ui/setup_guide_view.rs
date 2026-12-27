//! Two-panel Setup Guide view (POL.0c.2). The file panels behind it keep their state; this view
//! paints over the central workspace only while the guide is open.

use crate::model::Model;
use crate::model::setup_guide::{SetupGuideChoice, SetupGuideState};
use crate::theme::Palette;
use rc_runtime::configuration::{
    self, AssistanceMode, ConfigLevel, ConfigValue, SettingDescriptor, StepStatus,
};
use rc_runtime::provider_diagnostics::{DiagnosticStatus, ProviderDiagnosis, RepairProposal};
use rc_runtime::provider_setup::{GuideChapter, GuideChapterStatus, GuideTree};
use rc_runtime::provider_verification::VerificationScope;
use std::collections::HashSet;

pub(crate) enum GuideAction {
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
    SelectChapter(String),
    SetChapterModel(String),
    RunMetadataCheck(String),
    RunInferenceCheck(String),
    CancelVerification,
    WaitVerification,
    DeferVerification,
    CancelDiscovery(String),
    ApplyRepair(Box<RepairProposal>),
    DismissRepair,
    OpenStep(String),
    OpenOptionsTab(crate::model::dialogs::OptionsTab),
    DiscoverConnection(String),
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
    model: &mut Model,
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

    let guide_tree = model.provider_guide_tree();
    let available = ui.available_size();
    let tree_width = (available.x * 0.30).clamp(220.0, 360.0);
    let detail_width = (available.x - tree_width - 8.0).max(260.0);
    let assistant_height = (available.y * 0.46).clamp(240.0, 360.0);
    let assistant_reserved = if model.setup_assistant.open {
        assistant_height
    } else {
        42.0
    };
    let panes_height = (available.y - assistant_reserved).max(190.0);
    let model_ref: &Model = model;
    {
        let draw_tree =
            |ui: &mut egui::Ui, guide: &mut SetupGuideState, actions: &mut Vec<GuideAction>| {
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
                                let state = configuration::inspect(
                                    &model.settings,
                                    step.id,
                                    None,
                                    &guide.skipped,
                                )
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
                            if category.id == "ai" {
                                let matched: Option<HashSet<String>> = if query.is_empty() {
                                    None
                                } else {
                                    Some(
                                        guide_tree
                                            .search(&query, guide.level)
                                            .into_iter()
                                            .map(|chapter| chapter.id.clone())
                                            .collect(),
                                    )
                                };
                                draw_dynamic_tree(
                                    ui,
                                    model_ref,
                                    palette,
                                    guide,
                                    &guide_tree,
                                    matched.as_ref(),
                                    Some("category:ai"),
                                    0,
                                    actions,
                                );
                            }
                        }
                    });
            };
        let draw_detail =
            |ui: &mut egui::Ui, guide: &mut SetupGuideState, actions: &mut Vec<GuideAction>| {
                egui::ScrollArea::vertical()
                    .id_salt("setup_detail")
                    .auto_shrink([false, false])
                    .show(ui, |ui| right_panel(ui, model_ref, palette, guide, actions));
            };
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(tree_width, panes_height),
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
                egui::vec2(detail_width, panes_height),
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
    ui.separator();
    if model.setup_assistant.open {
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), assistant_height),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("setup_assistant_panel")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        super::setup_assistant_view::show(ui, model, palette, actions);
                    });
            },
        );
    } else {
        super::setup_assistant_view::show(ui, model, palette, actions);
    }
    let recovered: Vec<_> = model
        .durable_proposal_notices()
        .into_iter()
        .filter(|notice| {
            notice.recovered_from_earlier_session
                && !matches!(
                    notice.item.status,
                    rc_runtime::durable_proposals::DurableProposalState::Rejected
                        | rc_runtime::durable_proposals::DurableProposalState::Reverted
                )
        })
        .collect();
    let storage_failure = model.durable_storage_failure();
    if storage_failure.is_some() || !recovered.is_empty() {
        ui.separator();
        if let Some(failure) = storage_failure {
            ui.label(
                egui::RichText::new(model.tf(
                    "agent.proposals.storage.failure_banner",
                    &[("code", failure.code.as_str())],
                ))
                .small()
                .color(palette.warning),
            );
        }
        if !recovered.is_empty() {
            ui.label(
                egui::RichText::new(model.t("agent.proposals.recovered.title"))
                    .strong()
                    .color(palette.accent),
            );
            for notice in recovered.iter().take(3) {
                ui.label(
                    egui::RichText::new(super::agent_proposal_view::durable_notice_text(
                        model,
                        &notice.item,
                    ))
                    .small()
                    .color(
                        if notice.item.requires_reconciliation
                            || !notice.item.recovery_state.is_valid()
                        {
                            palette.warning
                        } else {
                            palette.hidden
                        },
                    ),
                );
            }
            if ui
                .button(model.t("agent.proposals.recovered.open_review"))
                .clicked()
            {
                actions.push(GuideAction::OpenOptionsTab(
                    crate::model::dialogs::OptionsTab::Security,
                ));
            }
        }
    }
}

fn right_panel(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    guide: &mut SetupGuideState,
    actions: &mut Vec<GuideAction>,
) {
    if let Some(chapter_id) = guide.chapter_id.clone() {
        draw_chapter_panel(ui, model, palette, guide, &chapter_id, actions);
        return;
    }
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
        GuideAction::SelectChapter(id) => model.setup_guide_select_chapter(&id),
        GuideAction::SetChapterModel(id) => {
            model.setup_guide.chapter_model_id = Some(id);
            model.setup_guide.selected_repair = None;
        }
        GuideAction::RunMetadataCheck(id) => {
            if let Err(error) = model.start_provider_verification(
                &id,
                None,
                VerificationScope::metadata_only(),
                false,
            ) {
                model.setup_guide.message = error;
            }
        }
        GuideAction::RunInferenceCheck(id) => {
            let model_id = model.setup_guide.chapter_model_id.clone();
            if let Err(error) = model.start_provider_verification(
                &id,
                model_id.as_deref(),
                VerificationScope::bounded_generation(false),
                false,
            ) {
                model.setup_guide.message = error;
            }
        }
        GuideAction::CancelVerification => model.cancel_provider_verification(),
        GuideAction::WaitVerification => {
            if let Err(error) = model.wait_provider_verification() {
                model.setup_guide.message = error;
            }
        }
        GuideAction::DeferVerification => {
            if let Err(error) = model.defer_provider_verification() {
                model.setup_guide.message = error;
            }
        }
        GuideAction::CancelDiscovery(id) => model.cancel_provider_discovery(&id),
        GuideAction::ApplyRepair(repair) => match model.apply_provider_repair(&repair) {
            Ok(_) => {
                model.setup_guide.selected_repair = None;
            }
            Err(error) => {
                model.setup_guide.message = match error {
                    rc_runtime::configuration::ConfigError::Stale => {
                        model.t("setup.repair.stale").to_string()
                    }
                    other => other.to_string(),
                };
            }
        },
        GuideAction::DismissRepair => {
            model.setup_guide.selected_repair = None;
            model.setup_guide.message = model.t("setup.repair.dismissed").to_string();
        }
        GuideAction::OpenStep(step) => model.setup_guide_select_step_from_chapter(&step),
        GuideAction::OpenOptionsTab(tab) => {
            model.open_options_on(tab);
        }
        GuideAction::DiscoverConnection(id) => {
            let _ = model.discover_models_background(&id);
            model.setup_guide.message = model.status.clone();
        }
    }
}

fn chapter_title(model: &Model, chapter: &GuideChapter) -> String {
    match &chapter.title_key {
        Some(key) if !key.is_empty() => model.t(key).to_string(),
        _ => chapter.title.clone(),
    }
}

fn branch_matches(tree: &GuideTree, id: &str, matched: &HashSet<String>) -> bool {
    if matched.contains(id) {
        return true;
    }
    tree.chapters
        .iter()
        .filter(|chapter| chapter.parent.as_deref() == Some(id))
        .any(|child| branch_matches(tree, &child.id, matched))
}

#[allow(clippy::too_many_arguments)]
fn draw_dynamic_tree(
    ui: &mut egui::Ui,
    model: &Model,
    _palette: &Palette,
    guide: &SetupGuideState,
    tree: &GuideTree,
    matched: Option<&HashSet<String>>,
    parent: Option<&str>,
    depth: usize,
    actions: &mut Vec<GuideAction>,
) {
    for chapter in tree.children(parent, guide.level) {
        if let Some(matched) = matched
            && !branch_matches(tree, &chapter.id, matched)
        {
            continue;
        }
        ui.horizontal(|ui| {
            if depth > 0 {
                ui.add_space(10.0);
            }
            let title = chapter_title(model, chapter);
            let label = format!("{} {}", chapter.status.marker(), title);
            if ui
                .selectable_label(
                    guide.chapter_id.as_deref() == Some(chapter.id.as_str()),
                    label,
                )
                .clicked()
            {
                actions.push(GuideAction::SelectChapter(chapter.id.clone()));
            }
        });
        draw_dynamic_tree(
            ui,
            model,
            _palette,
            guide,
            tree,
            matched,
            Some(&chapter.id),
            depth + 1,
            actions,
        );
    }
}

fn diagnostic_status_text(model: &Model, status: DiagnosticStatus) -> String {
    model.t(status.label_key()).to_string()
}

fn diagnosis_marker(status: DiagnosticStatus) -> &'static str {
    match status {
        DiagnosticStatus::Ok => "✓",
        DiagnosticStatus::Failed => "×",
        DiagnosticStatus::Unverified => "?",
        DiagnosticStatus::Unsupported => "–",
        DiagnosticStatus::Skipped => "·",
        DiagnosticStatus::PermissionRequired => "!",
    }
}

fn guide_chapter_status_key(status: GuideChapterStatus) -> &'static str {
    match status {
        GuideChapterStatus::Ready => "setup.chapter.status.ready",
        GuideChapterStatus::NeedsAttention => "setup.chapter.status.needs_attention",
        GuideChapterStatus::Unavailable => "setup.chapter.status.unavailable",
        GuideChapterStatus::Unknown => "setup.chapter.status.unknown",
    }
}

fn draw_chapter_panel(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    guide: &mut SetupGuideState,
    chapter_id: &str,
    actions: &mut Vec<GuideAction>,
) {
    let tree = model.provider_guide_tree();
    let Some(chapter) = tree.find(chapter_id).cloned() else {
        ui.label(model.t("setup.chapter.missing"));
        return;
    };
    ui.heading(chapter_title(model, &chapter));
    if let Some(key) = &chapter.description_key {
        ui.add(egui::Label::new(model.t(key)).wrap());
    } else if !chapter.description.is_empty() {
        let safe = crate::ui::agent_proposal_view::mask_sensitive_text(&chapter.description);
        ui.add(egui::Label::new(safe).wrap());
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new(model.t("setup.status")).strong());
        ui.label(model.t(guide_chapter_status_key(chapter.status)));
        if let Some(key) = &chapter.status_key {
            ui.label(
                egui::RichText::new(model.t(key))
                    .small()
                    .color(palette.hidden),
            );
        }
        ui.separator();
        ui.label(egui::RichText::new(model.t("setup.chapter.source")).strong());
        ui.label(model.t(&format!("setup.chapter.source.{}", chapter.source.code())));
        if chapter.declarative {
            ui.label(
                egui::RichText::new(model.t("setup.chapter.declarative"))
                    .small()
                    .color(palette.hidden),
            );
        }
    });
    if let Some(definition_id) = &chapter.definition_id {
        ui.label(
            egui::RichText::new(format!(
                "{}: {definition_id}",
                model.t("setup.chapter.definition")
            ))
            .small()
            .color(palette.hidden),
        );
    }
    if let Some(plugin_id) = &chapter.plugin_id {
        ui.label(
            egui::RichText::new(format!("{}: {plugin_id}", model.t("setup.chapter.plugin")))
                .small()
                .color(palette.hidden),
        );
    }
    ui.separator();
    if let Some(connection_id) = &chapter.connection_id {
        draw_connection_chapter(ui, model, palette, guide, &chapter, connection_id, actions);
    } else {
        draw_builtin_chapter(ui, model, palette, guide, &chapter, actions);
    }
}

fn draw_builtin_chapter(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    guide: &mut SetupGuideState,
    chapter: &GuideChapter,
    actions: &mut Vec<GuideAction>,
) {
    match chapter.id.as_str() {
        "ai.overview" => {
            let connections = model.settings.agent.model_catalog.connections.len();
            let models = model.settings.agent.model_catalog.models.len();
            ui.label(model.tf(
                "setup.chapter.overview.summary",
                &[
                    ("connections", &connections.to_string()),
                    ("models", &models.to_string()),
                ],
            ));
            ui.label(model.t("setup.chapter.overview.offline"));
            if ui.button(model.t("setup.chapter.add_provider")).clicked() {
                actions.push(GuideAction::OpenStep("ai.connections".into()));
            }
        }
        "ai.add_provider" => {
            ui.label(model.t("setup.chapter.add_provider.help"));
            if ui
                .button(model.t("setup.chapter.open_connections"))
                .clicked()
            {
                actions.push(GuideAction::OpenStep("ai.connections".into()));
            }
        }
        "ai.services" => {
            let known = model.provider_guide_tree();
            ui.label(model.t("setup.chapter.services.help"));
            for child in known.children(Some("ai.services"), guide.level) {
                let line = format!("{} {}", child.status.marker(), chapter_title(model, child));
                if ui
                    .selectable_label(guide.chapter_id.as_deref() == Some(child.id.as_str()), line)
                    .clicked()
                {
                    actions.push(GuideAction::SelectChapter(child.id.clone()));
                }
            }
        }
        "ai.defaults" | "ai.routing" => {
            ui.label(model.t("setup.chapter.routing.help"));
            if ui.button(model.t("setup.chapter.open_routing")).clicked() {
                actions.push(GuideAction::OpenStep("ai.routing.default".into()));
            }
        }
        "ai.usage" => {
            ui.label(model.t("setup.chapter.usage.help"));
            ui.label(
                egui::RichText::new(model.t("setup.chapter.usage.unknown"))
                    .small()
                    .color(palette.hidden),
            );
        }
        "ai.diagnostics" => {
            ui.label(model.t("setup.chapter.diagnostics.help"));
            if ui.button(model.t("setup.action.run_diagnostics")).clicked() {
                actions.push(GuideAction::RunDiagnostics);
            }
            let tree = model.provider_guide_tree();
            for connection in tree.children(Some("ai.services"), guide.level) {
                if let Some(connection_id) = &connection.connection_id {
                    let summary = model
                        .provider_diagnosis(connection_id, guide.chapter_model_id.as_deref())
                        .map(|diagnosis| model.t(&diagnosis.summary_key).to_string())
                        .unwrap_or_default();
                    ui.label(format!(
                        "{} — {}",
                        chapter_title(model, connection),
                        summary
                    ));
                }
            }
        }
        "ai.history" => {
            ui.label(model.t("setup.chapter.history.help"));
            if guide.history.is_empty() {
                ui.label(model.t("setup.chapter.history.empty"));
            } else {
                for entry in guide.history.iter().rev().take(10) {
                    ui.label(format!("• {entry}"));
                }
            }
            if guide.receipt.is_some() && ui.button(model.t("setup.action.revert")).clicked() {
                actions.push(GuideAction::Revert);
            }
        }
        _ => {
            if let Some(step) = &chapter.step_id
                && ui.button(model.t("setup.chapter.open_setting")).clicked()
            {
                actions.push(GuideAction::OpenStep(step.clone()));
            }
        }
    }
}

fn draw_connection_chapter(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    guide: &mut SetupGuideState,
    chapter: &GuideChapter,
    connection_id: &str,
    actions: &mut Vec<GuideAction>,
) {
    let Some(connection) = model.provider_connection(connection_id) else {
        ui.label(model.t("setup.chapter.connection_missing"));
        return;
    };
    let models = model.provider_models_for(connection_id);
    let selected_model_id = guide
        .chapter_model_id
        .clone()
        .filter(|id| models.iter().any(|model| model.id == *id))
        .or_else(|| {
            models
                .iter()
                .find(|model| model.enabled)
                .map(|model| model.id.clone())
        })
        .or_else(|| models.first().map(|model| model.id.clone()));
    let inspection =
        model.provider_capability_inspection(connection_id, selected_model_id.as_deref());
    let diagnosis = model.provider_diagnosis(connection_id, selected_model_id.as_deref());
    let repairs = model
        .provider_repairs(connection_id, selected_model_id.as_deref())
        .map(|(_, repairs)| repairs)
        .unwrap_or_default();

    // Plain-language summary first, independent of technical detail level.
    if let Ok(diagnosis) = &diagnosis {
        ui.label(egui::RichText::new(model.t(&diagnosis.summary_key)).heading());
        if diagnosis.summary_key == "guide.diag.summary.ollama_not_running"
            || diagnosis.summary_key == "guide.diag.summary.strata_desktop_host"
            || diagnosis.summary_key == "guide.diag.summary.strata_direct_engine"
            || diagnosis.summary_key == "guide.diag.summary.localmaxxer_no_models"
            || diagnosis.summary_key == "guide.diag.summary.discovery_manual_model"
            || diagnosis.summary_key == "guide.diag.summary.historically_verified_unavailable"
        {
            ui.label(model.t(&format!("{}.help", diagnosis.summary_key)));
        }
    }

    // Model chooser. Multiple models keep independent metadata; nothing is auto-selected in chat.
    if models.is_empty() {
        ui.label(egui::RichText::new(model.t("setup.chapter.no_models")).color(palette.warning));
    } else {
        ui.label(egui::RichText::new(model.t("setup.chapter.model")).strong());
        ui.horizontal_wrapped(|ui| {
            for profile in &models {
                let locality = if profile.local {
                    model.t("setup.chapter.model.local")
                } else {
                    model.t("setup.chapter.model.remote")
                };
                let mut label = format!("{} ({locality})", profile.model_id);
                if !profile.enabled {
                    label.push_str(&format!(" — {}", model.t("setup.chapter.model.disabled")));
                }
                if ui
                    .selectable_label(
                        selected_model_id.as_deref() == Some(profile.id.as_str()),
                        label,
                    )
                    .clicked()
                {
                    actions.push(GuideAction::SetChapterModel(profile.id.clone()));
                }
            }
        });
    }

    let selected_profile = selected_model_id
        .as_ref()
        .and_then(|id| models.iter().find(|model| model.id == *id));
    if let Some(profile) = selected_profile {
        let mut facts = Vec::new();
        if let Some(configured) = profile.context_tokens {
            facts.push(format!(
                "{}: {configured}",
                model.t("setup.chapter.fact.configured_context")
            ));
        }
        if let Some(effective) = profile.effective_context_tokens() {
            facts.push(format!(
                "{}: {effective}",
                model.t("setup.chapter.fact.effective_context")
            ));
        }
        if facts.is_empty() {
            facts.push(model.t("setup.chapter.fact.context_unknown").to_string());
        }
        ui.label(egui::RichText::new(facts.join(" · ")).small());
    }

    // Plain questions for SIMPLE level.
    if guide.level == ConfigLevel::Simple {
        ui.separator();
        let local = connection.looks_local() || connection.is_native_process();
        ui.label(if local {
            model.t("setup.chapter.privacy.local")
        } else {
            model.t("setup.chapter.privacy.remote")
        });
        if let Ok(diagnosis) = &diagnosis {
            let price = diagnosis.facts.price_known;
            ui.label(if price == Some(true) {
                model.t("setup.chapter.price.known")
            } else {
                model.t("setup.chapter.price.unknown")
            });
        }
    }

    // Active controls; passive opening does nothing until one is pressed.
    ui.separator();
    ui.label(egui::RichText::new(model.t("setup.verify.title")).strong());
    let job = model.provider_verification_view();
    let job_for_connection = job
        .as_ref()
        .filter(|view| view.connection_id == connection_id);
    if let Some(view) = job_for_connection {
        let color = match view.state {
            crate::model::provider_verification_job::ProviderVerificationState::Failed
            | crate::model::provider_verification_job::ProviderVerificationState::TimedOut
            | crate::model::provider_verification_job::ProviderVerificationState::Stale
            | crate::model::provider_verification_job::ProviderVerificationState::Blocked => {
                palette.warning
            }
            _ => palette.hidden,
        };
        ui.horizontal_wrapped(|ui| {
            if matches!(
                view.state,
                crate::model::provider_verification_job::ProviderVerificationState::Running
                    | crate::model::provider_verification_job::ProviderVerificationState::WaitingResource
            ) {
                ui.spinner();
            }
            ui.label(egui::RichText::new(model.t(view.state.label_key())).color(color));
            ui.label(egui::RichText::new(&view.message).small());
        });
        if let Some(block) = &view.block {
            ui.label(
                egui::RichText::new(model.t(block.message_key()))
                    .small()
                    .color(palette.warning),
            );
        }
        if let Some(demand) = &view.demand
            && guide.level == ConfigLevel::Full
        {
            for line in &demand.provenance {
                ui.label(
                    egui::RichText::new(format!("• {line}"))
                        .small()
                        .color(palette.hidden),
                );
            }
        }
        if let Some(report) = &view.report {
            for step in &report.steps {
                ui.label(format!(
                    "{} {} — {}",
                    if step.ok { "✓" } else { "×" },
                    step.step,
                    step.detail
                ));
            }
        }
    }
    let running = job_for_connection.is_some_and(|view| {
        view.state == crate::model::provider_verification_job::ProviderVerificationState::Running
    });
    let blocked_or_waiting = job_for_connection.is_some_and(|view| {
        matches!(
            view.state,
            crate::model::provider_verification_job::ProviderVerificationState::Blocked
                | crate::model::provider_verification_job::ProviderVerificationState::WaitingResource
        )
    });
    ui.horizontal_wrapped(|ui| {
        if ui
            .add_enabled(
                !running,
                egui::Button::new(model.t("setup.action.test_connection")),
            )
            .clicked()
        {
            actions.push(GuideAction::RunMetadataCheck(connection_id.to_string()));
        }
        if ui
            .add_enabled(
                !running,
                egui::Button::new(model.t("setup.action.verify_capabilities")),
            )
            .clicked()
        {
            actions.push(GuideAction::RunMetadataCheck(connection_id.to_string()));
        }
        if ui
            .add_enabled(
                !running && selected_model_id.is_some(),
                egui::Button::new(model.t("setup.action.test_inference")),
            )
            .clicked()
        {
            actions.push(GuideAction::RunInferenceCheck(connection_id.to_string()));
        }
        if blocked_or_waiting {
            let waiting = job_for_connection.is_some_and(|view| {
                view.state == crate::model::provider_verification_job::ProviderVerificationState::WaitingResource
            });
            if ui
                .add_enabled(
                    !waiting,
                    egui::Button::new(model.t("setup.verify.choice.wait")),
                )
                .clicked()
            {
                actions.push(GuideAction::WaitVerification);
            }
            if ui.button(model.t("setup.verify.choice.defer")).clicked() {
                actions.push(GuideAction::DeferVerification);
            }
            if ui.button(model.t("setup.verify.choice.cancel")).clicked() {
                actions.push(GuideAction::CancelVerification);
            }
        }
        let discovery = model.provider_discovery_view(connection_id);
        let discovering = discovery.as_ref().is_some_and(|view| {
            view.state
                == crate::model::provider_discovery_job::ProviderDiscoveryState::Running
        });
        let discovery_active = discovery
            .as_ref()
            .is_some_and(|view| view.state.active());
        if let Some(view) = &discovery {
            ui.label(
                egui::RichText::new(model.t(view.state.label_key()))
                    .small()
                    .color(palette.hidden),
            );
            if !view.message.is_empty() {
                ui.label(egui::RichText::new(&view.message).small());
            }
        }
        if ui
            .add_enabled(
                !discovering,
                egui::Button::new(model.t("setup.action.discover_models")),
            )
            .clicked()
        {
            actions.push(GuideAction::DiscoverConnection(connection_id.to_string()));
        }
        if discovery_active && ui.button(model.t("setup.action.cancel")).clicked() {
            actions.push(GuideAction::CancelDiscovery(connection_id.to_string()));
        }
        if matches!(
            job_for_connection.map(|view| view.state),
            Some(
                crate::model::provider_verification_job::ProviderVerificationState::Running
                    | crate::model::provider_verification_job::ProviderVerificationState::CancelRequested
            )
        ) && ui.button(model.t("setup.action.cancel")).clicked()
        {
            actions.push(GuideAction::CancelVerification);
        }
        if !running && ui.button(model.t("setup.action.show_technical")).clicked() {
            actions.push(GuideAction::SetLevel(ConfigLevel::Full));
        }
        if ui.button(model.t("setup.action.copy_report")).clicked() {
            let text = build_sanitized_report(model, connection_id, &diagnosis, &inspection);
            ui.ctx().copy_text(text);
        }
    });
    if ui
        .button(model.t("setup.action.check_configuration"))
        .clicked()
    {
        // Passive check: just refresh the chapter view and state message.
        let _ = model.setup_guide.message.clone();
    }

    // ADVANCED and FULL diagnostics/effective configuration.
    if guide.level.allows(ConfigLevel::Advanced) {
        ui.separator();
        ui.label(egui::RichText::new(model.t("setup.chapter.effective")).strong());
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new(model.t("setup.chapter.endpoint")).small());
            ui.label(
                egui::RichText::new(&connection.base_url)
                    .monospace()
                    .small(),
            );
        });
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new(model.t("setup.chapter.auth")).small());
            ui.label(model.t(if connection.needs_credential() {
                "setup.chapter.auth.required"
            } else {
                "setup.chapter.auth.not_required"
            }));
            if connection.needs_credential()
                && ui.button(model.t("setup.action.open_wallet")).clicked()
            {
                actions.push(GuideAction::OpenDestination("wallet".into()));
            }
        });
        if let Ok(inspection) = &inspection {
            let supported: Vec<String> = inspection
                .operations
                .iter()
                .filter(|row| {
                    row.resolution.is_supported()
                        || matches!(
                            row.effective_availability,
                            rc_core::provider_operations::Availability::RequiresAuthorization { .. }
                        )
                })
                .map(|row| {
                    let key = format!("providers.operation.{}", row.operation.as_str());
                    model.t(&key).to_string()
                })
                .collect();
            ui.label(format!(
                "{}: {}",
                model.t("setup.chapter.operations"),
                if supported.is_empty() {
                    model.t("setup.chapter.operations.none").to_string()
                } else {
                    supported.join(", ")
                }
            ));
        }
        if let Ok(diagnosis) = &diagnosis {
            ui.separator();
            ui.label(egui::RichText::new(model.t("setup.chapter.diagnosis")).strong());
            for stage in &diagnosis.stages {
                let detail = stage
                    .detail_key
                    .as_ref()
                    .map(|key| model.t(key).to_string())
                    .unwrap_or_default();
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!(
                        "{} {}",
                        diagnosis_marker(stage.status),
                        model.t(&stage.title_key)
                    ));
                    ui.label(
                        egui::RichText::new(diagnostic_status_text(model, stage.status))
                            .small()
                            .color(palette.hidden),
                    );
                    if !detail.is_empty() {
                        ui.label(egui::RichText::new(detail).small());
                    }
                    if !stage.detail.is_empty() && guide.level == ConfigLevel::Full {
                        ui.label(
                            egui::RichText::new(&stage.detail)
                                .small()
                                .color(palette.hidden),
                        );
                    }
                });
            }
            if let Some(blocker) = &diagnosis.first_blocker {
                ui.label(egui::RichText::new(format!(
                    "{}: {blocker}",
                    model.t("setup.chapter.first_blocker")
                )));
            }
            if !diagnosis.independent_issues.is_empty() {
                ui.label(format!(
                    "{}: {}",
                    model.t("setup.chapter.independent_issues"),
                    diagnosis.independent_issues.join(", ")
                ));
            }
            ui.separator();
            ui.label(egui::RichText::new(model.t("setup.chapter.facts")).strong());
            ui.label(format!(
                "{}: {}",
                model.t("setup.chapter.fact.architectural_context"),
                diagnosis
                    .facts
                    .architectural_context
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| model.t("setup.chapter.fact.unknown").to_string())
            ));
            ui.label(format!(
                "{}: {}",
                model.t("setup.chapter.fact.configured_context"),
                diagnosis
                    .facts
                    .configured_context
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| model.t("setup.chapter.fact.unknown").to_string())
            ));
            ui.label(format!(
                "{}: {}",
                model.t("setup.chapter.fact.active_context"),
                diagnosis
                    .facts
                    .active_context
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| model.t("setup.chapter.fact.unknown").to_string())
            ));
            ui.label(format!(
                "{}: {}",
                model.t("setup.chapter.fact.available_context"),
                diagnosis
                    .facts
                    .context_available
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| model.t("setup.chapter.fact.unknown").to_string())
            ));
            ui.label(format!(
                "{}: {}",
                model.t("setup.chapter.fact.answer_reserve"),
                diagnosis
                    .facts
                    .answer_reserve
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| model.t("setup.chapter.fact.unknown").to_string())
            ));
            ui.label(format!(
                "{}: {}",
                model.t("setup.chapter.fact.vram"),
                diagnosis
                    .facts
                    .vram_available_bytes
                    .map(|bytes| format!("{} MB", bytes / (1024 * 1024)))
                    .unwrap_or_else(|| model.t("setup.chapter.fact.unknown").to_string())
            ));
            ui.label(format!(
                "{}: {}",
                model.t("setup.chapter.fact.price"),
                if diagnosis.facts.price_known == Some(true) {
                    model.t("setup.chapter.price.known")
                } else {
                    model.t("setup.chapter.price.unknown")
                }
            ));
        }
        // Typed repair proposals.
        ui.separator();
        ui.label(egui::RichText::new(model.t("setup.chapter.repairs")).strong());
        if repairs.is_empty() {
            ui.label(
                egui::RichText::new(model.t("setup.chapter.repairs.none"))
                    .small()
                    .color(palette.hidden),
            );
        }
        for (index, repair) in repairs.iter().enumerate() {
            let stale = repair.is_stale(&model.settings);
            let header = format!(
                "{} {} — {}",
                if stale { "!" } else { "→" },
                model.t(repair.kind.title_key()),
                repair.proposed_summary()
            );
            egui::CollapsingHeader::new(header)
                .id_salt(("setup-repair", connection_id, index, &repair.id))
                .default_open(false)
                .show(ui, |ui| {
                    ui.label(model.t(&repair.problem_key));
                    ui.label(format!(
                        "{}: {}",
                        model.t("setup.repair.proposed"),
                        repair.proposed_summary()
                    ));
                    for evidence in &repair.evidence {
                        ui.label(format!("• {}", model.t(evidence)));
                    }
                    for assumption in &repair.assumptions {
                        ui.label(format!("• {}", model.t(assumption)));
                    }
                    if !repair.affected_settings.is_empty() {
                        ui.label(format!(
                            "{}: {}",
                            model.t("setup.repair.affected"),
                            repair.affected_settings.join(", ")
                        ));
                    }
                    ui.label(format!(
                        "{}: {}",
                        model.t("setup.repair.expected"),
                        model.t(&repair.expected_outcome_key)
                    ));
                    ui.label(format!(
                        "{}: {} · {}: {}",
                        model.t("setup.repair.permission"),
                        model.t(&format!(
                            "setup.repair.permission.{}",
                            repair.required_permission.code()
                        )),
                        model.t("setup.repair.reversible"),
                        if repair.reversible {
                            model.t("setup.yes")
                        } else {
                            model.t("setup.no")
                        }
                    ));
                    ui.label(format!(
                        "{}: {}",
                        model.t("setup.repair.verify_step"),
                        repair.verify_step
                    ));
                    if stale {
                        ui.label(
                            egui::RichText::new(model.t("setup.repair.stale"))
                                .color(palette.warning),
                        );
                    }
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(!stale, egui::Button::new(model.t("setup.repair.apply")))
                            .clicked()
                        {
                            actions.push(GuideAction::ApplyRepair(Box::new(repair.clone())));
                        }
                        if ui.button(model.t("setup.repair.dismiss")).clicked() {
                            actions.push(GuideAction::DismissRepair);
                        }
                    });
                });
        }
    }

    // FULL technical data.
    if guide.level == ConfigLevel::Full {
        ui.separator();
        ui.label(egui::RichText::new(model.t("setup.chapter.technical")).strong());
        if let Ok(inspection) = &inspection {
            ui.label(format!(
                "{}: {} · {}: {} · {}: {} · {}: {}",
                model.t("setup.chapter.protocol"),
                inspection.protocol,
                model.t("setup.chapter.adapter"),
                inspection.adapter_id,
                model.t("setup.chapter.adapter_version"),
                inspection.adapter_version,
                model.t("setup.chapter.protocol_version"),
                inspection.protocol_version
            ));
            ui.label(format!(
                "{}: {}",
                model.t("setup.chapter.definition_state"),
                inspection.definition.state.code()
            ));
            if let rc_runtime::provider_inspection::DefinitionState::Incompatible { reason } =
                &inspection.definition.state
            {
                ui.label(format!("• {reason}"));
            }
            if inspection.extensions.is_empty() {
                ui.label(model.t("setup.chapter.extensions.none"));
            } else {
                ui.label(egui::RichText::new(model.t("setup.chapter.extensions")).strong());
                for extension in &inspection.extensions {
                    let reason = match &extension.state {
                        rc_runtime::provider_inspection::ExtensionState::Incompatible {
                            reason,
                        } => reason.clone(),
                        _ => String::new(),
                    };
                    ui.label(format!(
                        "• {} — {} — {}",
                        extension.plugin_id,
                        extension.state.code(),
                        reason
                    ));
                }
            }
            if let Some(health) = &inspection.health {
                ui.label(format!(
                    "{}: {} · {}: {} · {}: {}",
                    model.t("setup.chapter.health"),
                    if health.reachable {
                        model.t("setup.chapter.health.reachable")
                    } else {
                        model.t("setup.chapter.health.unreachable")
                    },
                    model.t("setup.chapter.health.fresh"),
                    if health.fresh {
                        model.t("setup.yes")
                    } else {
                        model.t("setup.no")
                    },
                    model.t("setup.chapter.health.explanation"),
                    health.explanation
                ));
            }
            if let Some(problem) = &inspection.evidence_store_problem {
                ui.label(format!(
                    "{}: {problem}",
                    model.t("setup.chapter.evidence_problem")
                ));
            }
            ui.label(egui::RichText::new(model.t("setup.chapter.operations")).strong());
            for row in &inspection.operations {
                if row.verification == rc_runtime::provider_inspection::VerificationStatus::Unknown
                    && !row.resolution.is_supported()
                    && !matches!(
                        row.resolution.availability,
                        rc_core::provider_operations::Availability::RequiresAuthorization { .. }
                    )
                {
                    continue;
                }
                let key = format!("providers.operation.{}", row.operation.as_str());
                ui.label(format!(
                    "• {} — {} — {} — {}",
                    model.t(&key),
                    row.resolution.availability.code(),
                    row.verification.code(),
                    row.adapter_implementation.code()
                ));
                if let Some(evidence) = row.evidence.as_ref().or(row.stale_evidence.as_ref()) {
                    ui.label(
                        egui::RichText::new(format!(
                            "   {} — {}",
                            evidence.explanation,
                            if evidence.fresh {
                                model.t("setup.chapter.fresh")
                            } else {
                                model.t("setup.chapter.stale")
                            }
                        ))
                        .small()
                        .color(palette.hidden),
                    );
                }
            }
        }
        if let Some(step) = &chapter.step_id
            && ui.button(model.t("setup.chapter.open_setting")).clicked()
        {
            actions.push(GuideAction::OpenStep(step.clone()));
        }
    }
}

fn build_sanitized_report(
    model: &Model,
    connection_id: &str,
    diagnosis: &Result<ProviderDiagnosis, String>,
    inspection: &Result<rc_runtime::provider_inspection::ConnectionInspection, String>,
) -> String {
    let mut report = format!("RCommander provider report — {connection_id}\n");
    match diagnosis {
        Ok(diagnosis) => {
            report.push_str(&format!(
                "summary: {} ({})\n",
                model.t(&diagnosis.summary_key),
                diagnosis.summary_key
            ));
            for stage in &diagnosis.stages {
                report.push_str(&format!(
                    "- {}: {} ({})\n",
                    stage.id,
                    stage.status.code(),
                    stage.detail_key.as_deref().unwrap_or("")
                ));
            }
            if let Some(blocker) = &diagnosis.first_blocker {
                report.push_str(&format!("first_blocker: {blocker}\n"));
            }
        }
        Err(error) => report.push_str(&format!("diagnosis unavailable: {error}\n")),
    }
    if let Ok(inspection) = inspection {
        report.push_str(&format!(
            "protocol: {} · adapter: {} {}\n",
            inspection.protocol, inspection.adapter_id, inspection.adapter_version
        ));
        report.push_str(&format!(
            "definition: {} ({})\n",
            inspection.definition.state.code(),
            inspection.definition_id.as_deref().unwrap_or("none")
        ));
        for row in &inspection.operations {
            if row.verification == rc_runtime::provider_inspection::VerificationStatus::Verified
                || row.resolution.is_supported()
            {
                report.push_str(&format!(
                    "- {}: {} / {}\n",
                    row.operation.as_str(),
                    row.resolution.availability.code(),
                    row.verification.code()
                ));
            }
        }
    }
    report
}
