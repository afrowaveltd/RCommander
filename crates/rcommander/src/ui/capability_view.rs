//! Native Workplace capability-routing and missing-tool workshop panel (KIT.2).

use crate::model::Model;
use crate::theme::Palette;
use egui::{RichText, ScrollArea};
use rc_runtime::capability_workshop::{CapabilityTaskOperation, workshop_scope_digest};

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
    SelectWorkshop(String),
    SelectRegistration(String),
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

fn discovery_source_label(model: &Model, source: &str) -> String {
    let key = format!("capability.discovery.source.{source}");
    let value = model.t(&key);
    if value == key {
        source.to_string()
    } else {
        value.to_string()
    }
}

fn discovery_outcome_label(model: &Model, outcome: &str) -> String {
    let key = format!("capability.discovery.outcome.{outcome}");
    let value = model.t(&key);
    if value == key {
        outcome.to_string()
    } else {
        value.to_string()
    }
}

fn check_code_label(model: &Model, code: &str) -> String {
    let key = format!("capability.check_code.{code}");
    let value = model.t(&key);
    if value == key {
        code.to_string()
    } else {
        value.to_string()
    }
}

fn translation_status_label(model: &Model, status: &str) -> String {
    let key = format!("capability.translation_status.{status}");
    let value = model.t(&key);
    if value == key {
        status.to_string()
    } else {
        value.to_string()
    }
}

fn error_label(model: &Model, code: &str) -> String {
    let key = format!("capability.error.{code}");
    let value = model.t(&key);
    if value == key {
        model.tf("capability.error", &[("code", code)])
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
                    .add(egui::TextEdit::singleline(&mut max_cost).desired_width(120.0))
                    .changed()
                {
                    actions.push(Action::SetMaxCost(max_cost));
                }
                ui.label(model.t("capability.max_cost_help"));
            });
            if state.budget_invalid {
                ui.label(
                    RichText::new(model.t("capability.budget_invalid")).color(palette.warning),
                );
            }
            ui.label(model.t("capability.allow_remote_help"));
            ui.label(model.t("capability.public_authorized_help"));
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
                    ui.label(RichText::new(error_label(model, code)).color(palette.warning));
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
                        if let Some(output) = &execution.output {
                            if let Some(text) =
                                output.get("text").and_then(serde_json::Value::as_str)
                            {
                                ui.label(text);
                            }
                            if let Some(status) = output
                                .get("translation_status")
                                .and_then(serde_json::Value::as_str)
                            {
                                ui.label(format!(
                                    "{}: {}",
                                    model.t("capability.translation_status"),
                                    translation_status_label(model, status)
                                ));
                            }
                        }
                        if let Some(error) = &execution.error_code {
                            ui.label(error_label(model, error));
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
                        if !resolution.candidate_native_ids.is_empty() {
                            ui.label(model.tf(
                                "capability.native_candidates",
                                &[("matches", &resolution.candidate_native_ids.join(", "))],
                            ));
                        }
                        if !resolution.keyword_only_native_ids.is_empty() {
                            ui.label(
                                RichText::new(model.tf(
                                    "capability.keyword_matches_unverified",
                                    &[("matches", &resolution.keyword_only_native_ids.join(", "))],
                                ))
                                .color(palette.warning),
                            );
                        }
                        if !resolution.unchecked_sources.is_empty() {
                            ui.label(model.tf(
                                "capability.unchecked_sources",
                                &[("sources", &resolution.unchecked_sources.join(", "))],
                            ));
                        }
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
                        for code in &resolution.explanation_codes {
                            ui.label(localized_reason(model, code));
                        }
                        if !resolution.discovery_steps.is_empty() {
                            ui.label(RichText::new(model.t("capability.discovery.title")).strong());
                        }
                        for step in &resolution.discovery_steps {
                            let mut line = format!(
                                "{}: {}",
                                discovery_source_label(model, &step.source),
                                discovery_outcome_label(model, &step.outcome)
                            );
                            if !step.matches.is_empty() {
                                line.push_str(&format!(" ({})", step.matches.join(", ")));
                            }
                            ui.label(line);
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
                    ui.label(RichText::new(model.t("capability.reviewed_scope_title")).strong());
                    if let Some(workshop) = &state.workshop {
                        ui.label(format!(
                            "{} — {} — {} — {}",
                            workshop.id,
                            workshop.capability_id,
                            workshop.transform,
                            model.tf(
                                "capability.reviewed_scope_digest",
                                &[(
                                    "digest",
                                    &workshop_scope_digest(workshop)
                                        .chars()
                                        .take(16)
                                        .collect::<String>()
                                )]
                            )
                        ));
                        ui.label(model.tf(
                            "capability.reviewed_scope_stored",
                            &[
                                (
                                    "distribution",
                                    &distribution_label(model, workshop.distribution_scope.code()),
                                ),
                                ("ownership", &workshop.ownership),
                                ("environment", &workshop.environment),
                            ],
                        ));
                        ui.label(model.tf(
                            "capability.reviewed_scope_criteria",
                            &[("criteria", &workshop.acceptance_criteria.join(" | "))],
                        ));
                        ui.label(model.tf(
                            "capability.reviewed_scope_state",
                            &[("state", &workshop_state_label(model, &workshop.state))],
                        ));
                    } else {
                        ui.label(model.t("capability.reviewed_scope_none"));
                    }
                    ui.separator();
                    ui.label(RichText::new(model.t("capability.workshop")).strong());
                    ui.label(model.t("capability.draft_fields_note"));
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
                        ui.label(model.t("capability.workshop_id"));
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
                        let reviewed_public = state.workshop.as_ref().is_some_and(|workshop| {
                            workshop.id == state.workshop_id
                                && workshop.distribution_scope.code() == "public"
                        });
                        if reviewed_public {
                            let mut public_auth = state.public_authorized;
                            if ui
                                .checkbox(&mut public_auth, model.t("capability.public_authorized"))
                                .changed()
                            {
                                actions.push(Action::TogglePublicAuthorized);
                            }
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
                                    check_code_label(model, &check.code)
                                ));
                            }
                            if verification.manual_review_required {
                                ui.label(
                                    RichText::new(model.t("capability.manual_review_required"))
                                        .color(palette.warning),
                                );
                                for criterion in &verification.manual_review_criteria {
                                    ui.label(criterion);
                                }
                            }
                        }
                    }
                    if !state.workshops.is_empty() {
                        ui.label(RichText::new(model.t("capability.workshops")).strong());
                    }
                    for workshop in &state.workshops {
                        let selected = workshop.id == state.workshop_id;
                        let label = format!(
                            "{} | {} | {}",
                            workshop.id,
                            workshop.capability_id,
                            workshop_state_label(model, &workshop.state)
                        );
                        if ui.selectable_label(selected, label).clicked() {
                            actions.push(Action::SelectWorkshop(workshop.id.clone()));
                        }
                    }
                    if !state.registrations.is_empty() {
                        ui.label(RichText::new(model.t("capability.registrations")).strong());
                    }
                    for registration in &state.registrations {
                        let selected = registration.id == state.registration_id;
                        let label = format!(
                            "{} | {} | {} | {}",
                            registration.id,
                            registration.capability_id,
                            workshop_state_label(model, &registration.lifecycle_state),
                            distribution_label(model, registration.distribution_scope.code())
                        );
                        if ui.selectable_label(selected, label).clicked() {
                            actions.push(Action::SelectRegistration(registration.id.clone()));
                        }
                    }
                });
        });
    model.capability.open = open;
    for action in actions {
        dispatch_action(model, action);
    }
}

fn dispatch_action(model: &mut Model, action: Action) {
    match action {
        Action::SetCapability(value) => {
            model.capability.capability_id = value;
            model.capability_clear_stale_results();
        }
        Action::SetOperation(value) => {
            model.capability.action = value;
            model.capability_clear_stale_results();
        }
        Action::SetText(value) => {
            model.capability.text = value;
            model.capability_clear_stale_results();
        }
        Action::SetSource(value) => {
            model.capability.source_language = value;
            model.capability_clear_stale_results();
        }
        Action::SetTarget(value) => {
            model.capability.target_language = value;
            model.capability_clear_stale_results();
        }
        Action::SetPreferred(value) => {
            model.capability.preferred_provider = value;
            model.capability_clear_stale_results();
        }
        Action::SetExcluded(value) => {
            model.capability.excluded_providers = value;
            model.capability_clear_stale_results();
        }
        Action::SetMaxCost(value) => {
            model.capability.max_cost_micros = value;
            model.capability.budget_invalid = false;
            model.capability_clear_stale_results();
        }
        Action::ToggleLocalOnly => {
            model.capability.local_only = !model.capability.local_only;
            model.capability_clear_stale_results();
        }
        Action::TogglePrivate => {
            model.capability.private_input = !model.capability.private_input;
            model.capability_clear_stale_results();
        }
        Action::ToggleRemote => {
            model.capability.allow_remote = !model.capability.allow_remote;
            model.capability_clear_stale_results();
        }
        Action::ToggleFallback => {
            model.capability.allow_fallback = !model.capability.allow_fallback;
            model.capability_clear_stale_results();
        }
        Action::SetTransform(value) => {
            model.capability.transform = value;
            model.capability_scope_changed();
        }
        Action::SetEnvironment(value) => {
            model.capability.environment = value;
            model.capability_scope_changed();
        }
        Action::SetOwnership(value) => {
            model.capability.ownership = value;
            model.capability_scope_changed();
        }
        Action::SetDistribution(value) => {
            model.capability.distribution = value;
            model.capability_scope_changed();
        }
        Action::SetAcceptance(value) => {
            model.capability.acceptance_criteria = value;
            model.capability_scope_changed();
        }
        Action::SetWorkshopId(value) => {
            let changed = model.capability.workshop_id != value;
            model.capability.workshop_id = value;
            if changed {
                model.capability.workshop = None;
                model.capability.consent_accepted = false;
                model.capability.public_authorized = false;
            }
        }
        Action::ToggleConsent => {
            model.capability.consent_accepted = !model.capability.consent_accepted;
        }
        Action::TogglePublicAuthorized => {
            model.capability.public_authorized = !model.capability.public_authorized;
        }
        Action::Inventory => model.capability_providers(),
        Action::Route => model.capability_route(),
        Action::Execute => model.capability_execute(),
        Action::Resolve => model.capability_resolve_missing(),
        Action::ProposeWorkshop => model.capability_propose_workshop(),
        Action::Workshop(operation) => {
            if operation == CapabilityTaskOperation::WorkshopConsent {
                model.capability_consent_workshop();
            } else {
                model.capability_workshop_operation(operation);
            }
            if matches!(
                operation,
                CapabilityTaskOperation::WorkshopApprove
                    | CapabilityTaskOperation::WorkshopDisable
                    | CapabilityTaskOperation::WorkshopRemove
            ) {
                model.capability_refresh_registrations();
            }
        }
        Action::SelectWorkshop(id) => model.capability_select_workshop(&id),
        Action::SelectRegistration(id) => model.capability_select_registration(&id),
        Action::RefreshRegistrations => model.capability_refresh_registrations(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Model;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_runtime::durable_tasks::SqliteTaskStore;
    use rc_runtime::session_store::{SESSION_DATABASE_FILE, profile_identity};

    fn fixture() -> (tempfile::TempDir, Model) {
        let dir = tempfile::tempdir().unwrap();
        let locale_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
        let mut model = Model::boot(
            Settings::default(),
            Box::new(crate::i18n::TranslatorStrings::discover(&locale_dir, "en")),
            Location::local(dir.path()),
            Location::local(dir.path()),
        );
        model.config_dir_override = Some(dir.path().to_path_buf());
        let store = SqliteTaskStore::open_for_profile(
            dir.path().join(SESSION_DATABASE_FILE),
            &profile_identity(dir.path()),
        )
        .unwrap();
        model.durable_task_store = Some(store);
        (dir, model)
    }

    #[test]
    fn capability_panel_actions_route_consent_budget_and_stale_results() {
        let (_dir, mut model) = fixture();
        model.capability.capability_id = "workshop.ui_reverse".into();
        model.capability.transform = "reverse_words".into();
        model.capability.acceptance_criteria = "Reverse words in the input".into();
        dispatch_action(&mut model, Action::ProposeWorkshop);
        assert_eq!(
            model.capability.notice.as_deref(),
            Some("ok:workshop_propose")
        );
        let workshop_id = model.capability.workshop_id.clone();
        dispatch_action(&mut model, Action::SelectWorkshop(workshop_id));
        assert_eq!(
            model.capability.workshop.as_ref().map(|w| w.state.as_str()),
            Some("proposed")
        );
        assert!(!model.capability.consent_accepted);
        dispatch_action(&mut model, Action::ToggleConsent);
        assert!(model.capability.consent_accepted);
        // This is the actual UI dispatcher path that previously sent WorkshopConsent without a
        // consent payload.
        dispatch_action(
            &mut model,
            Action::Workshop(CapabilityTaskOperation::WorkshopConsent),
        );
        assert_eq!(
            model.capability.workshop.as_ref().map(|w| w.state.as_str()),
            Some("in_progress"),
            "notice={:?}",
            model.capability.notice
        );

        model.capability.capability_id = "translate_text_from_to".into();
        model.capability.text = "Save".into();
        model.capability.source_language = "en".into();
        model.capability.target_language = "cs".into();
        dispatch_action(&mut model, Action::SetMaxCost("-5".into()));
        dispatch_action(&mut model, Action::Route);
        assert!(model.capability.budget_invalid);
        assert_eq!(
            model.capability.notice.as_deref(),
            Some("error:capability_budget_invalid")
        );
        assert!(model.capability.decision.is_none());
        dispatch_action(&mut model, Action::SetMaxCost("0".into()));
        dispatch_action(&mut model, Action::Route);
        assert!(!model.capability.budget_invalid);
        assert!(model.capability.decision.is_some());
        dispatch_action(&mut model, Action::Execute);
        assert!(model.capability.execution.is_some());
        dispatch_action(&mut model, Action::Route);
        assert!(
            model.capability.execution.is_none(),
            "fresh route must not be obscured by stale execution"
        );
        assert!(model.capability.decision.is_some());
        dispatch_action(&mut model, Action::SetText("Cancel".into()));
        assert!(model.capability.decision.is_none());
        assert!(model.capability.execution.is_none());
    }
}
