//! Named snapshots of the conversation (CHAT.2).
//!
//! The rolling record is one automatic recovery point; a named snapshot is a deliberate copy the
//! owner keeps. Snapshots are listed across conversations, because a named copy must survive a
//! clean restart that starts a new conversation. Restoring one replaces the transcript and draft
//! but never sends, starts a job or reconstructs a grant. The window is intentionally small: save,
//! restore, delete, and a second click before either destructive action.

use super::ChatUi;
use crate::model::Model;
use egui::{Context, RichText};

pub(super) fn window(ctx: &Context, model: &mut Model, state: &mut ChatUi) {
    if !state.snapshots_open {
        return;
    }
    let mut open = true;
    egui::Window::new(model.t("ai.chat.snapshots.title"))
        .id(egui::Id::unique("chat-named-snapshots"))
        .open(&mut open)
        .default_width(520.0)
        .resizable(true)
        .show(ctx, |ui| {
            ui.label(model.t("ai.chat.snapshots.warning"));
            let list = model.chat_all_recovery_snapshots();
            if list.snapshots.is_empty() && list.unreadable.is_empty() {
                ui.add_space(4.0);
                ui.weak(model.t("ai.chat.snapshots.empty"));
            } else {
                egui::ScrollArea::vertical()
                    .max_height(220.0)
                    .show(ui, |ui| {
                        for snapshot in &list.snapshots {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new(&snapshot.name).strong());
                                if ui
                                    .add_enabled(
                                        !model.chat_is_running(),
                                        egui::Button::new(model.t("ai.chat.snapshots.restore")),
                                    )
                                    .clicked()
                                {
                                    state.snapshot_confirm_restore = Some((
                                        snapshot.conversation.clone(),
                                        snapshot.name.clone(),
                                    ));
                                    state.snapshot_confirm_delete = None;
                                }
                                if ui.button(model.t("ai.chat.snapshots.delete")).clicked() {
                                    state.snapshot_confirm_delete = Some((
                                        snapshot.conversation.clone(),
                                        snapshot.name.clone(),
                                    ));
                                    state.snapshot_confirm_restore = None;
                                }
                            });
                            let date = chrono::DateTime::from_timestamp(snapshot.saved_at, 0)
                                .map(|stamp| {
                                    stamp
                                        .with_timezone(&chrono::Local)
                                        .format("%Y-%m-%d %H:%M")
                                        .to_string()
                                })
                                .unwrap_or_default();
                            let mut meta = model.tf(
                                "ai.chat.snapshots.meta",
                                &[
                                    ("date", &date),
                                    ("model", &snapshot.model),
                                    ("count", &snapshot.lines.to_string()),
                                ],
                            );
                            if snapshot.conversation != model.chat_conversation_id() {
                                meta.push_str(" · ");
                                meta.push_str(&model.t("ai.chat.snapshots.other"));
                            }
                            ui.weak(meta);
                            ui.add_space(6.0);
                        }
                    });
                if !list.unreadable.is_empty() {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(model.tf(
                            "ai.chat.snapshots.unreadable",
                            &[("names", &list.unreadable.join(", "))],
                        ))
                        .color(ui.visuals().warn_fg_color),
                    );
                }
            }

            if let Some((conversation, name)) = state.snapshot_confirm_restore.clone() {
                ui.separator();
                ui.label(
                    RichText::new(
                        model.tf("ai.chat.snapshots.confirm_restore", &[("name", &name)]),
                    )
                    .strong(),
                );
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            !model.chat_is_running(),
                            egui::Button::new(model.t("ai.chat.snapshots.confirm")),
                        )
                        .clicked()
                    {
                        state.snapshot_notice = Some(
                            match model.chat_restore_recovery_snapshot_from(&conversation, &name) {
                                Ok(()) => model.t("ai.chat.snapshots.restored"),
                                Err(error) => {
                                    model.tf("ai.chat.snapshots.failed", &[("reason", &error)])
                                }
                            },
                        );
                        state.snapshot_confirm_restore = None;
                    }
                    if ui.button(model.t("ai.chat.snapshots.cancel")).clicked() {
                        state.snapshot_confirm_restore = None;
                    }
                });
            }

            if let Some((conversation, name)) = state.snapshot_confirm_delete.clone() {
                ui.separator();
                ui.label(
                    RichText::new(model.tf("ai.chat.snapshots.confirm_delete", &[("name", &name)]))
                        .strong(),
                );
                ui.horizontal(|ui| {
                    if ui
                        .button(model.t("ai.chat.snapshots.delete_confirm"))
                        .clicked()
                    {
                        state.snapshot_notice = Some(
                            match model.chat_delete_recovery_snapshot_from(&conversation, &name) {
                                Ok(true) => model.t("ai.chat.snapshots.deleted"),
                                Ok(false) => model.t("ai.chat.snapshots.missing"),
                                Err(error) => {
                                    model.tf("ai.chat.snapshots.failed", &[("reason", &error)])
                                }
                            },
                        );
                        state.snapshot_confirm_delete = None;
                    }
                    if ui.button(model.t("ai.chat.snapshots.cancel")).clicked() {
                        state.snapshot_confirm_delete = None;
                    }
                });
            }

            ui.separator();
            let can_save =
                model.chat_can_save_recovery_snapshot() && !state.snapshot_name.trim().is_empty();
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut state.snapshot_name)
                        .hint_text(model.t("ai.chat.snapshots.name_hint"))
                        .desired_width(220.0),
                );
                if ui
                    .add_enabled(
                        can_save,
                        egui::Button::new(model.t("ai.chat.snapshots.save")),
                    )
                    .clicked()
                {
                    let name = state.snapshot_name.trim().to_string();
                    state.snapshot_notice = Some(match model.chat_save_recovery_snapshot(&name) {
                        Ok(()) => {
                            state.snapshot_name.clear();
                            model.t("ai.chat.snapshots.saved")
                        }
                        Err(error) => model.tf("ai.chat.snapshots.failed", &[("reason", &error)]),
                    });
                }
            });
            if !model.chat_can_save_recovery_snapshot() {
                ui.weak(model.t("ai.chat.snapshots.nothing"));
            }
            if let Some(notice) = &state.snapshot_notice {
                ui.add_space(4.0);
                ui.label(RichText::new(notice).color(ui.visuals().warn_fg_color));
            }
        });
    state.snapshots_open = open;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::chat_window::ChatUi;
    use egui_kittest::{Harness, kittest::Queryable};
    use rc_core::{config::Settings, location::Location};

    #[test]
    fn the_window_lists_a_saved_snapshot_by_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(dir.path()),
            Location::local(dir.path()),
        );
        model.config_dir_override = Some(dir.path().to_path_buf());
        model.attach_chat_recovery_at(dir.path().join("chat-recovery"));
        model
            .chat_session
            .push(crate::model::chat::Speaker::User, "a question");
        model.chat_session.input = "a draft".into();
        model
            .chat_save_recovery_snapshot("Předávání")
            .expect("a snapshot");

        let state = ChatUi {
            snapshots_open: true,
            ..ChatUi::default()
        };
        let mut harness = Harness::builder()
            .allow_missing_glyphs()
            .with_max_steps(32)
            .build_ui_state(
                move |ui, (model, state)| window(ui.ctx(), model, state),
                (model, state),
            );
        harness.run();
        assert!(
            harness.query_by_label("Předávání").is_some(),
            "the snapshot name is listed"
        );
    }
}
