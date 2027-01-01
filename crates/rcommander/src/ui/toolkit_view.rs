//! Native Workplace toolkit panel (KIT.1).
//!
//! This view only presents toolkit state and sends typed owner actions to the shared
//! `ToolkitService` through `Model`. It never executes a selected tool, edits permissions or
//! changes project files; all execution still goes through the existing broker and policy path.

use crate::model::Model;
use crate::theme::Palette;
use egui::{RichText, ScrollArea};
use rc_runtime::toolkits::{ToolkitMissing, ToolkitRecommendationView};

enum Action {
    SetProject(String),
    SetActivity(String),
    SetText(String),
    SetInput(String),
    SetQuery(String),
    SetPreset(String),
    SetMaxBatch(String),
    Inspect,
    Prepare,
    Add,
    Return(String),
    Pin(String),
    Unpin(String),
    Reset,
    Recommend,
    Accept(String, String),
    Reject(String),
    Search,
    Describe(String),
    Inventory,
    Metrics,
    SavePreset,
    ApplyPreset(String),
    DeletePreset(String),
    Use(String),
    Explain,
    Replace,
}

fn availability_color(available: bool, palette: &Palette) -> egui::Color32 {
    if available {
        palette.foreground
    } else {
        palette.warning
    }
}

pub fn window(ctx: &egui::Context, model: &mut Model, palette: &Palette) {
    if !model.toolkit.open {
        return;
    }
    let mut actions: Vec<Action> = Vec::new();
    let mut open = model.toolkit.open;
    egui::Window::new(model.t("toolkit.title"))
        .open(&mut open)
        .resizable(true)
        .default_size([920.0, 680.0])
        .show(ctx, |ui| {
            let state = &model.toolkit;
            ui.horizontal_wrapped(|ui| {
                ui.label(model.t("toolkit.project"));
                let mut project = state.project_path.clone();
                if ui
                    .add(egui::TextEdit::singleline(&mut project).desired_width(260.0))
                    .changed()
                {
                    actions.push(Action::SetProject(project));
                }
                ui.label(model.t("toolkit.activity"));
                let mut activity = state.activity_id.clone();
                if ui
                    .add(egui::TextEdit::singleline(&mut activity).desired_width(140.0))
                    .changed()
                {
                    actions.push(Action::SetActivity(activity));
                }
                if ui.button(model.t("toolkit.inspect")).clicked() {
                    actions.push(Action::Inspect);
                }
                if ui.button(model.t("toolkit.inventory")).clicked() {
                    actions.push(Action::Inventory);
                }
                if ui.button(model.t("toolkit.metrics")).clicked() {
                    actions.push(Action::Metrics);
                }
            });
            ui.horizontal_wrapped(|ui| {
                let mut text = state.request_text.clone();
                ui.label(model.t("toolkit.request_text"));
                if ui
                    .add(egui::TextEdit::singleline(&mut text).desired_width(360.0))
                    .changed()
                {
                    actions.push(Action::SetText(text));
                }
                if ui.button(model.t("toolkit.prepare")).clicked() {
                    actions.push(Action::Prepare);
                }
                if ui.button(model.t("toolkit.replace")).clicked() {
                    actions.push(Action::Replace);
                }
                if ui.button(model.t("toolkit.recommend")).clicked() {
                    actions.push(Action::Recommend);
                }
                let mut max_batch = state.max_batch.clone();
                ui.label(model.t("toolkit.max_batch"));
                if ui
                    .add(egui::TextEdit::singleline(&mut max_batch).desired_width(36.0))
                    .changed()
                {
                    actions.push(Action::SetMaxBatch(max_batch));
                }
            });
            ui.horizontal_wrapped(|ui| {
                let mut tool = state.tool_input.clone();
                ui.label(model.t("toolkit.tool_input"));
                if ui
                    .add(egui::TextEdit::singleline(&mut tool).desired_width(280.0))
                    .changed()
                {
                    actions.push(Action::SetInput(tool));
                }
                if ui.button(model.t("toolkit.add")).clicked() {
                    actions.push(Action::Add);
                }
                if ui.button(model.t("toolkit.pin")).clicked() {
                    actions.push(Action::Pin(state.tool_input.trim().to_string()));
                }
                if ui.button(model.t("toolkit.unpin")).clicked() {
                    actions.push(Action::Unpin(state.tool_input.trim().to_string()));
                }
                if ui.button(model.t("toolkit.return")).clicked() {
                    actions.push(Action::Return(state.tool_input.trim().to_string()));
                }
                if ui.button(model.t("toolkit.reset")).clicked() {
                    actions.push(Action::Reset);
                }
                if ui.button(model.t("toolkit.explain")).clicked() {
                    actions.push(Action::Explain);
                }
            });
            ui.horizontal_wrapped(|ui| {
                let mut query = state.query.clone();
                ui.label(model.t("toolkit.query"));
                if ui
                    .add(egui::TextEdit::singleline(&mut query).desired_width(240.0))
                    .changed()
                {
                    actions.push(Action::SetQuery(query));
                }
                if ui.button(model.t("toolkit.search")).clicked() {
                    actions.push(Action::Search);
                }
                if let Some(notice) = &state.notice {
                    ui.label(RichText::new(notice_line(model, notice)).color(palette.warning));
                }
            });
            ui.separator();
            if let Some(view) = &state.view {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "{}: {} | {}: {} | {}: {}",
                            model.t("toolkit.activity"),
                            view.activity_id,
                            model.t("toolkit.revision"),
                            view.activity_revision,
                            model.t("toolkit.record_revision"),
                            view.record_revision
                        ))
                        .strong(),
                    );
                    ui.label(format!(
                        "{}: {} / {} (~{} tokens / ~{} tokens)",
                        model.t("toolkit.context"),
                        view.context.compact_view_bytes,
                        view.context.full_catalogue_schema_bytes,
                        view.context.toolkit_estimated_tokens,
                        view.context.full_catalogue_estimated_tokens
                    ));
                });
                ScrollArea::vertical()
                    .id_salt("toolkit_panel_scroll")
                    .max_height(220.0)
                    .show(ui, |ui| {
                        if view.effective_tools.is_empty() {
                            ui.label(model.t("toolkit.empty"));
                        }
                        for tool in &view.effective_tools {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(&tool.id)
                                        .strong()
                                        .color(availability_color(tool.usable, palette)),
                                );
                                ui.label(availability_line(
                                    model,
                                    tool.availability.code(),
                                    &tool.availability_reason,
                                    &tool.required_permissions,
                                ));
                                ui.label(format!(
                                    "{} | {} | {}",
                                    tool.memberships.join("+"),
                                    tool.danger,
                                    tool.families.join(",")
                                ));
                                if !tool.required_permissions.is_empty() {
                                    ui.label(format!(
                                        "{}: {}",
                                        model.t("toolkit.requires_permission"),
                                        tool.required_permissions.join(",")
                                    ));
                                }
                                if ui.small_button(model.t("toolkit.use")).clicked() {
                                    actions.push(Action::Use(tool.id.clone()));
                                }
                                if ui.small_button(model.t("toolkit.describe")).clicked() {
                                    actions.push(Action::Describe(tool.id.clone()));
                                }
                                if tool.pinned {
                                    if ui.small_button(model.t("toolkit.unpin")).clicked() {
                                        actions.push(Action::Unpin(tool.id.clone()));
                                    }
                                } else if ui.small_button(model.t("toolkit.pin")).clicked() {
                                    actions.push(Action::Pin(tool.id.clone()));
                                }
                                if ui.small_button(model.t("toolkit.return")).clicked() {
                                    actions.push(Action::Return(tool.id.clone()));
                                }
                            });
                        }
                    });
                if !state.missing.is_empty() {
                    ui.label(RichText::new(model.t("toolkit.missing")).strong());
                    for row in &state.missing {
                        ui.label(missing_line(model, row));
                    }
                }
                if !state.unauthorized.is_empty() {
                    ui.label(RichText::new(model.t("toolkit.unauthorized")).strong());
                    for row in &state.unauthorized {
                        ui.label(missing_line(model, row));
                    }
                }
                if !view.pruned_tools.is_empty() {
                    ui.label(format!(
                        "{}: {}",
                        model.t("toolkit.pruned"),
                        view.pruned_tools.join(", ")
                    ));
                }
            } else {
                ui.label(model.t("toolkit.empty"));
            }
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                let mut preset = state.preset_name.clone();
                ui.label(model.t("toolkit.preset_name"));
                if ui
                    .add(egui::TextEdit::singleline(&mut preset).desired_width(160.0))
                    .changed()
                {
                    actions.push(Action::SetPreset(preset));
                }
                if ui.button(model.t("toolkit.save_preset")).clicked() {
                    actions.push(Action::SavePreset);
                }
            });
            for preset in &state.presets {
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!("{}: {}", preset.name, preset.tool_ids.join(", ")));
                    if ui.small_button(model.t("toolkit.apply_preset")).clicked() {
                        actions.push(Action::ApplyPreset(preset.name.clone()));
                    }
                    if ui.small_button(model.t("toolkit.delete_preset")).clicked() {
                        actions.push(Action::DeletePreset(preset.name.clone()));
                    }
                });
            }
            if let Some(rec) = &state.recommendation {
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "{}: {} ({})",
                            model.t("toolkit.recommendation"),
                            recommendation_state_line(model, &rec.state),
                            recommendation_reason_line(model, rec)
                        ))
                        .strong(),
                    );
                });
                for tool in &rec.tools {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!(
                            "{} | {} | {} {}",
                            tool.tool_id,
                            availability_line(
                                model,
                                tool.availability.code(),
                                &tool.availability_reason,
                                &tool.required_permissions,
                            ),
                            tool.schema_bytes,
                            model.t("toolkit.bytes")
                        ));
                        if rec.state == "offered" {
                            if ui.small_button(model.t("toolkit.accept")).clicked() {
                                actions.push(Action::Accept(rec.id.clone(), tool.tool_id.clone()));
                            }
                            if ui.small_button(model.t("toolkit.reject")).clicked() {
                                actions.push(Action::Reject(rec.id.clone()));
                            }
                        }
                    });
                }
            }
            if !state.matches.is_empty() {
                ui.separator();
                ui.label(RichText::new(model.t("toolkit.matches")).strong());
                for row in &state.matches {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!(
                            "{} | {} | {} | {}",
                            row.id,
                            availability_line(
                                model,
                                row.availability.code(),
                                &row.availability_reason,
                                &row.required_permissions,
                            ),
                            row.source.code(),
                            localized_reason_code(model, &row.availability_reason)
                        ));
                        if ui.small_button(model.t("toolkit.describe")).clicked() {
                            actions.push(Action::Describe(row.id.clone()));
                        }
                    });
                }
            }
            if let Some(description) = &state.description {
                ui.separator();
                ui.label(RichText::new(&description.id).strong());
                ui.label(&description.summary);
                ui.label(format!(
                    "{} | {} | {} bytes",
                    description.availability.code(),
                    description.required_permissions.join(","),
                    description.schema_bytes
                ));
                if let Some(schema) = &description.schema {
                    ui.code(schema);
                }
            }
            if let Some(inventory) = &state.inventory {
                ui.separator();
                ui.label(format!(
                    "{}: {} | {}: {} | {}: {}",
                    model.t("toolkit.inventory"),
                    inventory.total,
                    model.t("toolkit.inventory.external"),
                    inventory.external_collaboration_operations,
                    model.t("toolkit.inventory.file_manager"),
                    inventory.file_manager_mcp_tools
                ));
            }
            if let Some(metrics) = &state.metrics {
                ui.separator();
                for row in &metrics.rows {
                    ui.label(format!(
                        "{} offered={} selected={} used={} missed={} expired={} rejected={}",
                        row.tool_id,
                        row.offered,
                        row.selected,
                        row.used,
                        row.missed,
                        row.expired,
                        row.rejected
                    ));
                }
            }
            if !state.pending_tasks.is_empty() {
                ui.separator();
                ui.label(RichText::new(model.t("toolkit.pending_tasks")).strong());
                for (id, title, task_state) in &state.pending_tasks {
                    ui.label(format!("{id} | {title} | {task_state}"));
                }
            }
        });
    model.toolkit.open = open;
    for action in actions {
        apply(model, action);
    }
}

fn localized_reason_code(model: &Model, reason: &str) -> String {
    let lower = reason.to_ascii_lowercase();
    let key = if lower.contains("permission") || lower.contains("unauthorized") {
        "toolkit.reason.permission"
    } else if lower.contains("trust") {
        "toolkit.reason.trust"
    } else if lower.contains("stale") || lower.contains("revision") {
        "toolkit.reason.stale"
    } else if lower.contains("readiness")
        || lower.contains("unavailable")
        || lower.contains("unconfigured")
    {
        "toolkit.reason.readiness"
    } else if lower.contains("missing") || lower.contains("unknown") {
        "toolkit.reason.missing"
    } else {
        "toolkit.reason.generic"
    };
    model.t(key).to_string()
}

fn availability_line(
    model: &Model,
    code: &str,
    reason: &str,
    required_permissions: &[String],
) -> String {
    let key = format!("toolkit.availability.{code}");
    let label = model.t(&key);
    let mut parts = vec![label.to_string()];
    let reason_label = localized_reason_code(model, reason);
    if !reason_label.is_empty() && reason.trim() != code {
        parts.push(reason_label);
    }
    if !required_permissions.is_empty() {
        parts.push(model.tf(
            "toolkit.requires_permission_value",
            &[("permissions", &required_permissions.join(", "))],
        ));
    }
    parts.join(" · ")
}

fn recommendation_state_line(model: &Model, state: &str) -> String {
    let key = format!("toolkit.recommendation.state.{state}");
    model.t(&key).to_string()
}

fn recommendation_reason_line(model: &Model, rec: &ToolkitRecommendationView) -> String {
    let lower = rec.reason.to_ascii_lowercase();
    let key = if lower.contains("exact tool mention") {
        "toolkit.recommendation.reason.exact"
    } else if lower.contains("clarification") {
        "toolkit.recommendation.reason.clarification"
    } else if lower.contains("family") {
        "toolkit.recommendation.reason.family"
    } else {
        "toolkit.recommendation.reason.generic"
    };
    model.t(key).to_string()
}

fn notice_line(model: &Model, notice: &str) -> String {
    if let Some(code) = notice.strip_prefix("error:") {
        return model.tf("toolkit.notice.error", &[("code", code)]);
    }
    if let Some(stripped) = notice.strip_prefix("operation:") {
        let mut operation = "";
        let mut fields = Vec::new();
        for part in stripped.split_whitespace() {
            if let Some((key, value)) = part.split_once(':') {
                match key {
                    "operation" => operation = value,
                    "inference_used" => fields.push(format!(
                        "{}: {}",
                        model.t("toolkit.notice.inference_used"),
                        model.t(if value == "true" {
                            "toolkit.notice.yes"
                        } else {
                            "toolkit.notice.no"
                        })
                    )),
                    "executed_tools" => fields.push(format!(
                        "{}: {}",
                        model.t("toolkit.notice.executed_tools"),
                        model.t(if value == "true" {
                            "toolkit.notice.yes"
                        } else {
                            "toolkit.notice.no"
                        })
                    )),
                    "permissions_changed" => fields.push(format!(
                        "{}: {}",
                        model.t("toolkit.notice.permissions_changed"),
                        model.t(if value == "true" {
                            "toolkit.notice.yes"
                        } else {
                            "toolkit.notice.no"
                        })
                    )),
                    "no_action" => fields.push(model.t("toolkit.notice.no_action").to_string()),
                    "clarification" => fields.push(format!(
                        "{}: {}",
                        model.t("toolkit.notice.clarification"),
                        value.split('|').collect::<Vec<_>>().join(", ")
                    )),
                    "added" => fields.push(format!(
                        "{}: {}",
                        model.t("toolkit.notice.added"),
                        value.split(',').collect::<Vec<_>>().join(", ")
                    )),
                    "removed" => fields.push(format!(
                        "{}: {}",
                        model.t("toolkit.notice.removed"),
                        value.split(',').collect::<Vec<_>>().join(", ")
                    )),
                    "missing" => fields.push(format!(
                        "{}: {}",
                        model.t("toolkit.notice.missing"),
                        value.split(',').collect::<Vec<_>>().join(", ")
                    )),
                    "unauthorized" => fields.push(format!(
                        "{}: {}",
                        model.t("toolkit.notice.unauthorized"),
                        value.split(',').collect::<Vec<_>>().join(", ")
                    )),
                    _ => {}
                }
            }
        }
        let op_key = format!("toolkit.operation.{operation}");
        let op_label = model.t(&op_key);
        let op_label = if op_label == op_key {
            operation
        } else {
            op_label.as_str()
        };
        let header = model.tf("toolkit.notice.summary", &[("operation", op_label)]);
        if fields.is_empty() {
            return header;
        }
        return format!("{header} — {}", fields.join(" · "));
    }
    model.t("toolkit.notice.generic").to_string()
}

fn missing_line(model: &Model, row: &ToolkitMissing) -> String {
    format!(
        "{} | {} | {}{}",
        row.token,
        model.t(&format!("toolkit.availability.{}", row.availability.code())),
        localized_reason_code(model, &row.reason),
        if row.required_permissions.is_empty() {
            String::new()
        } else {
            format!(
                " ({})",
                model.tf(
                    "toolkit.requires_permission_value",
                    &[("permissions", &row.required_permissions.join(", "))]
                )
            )
        }
    )
}

fn apply(model: &mut Model, action: Action) {
    match action {
        Action::SetProject(value) => model.toolkit.project_path = value,
        Action::SetActivity(value) => model.toolkit.activity_id = value,
        Action::SetText(value) => model.toolkit.request_text = value,
        Action::SetInput(value) => model.toolkit.tool_input = value,
        Action::SetQuery(value) => model.toolkit.query = value,
        Action::SetPreset(value) => model.toolkit.preset_name = value,
        Action::SetMaxBatch(value) => model.toolkit.max_batch = value,
        Action::Inspect => model.toolkit_refresh(),
        Action::Prepare => {
            let text = model.toolkit.request_text.clone();
            model.toolkit_prepare_text(text);
        }
        Action::Replace => {
            let text = model.toolkit.request_text.clone();
            model.toolkit_execute_request(rc_runtime::toolkits::ToolkitTaskRequest {
                operation: Some(rc_runtime::toolkits::ToolkitTaskOperation::Replace),
                request_text: Some(text),
                ..rc_runtime::toolkits::ToolkitTaskRequest::default()
            });
        }
        Action::Add => {
            let value = model.toolkit.tool_input.trim().to_string();
            if !value.is_empty() {
                model.toolkit_add_tools(vec![value]);
            }
        }
        Action::Return(value) => {
            if !value.is_empty() {
                model.toolkit_return_tools(vec![value]);
            }
        }
        Action::Pin(value) => {
            if !value.is_empty() {
                model.toolkit_pin(value, true);
            }
        }
        Action::Unpin(value) => {
            if !value.is_empty() {
                model.toolkit_pin(value, false);
            }
        }
        Action::Reset => model.toolkit_reset(),
        Action::Recommend => {
            let text = model.toolkit.request_text.clone();
            model.toolkit_recommend(text);
        }
        Action::Accept(id, tool) => model.toolkit_accept_recommendation(id, tool),
        Action::Reject(id) => model.toolkit_reject_recommendation(id),
        Action::Search => {
            let query = model.toolkit.query.clone();
            model.toolkit_search(query);
        }
        Action::Describe(value) => model.toolkit_describe(value),
        Action::Inventory => model.toolkit_inventory(),
        Action::Metrics => model.toolkit_metrics(),
        Action::SavePreset => model.toolkit_save_preset(),
        Action::ApplyPreset(name) => model.toolkit_apply_preset(name),
        Action::DeletePreset(name) => model.toolkit_delete_preset(name),
        Action::Use(value) => model.toolkit_use(value),
        Action::Explain => {
            let text = model.toolkit.request_text.clone();
            model.toolkit_execute_request(rc_runtime::toolkits::ToolkitTaskRequest {
                operation: Some(rc_runtime::toolkits::ToolkitTaskOperation::Explain),
                request_text: Some(text),
                ..rc_runtime::toolkits::ToolkitTaskRequest::default()
            });
        }
    }
}
