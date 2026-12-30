//! Token House personal memory and Memory Album window (AM.5/AM.6), presentation only.
//!
//! This view shows only the profile's own human resident and never triggers inference. Album
//! browsing is organized like a personal album: albums first, then memories and referenced
//! artifacts with annotations and explicit availability. Durable behavior stays in
//! [`crate::model::memory`] and `rc_runtime::memory`.

use crate::model::Model;
use crate::model::memory::{MemoryEditorMode, MemoryUiTab};
use crate::theme::Palette;

enum UiAction {
    Refresh,
    Tab(MemoryUiTab),
    Search,
    Select(String),
    NewJournal,
    StartRevision,
    SaveEditor,
    CancelEditor,
    PutBackend,
    Restore(String, u64),
    Retire,
    Forget,
    CreateAlbum,
    SelectAlbum(String),
    AddSelectedToAlbum,
    RemoveAlbumItem(String),
    MoveAlbumItem(String, i32),
    OfferAction(String, &'static str),
    ShareSelected,
    RevokeShare(String),
    ReadShare(String),
    ExportPreview,
}

pub fn show(ctx: &egui::Context, model: &mut Model, palette: &Palette) -> bool {
    let mut open = model.memory_ui.open;
    egui::Window::new(model.t("memory.window.title"))
        .open(&mut open)
        .resizable(true)
        .default_size([980.0, 700.0])
        .show(ctx, |ui| {
            let mut actions: Vec<UiAction> = Vec::new();
            egui::ScrollArea::vertical().show(ui, |ui| {
                draw_header(ui, model, palette, &mut actions);
                ui.separator();
                draw_tabs(ui, model, palette, &mut actions);
                ui.separator();
                match model.memory_ui.tab {
                    MemoryUiTab::Memories => draw_memories(ui, model, palette, &mut actions),
                    MemoryUiTab::Albums => draw_albums(ui, model, palette, &mut actions),
                    MemoryUiTab::Backend => draw_backend(ui, model, palette, &mut actions),
                    MemoryUiTab::Offers => draw_offers(ui, model, palette, &mut actions),
                    MemoryUiTab::Shares => draw_shares(ui, model, palette, &mut actions),
                    MemoryUiTab::Time => draw_time(ui, model, palette, &mut actions),
                }
            });
            apply(model, actions);
        });
    model.memory_ui.open = open;
    !open
}

fn apply(model: &mut Model, actions: Vec<UiAction>) {
    for action in actions {
        match action {
            UiAction::Refresh => {
                model.memory_refresh();
            }
            UiAction::Tab(tab) => {
                model.memory_ui.tab = tab;
                model.memory_ui.error = None;
            }
            UiAction::Search => {
                model.memory_refresh();
            }
            UiAction::Select(id) => {
                model.memory_select(&id);
            }
            UiAction::NewJournal => model.memory_start_journal(),
            UiAction::StartRevision => model.memory_start_revision(),
            UiAction::SaveEditor => {
                model.memory_save_editor();
            }
            UiAction::CancelEditor => model.memory_cancel_editor(),
            UiAction::PutBackend => {
                model.memory_put_selected_to_backend();
            }
            UiAction::Restore(id, revision) => {
                model.memory_restore_from_backend(&id, revision);
            }
            UiAction::Retire => {
                model.memory_retire_selected();
            }
            UiAction::Forget => {
                model.memory_forget_selected();
            }
            UiAction::CreateAlbum => {
                model.memory_album_create();
            }
            UiAction::SelectAlbum(id) => {
                model.memory_album_select(&id);
            }
            UiAction::AddSelectedToAlbum => {
                model.memory_album_add_selected();
            }
            UiAction::RemoveAlbumItem(id) => {
                model.memory_album_remove_item(&id);
            }
            UiAction::MoveAlbumItem(id, delta) => {
                model.memory_album_move_item(&id, delta);
            }
            UiAction::OfferAction(id, decision) => {
                model.memory_offer_decide(&id, decision);
            }
            UiAction::ShareSelected => {
                model.memory_share_selected();
            }
            UiAction::RevokeShare(id) => {
                model.memory_share_revoke(&id);
            }
            UiAction::ReadShare(id) => {
                model.memory_share_read(&id);
            }
            UiAction::ExportPreview => {
                model.memory_export_preview();
            }
        }
    }
}

fn draw_header(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    actions: &mut Vec<UiAction>,
) {
    ui.heading(model.t("memory.window.title"));
    ui.label(egui::RichText::new(model.t("memory.explain")).color(palette.hidden));
    ui.label(egui::RichText::new(model.t("memory.privacy")).color(palette.hidden));
    if let Some((code, message)) = model.memory_ui.error.clone() {
        ui.label(egui::RichText::new(format!("{code}: {message}")).color(palette.warning));
    }
    if let Some(status) = model.memory_ui.status.clone() {
        ui.label(egui::RichText::new(status).color(palette.accent));
    }
    ui.horizontal_wrapped(|ui| {
        if ui.button(model.t("memory.refresh")).clicked() {
            actions.push(UiAction::Refresh);
        }
        if ui.button(model.t("memory.export.button")).clicked() {
            actions.push(UiAction::ExportPreview);
        }
    });
    if let Some(preview) = model.memory_ui.export_preview.clone() {
        egui::CollapsingHeader::new(model.t("memory.export.title"))
            .default_open(false)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .max_height(180.0)
                    .show(ui, |ui| {
                        ui.monospace(preview);
                    });
            });
    }
}

fn draw_tabs(ui: &mut egui::Ui, model: &mut Model, palette: &Palette, actions: &mut Vec<UiAction>) {
    ui.horizontal_wrapped(|ui| {
        for (tab, key) in [
            (MemoryUiTab::Memories, "memory.tab.memories"),
            (MemoryUiTab::Albums, "memory.tab.albums"),
            (MemoryUiTab::Backend, "memory.tab.backend"),
            (MemoryUiTab::Offers, "memory.tab.offers"),
            (MemoryUiTab::Shares, "memory.tab.shares"),
            (MemoryUiTab::Time, "memory.tab.time"),
        ] {
            let selected = model.memory_ui.tab == tab;
            let label = egui::RichText::new(model.t(key));
            let label = if selected {
                label.strong().color(palette.accent)
            } else {
                label
            };
            if ui.selectable_label(selected, label).clicked() {
                actions.push(UiAction::Tab(tab));
            }
        }
    });
}

fn draw_editor(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    actions: &mut Vec<UiAction>,
) {
    let mode = model.memory_ui.editor_mode.clone();
    if mode == MemoryEditorMode::None {
        return;
    }
    egui::Frame::group(ui.style()).show(ui, |ui| {
        let heading = if matches!(mode, MemoryEditorMode::NewJournal) {
            model.t("memory.editor.new_journal")
        } else {
            model.t("memory.editor.revising")
        };
        ui.label(egui::RichText::new(heading).strong().color(palette.accent));
        ui.label(model.t("memory.editor.title"));
        ui.text_edit_singleline(&mut model.memory_ui.title_input);
        ui.label(model.t("memory.editor.body"));
        ui.add(egui::TextEdit::multiline(&mut model.memory_ui.body_input).desired_rows(4));
        ui.label(model.t("memory.editor.tags"));
        ui.text_edit_singleline(&mut model.memory_ui.tags_input);
        ui.horizontal(|ui| {
            if ui.button(model.t("memory.editor.save")).clicked() {
                actions.push(UiAction::SaveEditor);
            }
            if ui.button(model.t("memory.editor.cancel")).clicked() {
                actions.push(UiAction::CancelEditor);
            }
        });
    });
}

fn draw_memories(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    actions: &mut Vec<UiAction>,
) {
    ui.horizontal(|ui| {
        let search_hint = model.t("memory.search.hint");
        let response = ui.add(
            egui::TextEdit::singleline(&mut model.memory_ui.search)
                .desired_width(280.0)
                .hint_text(search_hint),
        );
        if response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)) {
            actions.push(UiAction::Search);
        }
        if ui.button(model.t("memory.search.button")).clicked() {
            actions.push(UiAction::Search);
        }
        if ui.button(model.t("memory.new_journal")).clicked() {
            actions.push(UiAction::NewJournal);
        }
    });
    draw_editor(ui, model, palette, actions);
    ui.separator();
    ui.columns(2, |columns| {
        columns[0].label(egui::RichText::new(model.t("memory.list.title")).strong());
        if model.memory_ui.memories.is_empty() {
            columns[0].label(egui::RichText::new(model.t("memory.empty")).color(palette.hidden));
        }
        for summary in model.memory_ui.memories.clone() {
            let selected = model.memory_ui.selected_memory.as_deref() == Some(summary.id.as_str());
            let label = format!(
                "{} · {} · {}",
                summary.title,
                model.t(&format!("memory.kind.{}", summary.kind.code())),
                summary.updated_at
            );
            if columns[0].selectable_label(selected, label).clicked() {
                actions.push(UiAction::Select(summary.id.clone()));
            }
        }
        columns[1].label(egui::RichText::new(model.t("memory.detail.title")).strong());
        let Some(detail) = model.memory_ui.detail.clone() else {
            columns[1]
                .label(egui::RichText::new(model.t("memory.detail.none")).color(palette.hidden));
            return;
        };
        let entry = &detail.entry;
        columns[1].label(egui::RichText::new(&entry.title).strong());
        columns[1].label(model.tf(
            "memory.detail.meta",
            &[
                (
                    "kind",
                    &model.t(&format!("memory.kind.{}", entry.kind.code())),
                ),
                (
                    "nature",
                    &model.t(&format!("memory.nature.{}", entry.nature.code())),
                ),
                (
                    "state",
                    &model.t(&format!("memory.state.{}", entry.state.code())),
                ),
                ("revision", &entry.record_revision.to_string()),
            ],
        ));
        columns[1].label(
            model.tf(
                "memory.detail.times",
                &[
                    ("recorded", &entry.created_at.to_string()),
                    ("updated", &entry.updated_at.to_string()),
                    (
                        "event",
                        &entry
                            .event_time
                            .map(|v| v.to_string())
                            .unwrap_or_else(|| "—".into()),
                    ),
                ],
            ),
        );
        if !entry.tags.is_empty() {
            columns[1].label(format!(
                "{}: {}",
                model.t("memory.detail.tags"),
                entry.tags.join(", ")
            ));
        }
        columns[1].label(
            egui::RichText::new(model.t(&format!(
                "memory.provenance.{}",
                detail.entry.author.kind.code()
            )))
            .color(palette.hidden),
        );
        egui::ScrollArea::vertical()
            .max_height(160.0)
            .show(&mut columns[1], |ui| {
                ui.label(&entry.body);
            });
        if let Some(note) = &entry.backend_note {
            columns[1].label(
                egui::RichText::new(format!("{}: {note}", model.t("memory.backend.browse_note")))
                    .color(palette.accent),
            );
        }
        columns[1].label(model.tf(
            "memory.detail.provenance_counts",
            &[
                ("sources", &detail.sources.len().to_string()),
                ("links", &detail.related_links.len().to_string()),
                ("versions", &detail.version_count.to_string()),
            ],
        ));
        for source in &detail.sources {
            columns[1].label(format!(
                "• {}: {} · {}",
                model.t("memory.detail.source"),
                source.reference,
                source.explanation
            ));
        }
        columns[1].label(model.t("memory.note"));
        columns[1].text_edit_singleline(&mut model.memory_ui.note_input);
        columns[1].horizontal_wrapped(|ui| {
            if entry.state == rc_runtime::memory::MemoryState::Active {
                if ui.button(model.t("memory.action.revise")).clicked() {
                    actions.push(UiAction::StartRevision);
                }
                if ui.button(model.t("memory.action.put_backend")).clicked() {
                    actions.push(UiAction::PutBackend);
                }
                if ui.button(model.t("memory.action.retire")).clicked() {
                    actions.push(UiAction::Retire);
                }
            } else if entry.state == rc_runtime::memory::MemoryState::Backend
                && ui.button(model.t("memory.action.restore")).clicked()
            {
                actions.push(UiAction::Restore(entry.id.clone(), entry.record_revision));
            }
        });
        columns[1].separator();
        columns[1].label(model.t("memory.action.forget_explain"));
        let confirm_label = model.t("memory.action.confirm_forget");
        columns[1].checkbox(&mut model.memory_ui.confirm_forget, confirm_label);
        if columns[1].button(model.t("memory.action.forget")).clicked() {
            actions.push(UiAction::Forget);
        }
        columns[1].separator();
        columns[1].label(egui::RichText::new(model.t("memory.share.title")).strong());
        columns[1].label(model.t("memory.shares.recipient"));
        if model.memory_ui.recipients.is_empty() {
            columns[1].label(
                egui::RichText::new(model.t("memory.shares.no_recipients")).color(palette.hidden),
            );
        } else {
            egui::ComboBox::from_id_salt("memory_share_recipient")
                .selected_text(if model.memory_ui.recipient_input.is_empty() {
                    model.t("memory.shares.choose")
                } else {
                    model.memory_ui.recipient_input.clone()
                })
                .show_ui(&mut columns[1], |ui| {
                    for (id, name) in &model.memory_ui.recipients {
                        ui.selectable_value(
                            &mut model.memory_ui.recipient_input,
                            id.clone(),
                            format!("{name} ({id})"),
                        );
                    }
                });
        }
        columns[1].label(model.t("memory.shares.fragment"));
        columns[1].text_edit_singleline(&mut model.memory_ui.fragment_input);
        if columns[1]
            .button(model.t("memory.shares.share_selected"))
            .clicked()
        {
            actions.push(UiAction::ShareSelected);
        }
    });
}

fn draw_albums(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    actions: &mut Vec<UiAction>,
) {
    ui.label(egui::RichText::new(model.t("memory.albums.explain")).color(palette.hidden));
    ui.horizontal(|ui| {
        ui.label(model.t("memory.albums.title"));
        ui.text_edit_singleline(&mut model.memory_ui.album_title_input);
        ui.label(model.t("memory.albums.description"));
        ui.text_edit_singleline(&mut model.memory_ui.album_description_input);
        if ui.button(model.t("memory.albums.create")).clicked() {
            actions.push(UiAction::CreateAlbum);
        }
    });
    ui.separator();
    ui.columns(2, |columns| {
        columns[0].label(egui::RichText::new(model.t("memory.albums.list")).strong());
        if model.memory_ui.albums.is_empty() {
            columns[0]
                .label(egui::RichText::new(model.t("memory.albums.empty")).color(palette.hidden));
        }
        for album in model.memory_ui.albums.clone() {
            let selected = model.memory_ui.selected_album.as_deref() == Some(album.id.as_str());
            let label = format!(
                "{} · {} {}",
                album.title,
                album.item_count,
                model.t("memory.albums.items")
            );
            if columns[0].selectable_label(selected, label).clicked() {
                actions.push(UiAction::SelectAlbum(album.id.clone()));
            }
        }
        columns[0].separator();
        columns[0].label(model.t("memory.albums.note"));
        columns[0].text_edit_singleline(&mut model.memory_ui.note_input);
        let has_selection = model.memory_ui.selected_memory.is_some();
        if columns[0]
            .add_enabled(
                has_selection,
                egui::Button::new(model.t("memory.albums.add_selected")),
            )
            .clicked()
        {
            actions.push(UiAction::AddSelectedToAlbum);
        }
        let Some(view) = model.memory_ui.album_view.clone() else {
            columns[1]
                .label(egui::RichText::new(model.t("memory.albums.select")).color(palette.hidden));
            return;
        };
        columns[1].label(egui::RichText::new(&view.album.title).strong());
        if let Some(description) = &view.album.description {
            columns[1].label(description);
        }
        columns[1].label(model.tf(
            "memory.albums.order",
            &[(
                "order",
                &model.t(&format!("memory.albums.order.{}", view.album.order.code())),
            )],
        ));
        if view.items.is_empty() {
            columns[1].label(
                egui::RichText::new(model.t("memory.albums.no_items")).color(palette.hidden),
            );
        }
        for item in &view.items {
            egui::Frame::group(columns[1].style()).show(&mut columns[1], |ui| {
                match &item.item {
                    rc_runtime::memory::AlbumItemKind::Memory { memory_id } => {
                        if let Some(memory) = &item.memory {
                            ui.label(egui::RichText::new(&memory.title).strong());
                            ui.label(memory.snippet.clone());
                        } else {
                            ui.label(
                                egui::RichText::new(format!(
                                    "{} · {memory_id}",
                                    model.t("memory.albums.missing")
                                ))
                                .color(palette.warning),
                            );
                        }
                    }
                    rc_runtime::memory::AlbumItemKind::Artifact {
                        label, reference, ..
                    } => {
                        ui.label(
                            egui::RichText::new(format!(
                                "{}: {label}",
                                model.t("memory.albums.artifact")
                            ))
                            .strong(),
                        );
                        ui.label(reference.clone());
                    }
                }
                ui.label(
                    egui::RichText::new(format!(
                        "{}: {}",
                        model.t("memory.albums.availability"),
                        model.t(&format!("memory.albums.availability.{}", item.availability))
                    ))
                    .color(if item.available {
                        palette.hidden
                    } else {
                        palette.warning
                    }),
                );
                if let Some(annotation) = &item.annotation {
                    ui.label(format!(
                        "{}: {annotation}",
                        model.t("memory.albums.annotation")
                    ));
                }
                ui.horizontal_wrapped(|ui| {
                    if ui.button(model.t("memory.albums.move_up")).clicked() {
                        actions.push(UiAction::MoveAlbumItem(item.item_id.clone(), -1));
                    }
                    if ui.button(model.t("memory.albums.move_down")).clicked() {
                        actions.push(UiAction::MoveAlbumItem(item.item_id.clone(), 1));
                    }
                    if ui.button(model.t("memory.albums.remove")).clicked() {
                        actions.push(UiAction::RemoveAlbumItem(item.item_id.clone()));
                    }
                });
            });
        }
    });
}

fn draw_backend(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    actions: &mut Vec<UiAction>,
) {
    ui.label(egui::RichText::new(model.t("memory.backend.explain")).color(palette.hidden));
    if model.memory_ui.backend_items.is_empty() {
        ui.label(egui::RichText::new(model.t("memory.backend.empty")).color(palette.hidden));
    }
    for summary in model.memory_ui.backend_items.clone() {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.label(egui::RichText::new(&summary.title).strong());
            ui.label(summary.snippet.clone());
            if let Some(note) = &summary.backend_note {
                ui.label(format!("{}: {note}", model.t("memory.backend.browse_note")));
            }
            ui.horizontal(|ui| {
                if ui.button(model.t("memory.action.restore")).clicked() {
                    actions.push(UiAction::Restore(
                        summary.id.clone(),
                        summary.record_revision,
                    ));
                }
                if ui.button(model.t("memory.action.open")).clicked() {
                    actions.push(UiAction::Select(summary.id.clone()));
                    actions.push(UiAction::Tab(MemoryUiTab::Memories));
                }
            });
        });
    }
}

fn draw_offers(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    actions: &mut Vec<UiAction>,
) {
    ui.label(egui::RichText::new(model.t("memory.offers.explain")).color(palette.hidden));
    if model.memory_ui.offers.is_empty() {
        ui.label(egui::RichText::new(model.t("memory.offers.empty")).color(palette.hidden));
    }
    for offer in model.memory_ui.offers.clone() {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.label(
                egui::RichText::new(format!(
                    "{} · {}",
                    offer.title,
                    model.t(&format!("memory.offer_status.{}", offer.status.code()))
                ))
                .strong(),
            );
            ui.label(&offer.body);
            ui.label(model.tf("memory.offers.reason", &[("reason", &offer.reason)]));
            let decidable = matches!(
                offer.status,
                rc_runtime::memory::MemoryOfferStatus::Pending
                    | rc_runtime::memory::MemoryOfferStatus::Deferred
            );
            if decidable {
                ui.horizontal_wrapped(|ui| {
                    if ui.button(model.t("memory.offers.accept")).clicked() {
                        actions.push(UiAction::OfferAction(offer.id.clone(), "accept"));
                    }
                    if ui.button(model.t("memory.offers.decline")).clicked() {
                        actions.push(UiAction::OfferAction(offer.id.clone(), "decline"));
                    }
                    if ui.button(model.t("memory.offers.defer")).clicked() {
                        actions.push(UiAction::OfferAction(offer.id.clone(), "defer"));
                    }
                });
            }
        });
    }
}

fn draw_shares(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    actions: &mut Vec<UiAction>,
) {
    ui.label(egui::RichText::new(model.t("memory.shares.explain")).color(palette.hidden));
    ui.label(egui::RichText::new(model.t("memory.shares.own")).strong());
    if model.memory_ui.shares.is_empty() {
        ui.label(egui::RichText::new(model.t("memory.shares.empty")).color(palette.hidden));
    }
    for share in model.memory_ui.shares.clone() {
        ui.horizontal_wrapped(|ui| {
            let active = share.revoked_at.is_none()
                && share
                    .expires_at
                    .is_none_or(|expires| expires > chrono::Local::now().timestamp());
            ui.label(format!(
                "{} · {} → {} ({})",
                model.t(&format!("memory.share_scope.{}", share.scope.code())),
                share.owner_resident_id,
                share.recipient_resident_id,
                model.t(if active {
                    "memory.shares.active"
                } else {
                    "memory.shares.inactive"
                })
            ));
            if active && ui.button(model.t("memory.shares.revoke")).clicked() {
                actions.push(UiAction::RevokeShare(share.id.clone()));
            }
        });
    }
    ui.separator();
    ui.label(egui::RichText::new(model.t("memory.shares.received")).strong());
    if model.memory_ui.received_shares.is_empty() {
        ui.label(egui::RichText::new(model.t("memory.shares.no_received")).color(palette.hidden));
    }
    for summary in model.memory_ui.received_shares.clone() {
        ui.horizontal_wrapped(|ui| {
            ui.label(format!(
                "{} · {} → {} ({})",
                model.t(&format!("memory.share_scope.{}", summary.scope.code())),
                summary.owner_resident_id,
                summary.recipient_resident_id,
                model.t(if summary.active {
                    "memory.shares.active"
                } else {
                    "memory.shares.inactive"
                })
            ));
            if summary.active && ui.button(model.t("memory.shares.read")).clicked() {
                actions.push(UiAction::ReadShare(summary.id.clone()));
            }
        });
    }
    if let Some(view) = model.memory_ui.read_share.clone() {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.label(egui::RichText::new(&view.title).strong());
            if let Some(body) = &view.body {
                ui.label(body);
            }
            if let Some(fragment) = &view.fragment {
                ui.label(fragment);
            }
            if view.delivered_copy {
                ui.label(model.t("memory.shares.delivered_copy"));
            } else {
                ui.label(model.t("memory.shares.revocable_view"));
            }
            if let Some(album) = &view.album {
                for item in &album.items {
                    ui.label(format!(
                        "• {} · {}",
                        model.t(&format!("memory.albums.availability.{}", item.availability)),
                        item.memory
                            .as_ref()
                            .map(|m| m.title.clone())
                            .unwrap_or_else(|| "—".into())
                    ));
                }
            }
        });
    }
}

fn draw_time(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    _actions: &mut Vec<UiAction>,
) {
    let Some(facts) = model.memory_ui.time_facts.clone() else {
        ui.label(egui::RichText::new(model.t("memory.time.empty")).color(palette.hidden));
        return;
    };
    ui.label(egui::RichText::new(model.t("memory.time.explain")).color(palette.hidden));
    ui.label(
        model.tf(
            "memory.time.created",
            &[(
                "value",
                &facts
                    .resident_created_at
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "—".into()),
            )],
        ),
    );
    ui.label(model.tf(
        "memory.time.counts",
        &[
            ("active", &facts.active_memory_count.to_string()),
            ("backend", &facts.backend_memory_count.to_string()),
            ("retired", &facts.retired_memory_count.to_string()),
            ("albums", &facts.album_count.to_string()),
            ("offers", &facts.offer_pending_count.to_string()),
        ],
    ));
    ui.label(
        model.tf(
            "memory.time.memories",
            &[
                (
                    "first",
                    &facts
                        .first_memory_at
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "—".into()),
                ),
                (
                    "latest",
                    &facts
                        .most_recent_memory_at
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "—".into()),
                ),
            ],
        ),
    );
    ui.label(
        model.tf(
            "memory.time.sessions",
            &[
                ("count", &facts.session_count.to_string()),
                (
                    "first",
                    &facts
                        .first_session_at
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "—".into()),
                ),
                (
                    "last",
                    &facts
                        .last_session_at
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "—".into()),
                ),
            ],
        ),
    );
    ui.label(model.t("memory.time.runtime_unavailable"));
    for note in &facts.notes {
        ui.label(egui::RichText::new(note).color(palette.hidden));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_runtime::durable_tasks::SqliteTaskStore;
    use rc_runtime::session_store::{SESSION_DATABASE_FILE, profile_identity};

    #[test]
    fn memory_window_labels_have_localizations_and_rtl_safe_keys() {
        for key in [
            "memory.window.title",
            "memory.explain",
            "memory.privacy",
            "memory.tab.memories",
            "memory.tab.albums",
            "memory.tab.backend",
            "memory.tab.offers",
            "memory.tab.shares",
            "memory.tab.time",
            "memory.editor.new_journal",
            "memory.album.availability.forgotten",
            "memory.shares.revocable_view",
            "memory.time.runtime_unavailable",
        ] {
            let fallback = key.replace("memory.album.availability", "memory.albums.availability");
            let translator = rc_i18n::Translator::new(rc_i18n::english(), Vec::new());
            let translated = translator.t(&fallback);
            assert!(
                !translated.is_empty() && translated != fallback,
                "missing {key}"
            );
        }
        // The window itself can open and draw without a resident (shows setup guidance, no panic).
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        std::fs::create_dir_all(&profile).unwrap();
        let profile_id = profile_identity(&profile);
        let store =
            SqliteTaskStore::open_for_profile(profile.join(SESSION_DATABASE_FILE), &profile_id)
                .unwrap();
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(dir.path()),
            Location::local(dir.path()),
        );
        model.durable_task_store = Some(store);
        model.config_dir_override = Some(profile);
        model.task_evidence_root = Some(dir.path().join("task-evidence"));
        model.memory_ui.open = true;
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let palette = Palette::dark();
            show(ui.ctx(), &mut model, &palette);
        });
        output.textures_delta.clear();
        assert!(model.memory_ui.open);
    }
}
