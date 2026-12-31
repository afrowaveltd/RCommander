//! Native Workplace capability-routing and missing-tool workshop panel (KIT.2).

use crate::model::Model;
use crate::theme::Palette;
use egui::{RichText, ScrollArea};
use rc_runtime::capability_workshop::CapabilityTaskOperation;

enum Action {
    SetCapability(String),
    SetOperation(String),
    SetText(String),
    SetSource(String),
    SetTarget(String),
    SetPreferred(String),
    SetExcluded(String),
    SetMaxCost(String),
    ToggleLocalOnly,
    TogglePrivate,
    ToggleRemote,
    ToggleFallback,
    SetTransform(String),
    SetEnvironment(String),
    SetOwnership(String),
    SetDistribution(String),
    SetAcceptance(String),
    SetWorkshopId(String),
    ToggleConsent,
    TogglePublicAuthorized,
    Inventory,
    Route,
    Execute,
    Resolve,
    ProposeWorkshop,
    Workshop(CapabilityTaskOperation),
    RefreshRegistrations,
}

fn localized_reason(model: &Model, code: &str) -> String {
    let key = format!("capability.reason.{code}");
    let value = model.t(&key);
    if value == key {
        model.tf("capability.reason.generic", &[("code", code)])
    } else {
        value.to_string()
    }
}

fn readiness_label(model: &Model, code: &str) -> String {
    let key = format!("capability.{code}");
    let value = model.t(&key);
    if value == key {
        model.t("capability.unknown").to_string()
    } else {
        value.to_string()
    }
}

fn workshop_state_label(model: &Model, state: &str) -> String {
    let key = format!("capability.workshop_state.{state}");
    let value = model.t(&key);
    if value == key {
        model.t("capability.unknown").to_string()
    } else {
        value.to_string()
    }
}

fn status_code_key(status: &str) -> String {
    let mut out = String::new();
    for (index, ch) in status.chars().enumerate() {
        if ch.is_ascii_uppercase() {
            if index > 0 {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

fn status_label(model: &Model, status: &str) -> String {
    let key = format!("capability.status.{}", status_code_key(status));
    let value = model.t(&key);
    if value == key {
        model.t("capability.execute_failed").to_string()
    } else {
        value.to_string()
    }
}

fn check_label(model: &Model, name: &str) -> String {
    let key = format!("capability.check.{name}");
    let value = model.t(&key);
    if value == key {
        name.to_string()
    } else {
        value.to_string()
    }
}

fn distribution_label(model: &Model, code: &str) -> String {
    let key = format!("capability.distribution.{code}");
    let value = model.t(&key);
    if value == key {
        model.t("capability.unknown").to_string()
    } else {
        value.to_string()
    }
}

pub fn window(ctx: &egui::Context, model: &mut Model, palette: &Palette) {
    if !model.capability.open {
        return;
    }
    let mut actions: Vec<Action> = Vec::new();
    let mut open = model.capability.open;
    egui::Window::new(model.t("capability.title"))
        .open(&mut open)
        .resizable(true)
        .default_size([900.0, 640.0])
        .show(ctx, |ui| {
            let state = &model.capability;
            ui.horizontal_wrapped(|ui| {
                ui.label(model.t("capability.capability_id"));
                let mut value = state.capability_id.clone();
                if ui
                    .add(egui::TextEdit::singleline(&mut value).desired_width(260.0))
                    .changed()
                {
                    actions.push(Action::SetCapability(value));
                }
                ui.label(model.t("capability.action"));
                let mut action = state.action.clone();
                if ui
                    .add(egui::TextEdit::singleline(&mut action).desired_width(110.0))
                    .changed()
                {
                    actions.push(Action::SetOperation(action));
                }
                if ui.button(model.t("capability.inventory")).clicked() {
                    actions.push(Action::Inventory);
                }
                if ui.button(model.t("capability.resolve")).clicked() {
                    actions.push(Action::Resolve);
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(model.t("capability.source_lang"));
                let mut source = state.source_language.clone();
                if ui
                    .add(egui::TextEdit::singleline(&mut source).desired_width(56.0))
                    .changed()
                {
                    actions.push(Action::SetSource(source));
                }
                ui.label(model.t("capability.target_lang"));
                let mut target = state.target_language.clone();
                if ui
                    .add(egui::TextEdit::singleline(&mut target).desired_width(56.0))
                    .changed()
                {
                    actions.push(Action::SetTarget(target));
                }
                ui.label(model.t("capability.preferred"));
                let mut preferred = state.preferred_provider.clone();
                if ui
                    .add(egui::TextEdit::singleline(&mut preferred).desired_width(220.0))
                    .changed()
                {
                    actions.push(Action::SetPreferred(preferred));
                }
                ui.label(model.t("capability.excluded"));
                let mut excluded = state.excluded_providers.clone();
                if ui
                    .add(egui::TextEdit::singleline(&mut excluded).desired_width(200.0))
                    .changed()
                {
                    actions.push(Action::SetExcluded(excluded));
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(model.t("capability.text"));
                let mut text = state.text.clone();
                if ui
                    .add(
                        egui::TextEdit::multiline(&mut text)
                            .desired_rows(2)
                            .desired_width(620.0),
                    )
                    .changed()
                {
                    actions.push(Action::SetText(text));
                }
            });
            ui.horizontal_wrapped(|ui| {
                let mut local_only = state.local_only;
                if ui
                    .checkbox(&mut local_only, model.t("capability.local_only"))
                    .changed()
                {
                    actions.push(Action::ToggleLocalOnly);
                }
                let mut private = state.private_input;
                if ui
                    .checkbox(&mut private, model.t("capability.private_input"))
                    .changed()
                {
                    actions.push(Action::TogglePrivate);
                }
                let mut remote = state.allow_remote;
                if ui
                    .checkbox(&mut remote, model.t("capability.allow_remote"))
                    .changed()
                {
                    actions.push(Action::ToggleRemote);
                }
                let mut fallback = state.allow_fallback;
                if ui
                    .checkbox(&mut fallback, model.t("capability.allow_fallback"))
                    .changed()
                {
                    actions.push(Action::ToggleFallback);
                }
                ui.label(model.t("capability.max_cost"));
                let mut max_cost = state.max_cost_micros.clone();
                if ui
                    .add(egui::TextEdit::singleline(&mut max_cost).desired_width(90.0))
                    .changed()
                {
                    actions.push(Action::SetMaxCost(max_cost));
                }
            });
            ui.horizontal_wrapped(|ui| {
                if ui.button(model.t("capability.route")).clicked() {
                    actions.push(Action::Route);
                }
                if ui.button(model.t("capability.execute")).clicked() {
                    actions.push(Action::Execute);
                }
                ui.label(model.t("capability.content_data_only"));
                ui.label(model.t("capability.inference_none"));
            });
            if let Some(notice) = &state.notice {
                ui.separator();
                if let Some(code) = notice.strip_prefix("error:") {
                    ui.label(
                        RichText::new(model.tf("capability.error", &[("code", code)]))
                            .color(palette.warning),
                    );
                } else if let Some(operation) = notice.strip_prefix("ok:") {
                    ui.label(model.tf("capability.notice.ok", &[("operation", operation)]));
                }
            }
            ui.separator();
            ScrollArea::vertical()
                .id_salt("capability_panel_scroll")
                .max_height(420.0)
                .show(ui, |ui| {
                    if let Some(execution) = &state.execution {
                        ui.label(
                            RichText::new(format!(
                                "{}: {} — {}",
                                model.t("capability.result"),
                                status_label(model, &format!("{:?}", execution.status)),
                                execution.provider_id.as_deref().unwrap_or("-")
                            ))
                            .strong(),
                        );
                        if execution.requires_disclosure_approval {
                            ui.label(model.t("capability.safe_refusal"));
                        }
                        if let Some(output) = &execution.output
                            && let Some(text) =
                                output.get("text").and_then(serde_json::Value::as_str)
                        {
                            ui.label(text);
                        }
                        if let Some(error) = &execution.error_code {
                            ui.label(model.tf("capability.error", &[("code", error)]));
                        }
                    } else if let Some(decision) = &state.decision {
                        ui.label(RichText::new(model.t("capability.result")).strong());
                        for code in &decision.explanation_codes {
                            ui.label(format!(
                                "{}: {}",
                                model.t("capability.route"),
                                localized_reason(model, code)
                            ));
                        }
                        for candidate in &decision.eligible {
                            ui.label(format!(
                                "{} | {} | {} | {}",
                                candidate.provider_id,
                                readiness_label(model, candidate.readiness.code()),
                                if candidate.effective_locality
                                    == rc_core::capabilities::Locality::Local
                                {
                                    model.t("capability.local")
                                } else {
                                    model.t("capability.remote")
                                },
                                candidate.translation_mode.as_deref().unwrap_or("-")
                            ));
                        }
                        if !decision.alternatives.is_empty() {
                            ui.label(model.tf(
                                "capability.reason.alternatives",
                                &[("providers", &decision.alternatives.join(", "))],
                            ));
                        }
                    }
                    if let Some(resolution) = &state.resolution {
                        ui.separator();
                        ui.label(
                            RichText::new(format!(
                                "{}: {}",
                                model.t("capability.missing"),
                                localized_reason(model, &resolution.status)
                            ))
                            .strong(),
                        );
                        if !resolution.existing_provider_ids.is_empty() {
                            ui.label(model.tf(
                                "capability.reason.alternatives",
                                &[("providers", &resolution.existing_provider_ids.join(", "))],
                            ));
                        }
                        if let Some(proposal) = &resolution.acquisition_proposal {
                            ui.label(
                                RichText::new(model.t("capability.acquisition_offer")).strong(),
                            );
                            ui.label(format!(
                                "{} {} — {} — {} — {} ({})",
                                proposal.application,
                                proposal.version,
                                proposal.author,
                                proposal.license,
                                proposal.project_url,
                                proposal.platform
                            ));
                            ui.label(&proposal.configuration_changes);
                            ui.label(&proposal.verification_procedure);
                            ui.label(model.t("capability.no_tool_auto"));
                        }
                        if resolution.workshop_recommended {
                            ui.label(model.t("capability.workshop_recommended"));
                        }
                    }
                    if !state.providers.is_empty() {
                        ui.separator();
                        ui.label(RichText::new(model.t("capability.provider_inventory")).strong());
                        for provider in &state.providers {
                            ui.label(format!(
                                "{} | {} | {} | {} | {}",
                                provider.provider_id,
                                provider.capability_id,
                                readiness_label(model, provider.readiness.code()),
                                provider.provenance.author,
                                provider.provenance.license
                            ));
                        }
                    }
                    ui.separator();
                    ui.label(RichText::new(model.t("capability.workshop")).strong());
                    ui.label(model.t("capability.no_tool_auto"));
                    ui.horizontal_wrapped(|ui| {
                        ui.label(model.t("capability.transform"));
                        let mut transform = state.transform.clone();
                        if ui
                            .add(egui::TextEdit::singleline(&mut transform).desired_width(130.0))
                            .changed()
                        {
                            actions.push(Action::SetTransform(transform));
                        }
                        ui.label(model.t("capability.environment"));
                        let mut environment = state.environment.clone();
                        if ui
                            .add(egui::TextEdit::singleline(&mut environment).desired_width(160.0))
                            .changed()
                        {
                            actions.push(Action::SetEnvironment(environment));
                        }
                        ui.label(model.t("capability.ownership"));
                        let mut ownership = state.ownership.clone();
                        if ui
                            .add(egui::TextEdit::singleline(&mut ownership).desired_width(90.0))
                            .changed()
                        {
                            actions.push(Action::SetOwnership(ownership));
                        }
                        ui.label(model.t("capability.distribution"));
                        let mut distribution = state.distribution.clone();
                        if ui
                            .add(egui::TextEdit::singleline(&mut distribution).desired_width(80.0))
                            .changed()
                        {
                            actions.push(Action::SetDistribution(distribution));
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.label(model.t("capability.acceptance"));
                        let mut acceptance = state.acceptance_criteria.clone();
                        if ui
                            .add(egui::TextEdit::singleline(&mut acceptance).desired_width(300.0))
                            .changed()
                        {
                            actions.push(Action::SetAcceptance(acceptance));
                        }
                        ui.label("Workshop");
                        let mut workshop_id = state.workshop_id.clone();
                        if ui
                            .add(egui::TextEdit::singleline(&mut workshop_id).desired_width(160.0))
                            .changed()
                        {
                            actions.push(Action::SetWorkshopId(workshop_id));
                        }
                        let mut consent = state.consent_accepted;
                        if ui
                            .checkbox(&mut consent, model.t("capability.consent"))
                            .changed()
                        {
                            actions.push(Action::ToggleConsent);
                        }
                        let mut public_auth = state.public_authorized;
                        if ui
                            .checkbox(&mut public_auth, model.t("capability.allow_remote"))
                            .changed()
                        {
                            actions.push(Action::TogglePublicAuthorized);
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        if ui.button(model.t("capability.workshop_propose")).clicked() {
                            actions.push(Action::ProposeWorkshop);
                        }
                        for (label, operation) in [
                            (
                                "capability.workshop_consent",
                                CapabilityTaskOperation::WorkshopConsent,
                            ),
                            (
                                "capability.workshop_artifact",
                                CapabilityTaskOperation::WorkshopArtifact,
                            ),
                            (
                                "capability.workshop_verify",
                                CapabilityTaskOperation::WorkshopVerify,
                            ),
                            (
                                "capability.workshop_approve",
                                CapabilityTaskOperation::WorkshopApprove,
                            ),
                            (
                                "capability.workshop_reject",
                                CapabilityTaskOperation::WorkshopReject,
                            ),
                            (
                                "capability.workshop_disable",
                                CapabilityTaskOperation::WorkshopDisable,
                            ),
                            (
                                "capability.workshop_remove",
                                CapabilityTaskOperation::WorkshopRemove,
                            ),
                            (
                                "capability.workshop_list",
                                CapabilityTaskOperation::WorkshopList,
                            ),
                        ] {
                            if ui.small_button(model.t(label)).clicked() {
                                actions.push(Action::Workshop(operation));
                            }
                        }
                        if ui
                            .small_button(model.t("capability.registrations"))
                            .clicked()
                        {
                            actions.push(Action::RefreshRegistrations);
                        }
                    });
                    if let Some(workshop) = &state.workshop {
                        ui.label(format!(
                            "{}: {} | {} | {}",
                            workshop.id,
                            workshop_state_label(model, &workshop.state),
                            workshop.capability_id,
                            distribution_label(model, workshop.distribution_scope.code())
                        ));
                        if let Some(verification) = &workshop.verification {
                            for check in &verification.checks {
                                ui.label(format!(
                                    "{}: {} ({})",
                                    check_label(model, &check.name),
                                    if check.passed {
                                        model.t("capability.ready")
                                    } else {
                                        model.t("capability.execute_failed")
                                    },
                                    check.code
                                ));
                            }
                        }
                    }
                    for workshop in &state.workshops {
                        ui.label(format!(
                            "{} | {} | {}",
                            workshop.id,
                            workshop.capability_id,
                            workshop_state_label(model, &workshop.state)
                        ));
                    }
                    for registration in &state.registrations {
                        ui.label(format!(
                            "{} | {} | {} | {}",
                            registration.id,
                            registration.capability_id,
                            workshop_state_label(model, &registration.lifecycle_state),
                            distribution_label(model, registration.distribution_scope.code())
                        ));
                    }
                });
        });
    model.capability.open = open;
    for action in actions {
        match action {
            Action::SetCapability(value) => model.capability.capability_id = value,
            Action::SetOperation(value) => model.capability.action = value,
            Action::SetText(value) => model.capability.text = value,
            Action::SetSource(value) => model.capability.source_language = value,
            Action::SetTarget(value) => model.capability.target_language = value,
            Action::SetPreferred(value) => model.capability.preferred_provider = value,
            Action::SetExcluded(value) => model.capability.excluded_providers = value,
            Action::SetMaxCost(value) => model.capability.max_cost_micros = value,
            Action::ToggleLocalOnly => model.capability.local_only = !model.capability.local_only,
            Action::TogglePrivate => {
                model.capability.private_input = !model.capability.private_input
            }
            Action::ToggleRemote => model.capability.allow_remote = !model.capability.allow_remote,
            Action::ToggleFallback => {
                model.capability.allow_fallback = !model.capability.allow_fallback
            }
            Action::SetTransform(value) => model.capability.transform = value,
            Action::SetEnvironment(value) => model.capability.environment = value,
            Action::SetOwnership(value) => model.capability.ownership = value,
            Action::SetDistribution(value) => model.capability.distribution = value,
            Action::SetAcceptance(value) => model.capability.acceptance_criteria = value,
            Action::SetWorkshopId(value) => model.capability.workshop_id = value,
            Action::ToggleConsent => {
                model.capability.consent_accepted = !model.capability.consent_accepted
            }
            Action::TogglePublicAuthorized => {
                model.capability.public_authorized = !model.capability.public_authorized
            }
            Action::Inventory => model.capability_providers(),
            Action::Route => model.capability_route(),
            Action::Execute => model.capability_execute(),
            Action::Resolve => model.capability_resolve_missing(),
            Action::ProposeWorkshop => model.capability_propose_workshop(),
            Action::Workshop(operation) => {
                model.capability_workshop_operation(operation);
                if matches!(
                    operation,
                    CapabilityTaskOperation::WorkshopApprove
                        | CapabilityTaskOperation::WorkshopDisable
                        | CapabilityTaskOperation::WorkshopRemove
                ) {
                    model.capability_refresh_registrations();
                }
            }
            Action::RefreshRegistrations => model.capability_refresh_registrations(),
        }
    }
}
