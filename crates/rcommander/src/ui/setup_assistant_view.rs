//! Optional contextual Setup Guide assistant panel (Milestone 2D.1).
//!
//! This is a reusable egui panel drawn inside the existing Setup Guide workspace. It is passive
//! when opened or navigated: only the explicit Send/Ask action starts a background turn. The
//! deterministic Guide context, diagnosis and manual navigation stay visible whether or not an
//! AI provider, credential, permission or network is available.

use crate::model::Model;
use crate::model::setup_assistant::SetupAssistantRole;
use crate::theme::Palette;
use crate::ui::setup_guide_view::GuideAction;
use rc_core::agent_tools::SETUP_ASSISTANT_AGENT_ID;
use std::time::Duration;

fn expiry_text(timestamp: Option<i64>) -> String {
    let Some(timestamp) = timestamp else {
        return String::from("—");
    };
    chrono::DateTime::from_timestamp(timestamp, 0)
        .map(|time| {
            time.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| timestamp.to_string())
}

pub(crate) fn show(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    actions: &mut Vec<GuideAction>,
) {
    model.poll_setup_assistant();
    if model.setup_assistant_pending() {
        ui.ctx().request_repaint_after(Duration::from_millis(100));
    }
    if !model.setup_assistant.open {
        ui.horizontal_wrapped(|ui| {
            if ui.button(model.t("setup.assistant.open")).clicked() {
                model.setup_assistant_open();
            }
            ui.label(
                egui::RichText::new(model.t("setup.assistant.passive_hint"))
                    .small()
                    .color(palette.hidden),
            );
        });
        return;
    }

    let busy = model.setup_assistant_pending();
    let context = model.setup_assistant_context_snapshot();
    let selected = model.setup_assistant_selected_model();
    let target_label = context
        .target_connection_id
        .clone()
        .unwrap_or_else(|| model.t("setup.guide.context.none"));
    let assisting_label = selected
        .as_ref()
        .map(|choice| format!("{} · {}", choice.connection_label, choice.model_id))
        .unwrap_or_else(|| model.t("setup.assistant.provider.none"));

    ui.separator();
    ui.horizontal_wrapped(|ui| {
        ui.label(
            egui::RichText::new(model.t("setup.assistant.title"))
                .strong()
                .color(palette.accent),
        );
        ui.label(
            egui::RichText::new(model.tf(
                "setup.assistant.identity",
                &[("agent", SETUP_ASSISTANT_AGENT_ID)],
            ))
            .small()
            .color(palette.hidden),
        );
        if ui.button(model.t("setup.assistant.close")).clicked() {
            model.setup_assistant_close();
        }
        if ui
            .button(model.t("setup.assistant.return_manual"))
            .clicked()
        {
            model.setup_assistant_use_manual();
        }
    });

    ui.add(
        egui::Label::new(
            egui::RichText::new(model.t("setup.assistant.passive_note"))
                .small()
                .color(palette.hidden),
        )
        .wrap(),
    );
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new(model.t("setup.assistant.context.guide")).strong());
        ui.label(format!("{} · {}", context.guide_title, context.step_id));
        ui.separator();
        ui.label(egui::RichText::new(model.t("setup.assistant.context.target")).strong());
        ui.label(&target_label);
        ui.separator();
        ui.label(egui::RichText::new(model.t("setup.assistant.context.assisting")).strong());
        ui.label(&assisting_label);
    });
    if !model.setup_assistant.status_message.is_empty() {
        let status = model.setup_assistant.status_message.clone();
        let color = if model.setup_assistant.status_is_error {
            palette.warning
        } else {
            palette.hidden
        };
        ui.label(egui::RichText::new(status).small().color(color));
    }

    // Deterministic context and manual path: always available, including offline/zero-provider.
    ui.add_space(4.0);
    ui.label(egui::RichText::new(model.t("setup.assistant.manual.title")).strong());
    if let Some(summary) = &context.diagnosis_summary {
        ui.add(
            egui::Label::new(
                egui::RichText::new(model.tf(
                    "setup.assistant.verified_context",
                    &[("summary", summary.as_str())],
                ))
                .small(),
            )
            .wrap(),
        );
    } else {
        ui.label(
            egui::RichText::new(model.t("setup.assistant.no_diagnosis"))
                .small()
                .color(palette.hidden),
        );
    }
    let manual_current = model.setup_assistant_manual_destination();
    ui.horizontal_wrapped(|ui| {
        if ui
            .button(model.tf(
                "setup.assistant.manual.open",
                &[("target", manual_current.as_str())],
            ))
            .clicked()
        {
            if let Some(chapter_id) = context.chapter_id.clone() {
                actions.push(GuideAction::SelectChapter(chapter_id));
            } else if let Some(connection_id) = context.target_connection_id.clone() {
                actions.push(GuideAction::SelectChapter(format!(
                    "provider:{connection_id}"
                )));
            } else {
                actions.push(GuideAction::Select(context.step_id.clone()));
            }
        }
        if ui
            .add_enabled(
                !busy,
                egui::Button::new(model.t("setup.assistant.suggest.manual")),
            )
            .clicked()
        {
            let prompt = model.t("setup.assistant.suggest.manual.prompt");
            model.setup_assistant_ask(&prompt);
        }
        if ui
            .add_enabled(
                !busy,
                egui::Button::new(model.t("setup.assistant.suggest.diagnose")),
            )
            .clicked()
        {
            let prompt = model.t("setup.assistant.suggest.diagnose.prompt");
            model.setup_assistant_ask(&prompt);
        }
        if ui
            .add_enabled(
                !busy,
                egui::Button::new(model.t("setup.assistant.suggest.models")),
            )
            .clicked()
        {
            let prompt = model.t("setup.assistant.suggest.models.prompt");
            model.setup_assistant_ask(&prompt);
        }
    });

    // Temporary helping provider selection and explicit return to the original selection.
    if let Some((assisting, target)) = model.setup_assistant_temporary_help_labels() {
        ui.add(
            egui::Label::new(
                egui::RichText::new(model.tf(
                    "setup.assistant.temporary_help",
                    &[
                        ("assistant", assisting.as_str()),
                        ("target", target.as_str()),
                    ],
                ))
                .strong()
                .color(palette.accent),
            )
            .wrap(),
        );
        if let Some(original) = model.setup_assistant_original_model_id() {
            ui.label(
                egui::RichText::new(model.tf(
                    "setup.assistant.original_provider",
                    &[("model", original.as_str())],
                ))
                .small()
                .color(palette.hidden),
            );
        }
        if ui
            .add_enabled(
                !busy,
                egui::Button::new(model.t("setup.assistant.return_original")),
            )
            .clicked()
        {
            match model.setup_assistant_return_to_original() {
                Ok(()) => {}
                Err(key) => {
                    let message = model.t(key);
                    model.setup_assistant.status_message = message;
                    model.setup_assistant.status_is_error = true;
                }
            }
        }
    }

    // Assisting provider/model choice (local options first; remote needs explicit consent).
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new(model.t("setup.assistant.provider.choose")).strong());
        let choices = model.setup_assistant_available_models();
        let selected_id = selected.as_ref().map(|choice| choice.model_id.clone());
        ui.add_enabled_ui(!busy, |ui| {
            egui::ComboBox::from_id_salt("setup_assistant_provider")
                .selected_text(if selected.is_some() {
                    assisting_label.clone()
                } else if choices.is_empty() {
                    model.t("setup.assistant.provider.none_configured")
                } else {
                    model.t("setup.assistant.provider.none")
                })
                .show_ui(ui, |ui| {
                    for choice in &choices {
                        let kind = if choice.local {
                            model.t("setup.assistant.provider.local")
                        } else {
                            model.t("setup.assistant.provider.remote")
                        };
                        let target_marker = if choice.target {
                            format!(" · {}", model.t("setup.assistant.provider.target"))
                        } else {
                            String::new()
                        };
                        let label = format!(
                            "{} · {} [{}{}]",
                            choice.connection_label, choice.model_id, kind, target_marker
                        );
                        if ui
                            .selectable_label(
                                selected_id.as_deref() == Some(choice.model_id.as_str()),
                                label,
                            )
                            .clicked()
                            && let Err(key) = model.setup_assistant_select_model(&choice.model_id)
                        {
                            let message = model.t(&key);
                            model.setup_assistant.status_message = message;
                            model.setup_assistant.status_is_error = true;
                        }
                    }
                });
        });
    });
    if selected.as_ref().is_some_and(|choice| choice.remote) {
        ui.add(
            egui::Label::new(
                egui::RichText::new(model.t("setup.assistant.remote.explain"))
                    .small()
                    .color(palette.warning),
            )
            .wrap(),
        );
        let mut consent = model.setup_assistant_remote_consent_active();
        let label = model.t("setup.assistant.remote.consent");
        if ui
            .add_enabled(!busy, egui::Checkbox::new(&mut consent, label))
            .changed()
        {
            model.setup_assistant_set_remote_consent(consent);
        }
    }

    input_ui(ui, model, palette, busy);

    // Conversation history: wrapped, selectable text and separate verified tool evidence.
    let messages = model.setup_assistant.messages.clone();
    ui.add_space(4.0);
    if messages.is_empty() {
        ui.label(
            egui::RichText::new(model.t("setup.assistant.empty"))
                .small()
                .color(palette.hidden),
        );
    } else {
        egui::ScrollArea::vertical()
            .id_salt("setup_assistant_messages")
            .max_height(190.0)
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for message in &messages {
                    let role_key = match message.role {
                        SetupAssistantRole::User => "setup.assistant.role.user",
                        SetupAssistantRole::Assistant => "setup.assistant.role.assistant",
                    };
                    ui.label(
                        egui::RichText::new(model.t(role_key))
                            .strong()
                            .small()
                            .color(palette.accent),
                    );
                    ui.add(
                        egui::Label::new(message.text.as_str())
                            .selectable(true)
                            .wrap(),
                    );
                    if message.deterministic {
                        ui.label(
                            egui::RichText::new(model.t("setup.assistant.deterministic_note"))
                                .small()
                                .color(palette.hidden),
                        );
                    }
                    if !message.evidence.is_empty() {
                        ui.label(
                            egui::RichText::new(model.t("setup.assistant.evidence.title"))
                                .small()
                                .strong(),
                        );
                        for evidence in &message.evidence {
                            let state = if evidence.verified {
                                model.t("setup.assistant.evidence.verified")
                            } else {
                                model.t("setup.assistant.evidence.refused")
                            };
                            let reason = evidence
                                .reason_code
                                .as_deref()
                                .map(|code| format!(" · {code}"))
                                .unwrap_or_default();
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(format!(
                                        "• {} — {}{} ({state})",
                                        evidence.tool, evidence.status, reason
                                    ))
                                    .small(),
                                )
                                .wrap(),
                            );
                        }
                    }
                    ui.add_space(4.0);
                }
            });
    }
    if busy {
        let active = model
            .setup_assistant
            .active_model_id
            .clone()
            .unwrap_or_else(|| model.t("setup.assistant.provider.none"));
        ui.label(
            egui::RichText::new(
                model.tf("setup.assistant.thinking", &[("model", active.as_str())]),
            )
            .small()
            .color(palette.accent),
        );
    }
    if let Some(stats) = &model.setup_assistant.last_stats {
        let stats_line = model.tf(
            "setup.assistant.context_stats",
            &[
                ("prompt", &stats.prompt_tokens.to_string()),
                ("window", &stats.window_tokens.to_string()),
                ("tools", &stats.tools_offered.to_string()),
            ],
        );
        ui.label(
            egui::RichText::new(stats_line)
                .small()
                .color(palette.hidden),
        );
    }

    let has_models = !model.setup_assistant_available_models().is_empty();
    let has_active_grants = !model.setup_assistant_access_grants().is_empty();
    if has_models || has_active_grants {
        // Permission disclosure and temporary grant control.
        if !model.setup_assistant_permissions_satisfied() {
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(model.t("setup.assistant.permission.title"))
                    .strong()
                    .color(palette.warning),
            );
            ui.add(
                egui::Label::new(
                    egui::RichText::new(model.t("setup.assistant.permission.explain")).small(),
                )
                .wrap(),
            );
            ui.add(
                egui::Label::new(
                    egui::RichText::new(model.tf(
                        "setup.assistant.permission.who",
                        &[("agent", SETUP_ASSISTANT_AGENT_ID)],
                    ))
                    .small(),
                )
                .wrap(),
            );
            let scope_label = if let Some(target) = &context.target_connection_id {
                target.clone()
            } else {
                model.t("setup.assistant.permission.scope.general")
            };
            let permissions: Vec<String> = model
                .setup_assistant_required_permissions()
                .into_iter()
                .map(|permission| model.t(permission.label_key()))
                .collect();
            ui.add(
                egui::Label::new(
                    egui::RichText::new(model.tf(
                        "setup.assistant.permission.details",
                        &[
                            ("scope", scope_label.as_str()),
                            ("permissions", &permissions.join(", ")),
                        ],
                    ))
                    .small(),
                )
                .wrap(),
            );
            ui.add(
                egui::Label::new(
                    egui::RichText::new(model.t("setup.assistant.permission.lifetime")).small(),
                )
                .wrap(),
            );
            if ui
                .add_enabled(
                    !busy,
                    egui::Button::new(model.t("setup.assistant.permission.allow")),
                )
                .clicked()
            {
                match model.setup_assistant_grant_access() {
                    Ok(_) => {
                        let message = model.t("setup.assistant.permission.granted");
                        model.setup_assistant.status_message = message;
                        model.setup_assistant.status_is_error = false;
                    }
                    Err(key) => {
                        let message = model.t(key);
                        model.setup_assistant.status_message = message;
                        model.setup_assistant.status_is_error = true;
                    }
                }
            }
        } else {
            let grants = model.setup_assistant_access_grants();
            if !grants.is_empty() {
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(model.t("setup.assistant.permission.active")).strong(),
                );
                for grant in &grants {
                    let permissions: Vec<String> = grant
                        .permissions
                        .iter()
                        .map(|permission| model.t(permission.label_key()))
                        .collect();
                    let scope = if grant.allow_any_connection {
                        model.t("setup.assistant.permission.scope.general")
                    } else if grant.connections.is_empty() {
                        model.t("setup.guide.context.none")
                    } else {
                        grant.connections.join(", ")
                    };
                    let label = format!(
                        "{} — {} · {} · {}",
                        if grant.label.trim().is_empty() {
                            grant.id.as_str()
                        } else {
                            grant.label.as_str()
                        },
                        permissions.join(", "),
                        scope,
                        expiry_text(grant.expires)
                    );
                    ui.add(egui::Label::new(egui::RichText::new(label).small()).wrap());
                }
                if ui
                    .button(model.t("setup.assistant.permission.revoke"))
                    .clicked()
                {
                    let count = model.setup_assistant_revoke_access();
                    let message = model.tf(
                        "setup.assistant.permission.revoked",
                        &[("count", &count.to_string())],
                    );
                    model.setup_assistant.status_message = message;
                    model.setup_assistant.status_is_error = false;
                }
            }
        }
    }
}

fn input_ui(ui: &mut egui::Ui, model: &mut Model, palette: &Palette, busy: bool) {
    // Ordinary conversational input. Sending is the only action that starts inference.
    let hint = model.t("setup.assistant.input.hint");
    let input_response = ui.add_enabled(
        !busy,
        egui::TextEdit::multiline(&mut model.setup_assistant.input)
            .desired_rows(2)
            .desired_width(f32::INFINITY)
            .hint_text(hint),
    );
    let keyboard_send = input_response.has_focus()
        && ui.input(|input| {
            input.key_pressed(egui::Key::Enter) && (input.modifiers.ctrl || input.modifiers.command)
        });
    let send_label = model.t("setup.assistant.send");
    let interrupt_label = model.t("setup.assistant.interrupt");
    let can_send = !busy && !model.setup_assistant.input.trim().is_empty();
    ui.horizontal_wrapped(|ui| {
        if ui
            .add_enabled(can_send, egui::Button::new(send_label))
            .clicked()
            || (can_send && keyboard_send)
        {
            model.setup_assistant_send();
        }
        if busy && ui.button(interrupt_label).clicked() {
            model.setup_assistant_cancel();
        }
        ui.label(
            egui::RichText::new(model.t("setup.assistant.keyboard_hint"))
                .small()
                .color(palette.hidden),
        );
    });
}
