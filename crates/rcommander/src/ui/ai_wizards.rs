//! Setup and diagnostics share the same navigation and review controls.

use crate::model::Model;
use crate::model::ai_diagnostics::{AiDiagnostics, DiagnosticsPage};
use crate::model::ai_wizard::{QuickSetup, SetupPage};
use crate::ui::dialogs::DialogAction;
use rc_runtime::ai_diagnostics::{Diagnosis, Finding, Status};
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
            use rc_core::providers::{ProviderConnection, ProviderKind};
            let before = state.connection.kind;
            ui.horizontal_wrapped(|ui| {
                ui.radio_value(&mut state.connection.kind, ProviderKind::Ollama, "Ollama");
                ui.radio_value(&mut state.connection.kind, ProviderKind::Strata, "Strata");
            });
            if state.connection.kind != before {
                let kind = state.connection.kind;
                state.connection = model
                    .catalogue_connections()
                    .iter()
                    .find(|connection| {
                        connection.kind == kind && connection.looks_local() && connection.enabled
                    })
                    .cloned()
                    .unwrap_or_else(|| ProviderConnection {
                        kind,
                        ..ProviderConnection::new(
                            format!("{}-local", kind.label()),
                            kind.default_url(),
                        )
                    });
                state.error = None;
            }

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
            if let SetupPage::Verifying(task) = &state.page {
                let (progress, elapsed) = task.progress();
                let target = state
                    .models
                    .get(state.selected)
                    .map(|model| model.id.as_str())
                    .unwrap_or("");
                ui.label(model.tf(
                    "ai.test.progress",
                    &[
                        ("model", target),
                        ("seconds", &elapsed.as_secs().to_string()),
                    ],
                ));
                ui.label(model.t(crate::model::ai::verification_progress_key(progress)));
            }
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
                        if ui
                            .radio_value(&mut state.selected, index, entry.describe())
                            .changed()
                        {
                            state.error = None;
                        }
                    }
                });
            ui.label(model.t("ai.quick.test_note"));
            let next = if matches!(
                state.error,
                Some(SetupError::Disabled | SetupError::RemoteBinding)
            ) {
                "ai.quick.confirm_local"
            } else if state.error == Some(SetupError::DisabledConnection) {
                "ai.quick.confirm_connection"
            } else {
                "ai.wizard.next"
            };
            (true, Some(next), "ai.wizard.cancel")
        }
        SetupPage::Review(plan) => {
            ui.heading(model.t("ai.wizard.review"));
            let provider = crate::model::ai::provider_name(state.connection.kind);
            ui.label(model.tf("ai.quick.verified", &[("model", &plan.selected_model)]));
            ui.label(model.tf(
                "ai.quick.provider",
                &[("provider", &provider), ("address", &plan.provider_url)],
            ));
            if plan.connection_enabled {
                ui.label(model.tf("ai.quick.review_connection", &[("provider", &provider)]));
            }
            if plan.model_reclassified {
                ui.label(model.t("ai.quick.review_local"));
            }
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
        let provider = crate::model::ai::provider_name(state.connection.kind);
        ui.colored_label(
            ui.visuals().error_fg_color,
            model.tf(setup_error_key(error), &[("provider", &provider)]),
        );
        if matches!(
            error,
            SetupError::Disabled
                | SetupError::RemoteBinding
                | SetupError::DisabledConnection
                | SetupError::AmbiguousConnection
                | SetupError::InvalidCatalogue
                | SetupError::Verification(_)
        ) && ui.button(model.t("ai.quick.open_settings")).clicked()
        {
            state.error = None;
            return DialogAction::OpenOptions(crate::model::dialogs::OptionsTab::Models);
        }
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
        SetupError::Disabled | SetupError::RemoteBinding => "ai.quick.repair_local",
        SetupError::DisabledConnection => "ai.quick.disabled_connection",
        SetupError::AmbiguousConnection => "ai.quick.explicit_binding",
        SetupError::NoText => "ai.quick.no_text",
        SetupError::InvalidCatalogue => "ai.quick.catalogue",
        SetupError::LedgerUnavailable => "ai.quick.ledger",
        SetupError::TestFailed => "ai.quick.test_failed",
        SetupError::Cancelled | SetupError::TimedOut => "ai.quick.timeout",
        SetupError::Stale => "ai.quick.stale",
        SetupError::Verification(error) => crate::model::ai::verification_error_key(error),
    }
}

pub fn diagnostics(
    ui: &mut egui::Ui,
    model: &mut Model,
    state: &mut AiDiagnostics,
) -> DialogAction {
    state.poll(model);
    let (back, next, cancel) = match &state.page {
        DiagnosticsPage::Intro => {
            ui.label(model.t("ai.diag.intro"));
            ui.checkbox(&mut state.checks.models, model.t("ai.diag.probe_models"));
            ui.checkbox(&mut state.checks.mcp, model.t("ai.diag.probe_mcp"));
            ui.checkbox(&mut state.checks.remote, model.t("ai.diag.probe_remote"));
            (false, Some("ai.wizard.next"), "ai.wizard.cancel")
        }
        DiagnosticsPage::Running { verifying, .. } => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(model.t(if *verifying {
                    "ai.diag.verifying"
                } else {
                    "ai.diag.running"
                }));
            });
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(40));
            (false, None, "ai.wizard.cancel")
        }
        DiagnosticsPage::Results { verified } => {
            if *verified {
                ui.heading(model.t("ai.diag.verified"));
            }
            if let Some(report) = &state.report {
                ui.horizontal_wrapped(|ui| {
                    if ui.button(model.t("ai.diag.copy")).clicked() {
                        ui.ctx().copy_text(report_text(model, report));
                    }
                    let repairs = report.repairs();
                    if !repairs.is_empty() && ui.button(model.t("ai.diag.select_safe")).clicked() {
                        state.selected = repairs;
                    }
                });
                egui::ScrollArea::vertical()
                    .max_height(320.0)
                    .show(ui, |ui| {
                        for finding in &report.findings {
                            let lines = finding_lines(model, finding);
                            ui.group(|ui| {
                                ui.strong(&lines[0]);
                                ui.label(&lines[1]);
                                ui.label(&lines[2]);
                                if let Some(repair) = finding.repair {
                                    let mut selected = state.selected.contains(&repair);
                                    if ui.checkbox(&mut selected, &lines[3]).changed() {
                                        state.selected.retain(|value| *value != repair);
                                        if selected {
                                            state.selected.push(repair);
                                        }
                                    }
                                } else {
                                    ui.label(&lines[3]);
                                }
                                ui.small(&lines[4]);
                            });
                        }
                    });
            }
            let next = if state.selected.is_empty() {
                "ai.diag.verify_again"
            } else {
                "ai.wizard.next"
            };
            (true, Some(next), "ai.wizard.close")
        }
        DiagnosticsPage::Review(plan) => {
            ui.heading(model.t("ai.wizard.review"));
            ui.label(model.t("ai.diag.review"));
            for repair in &plan.repairs {
                ui.label(model.t(repair.key()));
                let models = plan.model_order(*repair);
                if !models.is_empty() {
                    ui.monospace(models.join(", "));
                }
            }
            (true, Some("ai.wizard.apply"), "ai.wizard.cancel")
        }
    };
    if let Some(error) = state.error {
        let key = if error == SetupError::TimedOut {
            "ai.diag.probe_timeout"
        } else {
            "ai.diag.refresh"
        };
        ui.colored_label(ui.visuals().error_fg_color, model.t(key));
    }
    match controls(ui, model, back, next, cancel) {
        WizardAction::None => {}
        WizardAction::Cancel => return DialogAction::Close,
        WizardAction::Back => {
            state.error = None;
            state.page = match state.page {
                DiagnosticsPage::Review(_) => DiagnosticsPage::Results { verified: false },
                _ => DiagnosticsPage::Intro,
            }
        }
        WizardAction::Primary => match state.page {
            DiagnosticsPage::Intro => model.run_ai_diagnostics(state, false),
            DiagnosticsPage::Results { .. } if state.selected.is_empty() => {
                model.run_ai_diagnostics(state, true)
            }
            DiagnosticsPage::Results { .. } => model.review_ai_repairs(state),
            DiagnosticsPage::Review(_) => model.apply_ai_repairs(state),
            DiagnosticsPage::Running { .. } => {}
        },
    }
    DialogAction::None
}

fn finding_lines(model: &Model, finding: &Finding) -> [String; 5] {
    let scope = format!("ai.diag.{}", finding.check.name());
    let [a, b, c] = finding.evidence.map(|value| value.to_string());
    let advice = finding.repair.map_or_else(
        || {
            if finding.status == Status::Ok {
                model.t("ai.diag.no_repair")
            } else {
                model.t(&format!("{scope}.advice"))
            }
        },
        |repair| model.t(repair.key()),
    );
    [
        model.tf(
            "ai.diag.finding",
            &[
                ("check", &model.t(&scope)),
                ("status", &model.t(finding.status.key())),
            ],
        ),
        model.t(&format!("{scope}.summary")),
        model.tf(
            &format!("{scope}.evidence"),
            &[("a", &a), ("b", &b), ("c", &c)],
        ),
        advice,
        model.t(if finding.repair.is_some() {
            "ai.diag.confirm"
        } else {
            "ai.diag.manual"
        }),
    ]
}

fn report_text(model: &Model, report: &Diagnosis) -> String {
    let mut text = model.t("ai.diag.report");
    for finding in &report.findings {
        text.push_str("\n\n");
        text.push_str(&finding_lines(model, finding).join("\n"));
    }
    text
}
