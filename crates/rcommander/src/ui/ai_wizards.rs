//! Setup and diagnostics share the same navigation and review controls.

use crate::model::Model;
use crate::model::ai_wizard::{QuickSetup, SetupPage};
use crate::ui::dialogs::DialogAction;
use rc_runtime::ai_setup::SetupError;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum WizardAction {
    None,
    Back,
    Primary,
    Cancel,
}

pub(super) fn controls(
    ui: &mut egui::Ui,
    model: &Model,
    back: bool,
    primary: Option<&str>,
    cancel: &str,
) -> WizardAction {
    ui.separator();
    let mut action = WizardAction::None;
    ui.horizontal(|ui| {
        if back && ui.button(model.t("ai.wizard.back")).clicked() {
            action = WizardAction::Back;
        }
        if let Some(primary) = primary
            && ui.button(model.t(primary)).clicked()
        {
            action = WizardAction::Primary;
        }
        if ui.button(model.t(cancel)).clicked() {
            action = WizardAction::Cancel;
        }
    });
    if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
        WizardAction::Cancel
    } else {
        action
    }
}

pub fn quick_setup(ui: &mut egui::Ui, model: &mut Model, state: &mut QuickSetup) -> DialogAction {
    state.poll(&model.settings.agent.model);
    let (back, next, cancel) = match &state.page {
        SetupPage::Detect => {
            ui.label(model.t("ai.quick.detect"));
            ui.monospace(&state.connection.base_url);
            (false, Some("ai.wizard.next"), "ai.wizard.cancel")
        }
        SetupPage::Detecting(_) | SetupPage::Verifying(_) => {
            let key = if matches!(state.page, SetupPage::Detecting(_)) {
                "ai.quick.detecting"
            } else {
                "ai.quick.testing"
            };
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(model.t(key));
            });
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(40));
            (true, None, "ai.wizard.cancel")
        }
        SetupPage::Select => {
            ui.label(model.t("ai.quick.choose"));
            egui::ScrollArea::vertical()
                .max_height(200.0)
                .show(ui, |ui| {
                    for (index, entry) in state.models.iter().enumerate() {
                        ui.radio_value(&mut state.selected, index, entry.describe());
                    }
                });
            ui.label(model.t("ai.quick.test_note"));
            (true, Some("ai.wizard.next"), "ai.wizard.cancel")
        }
        SetupPage::Review(plan) => {
            ui.heading(model.t("ai.wizard.review"));
            ui.label(model.tf("ai.quick.verified", &[("model", &plan.selected_model)]));
            ui.label(model.tf("ai.quick.provider", &[("address", &plan.provider_url)]));
            if !plan.capabilities.is_empty() {
                ui.label(model.tf(
                    "ai.quick.capabilities",
                    &[("features", &plan.capabilities.join(", "))],
                ));
            }
            ui.label(model.tf(
                "ai.quick.chat_order",
                &[("models", &plan.chat_order.join(", "))],
            ));
            (true, Some("ai.wizard.apply"), "ai.wizard.cancel")
        }
        SetupPage::Applied => {
            ui.label(model.t("ai.quick.applied"));
            (false, Some("ai.quick.open_chat"), "ai.wizard.close")
        }
    };
    if let Some(error) = state.error {
        ui.colored_label(ui.visuals().error_fg_color, model.t(setup_error_key(error)));
    }
    match controls(ui, model, back, next, cancel) {
        WizardAction::Back => state.back(),
        WizardAction::Cancel => return DialogAction::Close,
        WizardAction::Primary => match state.page {
            SetupPage::Review(_) => model.apply_quick_setup(state),
            SetupPage::Applied => {
                model.show_chat_panel = true;
                return DialogAction::Close;
            }
            _ => model.advance_quick_setup(state),
        },
        WizardAction::None => {}
    }
    DialogAction::None
}

fn setup_error_key(error: SetupError) -> &'static str {
    match error {
        SetupError::UnsupportedEndpoint | SetupError::Unreachable => "ai.quick.unreachable",
        SetupError::NoModels => "ai.quick.no_models",
        SetupError::LocalityUnknown => "ai.quick.locality",
        SetupError::Disabled | SetupError::RemoteBinding | SetupError::AmbiguousConnection => {
            "ai.quick.explicit_binding"
        }
        SetupError::NoText => "ai.quick.no_text",
        SetupError::InvalidCatalogue => "ai.quick.catalogue",
        SetupError::LedgerUnavailable => "ai.quick.ledger",
        SetupError::TestFailed => "ai.quick.test_failed",
        SetupError::Cancelled | SetupError::TimedOut => "ai.quick.timeout",
        SetupError::Stale => "ai.quick.stale",
    }
}
