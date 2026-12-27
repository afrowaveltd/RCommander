//! Optional contextual Setup Guide assistant panel (Milestone 2D.1).
//!
//! This is a reusable egui panel drawn inside the existing Setup Guide workspace. It is passive
//! when opened or navigated: only the explicit Send/Ask action starts a background turn. The
//! deterministic Guide context, diagnosis and manual navigation stay visible whether or not an
//! AI provider, credential, permission or network is available.

use crate::model::Model;
use crate::model::dialogs::OptionsTab;
use crate::model::setup_assistant::{SetupAssistantProposalCard, SetupAssistantRole};
use crate::theme::Palette;
use crate::ui::agent_proposal_view::{
    config_step_label, config_value_display, proposal_problem_text, proposal_state_key,
    verify_step_label,
};
use crate::ui::setup_guide_view::GuideAction;
use rc_core::agent_tools::SETUP_ASSISTANT_AGENT_ID;
use rc_runtime::agent_provider_tools::{
    AgentProposalState, ProposalProblem, ProposalReviewError, StoredAgentProposal,
};
use rc_runtime::configuration::ConfigError;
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
        if ui
            .add_enabled(
                !busy,
                egui::Button::new(model.t("setup.assistant.repair.prepare")),
            )
            .clicked()
        {
            model.setup_assistant_prepare_repair();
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

    // Contextual least-privilege permission request for repair preparation: independent of the
    // read-only grant, narrowest connection/assistant scope, revocable and never silently renewed.
    if model.setup_assistant.repair_permission_prompt
        && !model.setup_assistant_repair_permissions_satisfied()
        && let Some(target) = model.setup_assistant_target_connection()
    {
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new(model.t("setup.assistant.repair.permission.title"))
                .strong()
                .color(palette.warning),
        );
        for key in [
            "setup.assistant.repair.permission.explain",
            "setup.assistant.repair.permission.allowed",
            "setup.assistant.repair.permission.prohibited",
            "setup.assistant.repair.permission.lifetime",
        ] {
            let text = model.t(key);
            ui.add(egui::Label::new(egui::RichText::new(text).small()).wrap());
        }
        let who = model
            .tf(
                "setup.assistant.repair.permission.who",
                &[("agent", SETUP_ASSISTANT_AGENT_ID)],
            )
            .to_string();
        ui.add(egui::Label::new(egui::RichText::new(who).small()).wrap());
        let connection = model
            .tf(
                "setup.assistant.repair.permission.connection",
                &[("connection", target.as_str())],
            )
            .to_string();
        ui.add(egui::Label::new(egui::RichText::new(connection).small()).wrap());
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    !busy,
                    egui::Button::new(model.t("setup.assistant.repair.permission.allow")),
                )
                .clicked()
            {
                match model.setup_assistant_grant_repair_access() {
                    Ok(_) => {}
                    Err(key) => {
                        let message = model.t(key).to_string();
                        model.setup_assistant.status_message = message;
                        model.setup_assistant.status_is_error = true;
                    }
                }
            }
            if ui
                .button(model.t("setup.assistant.repair.permission.open_settings"))
                .clicked()
            {
                actions.push(GuideAction::OpenOptionsTab(OptionsTab::Security));
            }
            if ui
                .add_enabled(
                    !busy,
                    egui::Button::new(model.t("setup.assistant.repair.permission.manual")),
                )
                .clicked()
            {
                model.setup_assistant_continue_manual_repair();
            }
            if ui
                .add_enabled(
                    !busy,
                    egui::Button::new(model.t("setup.assistant.repair.permission.decline")),
                )
                .clicked()
            {
                model.setup_assistant_decline_repair_access();
            }
        });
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

    // Contextual proposal cards prepared by the assistant (or held for the current target).
    // They render the runtime-held original typed proposal and its live state; the same
    // registry and state feed Options → Security.
    let cards = model.setup_assistant_proposals();
    if !cards.is_empty() {
        show_proposal_section(ui, model, palette, &cards, actions, busy);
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

fn info_line(ui: &mut egui::Ui, label: impl AsRef<str>, value: impl AsRef<str>) {
    ui.add(
        egui::Label::new(format!("{}: {}", label.as_ref(), value.as_ref()))
            .selectable(true)
            .wrap(),
    );
}

#[derive(Default)]
struct ProposalCardActions {
    approve: Option<String>,
    reject: Option<String>,
    revert: Option<String>,
    verify: Option<(String, Option<String>)>,
    fresh_repair: bool,
    fresh_diagnosis: bool,
}

fn show_proposal_section(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    cards: &[SetupAssistantProposalCard],
    actions: &mut Vec<GuideAction>,
    busy: bool,
) {
    ui.add_space(6.0);
    ui.separator();
    ui.label(
        egui::RichText::new(model.t("setup.assistant.proposal.section"))
            .strong()
            .color(palette.accent),
    );
    ui.add(
        egui::Label::new(
            egui::RichText::new(model.t("setup.assistant.proposal.section_help"))
                .small()
                .color(palette.hidden),
        )
        .wrap(),
    );
    let recommended = model.setup_assistant_recommended_proposal_id();
    for card in cards {
        if let Some(stored) = &card.stored {
            proposal_card(
                ui,
                model,
                palette,
                card,
                stored,
                recommended.as_deref(),
                actions,
                busy,
            );
        } else {
            unknown_proposal_card(ui, model, palette, &card.id, actions, busy);
        }
    }
}

fn handle_card_actions(model: &mut Model, card_actions: ProposalCardActions, connection_id: &str) {
    if card_actions.fresh_repair {
        model.setup_assistant_prepare_repair();
        return;
    }
    if card_actions.fresh_diagnosis {
        let prompt = model
            .t("setup.assistant.proposal.fresh_diagnosis_prompt")
            .to_string();
        model.setup_assistant_ask(&prompt);
        return;
    }
    if let Some(id) = card_actions.approve {
        match model.approve_agent_repair_proposal(&id) {
            Ok(Some(receipt)) => {
                let step = config_step_label(model, &receipt.step_id);
                let message = model
                    .tf(
                        "setup.assistant.proposal.applied_unverified",
                        &[("step", step.as_str()), ("connection", connection_id)],
                    )
                    .to_string();
                model.setup_assistant.status_message = message;
                model.setup_assistant.status_is_error = false;
            }
            Ok(None) => {
                let message = format!(
                    "{} {}",
                    model.t("agent.proposals.action_reviewed"),
                    model.t("setup.assistant.proposal.action_not_performed")
                );
                model.setup_assistant.status_message = message;
                model.setup_assistant.status_is_error = false;
            }
            Err(ProposalReviewError::Invalid(problem)) => {
                model.setup_assistant.status_message = proposal_problem_text(model, problem);
                model.setup_assistant.status_is_error = true;
            }
            Err(ProposalReviewError::Config(error)) => {
                model.setup_assistant.status_message = match error {
                    ConfigError::Stale => model.t("setup.repair.stale").to_string(),
                    other => other.to_string(),
                };
                model.setup_assistant.status_is_error = true;
            }
            Err(ProposalReviewError::Storage(failure)) => {
                model.setup_assistant.status_message = format!(
                    "{} ({})",
                    model.t("agent.proposals.storage_failure"),
                    failure.code
                );
                model.setup_assistant.status_is_error = true;
            }
        }
    }
    if let Some(id) = card_actions.reject {
        if model.reject_agent_repair_proposal(&id) {
            model.setup_assistant.status_message = model.t("agent.proposals.rejected").to_string();
            model.setup_assistant.status_is_error = false;
        } else {
            model.setup_assistant.status_message = model
                .t("setup.assistant.proposal.reject_failed")
                .to_string();
            model.setup_assistant.status_is_error = true;
        }
    }
    if let Some(id) = card_actions.revert {
        match model.revert_agent_repair_proposal(&id) {
            Ok(()) => {
                model.setup_assistant.status_message =
                    model.t("agent.proposals.reverted").to_string();
                model.setup_assistant.status_is_error = false;
            }
            Err(ProposalReviewError::Invalid(problem)) => {
                model.setup_assistant.status_message = proposal_problem_text(model, problem);
                model.setup_assistant.status_is_error = true;
            }
            Err(ProposalReviewError::Config(ConfigError::Stale)) => {
                model.setup_assistant.status_message =
                    model.t("setup.assistant.proposal.revert_stale").to_string();
                model.setup_assistant.status_is_error = true;
            }
            Err(ProposalReviewError::Config(error)) => {
                model.setup_assistant.status_message = error.to_string();
                model.setup_assistant.status_is_error = true;
            }
            Err(ProposalReviewError::Storage(failure)) => {
                model.setup_assistant.status_message = format!(
                    "{} ({})",
                    model.t("agent.proposals.storage_failure"),
                    failure.code
                );
                model.setup_assistant.status_is_error = true;
            }
        }
    }
    if let Some((connection, model_id)) = card_actions.verify {
        match model.setup_assistant_verify_connection_metadata(&connection, model_id.as_deref()) {
            Ok(()) => {
                model.setup_assistant.status_message = model
                    .t("setup.assistant.proposal.verify_started")
                    .to_string();
                model.setup_assistant.status_is_error = false;
            }
            Err(error) => {
                let message = model
                    .tf(
                        "setup.assistant.proposal.verify_failed",
                        &[("error", error.as_str())],
                    )
                    .to_string();
                model.setup_assistant.status_message = message;
                model.setup_assistant.status_is_error = true;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn proposal_card(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    card: &SetupAssistantProposalCard,
    stored: &StoredAgentProposal,
    recommended: Option<&str>,
    actions: &mut Vec<GuideAction>,
    busy: bool,
) {
    let proposal = &stored.proposal;
    let state_key = proposal_state_key(&stored.state);
    let pending = stored.state == AgentProposalState::Pending;
    let is_recommended = pending && recommended == Some(card.id.as_str());
    let review = if pending {
        Some(model.review_agent_repair_proposal(proposal))
    } else {
        None
    };
    let review_ok = matches!(review, Some(Ok(())));
    let model_part = proposal
        .binding
        .model_id
        .as_deref()
        .map(|model_id| format!(" / {model_id}"))
        .unwrap_or_default();
    let header = format!(
        "{} — {}{} — {}",
        model.t(proposal.proposal.kind.title_key()),
        proposal.binding.connection_id,
        model_part,
        model.t(state_key)
    );
    let mut card_actions = ProposalCardActions::default();
    let mut open_tab: Option<OptionsTab> = None;
    let mut guide_chapter: Option<String> = None;

    egui::CollapsingHeader::new(egui::RichText::new(header).strong())
        .id_salt(("setup_assistant_proposal", card.id.as_str()))
        .default_open(true)
        .show(ui, |ui| {
            if is_recommended {
                ui.label(
                    egui::RichText::new(model.t("setup.assistant.proposal.recommended"))
                        .strong()
                        .color(palette.accent),
                );
            }
            let problem = model.t(&proposal.proposal.problem_key).to_string();
            info_line(ui, model.t("setup.assistant.proposal.problem"), &problem);
            let solution = match &proposal.proposal.config_patch {
                Some(patch) => config_value_display(model, &patch.value),
                None => format!(
                    "{} ({})",
                    model.t(proposal.proposal.action.label_key()),
                    model.t("agent.proposals.action_only")
                ),
            };
            info_line(ui, model.t("setup.assistant.proposal.solution"), &solution);
            info_line(
                ui,
                model.t("agent.proposals.connection"),
                &proposal.binding.connection_id,
            );
            if let Some(model_id) = &proposal.binding.model_id {
                info_line(ui, model.t("agent.proposals.model"), model_id);
            }
            let benefit = model.t(&proposal.proposal.expected_outcome_key).to_string();
            info_line(ui, model.t("setup.assistant.proposal.benefit"), &benefit);
            let changes = if proposal.proposal.config_patch.is_some() {
                model.t("setup.yes")
            } else {
                model.t("setup.no")
            };
            info_line(
                ui,
                model.t("setup.assistant.proposal.changes_config"),
                changes,
            );
            let reversible = if proposal.proposal.reversible {
                model.t("setup.yes")
            } else {
                model.t("setup.no")
            };
            info_line(
                ui,
                model.t("setup.assistant.proposal.reversible"),
                reversible,
            );
            info_line(
                ui,
                model.t("setup.assistant.proposal.status"),
                model.t(state_key),
            );
            match &review {
                Some(Ok(())) => {
                    info_line(
                        ui,
                        model.t("setup.assistant.proposal.validity"),
                        model.t("setup.assistant.proposal.valid_now"),
                    );
                }
                Some(Err(problem)) => {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(model.t("agent.tool.repair.stale"))
                                .color(palette.warning),
                        )
                        .wrap(),
                    );
                    let detail = proposal_problem_text(model, *problem);
                    info_line(ui, model.t("setup.assistant.proposal.validity"), &detail);
                }
                None => {}
            }
            if pending && !review_ok {
                ui.add_space(2.0);
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(
                            !busy,
                            egui::Button::new(model.t("setup.assistant.proposal.fresh_repair")),
                        )
                        .clicked()
                    {
                        card_actions.fresh_repair = true;
                    }
                    if ui
                        .add_enabled(
                            !busy,
                            egui::Button::new(model.t("setup.assistant.proposal.fresh_diagnosis")),
                        )
                        .clicked()
                    {
                        card_actions.fresh_diagnosis = true;
                    }
                });
            }
            if matches!(stored.state, AgentProposalState::Rejected) {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(model.t("setup.assistant.proposal.not_replaced"))
                            .small()
                            .color(palette.hidden),
                    )
                    .wrap(),
                );
            }
            if let Some(receipt) = stored.state.receipt() {
                let step = config_step_label(model, &receipt.step_id);
                info_line(ui, model.t("agent.proposals.receipt"), &step);
                info_line(
                    ui,
                    model.t("setup.assistant.proposal.verification"),
                    model.t("setup.assistant.proposal.applied_unverified_short"),
                );
            }
            if pending && review_ok {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(model.t("setup.assistant.proposal.review_note"))
                            .small()
                            .color(palette.hidden),
                    )
                    .wrap(),
                );
            }
            if matches!(stored.state, AgentProposalState::Applied { receipt: None }) {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(
                            model.t("setup.assistant.proposal.action_not_performed"),
                        )
                        .small()
                        .color(palette.hidden),
                    )
                    .wrap(),
                );
            }
            if matches!(stored.state, AgentProposalState::Reverted) {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(model.t("setup.assistant.proposal.reverted_note"))
                            .small()
                            .color(palette.hidden),
                    )
                    .wrap(),
                );
            }

            // Progressive disclosure: technical details stay collapsed unless the owner opens
            // them. Values are typed and credentials/secrets are never shown.
            egui::CollapsingHeader::new(model.t("setup.assistant.proposal.technical"))
                .id_salt(("setup_assistant_proposal_technical", card.id.as_str()))
                .default_open(false)
                .show(ui, |ui| {
                    let (current, proposed) = match &proposal.proposal.config_patch {
                        Some(patch) => {
                            let step = config_step_label(model, &patch.step_id);
                            info_line(ui, model.t("agent.proposals.setting"), &step);
                            let current = rc_runtime::configuration::read_value(
                                &model.settings,
                                &patch.step_id,
                                patch.target.as_deref(),
                            )
                            .map(|value| config_value_display(model, &value))
                            .unwrap_or_else(|_| {
                                model.t("agent.proposals.current_unknown").to_string()
                            });
                            let proposed = config_value_display(model, &patch.value);
                            info_line(
                                ui,
                                model.t("agent.proposals.target"),
                                patch.target.as_deref().unwrap_or("-"),
                            );
                            (current, proposed)
                        }
                        None => (
                            "-".to_string(),
                            model.t(proposal.proposal.action.label_key()).to_string(),
                        ),
                    };
                    info_line(ui, model.t("agent.proposals.current_value"), &current);
                    info_line(ui, model.t("agent.proposals.proposed_value"), &proposed);
                    info_line(
                        ui,
                        model.t("setup.assistant.proposal.evidence"),
                        &if proposal.proposal.evidence.is_empty() {
                            "-".to_string()
                        } else {
                            proposal
                                .proposal
                                .evidence
                                .iter()
                                .map(|key| model.t(key))
                                .collect::<Vec<_>>()
                                .join(" · ")
                        },
                    );
                    info_line(
                        ui,
                        model.t("setup.assistant.proposal.assumptions"),
                        &if proposal.proposal.assumptions.is_empty() {
                            "-".to_string()
                        } else {
                            proposal
                                .proposal
                                .assumptions
                                .iter()
                                .map(|key| model.t(key))
                                .collect::<Vec<_>>()
                                .join(" · ")
                        },
                    );
                    info_line(
                        ui,
                        model.t("setup.assistant.proposal.unknowns"),
                        model.t("setup.assistant.proposal.unknowns_value"),
                    );
                    info_line(
                        ui,
                        model.t("setup.assistant.proposal.affected_settings"),
                        &if proposal.proposal.affected_settings.is_empty() {
                            "-".to_string()
                        } else {
                            proposal
                                .proposal
                                .affected_settings
                                .iter()
                                .map(|step| config_step_label(model, step))
                                .collect::<Vec<_>>()
                                .join(", ")
                        },
                    );
                    info_line(
                        ui,
                        model.t("setup.repair.verify_step"),
                        verify_step_label(model, &proposal.proposal.verify_step),
                    );
                    info_line(
                        ui,
                        model.t("agent.proposals.prepared_by"),
                        &proposal.binding.agent_id,
                    );
                    info_line(
                        ui,
                        model.t("agent.proposals.serving_model"),
                        &proposal.binding.serving_model_id,
                    );
                    info_line(
                        ui,
                        model.t("setup.assistant.proposal.grant"),
                        &proposal.binding.grant_id,
                    );
                    info_line(
                        ui,
                        model.t("setup.assistant.proposal.baseline"),
                        proposal.binding.baseline_revision.to_string(),
                    );
                    info_line(
                        ui,
                        model.t("setup.assistant.proposal.credential_generation"),
                        proposal.binding.credential_generation.to_string(),
                    );
                    info_line(
                        ui,
                        model.t("setup.assistant.proposal.definition"),
                        proposal.binding.definition_digest.as_deref().unwrap_or("-"),
                    );
                    info_line(
                        ui,
                        model.t("setup.assistant.proposal.id"),
                        &proposal.proposal.id,
                    );
                });

            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                let action_label = if proposal.proposal.config_patch.is_some() {
                    model.t("agent.proposals.approve")
                } else {
                    model.t("setup.assistant.proposal.review_recommendation")
                };
                if ui
                    .add_enabled(
                        pending && review_ok && !busy,
                        egui::Button::new(action_label),
                    )
                    .clicked()
                {
                    card_actions.approve = Some(card.id.clone());
                }
                if ui
                    .add_enabled(
                        pending && !busy,
                        egui::Button::new(model.t("agent.proposals.reject")),
                    )
                    .clicked()
                {
                    card_actions.reject = Some(card.id.clone());
                }
                if ui
                    .button(model.t("agent.proposals.open_settings"))
                    .clicked()
                {
                    open_tab = Some(if proposal.proposal.kind.code() == "open_wallet" {
                        OptionsTab::Wallet
                    } else {
                        OptionsTab::Models
                    });
                }
                if ui
                    .button(model.t("setup.assistant.proposal.return_guide"))
                    .clicked()
                {
                    let candidate = format!("provider:{}", proposal.binding.connection_id);
                    guide_chapter =
                        Some(if model.provider_guide_tree().find(&candidate).is_some() {
                            candidate
                        } else {
                            "ai.connections".to_string()
                        });
                }
                if stored.state.receipt().is_some()
                    && ui
                        .add_enabled(!busy, egui::Button::new(model.t("agent.proposals.revert")))
                        .clicked()
                {
                    card_actions.revert = Some(card.id.clone());
                }
                if stored.state.receipt().is_some()
                    && ui
                        .add_enabled(
                            !busy,
                            egui::Button::new(model.t("setup.assistant.proposal.verify_metadata")),
                        )
                        .clicked()
                {
                    card_actions.verify = Some((
                        proposal.binding.connection_id.clone(),
                        proposal.binding.model_id.clone(),
                    ));
                }
            });
        });

    if let Some(tab) = open_tab {
        actions.push(GuideAction::OpenOptionsTab(tab));
    }
    if let Some(chapter) = guide_chapter {
        actions.push(GuideAction::SelectChapter(chapter));
    }
    handle_card_actions(model, card_actions, &proposal.binding.connection_id);
}

fn unknown_proposal_card(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    id: &str,
    _actions: &mut Vec<GuideAction>,
    busy: bool,
) {
    let header = format!(
        "{} — {}",
        model.t("setup.assistant.proposal.unknown_title"),
        model.t("agent.proposals.state.pending")
    );
    let mut fresh_repair = false;
    let mut fresh_diagnosis = false;
    egui::CollapsingHeader::new(egui::RichText::new(header).strong())
        .id_salt(("setup_assistant_proposal_unknown", id))
        .default_open(true)
        .show(ui, |ui| {
            ui.add(
                egui::Label::new(
                    egui::RichText::new(model.t("setup.assistant.proposal.unknown_explanation"))
                        .color(palette.warning),
                )
                .wrap(),
            );
            let reason = proposal_problem_text(model, ProposalProblem::ProposalUnknown);
            info_line(ui, model.t("setup.assistant.proposal.validity"), &reason);
            info_line(ui, model.t("setup.assistant.proposal.id"), id);
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        !busy,
                        egui::Button::new(model.t("setup.assistant.proposal.fresh_repair")),
                    )
                    .clicked()
                {
                    fresh_repair = true;
                }
                if ui
                    .add_enabled(
                        !busy,
                        egui::Button::new(model.t("setup.assistant.proposal.fresh_diagnosis")),
                    )
                    .clicked()
                {
                    fresh_diagnosis = true;
                }
            });
        });
    handle_card_actions(
        model,
        ProposalCardActions {
            fresh_repair,
            fresh_diagnosis,
            ..ProposalCardActions::default()
        },
        "",
    );
}
