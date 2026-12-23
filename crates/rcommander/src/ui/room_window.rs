//! A desktop room: roster, transcript and composer (CHAT.2a.1/2, first UI slice).
//!
//! The room rules live in `rc_core::chat_room`, the session in `model::room`. This view never calls
//! a provider: it shows the roster, lets the owner choose an audience and commit the question, and
//! lets the current slot be passed while provider turns are a later slice. A choice is resolved to
//! stable participant IDs by the model before it is shown here.

use crate::model::Model;
use egui::{Context, RichText};
use rc_core::chat_room::{ComposerChoice, ParticipantKind, SlotState};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChoiceMode {
    #[default]
    One,
    Everyone,
    Private,
    Discuss,
    AskHuman,
}

#[derive(Default)]
pub struct RoomUi {
    pub open: bool,
    choice: ChoiceMode,
    target: String,
    input: String,
    notice: Option<String>,
    new_name: String,
    new_role: String,
    new_model: String,
    new_provider: String,
    /// Draft answers to pending human questions, kept per question id while the window is open.
    human_answers: BTreeMap<u64, String>,
}

pub fn show(ctx: &Context, model: &mut Model, state: &mut RoomUi) {
    state.open = model.show_room_window;
    if !state.open {
        return;
    }
    let Some(room) = model.room() else {
        state.open = false;
        return;
    };
    let mut open = state.open;
    let title = model.t("room.title");
    // Snapshot the data the window draws before any action borrows the model mutably.
    let participants: Vec<_> = room.participants.clone();
    let agents: Vec<(String, String)> = participants
        .iter()
        .filter(|participant| participant.kind == ParticipantKind::Agent)
        .map(|participant| (participant.id.clone(), participant.name.clone()))
        .collect();
    let current = room.current_speaker().cloned();
    let thinking = model.room_job_running();
    let restored = model.room_restored();
    let room_notice = model.room_notice().map(str::to_string);
    let streaming = model.room_partial().map(str::to_string);
    let current_state = room
        .round
        .as_ref()
        .and_then(|round| round.current())
        .map(|slot| slot.state);
    let round_complete = room
        .round
        .as_ref()
        .is_some_and(|round| round.state == rc_core::chat_room::RoundState::Complete);
    let round_stopped = room.round.as_ref().is_some_and(|round| {
        round.state == rc_core::chat_room::RoundState::Complete
            && round
                .slots
                .iter()
                .any(|slot| slot.state == SlotState::Interrupted)
    });
    let queued = room.pending_interventions.len();
    let pending_human: Vec<(u64, String, String)> = model
        .room_pending_human_questions()
        .into_iter()
        .map(|message| {
            (
                message.id,
                model.room_speaker_label(&message.author),
                message.text.clone(),
            )
        })
        .collect();
    let discussion = room
        .round
        .as_ref()
        .is_some_and(|round| round.kind == rc_core::chat_room::RoundKind::Discussion);
    let readiness: Vec<_> = room
        .round
        .as_ref()
        .map(|round| {
            round
                .readiness
                .iter()
                .map(|signal| {
                    (
                        signal.participant.clone(),
                        model.room_speaker_label(&signal.participant),
                        signal.ready,
                    )
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let messages: Vec<_> = model
        .room_visible_messages()
        .into_iter()
        .map(|message| {
            (
                model.room_speaker_label(&message.author),
                model.room_audience_label(&message.audience),
                message
                    .respondent
                    .as_deref()
                    .map(|id| model.room_speaker_label(id))
                    .unwrap_or_default(),
                message.text.clone(),
                message.interrupted,
            )
        })
        .collect();
    if state.target.is_empty()
        && let Some((id, _)) = agents.first()
    {
        state.target = id.clone();
    }

    let mut act_mute: Option<(String, bool)> = None;
    let mut act_pause: Option<(String, bool)> = None;
    let mut act_ready: Option<(String, bool)> = None;
    let mut resume = false;
    let mut add_agent = false;
    let mut send = false;
    let mut preview_transfer = false;
    let mut transfer_browser = false;
    let mut pass = false;
    let mut interrupt = false;
    let mut answer_human: Option<(u64, String)> = None;

    egui::Window::new(title)
        .id(egui::Id::unique("rcommander-room"))
        .open(&mut open)
        .default_size([980.0, 620.0])
        .resizable(true)
        .show(ctx, |ui| {
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(280.0, ui.available_height()),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.heading(model.t("room.roster"));
                        egui::ScrollArea::vertical()
                            .id_salt("room-roster")
                            .max_height(360.0)
                            .show(ui, |ui| {
                                for participant in &participants {
                                    let speaker =
                                        current.as_deref() == Some(participant.id.as_str());
                                    ui.horizontal(|ui| {
                                        let name = if speaker {
                                            RichText::new(&participant.name)
                                                .strong()
                                                .color(ui.visuals().hyperlink_color)
                                        } else {
                                            RichText::new(&participant.name).strong()
                                        };
                                        ui.label(name);
                                        if participant.kind == ParticipantKind::Agent {
                                            let muted = participant.muted;
                                            let label = if muted {
                                                model.t("room.unmute")
                                            } else {
                                                model.t("room.mute")
                                            };
                                            if ui.small_button(label).clicked() {
                                                act_mute = Some((participant.id.clone(), !muted));
                                            }
                                            let paused = participant.paused;
                                            let label = if paused {
                                                model.t("room.resume")
                                            } else {
                                                model.t("room.pause")
                                            };
                                            if ui.small_button(label).clicked() {
                                                act_pause = Some((participant.id.clone(), !paused));
                                            }
                                        }
                                    });
                                    if participant.kind == ParticipantKind::Agent {
                                        let mut meta = format!(
                                            "{} · {} · {}",
                                            participant.role,
                                            participant.model,
                                            participant.provider
                                        );
                                        if participant.local {
                                            meta.push_str(" · ");
                                            meta.push_str(&model.t("room.local"));
                                        }
                                        if participant.muted {
                                            meta.push_str(" · ");
                                            meta.push_str(&model.t("room.muted"));
                                        }
                                        if participant.paused {
                                            meta.push_str(" · ");
                                            meta.push_str(&model.t("room.paused"));
                                        }
                                        ui.weak(meta);
                                        if let Some(usage) = model.room_context(&participant.id) {
                                            ui.weak(model.tf(
                                                "room.context_usage",
                                                &[
                                                    ("used", &usage.share.occupied().to_string()),
                                                    ("window", &usage.share.window.to_string()),
                                                ],
                                            ));
                                            if usage.compacted {
                                                ui.weak(model.t("room.context_compacted"));
                                            }
                                            if let Some(stats) =
                                                model.room_generation_usage(&participant.id)
                                            {
                                                let rate = rc_runtime::generation_telemetry::format_rate(
                                                    stats.rate,
                                                    stats.rate_estimated,
                                                )
                                                .unwrap_or_else(|| "—".into());
                                                let output = stats.output.map_or_else(
                                                    || "—".into(),
                                                    |count| {
                                                        format!(
                                                            "{}{count}",
                                                            if stats.output_estimated { "≈" } else { "" }
                                                        )
                                                    },
                                                );
                                                let active = rc_runtime::generation_telemetry::format_duration(
                                                    Some(stats.active_duration),
                                                );
                                                let state = model.t(stats.state.code()).to_string();
                                                let line = model.tf(
                                                    "room.generation_usage",
                                                    &[
                                                        ("rate", &rate),
                                                        ("state", &state),
                                                        ("output", &output),
                                                        ("active", &active),
                                                    ],
                                                );
                                                ui.weak(line).on_hover_text(
                                                    model.generation_usage_details(&stats),
                                                );
                                            }
                                            ui.weak(
                                                model.tf(
                                                    "room.compression",
                                                    &[
                                                        (
                                                            "mode",
                                                            &model
                                                                .t(usage.compression.mode.code())
                                                                .to_string(),
                                                        ),
                                                        (
                                                            "trigger",
                                                            &model
                                                                .t(usage.compression.trigger.code())
                                                                .to_string(),
                                                        ),
                                                    ],
                                                ),
                                            );
                                            if let (Some(version), Some(through)) =
                                                (usage.digest_version, usage.digest_covered_through)
                                            {
                                                ui.weak(model.tf(
                                                    "room.context_digest",
                                                    &[
                                                        ("version", &version.to_string()),
                                                        ("through", &through.to_string()),
                                                    ],
                                                ));
                                            }
                                        }
                                    }
                                    ui.add_space(6.0);
                                }
                            });
                        ui.separator();
                        egui::CollapsingHeader::new(model.t("room.add_agent"))
                            .id_salt("room-add")
                            .show(ui, |ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut state.new_name)
                                        .hint_text(model.t("room.name")),
                                );
                                ui.add(
                                    egui::TextEdit::singleline(&mut state.new_role)
                                        .hint_text(model.t("room.role")),
                                );
                                ui.add(
                                    egui::TextEdit::singleline(&mut state.new_model)
                                        .hint_text(model.t("room.model")),
                                );
                                ui.add(
                                    egui::TextEdit::singleline(&mut state.new_provider)
                                        .hint_text(model.t("room.provider")),
                                );
                                if ui
                                    .add_enabled(
                                        !state.new_name.trim().is_empty(),
                                        egui::Button::new(model.t("room.add")),
                                    )
                                    .clicked()
                                {
                                    add_agent = true;
                                }
                            });
                    },
                );
                ui.separator();
                ui.vertical(|ui| {
                    ui.heading(model.t("room.transcript"));
                    egui::ScrollArea::vertical()
                        .id_salt("room-transcript")
                        .max_height(360.0)
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            if messages.is_empty() {
                                ui.weak(model.t("room.no_messages"));
                            }
                            for (author, audience, respondent, text, interrupted) in &messages {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(RichText::new(author).strong());
                                    ui.weak(audience);
                                    if !respondent.is_empty() {
                                        ui.weak(model.tf("room.to", &[("name", respondent)]));
                                    }
                                    if *interrupted {
                                        ui.weak(model.t("room.interrupted"));
                                    }
                                });
                                ui.label(text);
                                ui.add_space(6.0);
                            }
                            if thinking
                                && let Some(text) = streaming.as_deref()
                                && !text.is_empty()
                            {
                                let name = current
                                    .as_deref()
                                    .map(|id| model.room_speaker_label(id))
                                    .unwrap_or_default();
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(RichText::new(name).strong());
                                    ui.weak(model.t("room.streaming"));
                                });
                                ui.label(text);
                                ui.add_space(6.0);
                            }
                        });
                    ui.separator();
                    ui.label(RichText::new(model.t("room.human_questions")).strong());
                    if pending_human.is_empty() {
                        ui.weak(model.t("room.human_empty"));
                    }
                    for (question, asker, text) in &pending_human {
                        ui.push_id(("human-question", *question), |ui| {
                            ui.label(RichText::new(
                                model.tf("room.human_from", &[("name", asker)]),
                            ));
                            ui.label(text);
                            let answer = state.human_answers.entry(*question).or_default();
                            ui.add(
                                egui::TextEdit::multiline(answer)
                                    .hint_text(model.t("room.human_answer_hint"))
                                    .desired_rows(2)
                                    .desired_width(f32::INFINITY),
                            );
                            if ui
                                .add_enabled(
                                    !answer.trim().is_empty(),
                                    egui::Button::new(model.t("room.human_answer")),
                                )
                                .clicked()
                            {
                                answer_human = Some((*question, answer.trim().to_string()));
                            }
                        });
                    }
                    ui.separator();
                    if let Some(speaker) = &current {
                        let name = model.room_speaker_label(speaker);
                        let state_label = if thinking {
                            model.t("room.thinking")
                        } else {
                            match current_state {
                                Some(SlotState::Speaking) => model.t("room.speaking_now"),
                                _ => model.t("room.waiting"),
                            }
                        };
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(
                                model.tf(
                                    "room.current",
                                    &[("name", &name), ("state", &state_label)],
                                ),
                            ));
                            if restored
                                && !thinking
                                && ui.button(model.t("room.continue")).clicked()
                            {
                                resume = true;
                            }
                            if thinking
                                && ui
                                    .button(model.t("room.interrupt"))
                                    .on_hover_text(model.t("room.interrupt_hint"))
                                    .clicked()
                            {
                                interrupt = true;
                            }
                            if ui
                                .add_enabled(!thinking, egui::Button::new(model.t("room.pass")))
                                .clicked()
                            {
                                pass = true;
                            }
                        });
                    } else {
                        if round_complete {
                            let label = if round_stopped {
                                model.t("room.round_stopped")
                            } else {
                                model.t("room.round_complete")
                            };
                            ui.weak(label);
                        }
                        if restored && queued > 0 && ui.button(model.t("room.continue")).clicked() {
                            resume = true;
                        }
                    }
                    if queued > 0 {
                        ui.weak(model.tf(
                            "room.intervention_queued",
                            &[("count", &queued.to_string())],
                        ));
                    }
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.selectable_value(
                            &mut state.choice,
                            ChoiceMode::One,
                            model.t("room.public_to_one"),
                        );
                        ui.selectable_value(
                            &mut state.choice,
                            ChoiceMode::Everyone,
                            model.t("room.ask_everyone"),
                        );
                        ui.selectable_value(
                            &mut state.choice,
                            ChoiceMode::Private,
                            model.t("room.private"),
                        );
                        ui.selectable_value(
                            &mut state.choice,
                            ChoiceMode::Discuss,
                            model.t("room.discuss_together"),
                        );
                        ui.selectable_value(
                            &mut state.choice,
                            ChoiceMode::AskHuman,
                            model.t("room.ask_human"),
                        );
                    });
                    if matches!(
                        state.choice,
                        ChoiceMode::One | ChoiceMode::Private | ChoiceMode::AskHuman
                    ) {
                        egui::ComboBox::from_label(model.t("room.target"))
                            .selected_text(
                                agents
                                    .iter()
                                    .find(|(id, _)| id == &state.target)
                                    .map(|(_, name)| name.clone())
                                    .unwrap_or_else(|| model.t("room.target")),
                            )
                            .show_ui(ui, |ui| {
                                for (id, name) in &agents {
                                    ui.selectable_value(&mut state.target, id.clone(), name);
                                }
                            });
                    }
                    if discussion {
                        ui.separator();
                        ui.label(RichText::new(model.t("room.readiness")).strong());
                        for (id, name, ready) in &readiness {
                            let mut checked = *ready;
                            if ui.checkbox(&mut checked, name).changed() {
                                act_ready = Some((id.clone(), checked));
                            }
                        }
                        if round_complete {
                            ui.weak(model.t("room.all_ready"));
                        }
                    }
                    ui.add(
                        egui::TextEdit::multiline(&mut state.input)
                            .hint_text(model.t("room.composer_hint"))
                            .desired_rows(3)
                            .desired_width(f32::INFINITY),
                    );
                    ui.horizontal(|ui| {
                        let can_send = !state.input.trim().is_empty()
                            && !agents.is_empty()
                            && (state.choice == ChoiceMode::Everyone || !state.target.is_empty());
                        if ui
                            .add_enabled(can_send, egui::Button::new(model.t("room.send")))
                            .clicked()
                        {
                            send = true;
                        }
                        if matches!(state.choice, ChoiceMode::One)
                            && ui
                                .add_enabled(
                                    can_send,
                                    egui::Button::new(model.t("transfer.preview.open")),
                                )
                                .clicked()
                        {
                            preview_transfer = true;
                        }
                        if ui.small_button(model.t("transfer.browser.open")).clicked() {
                            transfer_browser = true;
                        }
                        if agents.is_empty() {
                            ui.weak(model.t("room.no_agents"));
                        }
                    });
                    if let Some(notice) = state.notice.as_ref().or(room_notice.as_ref()) {
                        ui.label(RichText::new(notice).color(ui.visuals().warn_fg_color));
                    }
                });
            });
        });

    if let Some((id, muted)) = act_mute
        && let Err(error) = model.room_set_muted(&id, muted)
    {
        state.notice = Some(error);
    }
    if let Some((id, paused)) = act_pause
        && let Err(error) = model.room_set_paused(&id, paused)
    {
        state.notice = Some(error);
    }
    if let Some((id, ready)) = act_ready
        && let Err(error) = model.room_set_ready(&id, ready)
    {
        state.notice = Some(error);
    }
    if add_agent {
        match model.room_add_agent(
            &state.new_name,
            &state.new_role,
            &state.new_model,
            &state.new_provider,
        ) {
            Ok(_) => {
                state.new_name.clear();
                state.new_role.clear();
                state.new_model.clear();
                state.new_provider.clear();
                state.notice = None;
            }
            Err(error) => state.notice = Some(error),
        }
    }
    if resume {
        model.room_resume();
    }
    if interrupt {
        state.notice = model.room_interrupt().err();
    }
    if pass {
        state.notice = model.room_pass().err();
    }
    if let Some((question, answer)) = answer_human {
        match model.room_answer_human(question, &answer) {
            Ok(_) => {
                state.human_answers.remove(&question);
                state.notice = None;
            }
            Err(error) => state.notice = Some(error),
        }
    }
    if preview_transfer {
        match model.preview_room_transfer(&state.target, &state.input) {
            crate::model::CommandOutcome::Ok => state.notice = None,
            crate::model::CommandOutcome::Failed(error) => state.notice = Some(error),
            _ => {}
        }
    }
    if transfer_browser {
        model.open_transfer_browser(crate::model::transfer::TransferSource::Room {
            participant: state.target.clone(),
        });
    }
    if send {
        let choice = match state.choice {
            ChoiceMode::One => ComposerChoice::PublicTo(state.target.clone()),
            ChoiceMode::Everyone => ComposerChoice::AskEveryone,
            ChoiceMode::Private => ComposerChoice::Private(state.target.clone()),
            ChoiceMode::Discuss => {
                state.notice = model.room_discuss(&state.input).err();
                if state.notice.is_none() {
                    state.input.clear();
                }
                state.open = open;
                return;
            }
            ChoiceMode::AskHuman => {
                state.notice = model.room_ask_human(&state.target, &state.input).err();
                if state.notice.is_none() {
                    state.input.clear();
                }
                state.open = open;
                return;
            }
        };
        match model.room_send(choice, &state.input) {
            Ok(_) => {
                state.input.clear();
                state.notice = None;
            }
            Err(error) => state.notice = Some(error),
        }
    }
    state.open = open;
    if !open {
        model.close_room();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::TranslatorStrings;
    use crate::model::Model;
    use egui_kittest::{Harness, kittest::Queryable};
    use rc_core::config::Settings;
    use rc_core::location::Location;

    fn fixture() -> (tempfile::TempDir, Model, RoomUi) {
        fixture_in("en")
    }

    fn fixture_in(language: &str) -> (tempfile::TempDir, Model, RoomUi) {
        let dir = tempfile::tempdir().unwrap();
        let locale_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
        let settings = Settings::default();
        let mut model = Model::boot(
            settings,
            Box::new(TranslatorStrings::discover(&locale_dir, language)),
            Location::local(dir.path()),
            Location::local(dir.path()),
        );
        model.config_dir_override = Some(dir.path().to_path_buf());
        model.open_room();
        model
            .room_add_agent("Anchor", "reviewer", "deepseek:8b", "Ollama")
            .unwrap();
        model
            .room_add_agent("Bridge", "challenger", "deepseek:8b", "DeepSeek API")
            .unwrap();
        let state = RoomUi {
            open: true,
            ..RoomUi::default()
        };
        (dir, model, state)
    }

    #[test]
    fn the_roster_and_composer_are_visible() {
        let (_dir, model, state) = fixture();
        let roster = model.t("room.roster");
        let send = model.t("room.send");
        let mut harness = Harness::builder()
            .allow_missing_glyphs()
            .with_max_steps(32)
            .build_ui_state(
                move |ui: &mut egui::Ui, (model, state): &mut (Model, RoomUi)| {
                    show(ui.ctx(), model, state);
                },
                (model, state),
            );
        harness.run();
        harness.get_by_label(&roster);
        harness.get_by_label("Anchor");
        harness.get_by_label("Bridge");
        harness.get_by_label(&send);
    }

    #[test]
    fn a_streaming_answer_is_visible_and_can_be_interrupted() {
        let (_dir, mut model, state) = fixture();
        let agent = model
            .room()
            .unwrap()
            .participants
            .iter()
            .find(|participant| participant.kind == ParticipantKind::Agent)
            .unwrap()
            .id
            .clone();
        model
            .room_send(ComposerChoice::PublicTo(agent.clone()), "question")
            .unwrap();
        let (_sender, receiver) = std::sync::mpsc::channel();
        if let Some(session) = model.room_session.as_mut() {
            session.notice = None;
            let mut job = crate::model::room::RoomJob::new(agent, receiver, Default::default());
            job.partial = "Half an answer".into();
            session.job = Some(job);
        }
        let interrupt = model.t("room.interrupt");
        let stopped = model.t("room.round_stopped");
        let mut harness = Harness::builder()
            .allow_missing_glyphs()
            .with_max_steps(32)
            .build_ui_state(
                move |ui: &mut egui::Ui, (model, state): &mut (Model, RoomUi)| {
                    show(ui.ctx(), model, state);
                },
                (model, state),
            );
        harness.run();
        harness.get_by_label("Half an answer");
        harness.get_by_label(&interrupt);
        harness.get_by_label(&interrupt).click();
        harness.run();
        let model = &harness.state().0;
        assert!(!model.room_job_running());
        let messages = &model.room().unwrap().messages;
        let partial = messages
            .iter()
            .find(|message| message.text == "Half an answer")
            .expect("the partial text was kept");
        assert!(partial.interrupted);
        harness.get_by_label(&stopped);
    }

    #[test]
    fn a_queued_intervention_is_visible_in_the_room() {
        let (_dir, mut model, state) = fixture();
        let agents: Vec<String> = model
            .room()
            .unwrap()
            .participants
            .iter()
            .filter(|participant| participant.kind == ParticipantKind::Agent)
            .map(|participant| participant.id.clone())
            .collect();
        model
            .room_send(ComposerChoice::PublicTo(agents[0].clone()), "first")
            .unwrap();
        model
            .room_send(ComposerChoice::PublicTo(agents[1].clone()), "queued next")
            .unwrap();
        let queued = model.tf("room.intervention_queued", &[("count", "1")]);
        let mut harness = Harness::builder()
            .allow_missing_glyphs()
            .with_max_steps(32)
            .build_ui_state(
                move |ui: &mut egui::Ui, (model, state): &mut (Model, RoomUi)| {
                    show(ui.ctx(), model, state);
                },
                (model, state),
            );
        harness.run();
        harness.get_by_label("queued next");
        harness.get_by_label(&queued);
    }

    #[test]
    fn a_room_turn_shows_its_window_usage_and_shortening() {
        let (_dir, mut model, state) = fixture();
        let agent = model
            .room()
            .unwrap()
            .participants
            .iter()
            .find(|participant| participant.kind == ParticipantKind::Agent)
            .unwrap()
            .id
            .clone();
        let share = rc_runtime::chat_context::WindowShare {
            window: 1000,
            reserved_output: 100,
            tool_schema: 0,
            tool_result_reserve: 0,
            instructions: 300,
            active_turn: 100,
            history: 50,
        };
        model.room_session.as_mut().unwrap().contexts.insert(
            agent,
            crate::model::room::RoomTurnContext {
                share,
                compacted: true,
                digest_version: Some(2),
                digest_covered_through: Some(12),
                compression: crate::model::room::RoomCompression {
                    mode: rc_core::compression::EconomicMode::Light,
                    mode_source: rc_core::compression::ProfileSource::Factory,
                    trigger: rc_core::compression::CompressionTrigger::Occupancy,
                    occupancy_percent: 55,
                    target_percent: 50,
                    technical: true,
                },
                technical: None,
            },
        );
        let usage = model.tf("room.context_usage", &[("used", "550"), ("window", "1000")]);
        let compacted = model.t("room.context_compacted");
        let digest = model.tf(
            "room.context_digest",
            &[("version", "2"), ("through", "12")],
        );
        let compression = model.tf(
            "room.compression",
            &[
                ("mode", &model.t("compression.mode.light").to_string()),
                (
                    "trigger",
                    &model.t("compression.trigger.occupancy").to_string(),
                ),
            ],
        );
        let mut harness = Harness::builder()
            .allow_missing_glyphs()
            .with_max_steps(32)
            .build_ui_state(
                move |ui: &mut egui::Ui, (model, state): &mut (Model, RoomUi)| {
                    show(ui.ctx(), model, state);
                },
                (model, state),
            );
        harness.run();
        harness.get_by_label(&usage);
        harness.get_by_label(&compacted);
        harness.get_by_label(&digest);
        harness.get_by_label(&compression);
    }
    #[test]
    fn a_pending_human_question_shows_its_asker_and_can_be_answered() {
        let (_dir, mut model, _) = fixture();
        let agent = model
            .room()
            .unwrap()
            .participants
            .iter()
            .find(|participant| participant.kind == ParticipantKind::Agent)
            .unwrap()
            .id
            .clone();
        let question = model
            .room_ask_human(&agent, "Which environment should I target?")
            .unwrap();
        let state = RoomUi {
            open: true,
            human_answers: BTreeMap::from([(question, "staging".into())]),
            ..RoomUi::default()
        };
        let from = model.tf("room.human_from", &[("name", "Anchor")]);
        let heading = model.t("room.human_questions");
        let answer_button = model.t("room.human_answer");
        let mut harness = Harness::builder()
            .allow_missing_glyphs()
            .with_max_steps(32)
            .build_ui_state(
                move |ui: &mut egui::Ui, (model, state): &mut (Model, RoomUi)| {
                    show(ui.ctx(), model, state);
                },
                (model, state),
            );
        harness.run();
        harness.get_by_label(&heading);
        harness.get_by_label(&from);
        assert!(
            harness
                .query_all_by_label("Which environment should I target?")
                .count()
                >= 2,
            "the question is visible in the transcript and in the pending list"
        );
        harness.get_by_label(&answer_button).click();
        harness.run();
        let model = &harness.state().0;
        assert!(model.room_pending_human_questions().is_empty());
        let answer = model
            .room()
            .unwrap()
            .messages
            .iter()
            .find(|message| message.reply_to == Some(question))
            .expect("the owner's answer is linked to the question");
        assert_eq!(answer.author, "owner");
        assert_eq!(answer.text, "staging");
        assert!(harness.state().1.human_answers.is_empty());
    }

    #[test]
    fn the_composer_can_ask_the_human_as_a_named_agent() {
        let (_dir, model, _) = fixture();
        let agent = model
            .room()
            .unwrap()
            .participants
            .iter()
            .find(|participant| participant.kind == ParticipantKind::Agent)
            .unwrap()
            .id
            .clone();
        let state = RoomUi {
            open: true,
            choice: ChoiceMode::AskHuman,
            target: agent.clone(),
            input: "Which environment should I target?".into(),
            ..RoomUi::default()
        };
        let send = model.t("room.send");
        let mut harness = Harness::builder()
            .allow_missing_glyphs()
            .with_max_steps(32)
            .build_ui_state(
                move |ui: &mut egui::Ui, (model, state): &mut (Model, RoomUi)| {
                    show(ui.ctx(), model, state);
                },
                (model, state),
            );
        harness.run();
        harness.get_by_label(&send).click();
        harness.run();
        let model = &harness.state().0;
        let pending = model.room_pending_human_questions();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].author, agent);
        assert_eq!(pending[0].text, "Which environment should I target?");
    }

    #[test]
    fn human_question_controls_are_localized_in_en_cs_and_ar() {
        for language in ["en", "cs", "ar"] {
            let (_dir, mut model, _) = fixture_in(language);
            let agent = model
                .room()
                .unwrap()
                .participants
                .iter()
                .find(|participant| participant.kind == ParticipantKind::Agent)
                .unwrap()
                .id
                .clone();
            let question = model.room_ask_human(&agent, "question").unwrap();
            let state = RoomUi {
                open: true,
                human_answers: BTreeMap::from([(question, "answer".into())]),
                ..RoomUi::default()
            };
            let heading = model.t("room.human_questions");
            let from = model.tf("room.human_from", &[("name", "Anchor")]);
            let answer = model.t("room.human_answer");
            let ask = model.t("room.ask_human");
            let mut harness = Harness::builder()
                .allow_missing_glyphs()
                .with_max_steps(32)
                .build_ui_state(
                    move |ui: &mut egui::Ui, (model, state): &mut (Model, RoomUi)| {
                        show(ui.ctx(), model, state);
                    },
                    (model, state),
                );
            harness.run();
            harness.get_by_label(&heading);
            harness.get_by_label(&from);
            harness.get_by_label(&answer);
            harness.get_by_label(&ask);
        }
    }
}
