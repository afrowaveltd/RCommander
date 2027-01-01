//! Modal dialog rendering.

use crate::model::dialogs::*;
use crate::model::{CommandOutcome, Model, ResetScope};
use egui::{Context, RichText};
use rc_core::config::SavedConnection;
use rc_runtime::project_transfer::TransferMode;

fn transfer_preview(
    ui: &mut egui::Ui,
    model: &mut Model,
    _state: &mut TransferPreviewState,
) -> DialogAction {
    let Some(pending) = model.pending_transfer().cloned() else {
        return DialogAction::Close;
    };
    let preview = pending.preview();
    ui.label(RichText::new(model.t("transfer.preview.target")).strong());
    ui.label(pending.target_label.clone());
    ui.label(model.tf(
        "transfer.preview.destination",
        &[
            ("account", &preview.destination_account),
            ("endpoint", &preview.destination_endpoint),
        ],
    ));
    let mode_label = match pending.mode() {
        Some(TransferMode::FullHistory) => model.t("transfer.preview.full"),
        Some(TransferMode::ReducedContextWithLookup) => model.t("transfer.preview.reduced"),
        None => model.t("transfer.preview.paused"),
    };
    ui.label(RichText::new(mode_label).strong());
    ui.label(
        model.tf(
            "transfer.preview.size",
            &[
                ("history", &preview.history_tokens.to_string()),
                ("outgoing", &preview.projected_outgoing_tokens.to_string()),
                (
                    "window",
                    &preview
                        .working_context_tokens
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| model.t("transfer.unknown_window")),
                ),
                (
                    "usable",
                    &preview
                        .usable_tokens
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| model.t("transfer.unknown_window")),
                ),
            ],
        ),
    );
    ui.label(
        model.tf(
            "transfer.preview.remaining",
            &[(
                "tokens",
                &preview
                    .remaining_context_tokens
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| model.t("transfer.unknown_window")),
            )],
        ),
    );
    if let Some(shortfall) = preview.shortfall_tokens {
        ui.label(model.tf(
            "transfer.preview.shortfall",
            &[("shortfall", &shortfall.to_string())],
        ));
    }
    ui.label(model.tf(
        "transfer.preview.included",
        &[
            ("count", &preview.included_entry_ids.len().to_string()),
            ("omitted", &preview.omissions.len().to_string()),
        ],
    ));
    if !preview.omissions.is_empty() {
        ui.label(RichText::new(model.t("transfer.preview.reduced_note")).italics());
    }
    if let Some(reason) = pending.paused_reason() {
        ui.label(RichText::new(model.t(reason.code())).color(ui.visuals().warn_fg_color));
    }
    ui.add_space(6.0);
    let mut action = DialogAction::None;
    ui.horizontal(|ui| {
        let approve = model.t("transfer.preview.approve");
        if ui
            .add_enabled(pending.can_approve(), egui::Button::new(approve))
            .clicked()
        {
            let outcome = model.confirm_pending_transfer();
            action = if matches!(outcome, CommandOutcome::Failed(_))
                && model.pending_transfer().is_some()
            {
                // History or destination changed: keep the dialog open on the freshly rebuilt
                // preview; the owner must approve the new digest explicitly.
                DialogAction::None
            } else {
                DialogAction::Close
            };
        }
        if action == DialogAction::None && ui.button(model.t("transfer.preview.cancel")).clicked() {
            model.cancel_pending_transfer();
            action = DialogAction::Close;
        }
    });
    action
}

fn transfer_uncertain(
    ui: &mut egui::Ui,
    model: &mut Model,
    state: &mut TransferUncertainState,
) -> DialogAction {
    let record = &state.record;
    ui.label(RichText::new(model.t("transfer.uncertain.heading")).strong());
    ui.label(
        model.tf(
            "transfer.uncertain.summary",
            &[
                ("id", &record.transfer_id),
                ("model", &record.destination_model),
                ("provider", &record.destination_provider),
                (
                    "started",
                    &record
                        .provider_started_at
                        .or(record.dispatch_started_at)
                        .unwrap_or_default()
                        .to_string(),
                ),
                (
                    "phase",
                    &model.t(match record.phase {
                        rc_runtime::project_transfer::TransferPhase::Dispatching => {
                            "transfer.phase.dispatching"
                        }
                        rc_runtime::project_transfer::TransferPhase::ProviderStarted => {
                            "transfer.phase.provider_started"
                        }
                        _ => "transfer.phase.unknown",
                    }),
                ),
            ],
        ),
    );
    ui.label(model.tf(
        "transfer.uncertain.destination",
        &[
            ("account", &record.destination_account),
            ("endpoint", &record.destination_endpoint),
        ],
    ));
    ui.label(
        model.tf(
            "transfer.uncertain.when",
            &[
                ("prepared", &record.prepared_at.to_string()),
                (
                    "dispatch",
                    &record
                        .dispatch_started_at
                        .map(|t| t.to_string())
                        .unwrap_or_else(|| "-".into()),
                ),
                (
                    "provider",
                    &record
                        .provider_started_at
                        .map(|t| t.to_string())
                        .unwrap_or_else(|| "-".into()),
                ),
            ],
        ),
    );
    ui.label(
        RichText::new(model.t(match record.phase {
            rc_runtime::project_transfer::TransferPhase::ProviderStarted => {
                "transfer.uncertain.may_have_charged"
            }
            _ => "transfer.uncertain.not_confirmed_sent",
        }))
        .color(ui.visuals().warn_fg_color),
    );
    ui.label(RichText::new(model.t("transfer.uncertain.isolation")).italics());
    ui.add_space(6.0);
    let mut action = DialogAction::None;
    ui.horizontal(|ui| {
        if ui.button(model.t("transfer.uncertain.resolve")).clicked() {
            let outcome = model.resolve_uncertain_transfer(&state.source, &record.preview_digest);
            if !matches!(outcome, CommandOutcome::Failed(_)) {
                action = DialogAction::Close;
            }
        }
        if action == DialogAction::None && ui.button(model.t("transfer.preview.cancel")).clicked() {
            action = DialogAction::Close;
        }
    });
    action
}

fn context_details(
    ui: &mut egui::Ui,
    model: &mut Model,
    _state: &mut ContextDetailsState,
) -> DialogAction {
    let indicator = model.chat_context_indicator();
    let measurement = &indicator.measurement;
    let unknown = model.t("context.unknown");
    let show = |value: Option<u64>| {
        value
            .map(|value| value.to_string())
            .unwrap_or_else(|| unknown.clone())
    };
    ui.label(
        RichText::new(format!(
            "{} {}",
            indicator.state.glyph(),
            model.t(indicator.state.code())
        ))
        .strong(),
    );
    if !indicator.model_label.is_empty() {
        ui.label(RichText::new(&indicator.model_label).strong());
    }
    ui.label(model.tf(
        "context.details.capacity",
        &[
            ("capacity", &show(measurement.max_context_tokens)),
            ("input", &show(measurement.max_input_tokens)),
            ("output", &show(measurement.max_output_tokens)),
            ("source", &model.t(measurement.capacity_source.code())),
        ],
    ));
    ui.label(
        model.tf(
            "context.details.occupancy",
            &[
                ("occupied", &measurement.total_tokens.to_string()),
                ("usable", &show(measurement.usable_capacity_tokens)),
                (
                    "percent",
                    &measurement
                        .occupancy_percent
                        .map(|percent| percent.to_string())
                        .unwrap_or_else(|| unknown.clone()),
                ),
                ("remaining", &show(measurement.remaining_tokens)),
                ("accuracy", &model.t(measurement.accuracy.code())),
            ],
        ),
    );
    ui.separator();
    let rows = [
        (
            "context.component.instructions",
            measurement.instructions_tokens,
        ),
        ("context.component.history", measurement.history_tokens),
        ("context.component.documents", measurement.document_tokens),
        ("context.component.tools", measurement.tool_schema_tokens),
        (
            "context.component.tool_results",
            measurement.tool_result_tokens,
        ),
        (
            "context.component.active_turn",
            measurement.active_turn_tokens,
        ),
        (
            "context.component.overhead",
            measurement.other_overhead_tokens,
        ),
        (
            "context.component.output",
            measurement.output_reserve_tokens,
        ),
        (
            "context.component.reasoning",
            measurement.reasoning_reserve_tokens,
        ),
        (
            "context.component.generation",
            measurement.generation_reserve_tokens,
        ),
    ];
    for (key, tokens) in rows {
        ui.label(model.tf(key, &[("tokens", &tokens.to_string())]));
    }
    if measurement.reasoning_inside_output_budget {
        ui.label(RichText::new(model.t("context.details.reasoning_shared")).italics());
    }
    ui.separator();
    ui.label(model.tf(
        "context.details.technical",
        &[
            (
                "enabled",
                &if indicator.technical.enabled {
                    model.t("context.enabled")
                } else {
                    model.t("context.disabled")
                },
            ),
            ("trigger", &indicator.technical.trigger_percent.to_string()),
            ("target", &indicator.technical.target_percent.to_string()),
        ],
    ));
    ui.label(
        model.tf(
            "context.details.compression",
            &[
                (
                    "last",
                    &indicator
                        .last_compression
                        .clone()
                        .unwrap_or_else(|| model.t("context.compression.none")),
                ),
                ("freed", &indicator.freed_tokens.to_string()),
            ],
        ),
    );
    if let Some(billed) = measurement.cumulative_billed_tokens {
        ui.label(model.tf("context.details.billed", &[("tokens", &billed.to_string())]));
    }
    ui.label(RichText::new(model.t("context.details.note")).italics());
    ui.add_space(6.0);
    if ui.button(model.t("transfer.preview.cancel")).clicked() {
        return DialogAction::Close;
    }
    DialogAction::None
}

fn transfer_browser(
    ui: &mut egui::Ui,
    model: &mut Model,
    state: &mut TransferBrowserState,
) -> DialogAction {
    const PAGE: usize = 15;
    let total = model.transfer_browser_len(&state.source);
    if state.offset >= total && total > 0 {
        state.offset = ((total - 1) / PAGE) * PAGE;
    }
    let rows = model.transfer_browser_rows(&state.source, state.offset, PAGE);
    ui.label(model.tf(
        "transfer.browser.page",
        &[
            ("from", &state.offset.saturating_add(1).to_string()),
            ("to", &(state.offset + rows.len()).to_string()),
            ("total", &total.to_string()),
        ],
    ));
    ui.label(RichText::new(model.t("transfer.browser.note")).italics());
    let mut chosen: Option<(String, u64)> = None;
    egui::ScrollArea::vertical()
        .id_salt("transfer_browser_rows")
        .max_height(220.0)
        .show(ui, |ui| {
            for row in &rows {
                let state_label = if row.included {
                    model.t("transfer.browser.included")
                } else if let Some(reason) = &row.omission_reason {
                    model.t(match reason {
                        rc_runtime::project_transfer::OmissionReason::Capacity => {
                            "transfer.omission.capacity"
                        }
                        rc_runtime::project_transfer::OmissionReason::ReferenceOnly => {
                            "transfer.omission.reference_only"
                        }
                        rc_runtime::project_transfer::OmissionReason::Redacted(_) => {
                            "transfer.omission.redacted"
                        }
                        rc_runtime::project_transfer::OmissionReason::Unavailable(_) => {
                            "transfer.omission.unavailable"
                        }
                    })
                } else {
                    model.t("transfer.browser.omitted")
                };
                let lookup = if row.lookup_available {
                    model.t("transfer.browser.lookup_available")
                } else {
                    model.t("transfer.browser.lookup_unavailable")
                };
                let label = format!(
                    "[{} r{}] {} {} {} {} {}",
                    row.id,
                    row.revision,
                    row.author,
                    match row.role {
                        rc_runtime::project_transfer::EntryRole::User => "user",
                        rc_runtime::project_transfer::EntryRole::Assistant => "assistant",
                        rc_runtime::project_transfer::EntryRole::System => "system",
                    },
                    row.kind.label(),
                    state_label,
                    lookup
                );
                let selected = state
                    .selected
                    .as_ref()
                    .is_some_and(|(id, revision)| id == &row.id && *revision == row.revision);
                if ui.selectable_label(selected, label).clicked() {
                    chosen = Some((row.id.clone(), row.revision));
                }
            }
        });
    if let Some((id, revision)) = chosen {
        state.error = None;
        model.transfer_browser_select(state, &id, revision);
    }
    ui.horizontal(|ui| {
        if ui
            .add_enabled(
                state.offset > 0,
                egui::Button::new(model.t("transfer.browser.prev")),
            )
            .clicked()
        {
            state.offset = state.offset.saturating_sub(PAGE);
        }
        if ui
            .add_enabled(
                state.offset + PAGE < total,
                egui::Button::new(model.t("transfer.browser.next")),
            )
            .clicked()
        {
            state.offset += PAGE;
        }
    });
    if let Some(error) = &state.error {
        ui.label(RichText::new(error).color(ui.visuals().warn_fg_color));
    }
    if let Some((id, revision)) = &state.selected {
        ui.separator();
        ui.label(
            RichText::new(model.tf(
                "transfer.browser.selected",
                &[("id", id), ("revision", &revision.to_string())],
            ))
            .strong(),
        );
        if let Some(detail) = &state.detail {
            egui::ScrollArea::vertical()
                .id_salt("transfer_browser_detail")
                .max_height(160.0)
                .show(ui, |ui| {
                    ui.label(detail);
                });
        }
        if !state.neighbors.is_empty() {
            ui.label(RichText::new(model.t("transfer.browser.neighbors")).strong());
            for neighbor in &state.neighbors {
                let preview: String = neighbor.content.chars().take(400).collect();
                ui.label(format!(
                    "[{} r{} {}] {}",
                    neighbor.id, neighbor.revision, neighbor.author, preview
                ));
            }
        }
    }
    ui.add_space(6.0);
    if ui.button(model.t("transfer.preview.cancel")).clicked() {
        return DialogAction::Close;
    }
    DialogAction::None
}

#[cfg(test)]
mod plugins_tests;
#[cfg(test)]
mod responsiveness_tests;
#[cfg(test)]
mod search_mode_tests;
#[cfg(test)]
mod workspace_tests;

/// What the dialog layer wants the application to do next.
#[derive(Clone, Debug, PartialEq)]
pub enum DialogAction {
    None,
    Close,
    Run,
    Command(String),
    OpenOptions(OptionsTab),
    /// Open the wallet form above the dialog that asked for a credential.
    OpenWallet(Option<&'static str>),
    /// Open the FTP/SFTP connect dialog above the settings page that asked for it.
    OpenFtpConnect,
    EndMcpSession(String),
    ConfirmMcpSessionEnd,
    ConfirmDeveloperScope,
}

/// Draw the topmost dialog, if any, and apply the user's decision.
pub fn show(ctx: &Context, model: &mut Model) -> DialogAction {
    let Some(mut dialog) = model.dialogs.last().cloned() else {
        return DialogAction::None;
    };
    let mut action = DialogAction::None;
    let mut open = true;
    let title = title_for(model, &dialog);
    let settings = matches!(
        &dialog,
        Dialog::Options(_) | Dialog::ButtonBar(_) | Dialog::ViewModes(_)
    );
    let keys = SettingsKeys::capture(ctx);
    let mut window = egui::Window::new(title).open(&mut open).collapsible(false);
    if settings {
        let id = match &dialog {
            Dialog::Options(_) => "settings_options",
            Dialog::ButtonBar(_) => "settings_button_bar",
            _ => "settings_view_modes",
        };
        let viewport = ctx.content_rect();
        let default_size = settings_size(viewport.size());
        let maximum = (viewport.size() - egui::vec2(16.0, 40.0)).max(egui::Vec2::splat(1.0));
        window = window
            .id(egui::Id::unique(id))
            .default_pos(viewport.center() - default_size * 0.5)
            .default_size(default_size)
            .min_size(if matches!(&dialog, Dialog::Options(_)) {
                egui::vec2(600.0, 300.0).min(maximum)
            } else {
                egui::vec2(360.0, 260.0).min(maximum)
            })
            .max_size(maximum)
            .constrain_to(viewport)
            .resizable(true);
    } else {
        window = window
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .resizable(true)
            .default_width(460.0);
        if matches!(&dialog, Dialog::UnlockSecrets(_)) {
            // The wallet form can be opened from a floating window (Hugging Face browser,
            // Providers); it must never hide behind the surface that asked for it.
            window = window.order(egui::Order::Foreground);
        }
    }
    window.show(ctx, |ui| {
        action = match &mut dialog {
            Dialog::WorkspaceRecovery(state) => workspace_recovery(ui, model, state),
            Dialog::WorkspaceReview(state) => workspace_review(ui, model, state),
            Dialog::OpenWith(state) => open_with(ui, model, state),
            Dialog::Transfer(state) => transfer(ui, model, state),
            Dialog::Overwrite(state) => overwrite(ui, model, state),
            Dialog::MakeDir(state) => mkdir(ui, model, state),
            Dialog::Rename(state) => rename(ui, model, state),
            Dialog::Delete(state) => delete(ui, model, state),
            Dialog::Search(state) => search(ui, model, state),
            Dialog::Pack(state) => pack(ui, model, state),
            Dialog::Unpack(state) => unpack(ui, model, state),
            Dialog::MultiRename(state) => multi_rename(ui, model, state),
            Dialog::Attributes(state) => attributes(ui, model, state),
            Dialog::Comment(state) => comment(ui, model, state),
            Dialog::Hotlist(state) => hotlist(ui, model, state),
            Dialog::Options(state) => options(ui, model, state, keys),
            Dialog::QuickAiSetup(state) => super::ai_wizards::quick_setup(ui, model, state),
            Dialog::AiDiagnostics(state) => super::ai_wizards::diagnostics(ui, model, state),
            Dialog::FtpConnect(state) => ftp(ui, model, state),
            Dialog::Synchronize(state) => sync(ui, model, state),
            Dialog::History(state) => history(ui, model, state),
            Dialog::MaskPrompt(state) => mask_prompt(ui, model, state),
            Dialog::Compare(state) => compare(ui, model, state),
            Dialog::Tree(state) => tree(ui, model, state),
            Dialog::ButtonBar(state) => button_bar(ui, model, state, keys),
            Dialog::ViewModes(state) => view_modes(ui, model, state, keys),
            Dialog::Split(state) => split(ui, model, state),
            Dialog::Combine(state) => combine(ui, model, state),
            Dialog::Checksum(state) => checksum(ui, model, state),
            Dialog::VerifyChecksum(state) => verify_checksum(ui, model, state),
            Dialog::CompareFiles(state) => compare_files(ui, model, state),
            Dialog::Duplicates(state) => duplicates(ui, model, state),
            Dialog::UnlockSecrets(state) => unlock_secrets(ui, model, state),
            Dialog::GitConfig(state) => git_config(ui, model, state),
            Dialog::GitCommit(state) => git_commit(ui, model, state),
            Dialog::GitBranches(state) => git_branches(ui, model, state),
            Dialog::GitRemote(state) => git_remote(ui, model, state),
            Dialog::GitClone(state) => git_clone(ui, model, state),
            Dialog::AgentApproval(state) => agent_approval(ui, model, state),
            Dialog::WorkloadApproval(state) => workload_approval(ui, model, state),
            Dialog::AgentInbox(state) => agent_inbox(ui, model, state),
            Dialog::NewWorkload(state) => new_workload(ui, model, state),
            Dialog::WorkloadRescue(state) => workload_rescue(ui, model, state),
            Dialog::AiModel(state) => ai_model(ui, model, state),
            Dialog::Encode(state) => encode_dialog(ui, model, state),
            Dialog::Decode(state) => decode_dialog(ui, model, state),
            Dialog::SaveSelection(state) => save_selection(ui, model, state),
            Dialog::LoadSelection(state) => load_selection(ui, model, state),
            Dialog::LanguagePicker => language_picker(ui, model),
            Dialog::About => about(ui, model),
            Dialog::McpSessionEnd(action) => mcp_session_end(ui, model, action),
            Dialog::DeveloperScopeReview(review) => developer_scope_review(ui, model, review),
            Dialog::Confirm {
                message,
                action: confirm_action,
                ..
            } => confirm(ui, model, message, *confirm_action),
            Dialog::Progress(state) => progress(ui, model, state),
            Dialog::HostTrust(state) => host_trust(ui, model, state),
            Dialog::TransferPreview(state) => transfer_preview(ui, model, state),
            Dialog::TransferUncertain(state) => transfer_uncertain(ui, model, state),
            Dialog::TransferBrowser(state) => transfer_browser(ui, model, state),
            Dialog::ContextDetails(state) => context_details(ui, model, state),
        };
    });
    if !open {
        // The window's × was pressed: close this dialog instead of writing the
        // state back (the previous code ignored `open` and the × did nothing).
        if matches!(dialog, Dialog::HostTrust(_)) {
            // Closing an identity question is a decision, not silence: the worker is
            // blocked on the answer, so an unanswered question has to cancel.
            model.answer_host_trust(rc_remote::HostTrustDecision::Cancel);
        }
        if matches!(dialog, Dialog::TransferPreview(_)) {
            model.cancel_pending_transfer();
        }
        model.dialogs.pop();
        return DialogAction::Close;
    }
    if let Some(target) = model.dialogs.pop() {
        let updated = replace_dialog(dialog, target);
        model.dialogs.push(updated);
    }
    match action {
        DialogAction::Close => {
            model.dialogs.pop();
            DialogAction::Close
        }
        DialogAction::OpenOptions(tab) => {
            model.open_options_on(tab);
            DialogAction::None
        }
        DialogAction::OpenWallet(reason) => {
            model.open_wallet_dialog(reason);
            DialogAction::None
        }
        DialogAction::OpenFtpConnect => {
            model.open_dialog(Dialog::FtpConnect(FtpConnectState::default()));
            DialogAction::None
        }
        DialogAction::EndMcpSession(server) => {
            model.request_mcp_session_end(McpSessionEnd::Server(server));
            DialogAction::None
        }
        DialogAction::ConfirmMcpSessionEnd => match model.confirm_mcp_session_end() {
            CommandOutcome::Quit => DialogAction::Command("rc_Quit".into()),
            _ => DialogAction::None,
        },
        DialogAction::ConfirmDeveloperScope => {
            model.confirm_developer_scope();
            DialogAction::None
        }
        other => other,
    }
}

fn workspace_recovery(
    ui: &mut egui::Ui,
    model: &mut Model,
    state: &mut WorkspaceRecoveryState,
) -> DialogAction {
    if let Some(error) = &state.error {
        ui.label(error);
    }
    if let Some(id) = &state.discard {
        ui.label(model.t("workspace.checkpoint.discard_confirm"));
        if ui.button(model.t("dialog.yes")).clicked() {
            match model.discard_workspace_checkpoint(id) {
                Ok(()) => {
                    state.entries.retain(|entry| &entry.id != id);
                    state.error = None;
                }
                Err(error) => state.error = Some(error),
            }
            state.discard = None;
        }
        if ui.button(model.t("dialog.no")).clicked() {
            state.discard = None;
        }
        return DialogAction::None;
    }
    if let Some(result) = &state.inspected {
        egui::ScrollArea::vertical()
            .max_height(380.0)
            .show(ui, |ui| {
                ui.label(result.as_ref());
            });
        if ui.button(model.t("workspace.checkpoint.back")).clicked() {
            state.inspected = None;
        }
        return DialogAction::None;
    }
    if state.entries.is_empty() {
        ui.label(model.t("workspace.checkpoint.empty"));
    }
    let can_open = !model.has_workspace() && !model.chat_is_running();
    let mut resume = None;
    egui::ScrollArea::vertical()
        .max_height(400.0)
        .show(ui, |ui| {
            for entry in &state.entries {
                ui.label(egui::RichText::new(&entry.objective).strong());
                if let Some(error) = &entry.error {
                    ui.label(error);
                } else {
                    ui.label(model.t(entry.state_key));
                    ui.label(model.tf(
                        entry.unit.coverage_key(),
                        &[
                            ("processed", &entry.confirmed.to_string()),
                            ("total", &entry.total.to_string()),
                        ],
                    ));
                    if let Some(notice) = &entry.pending_notice {
                        ui.label(notice);
                    }
                }
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(
                            entry.error.is_none(),
                            egui::Button::new(model.t("workspace.checkpoint.inspect")),
                        )
                        .clicked()
                    {
                        match model.inspect_workspace_checkpoint(&entry.id) {
                            Ok(text) => {
                                state.inspected = Some(text.into());
                                state.error = None;
                            }
                            Err(error) => state.error = Some(error),
                        }
                    }
                    if ui
                        .add_enabled(
                            can_open
                                && entry.error.is_none()
                                && entry.state_key != "workspace.checkpoint.complete",
                            egui::Button::new(model.t("workspace.checkpoint.resume")),
                        )
                        .clicked()
                    {
                        resume = Some((entry.id.clone(), false));
                    }
                    if ui
                        .add_enabled(
                            can_open && entry.error.is_none(),
                            egui::Button::new(model.t("workspace.checkpoint.restart")),
                        )
                        .clicked()
                    {
                        resume = Some((entry.id.clone(), true));
                    }
                    if ui.button(model.t("workspace.checkpoint.discard")).clicked() {
                        state.discard = Some(entry.id.clone());
                    }
                });
                ui.separator();
            }
        });
    if let Some((id, restart)) = resume {
        match model.recover_workspace_analysis(&id, restart) {
            crate::model::CommandOutcome::Failed(error) => state.error = Some(error),
            _ => return DialogAction::Close,
        }
    }
    DialogAction::None
}

/// Height the file list and the diff share. A vertical separator inside a horizontal layout takes
/// the whole height it is offered, so the row must be given a bounded one: an unbounded row pushes
/// the Apply/Cancel buttons out of the dialog, which is exactly what a review must never do.
const REVIEW_ROW_HEIGHT: f32 = 340.0;

/// The review dialog: the changed files on the left, their diff on the right.
///
/// The diff is the point. "This file differs" is not a review; `+ one line, - one line, here they
/// are` is. Files that did not change are listed greyed out and unticked, because a review that
/// hides them makes the user wonder what happened to them.
fn workspace_review(
    ui: &mut egui::Ui,
    model: &mut Model,
    state: &mut WorkspaceReviewState,
) -> DialogAction {
    use crate::model::workspacereview::diff_marker;
    use rc_core::diff::DiffLine;
    let palette = crate::theme::Palette::for_model(model);

    ui.label(
        egui::RichText::new(state.review.summary())
            .small()
            .color(palette.hidden),
    );
    if state.review.is_clean() {
        ui.label(egui::RichText::new(model.t("workspace.review.clean")).color(palette.archive));
    }
    if !state.review.note.is_empty() {
        ui.label(
            egui::RichText::new(&state.review.note)
                .small()
                .color(palette.hidden),
        );
    }
    ui.separator();
    // A finished check is collected before the review is borrowed, so the record can be stored
    // without holding a borrow of the items it describes.
    if state.job.relative().is_some() {
        state.finish_validation();
    }
    if state.job.relative().is_some() {
        // Keep drawing while a check runs, so "checking…" becomes its result without the owner
        // having to move the mouse.
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(50));
    }
    let mut apply = false;
    // Optional validation is requested from the row, but started after the review borrow ends:
    // starting one needs the state, and the row is reading the items.
    let mut validation_request: Option<(String, rc_core::validate::ValidationPlan)> = None;
    let mut cancel_check = false;
    let mut approve_check = false;
    let mut decline_check = false;
    // Everything the row needs to know about validation, gathered before the borrow.
    let validation = {
        let current = state.review.items.get(state.selected);
        let plan = current.map_or_else(
            || rc_core::validate::ValidationPlan::Unsupported {
                reason: String::new(),
            },
            |item| rc_core::validate::plan(&item.original),
        );
        let record = current
            .and_then(|item| state.validation_for(&item.relative, item))
            .cloned();
        let stale = record.is_none()
            && current.is_some_and(|item| state.validation.contains_key(&item.relative));
        let running =
            current.is_some_and(|item| state.job.relative() == Some(item.relative.as_str()));
        ValidationView {
            plan,
            record,
            stale,
            running,
            pending: state.pending.is_some(),
        }
    };
    let row = egui::vec2(
        ui.available_width(),
        ui.available_height().min(REVIEW_ROW_HEIGHT),
    );
    ui.allocate_ui_with_layout(row, egui::Layout::left_to_right(egui::Align::TOP), |ui| {
        // The list: a tick per file, plus what changed about it.
        ui.vertical(|ui| {
            ui.set_min_width(300.0);
            egui::ScrollArea::vertical()
                .max_height(300.0)
                .id_salt("workspace_review_list")
                .show(ui, |ui| {
                    for (index, item) in state.review.items.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            let mut tick = item.approved;
                            let enabled = item.blocked.is_none() && item.changed();
                            let checkbox =
                                ui.add_enabled(enabled, egui::Checkbox::without_text(&mut tick));
                            if checkbox.changed() {
                                item.approved = tick;
                            }
                            let label =
                                ui.selectable_label(state.selected == index, &item.relative);
                            checkbox.labelled_by(label.id);
                            if label.clicked() {
                                state.selected = index;
                            }
                            let summary = if item.binary {
                                model.t("workspace.review.binary").to_string()
                            } else {
                                item.diff.summary()
                            };
                            let colour = if item.blocked.is_some() {
                                palette.warning
                            } else {
                                palette.hidden
                            };
                            ui.label(egui::RichText::new(summary).small().color(colour));
                        });
                    }
                });
        });
        ui.separator();
        // The diff of the selected file.
        // The current file is taken mutably: the ticks are the whole point of the view.
        let selected_index = state.selected;

        ui.vertical(|ui| match state.review.items.get_mut(selected_index) {
            Some(item) => {
                if let Some(reason) = &item.blocked {
                    ui.label(egui::RichText::new(reason).color(palette.warning));
                }
                if item.binary {
                    ui.label(
                        egui::RichText::new(model.t("workspace.review.binary.hint"))
                            .small()
                            .color(palette.hidden),
                    );
                } else {
                    // The syntax verdict sits above the diff: a parser catches what a reader would
                    // have to notice, and a file with a syntax error is not pre-ticked.
                    match &item.syntax {
                        rc_core::validate::Verdict::Valid => {
                            ui.label(
                                egui::RichText::new(model.t("workspace.review.syntax.ok"))
                                    .small()
                                    .color(palette.archive),
                            );
                        }
                        rc_core::validate::Verdict::Broken(message) => {
                            ui.label(egui::RichText::new(message).small().color(palette.warning));
                        }
                        rc_core::validate::Verdict::Unknown => {}
                    }
                    // Optional validation: one check of this candidate, asked for explicitly. What
                    // would run is shown before it runs, and a program waits for its own approval.
                    match &validation.plan {
                        rc_core::validate::ValidationPlan::Unsupported { reason } => {
                            ui.label(
                                egui::RichText::new(
                                    model.tf(
                                        "workspace.validate.unsupported",
                                        &[("reason", reason)],
                                    ),
                                )
                                .small()
                                .color(palette.hidden),
                            );
                        }
                        plan => {
                            ui.horizontal(|ui| {
                                if validation.running {
                                    ui.label(
                                        egui::RichText::new(model.t("workspace.validate.running"))
                                            .small()
                                            .color(palette.accent),
                                    );
                                    if ui.button(model.t("workspace.validate.cancel")).clicked() {
                                        cancel_check = true;
                                    }
                                } else if ui
                                    .add_enabled(
                                        !validation.pending,
                                        egui::Button::new(model.t("workspace.validate.run")),
                                    )
                                    .clicked()
                                {
                                    validation_request =
                                        Some((item.relative.clone(), plan.clone()));
                                }
                                if let Some(command) = plan.command_line() {
                                    ui.label(
                                        egui::RichText::new(model.tf(
                                            "workspace.validate.would_run",
                                            &[("command", &command)],
                                        ))
                                        .small()
                                        .monospace()
                                        .color(palette.hidden),
                                    );
                                }
                            });
                            // The result, or why it no longer applies.
                            if let Some(record) = &validation.record {
                                let colour = if record.outcome.is_passed() {
                                    palette.archive
                                } else {
                                    palette.warning
                                };
                                ui.label(
                                    egui::RichText::new(model.tf(
                                        "workspace.validate.result",
                                        &[("label", record.outcome.label())],
                                    ))
                                    .small()
                                    .color(colour),
                                );
                                if let Some(detail) = record.outcome.detail() {
                                    ui.label(
                                        egui::RichText::new(detail)
                                            .small()
                                            .monospace()
                                            .color(palette.foreground),
                                    );
                                }
                                ui.label(
                                    egui::RichText::new(model.t("workspace.validate.note"))
                                        .small()
                                        .color(palette.hidden),
                                );
                            } else if validation.stale {
                                ui.label(
                                    egui::RichText::new(model.t("workspace.validate.stale"))
                                        .small()
                                        .color(palette.warning),
                                );
                            }
                        }
                    }
                    // The blocked state is read before the loop: the loop borrows the hunks
                    // mutably, and `item.blocked` would borrow all of `item`.
                    let blocked = item.blocked.is_some();
                    egui::ScrollArea::both()
                        .max_height(320.0)
                        .id_salt("workspace_review_diff")
                        .show(ui, |ui| {
                            for hunk_index in 0..item.hunks.len() {
                                // A tick per hunk: "this change yes, that one no" is a real answer.
                                let mut toggled = false;
                                let mut taken = item.hunks[hunk_index].taken;
                                let header = item.hunks[hunk_index].header.clone();
                                ui.horizontal(|ui| {
                                    let checkbox = ui.add_enabled(
                                        !blocked,
                                        egui::Checkbox::without_text(&mut taken),
                                    );
                                    if checkbox.changed() {
                                        toggled = true;
                                    }
                                    let heading = ui.label(
                                        egui::RichText::new(&header)
                                            .monospace()
                                            .small()
                                            .color(palette.accent),
                                    );
                                    checkbox.labelled_by(heading.id);
                                });
                                if toggled {
                                    item.hunks[hunk_index].taken = taken;
                                    // The file is written only if at least one hunk is taken.
                                    item.approved = item.hunks.iter().any(|hunk| hunk.taken);
                                }
                                for line in &item.hunks[hunk_index].lines {
                                    let marker = diff_marker(line);
                                    let colour = match line {
                                        DiffLine::Added(_) => palette.archive,
                                        DiffLine::Removed(_) => palette.readonly,
                                        DiffLine::Skipped(_) => palette.hidden,
                                        DiffLine::Same(_) => palette.foreground,
                                    };
                                    let text = match line {
                                        DiffLine::Same(content)
                                        | DiffLine::Added(content)
                                        | DiffLine::Removed(content) => {
                                            format!("{marker} {content}")
                                        }
                                        DiffLine::Skipped(count) => {
                                            format!("… {count} line(s) unchanged")
                                        }
                                    };
                                    ui.label(egui::RichText::new(text).monospace().color(colour));
                                }
                            }
                        });
                }
            }
            None => {
                ui.label(egui::RichText::new(model.t("workspace.review.none")));
            }
        });
    });
    // Starting a program check needs the owner's second, explicit approval. The request is
    // recorded first, then the approval is drawn, then the answer is acted on — in one frame, so
    // the owner sees the command they are approving immediately.
    if let Some(request) = validation_request {
        if request.1.needs_approval() {
            state.pending = Some(crate::model::dialogs::PendingValidation {
                relative: request.0,
                plan: request.1,
            });
        } else {
            // An in-process parse starts no program, so there is nothing to approve separately.
            start_workspace_check(model, state, &request.0, request.1);
        }
    }
    if let Some(pending) = state.pending.clone() {
        ui.separator();
        ui.label(
            egui::RichText::new(
                model.tf("workspace.validate.approve", &[("file", &pending.relative)]),
            )
            .color(palette.warning),
        );
        if let Some(command) = pending.command() {
            ui.label(
                egui::RichText::new(command)
                    .monospace()
                    .small()
                    .color(palette.foreground),
            );
        }
        if let Some(reason) = pending.reason() {
            ui.label(egui::RichText::new(reason).small().color(palette.hidden));
        }
        ui.label(
            egui::RichText::new(model.t("workspace.validate.separate"))
                .small()
                .color(palette.hidden),
        );
        ui.horizontal(|ui| {
            if ui.button(model.t("workspace.validate.confirm")).clicked() {
                approve_check = true;
            }
            if ui.button(model.t("workspace.validate.decline")).clicked() {
                decline_check = true;
            }
        });
    }
    if decline_check {
        state.pending = None;
    }
    if approve_check && let Some(pending) = state.pending.take() {
        start_workspace_check(model, state, &pending.relative, pending.plan);
    }
    if cancel_check {
        state.job.cancel();
    }
    if !state.status.is_empty() {
        ui.separator();
        ui.label(egui::RichText::new(&state.status).color(palette.warning));
    }
    ui.separator();
    let mut cancel = false;
    ui.horizontal(|ui| {
        let count = state.review.approved().len();
        let label = model.tf("workspace.review.apply", &[("count", &count.to_string())]);
        if ui
            .add_enabled(count > 0, egui::Button::new(label))
            .clicked()
        {
            apply = true;
        }
        if ui.button(model.t("dialog.config.cancel")).clicked() {
            cancel = true;
        }
    });
    if cancel {
        return DialogAction::Close;
    }
    if apply {
        match model.apply_workspace_review(&state.review) {
            crate::model::CommandOutcome::Ok => return DialogAction::Close,
            crate::model::CommandOutcome::Failed(message) => state.status = message,
            _ => {}
        }
    }
    DialogAction::None
}

/// What the review row needs to know about the selected candidate's check.
struct ValidationView {
    plan: rc_core::validate::ValidationPlan,
    record: Option<crate::model::dialogs::ValidationRecord>,
    /// A record exists but describes a different candidate, or a partial selection.
    stale: bool,
    running: bool,
    /// A program check is waiting for its own approval.
    pending: bool,
}

/// Start one check of the staged candidate.
///
/// An external check is a side effect, so it is written to the audit log with the approval that
/// allowed it; the in-process parse is not.
fn start_workspace_check(
    model: &mut Model,
    state: &mut WorkspaceReviewState,
    relative: &str,
    plan: rc_core::validate::ValidationPlan,
) {
    let Some(item) = state
        .review
        .items
        .iter()
        .find(|item| item.relative == relative)
        .cloned()
    else {
        return;
    };
    if plan.needs_approval() {
        model.audit().record(
            "workspace candidate check",
            "execute",
            &item.original.display().to_string(),
            "",
            rc_core::audit::Verdict::Allowed,
            "approved in the workspace review",
        );
    }
    state.drop_validation(relative);
    state.job = crate::model::dialogs::ValidationJob::start(
        relative.to_string(),
        &item,
        plan,
        rc_core::validate::Limits::default(),
    );
    // The first frame after starting must not wait for the owner to move the mouse.
    // (`workspace_review` requests a repaint while a job is in flight.)
}

/// The "open with" chooser: a searchable list of the desktop's applications.
fn open_with(ui: &mut egui::Ui, model: &mut Model, state: &mut OpenWithState) -> DialogAction {
    let palette = crate::theme::Palette::for_model(model);
    ui.label(
        egui::RichText::new(state.path.display().to_string())
            .monospace()
            .small(),
    );
    if state.apps.is_empty() {
        ui.separator();
        ui.label(egui::RichText::new(model.t("dialog.openwith.none")).color(palette.warning));
        ui.label(
            egui::RichText::new(model.t("dialog.openwith.none.hint"))
                .small()
                .color(palette.hidden),
        );
        let (_, cancel) = buttons(ui, model);
        return if cancel {
            DialogAction::Close
        } else {
            DialogAction::None
        };
    }
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut state.filter)
                .desired_width(240.0)
                .hint_text(model.t("dialog.openwith.filter")),
        );
        ui.label(
            egui::RichText::new(model.tf(
                "prompt.count",
                &[("count", &state.visible().len().to_string())],
            ))
            .small()
            .color(palette.hidden),
        );
    });
    ui.separator();
    let mut chosen: Option<usize> = None;
    let names: Vec<String> = state.visible().iter().map(|app| app.name.clone()).collect();
    let selected = state.selected;
    egui::ScrollArea::vertical()
        .max_height(220.0)
        .auto_shrink([false, true])
        .id_salt("open_with_list")
        .show(ui, |ui| {
            for (index, name) in names.iter().enumerate() {
                if ui.selectable_label(index == selected, name).clicked() {
                    chosen = Some(index);
                }
            }
        });
    if let Some(index) = chosen {
        state.selected = index;
    }
    let mut action = DialogAction::None;
    // A double click or Enter opens; so does the button, which is what a keyboard user reaches for.
    if ui.input(|i| i.key_pressed(egui::Key::Enter)) && !chosen.is_some() {
        chosen = Some(state.selected);
    }
    ui.separator();
    ui.horizontal(|ui| {
        if ui.button(model.t("dialog.openwith.open")).clicked() {
            chosen = Some(state.selected);
        }
        if ui.button(model.t("dialog.config.cancel")).clicked() {
            action = DialogAction::Close;
        }
    });
    if let Some(index) = chosen
        && let Some(app) = state.visible().get(index).copied()
    {
        let plan = app.command_for(&state.path);
        let action = rc_core::desktop::Action::OpenWith {
            path: state.path.clone(),
            app: plan.program.clone(),
        };
        // An application whose `Exec` had more than the program name is run as-is.
        let started = if plan.args.is_empty() {
            crate::system_open::run(&action)
        } else {
            crate::system_open::run_plan(&plan)
        };
        match started {
            Ok(started) => {
                let message = model.tf("status.opening", &[("what", &started.what)]);
                model.report(message);
                return DialogAction::Close;
            }
            Err(error) => {
                let message = model.tf("status.open.failed", &[("path", ""), ("error", &error)]);
                model.report_error(message);
            }
        }
    }
    action
}

fn replace_dialog(new: Dialog, old: Dialog) -> Dialog {
    // Keep the edited state, but preserve the variant identity of the old one.
    match (new, old) {
        (Dialog::Transfer(mut a), Dialog::Transfer(_)) => {
            a.sources.sort();
            Dialog::Transfer(a)
        }
        (a, _) => a,
    }
}

fn title_for(model: &Model, dialog: &Dialog) -> String {
    let key = match dialog {
        Dialog::WorkspaceRecovery(_) => "workspace.checkpoint.title",
        Dialog::WorkspaceReview(_) => "workspace.review.title",
        Dialog::OpenWith(_) => "dialog.openwith.title",
        Dialog::Transfer(state) => state.title_key(),
        Dialog::Overwrite(_) => "dialog.overwrite.title",
        Dialog::MakeDir(_) => "dialog.mkdir.title",
        Dialog::Rename(_) => "dialog.rename.title",
        Dialog::Delete(_) => "dialog.delete.title",
        Dialog::Search(_) => "dialog.search.title",
        Dialog::Pack(_) => "cmd.pack",
        Dialog::Unpack(_) => "cmd.unpack",
        Dialog::MultiRename(_) => "dialog.multi_rename.title",
        Dialog::Attributes(_) => "cmd.attributes",
        Dialog::Comment(_) => "cmd.edit_comment",
        Dialog::Hotlist(_) => "cmd.hotlist",
        Dialog::Options(_) => "dialog.config.title",
        Dialog::QuickAiSetup(_) => "ai.quick.title",
        Dialog::AiDiagnostics(_) => "ai.diag.title",
        Dialog::History(_) => "cmd.history",
        Dialog::MaskPrompt(_) => "cmd.select_user_spec",
        Dialog::Compare(_) => "cmd.compare_dirs",
        Dialog::Tree(_) => "cmd.cd_tree",
        Dialog::ButtonBar(_) => "cmd.button_bar",
        Dialog::ViewModes(_) => "cmd.custom_column_view",
        Dialog::Split(_) => "cmd.split_file",
        Dialog::Combine(_) => "cmd.combine_files",
        Dialog::Checksum(_) => "cmd.checksums",
        Dialog::VerifyChecksum(_) => "cmd.verify_checksums",
        Dialog::CompareFiles(_) => "cmd.compare_by_content",
        Dialog::Duplicates(_) => "cmd.duplicates",
        Dialog::UnlockSecrets(_) => "dialog.secrets.title",
        Dialog::GitConfig(_) => "git.title",
        Dialog::GitCommit(_) => "git.commit.title",
        Dialog::GitBranches(_) => "git.branches.title",
        Dialog::GitRemote(_) => "git.remote.title",
        Dialog::GitClone(_) => "git.clone.title",
        Dialog::AgentApproval(_) => "agent.approval.title",
        Dialog::WorkloadApproval(_) => "workload.approval.title",
        Dialog::AgentInbox(_) => "inbox.title",
        Dialog::NewWorkload(_) => "workload.proposal.title",
        Dialog::WorkloadRescue(_) => "workload.rescue.title",
        Dialog::AiModel(_) => "ai.model.title",
        Dialog::Encode(_) => "cmd.encode",
        Dialog::Decode(_) => "cmd.decode",
        Dialog::SaveSelection(_) => "cmd.save_selection",
        Dialog::LoadSelection(_) => "cmd.restore_selection",
        Dialog::FtpConnect(state) if state.password_session.is_some() => "session.password_title",
        Dialog::FtpConnect(_) => "ftp.connect",
        Dialog::Synchronize(_) => "cmd.sync_dirs",
        Dialog::LanguagePicker => return "Language (Ctrl+L)".to_string(),
        Dialog::About => "cmd.about",
        Dialog::McpSessionEnd(_) => "mcp.session.end.title",
        Dialog::DeveloperScopeReview(_) => "dev.scope.review",
        Dialog::Confirm { title_key, .. } => title_key.as_str(),
        Dialog::Progress(state) => state.title_key.as_str(),
        Dialog::HostTrust(state) => state.title_key(),
        Dialog::TransferPreview(_) => "transfer.preview.title",
        Dialog::TransferUncertain(_) => "transfer.uncertain.title",
        Dialog::TransferBrowser(_) => "transfer.browser.title",
        Dialog::ContextDetails(_) => "context.details.title",
    };
    model.t(key)
}

/// This is a recovery surface: native language names, explicit language codes,
/// and a stable English heading do not depend on the broken/unknown locale.
fn language_picker(ui: &mut egui::Ui, model: &mut Model) -> DialogAction {
    let mut languages = std::collections::BTreeMap::new();
    let english = rc_i18n::english();
    languages.insert("en".to_owned(), english.meta().selector_label());
    if let Ok(locales) = rc_i18n::Translator::load_dir(&crate::paths::locales_dir()) {
        for locale in locales {
            languages.insert(locale.code().to_owned(), locale.meta().selector_label());
        }
    }
    let current = model.strings.language();
    let mut chosen = None;
    egui::ScrollArea::vertical()
        .max_height(340.0)
        .show(ui, |ui| {
            for (code, name) in languages {
                if ui
                    .selectable_label(current == code, format!("{name} [{code}]"))
                    .clicked()
                {
                    chosen = Some(code);
                }
            }
        });
    if let Some(code) = chosen
        && model.set_language(&code)
    {
        // An options draft below the picker must not undo the rescue on OK.
        for dialog in &mut model.dialogs {
            if let Dialog::Options(state) = dialog {
                state.language_choice = code.clone();
                state.draft.language = code.clone();
            }
        }
        return DialogAction::Close;
    }
    ui.separator();
    if ui
        .button(format!("{} / Esc", model.t("dialog.config.cancel")))
        .clicked()
        || ui.input(|input| input.key_pressed(egui::Key::Escape))
    {
        return DialogAction::Close;
    }
    DialogAction::None
}

fn buttons(ui: &mut egui::Ui, model: &Model) -> (bool, bool) {
    let mut ok = false;
    let mut cancel = false;
    ui.horizontal(|ui| {
        if ui.button(model.t("dialog.config.ok")).clicked() {
            ok = true;
        }
        if ui.button(model.t("dialog.config.cancel")).clicked() {
            cancel = true;
        }
    });
    // Enter confirms a dialog; Esc cancels (unless a text field has the focus,
    // in which case egui consumes the key itself).
    if ui.memory(|m| m.focused()).is_none() {
        if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            ok = true;
        }
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            cancel = true;
        }
    }
    (ok, cancel)
}

fn transfer(ui: &mut egui::Ui, model: &mut Model, state: &mut TransferDialogState) -> DialogAction {
    ui.label(model.t("dialog.copy.to"));
    ui.add(egui::TextEdit::singleline(&mut state.destination).desired_width(f32::INFINITY));
    ui.label(state.summary());
    ui.checkbox(&mut state.background, model.t("dialog.copy.background"));
    ui.checkbox(&mut state.verify, model.t("dialog.copy.verify"));
    ui.checkbox(&mut state.preserve_times, model.t("dialog.copy.options"));
    ui.checkbox(
        &mut state.stop_on_error,
        model.t("dialog.copy.stop_on_error"),
    );
    ui.horizontal(|ui| {
        ui.label(model.t("dialog.copy.priority"));
        ui.add(egui::DragValue::new(&mut state.priority).range(0..=9));
    });
    ui.horizontal(|ui| {
        ui.label(model.t("dialog.copy.rate_limit"));
        ui.add(
            egui::TextEdit::singleline(&mut state.rate_limit_mib)
                .desired_width(80.0)
                .hint_text(model.t("dialog.copy.rate_limit_hint")),
        );
    });
    ui.horizontal_wrapped(|ui| {
        ui.label(model.t("dialog.copy.overwrite_all"));
        for (mode, key) in [
            (rc_core::ops::OverwriteMode::Fail, "dialog.copy.mode_fail"),
            (
                rc_core::ops::OverwriteMode::Overwrite,
                "dialog.copy.mode_overwrite",
            ),
            (rc_core::ops::OverwriteMode::Skip, "dialog.copy.mode_skip"),
            (
                rc_core::ops::OverwriteMode::Rename,
                "dialog.copy.mode_rename",
            ),
            (
                rc_core::ops::OverwriteMode::Append,
                "dialog.copy.mode_append",
            ),
        ] {
            ui.radio_value(&mut state.overwrite, mode, model.t(key));
        }
    });
    let (ok, cancel) = buttons(ui, model);
    if cancel {
        return DialogAction::Close;
    }
    if ok {
        if let Err(message) = state.validate() {
            model.report_error(message);
            return DialogAction::None;
        }
        let state = state.clone();
        if state.background {
            model.start_transfer(&state);
        } else {
            // The foreground choice also runs off the UI thread and opens the progress manager.
            model.start_transfer_foreground(&state);
        }
        return DialogAction::Close;
    }
    DialogAction::None
}

fn overwrite(
    ui: &mut egui::Ui,
    model: &mut Model,
    state: &mut OverwriteDialogState,
) -> DialogAction {
    ui.label(format!("{} → {}", state.source, state.destination));
    if state.size_differs() {
        ui.label(model.t("dialog.overwrite.size_differs"));
    }
    if state.source_is_newer() {
        ui.label(model.t("dialog.overwrite.newer"));
    }
    let mut action = DialogAction::None;
    ui.horizontal(|ui| {
        if ui.button(model.t("dialog.overwrite.title")).clicked() {
            action = DialogAction::Run;
        }
        if ui.button(model.t("dialog.overwrite.skip")).clicked() {
            action = DialogAction::Close;
        }
        if ui.button(model.t("dialog.config.cancel")).clicked() {
            action = DialogAction::Close;
        }
    });
    action
}

fn mkdir(ui: &mut egui::Ui, model: &mut Model, state: &mut MakeDirState) -> DialogAction {
    ui.label(model.t("dialog.mkdir.title"));
    let response = ui.add(egui::TextEdit::singleline(&mut state.name).desired_width(f32::INFINITY));
    response.request_focus();
    ui.checkbox(&mut state.in_target_panel, model.t("panel.target"));
    let (ok, cancel) = buttons(ui, model);
    if cancel {
        return DialogAction::Close;
    }
    if ok {
        let state = state.clone();
        if let CommandOutcome::Failed(message) = model.run_mkdir(&state) {
            model.report_error(message)
        }
        return DialogAction::Close;
    }
    DialogAction::None
}

fn rename(ui: &mut egui::Ui, model: &mut Model, state: &mut RenameState) -> DialogAction {
    ui.label(&state.original);
    let response = ui.add(egui::TextEdit::singleline(&mut state.name).desired_width(f32::INFINITY));
    response.request_focus();
    ui.checkbox(&mut state.keep_extension, model.t("col.ext"));
    let (ok, cancel) = buttons(ui, model);
    if cancel {
        return DialogAction::Close;
    }
    if ok {
        let state = state.clone();
        if let CommandOutcome::Failed(message) = model.run_rename(&state) {
            model.report_error(message);
        }
        return DialogAction::Close;
    }
    DialogAction::None
}

/// Localised confirmation: one target names the file, multiple targets show a count.
/// The former passed `count` to a `{name}` template, leaking the placeholder.
fn delete_confirmation_text(model: &Model, state: &DeleteState) -> String {
    if state.paths.len() == 1 {
        let name = std::path::Path::new(&state.paths[0])
            .file_name()
            .map(|part| part.to_string_lossy().into_owned())
            .unwrap_or_else(|| state.paths[0].clone());
        model.tf("dialog.delete.confirm", &[("name", &name)])
    } else {
        model.tf(
            "dialog.delete.confirm_many",
            &[("count", &state.count().to_string())],
        )
    }
}

fn delete(ui: &mut egui::Ui, model: &mut Model, state: &mut DeleteState) -> DialogAction {
    ui.label(delete_confirmation_text(model, state));
    ui.checkbox(&mut state.permanent, model.t("dialog.delete.permanent"));
    let (ok, cancel) = buttons(ui, model);
    if cancel {
        return DialogAction::Close;
    }
    if ok {
        let state = state.clone();
        if model.settings.copy.background {
            model.start_delete(&state);
        } else if let CommandOutcome::Failed(message) = model.run_delete(&state) {
            model.report_error(message);
        }
        return DialogAction::Close;
    }
    DialogAction::None
}

fn search(ui: &mut egui::Ui, model: &mut Model, state: &mut SearchState) -> DialogAction {
    // Each field is labelled *by* its caption rather than merely next to it, so a screen reader announces
    // what the box is for and the captions are not decorative text (Phase 42.3).
    egui::Grid::new("search_grid")
        .num_columns(2)
        .show(ui, |ui| {
            let caption = ui.label(model.t("panel.path"));
            ui.add(egui::TextEdit::singleline(&mut state.root).desired_width(280.0))
                .labelled_by(caption.id);
            ui.end_row();
            let caption = ui.label(model.t("dialog.search.name"));
            ui.add(egui::TextEdit::singleline(&mut state.name_mask).desired_width(280.0))
                .labelled_by(caption.id);
            ui.end_row();
            let caption = ui.label(model.t("dialog.search.text"));
            ui.add(egui::TextEdit::singleline(&mut state.content).desired_width(280.0))
                .labelled_by(caption.id);
            ui.end_row();
        });
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new(model.t("dialog.search.mode")).small());
        for (mode, key) in [
            (
                crate::model::dialogs::SearchMode::Classical,
                "dialog.search.mode.classical",
            ),
            (
                crate::model::dialogs::SearchMode::Intelligent,
                "dialog.search.mode.intelligent",
            ),
        ] {
            if ui
                .selectable_label(state.mode == mode, model.t(key))
                .on_hover_text(model.t(&format!("{key}.hint")))
                .clicked()
            {
                state.mode = mode;
            }
        }
    });
    ui.checkbox(
        &mut state.case_sensitive,
        model.t("dialog.search.case_sensitive"),
    );
    ui.checkbox(&mut state.regex, model.t("dialog.search.regex"));
    ui.checkbox(&mut state.subdirs, model.t("dialog.search.subdirs"));
    ui.checkbox(
        &mut state.search_archives,
        model.t("dialog.search.include_archives"),
    );
    let mut action = DialogAction::None;
    ui.horizontal(|ui| {
        let running = state.running;
        let start_label = if running {
            model.t("dialog.search.stop")
        } else {
            model.t("dialog.search.start")
        };
        if ui.button(start_label).clicked() {
            if running {
                action = DialogAction::Command("rc_StopSearch".to_string());
            } else if let Err(message) = state.validate() {
                model.report_error(message);
            } else {
                action = DialogAction::Command("rc_RunSearch".to_string());
            }
        }
        if ui.button(model.t("dialog.config.cancel")).clicked() {
            action = DialogAction::Close;
        }
    });
    if !state.results.is_empty() {
        ui.separator();
        ui.label(model.tf(
            "dialog.search.results_count",
            &[("count", &state.results.len().to_string())],
        ));
        egui::ScrollArea::vertical()
            .max_height(200.0)
            .show(ui, |ui| {
                for hit in state.results.iter().take(200) {
                    let label = match &hit.line {
                        Some(line) => format!("{} — {}", hit.path, line),
                        None => hit.path.clone(),
                    };
                    // Accepting a result goes through one seam: revalidate the file, then reveal it with
                    // the policy the mode implies, so an intelligent answer lands in the panel the owner is
                    // not working in and a classical one lands where it was asked for. The entry itself —
                    // not only its directory — is what ends up in front of them.
                    if ui.selectable_label(false, label).clicked() {
                        let path = std::path::PathBuf::from(&hit.path);
                        if model.accept_search_result(state.mode, &path)
                            == crate::model::CommandOutcome::Ok
                        {
                            action = DialogAction::Close;
                        }
                        // Otherwise the result has gone: the message is reported and the dialog stays open,
                        // because the list in front of the owner is the thing that is out of date.
                    }
                }
            });
    }
    action
}

fn pack(ui: &mut egui::Ui, model: &mut Model, state: &mut PackState) -> DialogAction {
    ui.label(model.t("dialog.copy.to"));
    ui.add(egui::TextEdit::singleline(&mut state.archive_name).desired_width(f32::INFINITY));
    ui.horizontal(|ui| {
        ui.label(model.t("archive.format"));
        ui.radio_value(&mut state.format, "zip".to_string(), "zip");
        ui.radio_value(&mut state.format, "tar.gz".to_string(), "tar.gz");
    });
    ui.add(egui::Slider::new(&mut state.level, 0..=9).text(model.t("archive.level")));
    let (ok, cancel) = buttons(ui, model);
    if cancel {
        return DialogAction::Close;
    }
    if ok {
        if let Err(message) = state.validate() {
            model.report_error(message);
            return DialogAction::None;
        }
        let destination = model.active().location().display();
        let name = state.archive_name.clone();
        let path = std::path::Path::new(&destination).join(name);
        let sources: Vec<std::path::PathBuf> =
            state.sources.iter().map(std::path::PathBuf::from).collect();
        let format = state.format.clone();
        let level = state.level;
        let outcome = crate::archive_bridge::create_archive(&path, &sources, &format, level);
        match outcome {
            Ok(added) => model.report(model.tf("status.done", &[("count", &added.to_string())])),
            Err(message) => model.report_error(message),
        }
        model.dialogs.clear();
        model.refresh_all();
        return DialogAction::Close;
    }
    DialogAction::None
}

fn unpack(ui: &mut egui::Ui, model: &mut Model, state: &mut UnpackState) -> DialogAction {
    ui.label(&state.archive);
    ui.label(model.t("dialog.copy.to"));
    ui.add(egui::TextEdit::singleline(&mut state.destination).desired_width(f32::INFINITY));
    let (ok, cancel) = buttons(ui, model);
    if cancel {
        return DialogAction::Close;
    }
    if ok {
        if let Err(message) = state.validate() {
            model.report_error(message);
            return DialogAction::None;
        }
        let archive = std::path::PathBuf::from(&state.archive);
        let destination = std::path::PathBuf::from(&state.destination);
        let cancel_token = rc_core::ops::CancelToken::new();
        let outcome = crate::archive_bridge::extract_archive(&archive, &destination, &cancel_token);
        match outcome {
            Ok(files) => model.report(model.tf("status.done", &[("count", &files.to_string())])),
            Err(message) => model.report_error(message),
        }
        model.dialogs.clear();
        model.refresh_all();
        return DialogAction::Close;
    }
    DialogAction::None
}

fn multi_rename(
    ui: &mut egui::Ui,
    model: &mut Model,
    state: &mut MultiRenameState,
) -> DialogAction {
    egui::Grid::new("mr_grid").num_columns(2).show(ui, |ui| {
        ui.label(model.t("dialog.rename_pattern"));
        ui.add(egui::TextEdit::singleline(&mut state.pattern).desired_width(260.0));
        ui.end_row();
        ui.label(model.t("col.ext"));
        ui.add(egui::TextEdit::singleline(&mut state.extension_pattern).desired_width(260.0));
        ui.end_row();
        ui.label(model.t("dialog.search.name"));
        ui.add(egui::TextEdit::singleline(&mut state.search_for).desired_width(260.0));
        ui.end_row();
        ui.label(model.t("dialog.rename.replace"));
        ui.add(egui::TextEdit::singleline(&mut state.replace_with).desired_width(260.0));
        ui.end_row();
        ui.label(model.t("dialog.rename.counter"));
        ui.horizontal(|ui| {
            ui.add(egui::DragValue::new(&mut state.counter_start));
            ui.add(egui::DragValue::new(&mut state.counter_step));
            ui.add(egui::DragValue::new(&mut state.counter_digits).range(0..=8));
        });
        ui.end_row();
    });
    state.refresh_preview();
    ui.separator();
    ui.label(model.t("dialog.rename_preview"));
    egui::ScrollArea::vertical()
        .max_height(180.0)
        .show(ui, |ui| {
            for (old, new) in &state.preview {
                ui.label(format!("{old} → {new}"));
            }
        });
    let (ok, cancel) = buttons(ui, model);
    if cancel {
        return DialogAction::Close;
    }
    if ok {
        let state = state.clone();
        if let CommandOutcome::Failed(message) = model.run_multi_rename(&state) {
            model.report_error(message);
        }
        return DialogAction::Close;
    }
    DialogAction::None
}

fn attributes(ui: &mut egui::Ui, model: &mut Model, state: &mut AttributesState) -> DialogAction {
    ui.label(model.tf(
        "panel.selected",
        &[("count", &state.paths.len().to_string())],
    ));
    let mut readonly = state.readonly.unwrap_or(false);
    let mut hidden = state.hidden.unwrap_or(false);
    let mut system = state.system.unwrap_or(false);
    let mut archive = state.archive.unwrap_or(false);
    let mut changed = false;
    if ui
        .checkbox(&mut readonly, model.t("attributes.readonly"))
        .changed()
    {
        state.readonly = Some(readonly);
        changed = true;
    }
    if ui
        .checkbox(&mut hidden, model.t("attributes.hidden"))
        .changed()
    {
        state.hidden = Some(hidden);
        changed |= true;
    }
    if ui
        .checkbox(&mut system, model.t("attributes.system"))
        .changed()
    {
        state.system = Some(system);
        changed |= true;
    }
    if ui
        .checkbox(&mut archive, model.t("attributes.archive"))
        .changed()
    {
        state.archive = Some(archive);
        changed |= true;
    }
    #[cfg(unix)]
    {
        let mut mode = state.unix_mode.unwrap_or(0o644);
        if ui
            .add(egui::Slider::new(&mut mode, 0..=0o777).text(model.t("attributes.unix_mode")))
            .changed()
        {
            state.unix_mode = Some(mode);
            changed |= true;
        }
        let _ = &mut mode;
    }
    let _ = changed;
    let (ok, cancel) = buttons(ui, model);
    if cancel {
        return DialogAction::Close;
    }
    if ok {
        let state = state.clone();
        if let CommandOutcome::Failed(message) = model.run_attributes(&state) {
            model.report_error(message);
        }
        return DialogAction::Close;
    }
    DialogAction::None
}

fn comment(ui: &mut egui::Ui, model: &mut Model, state: &mut CommentState) -> DialogAction {
    ui.label(&state.name);
    ui.add(
        egui::TextEdit::multiline(&mut state.text)
            .desired_rows(4)
            .desired_width(f32::INFINITY),
    );
    let (ok, cancel) = buttons(ui, model);
    if cancel {
        return DialogAction::Close;
    }
    if ok {
        let state = state.clone();
        if let CommandOutcome::Failed(message) = model.run_comment(&state) {
            model.report_error(message);
        }
        return DialogAction::Close;
    }
    DialogAction::None
}

fn hotlist(ui: &mut egui::Ui, model: &mut Model, state: &mut HotlistState) -> DialogAction {
    let path = rc_core::config::config_dir().join("hotlist.toml");
    let mut list = rc_core::hotlist::Hotlist::load(&path);
    let mut action = DialogAction::None;
    egui::ScrollArea::vertical()
        .max_height(220.0)
        .show(ui, |ui| {
            for (index, item) in list.items.iter().enumerate() {
                if item.separator {
                    ui.separator();
                    continue;
                }
                let selected = state.selected == Some(index);
                if ui
                    .selectable_label(selected, format!("{} — {}", item.title, item.path))
                    .clicked()
                {
                    state.selected = Some(index);
                    let location = rc_core::location::Location::parse(&item.path);
                    if let Ok(location) = location {
                        let _ = model.navigate(location);
                        action = DialogAction::Close;
                    }
                }
            }
        });
    ui.separator();
    ui.horizontal(|ui| {
        if ui.button(model.t("toolbar.add_directory")).clicked() {
            let current = model.active().location().display();
            list.add(current.clone(), current);
            let _ = list.save(&path);
        }
        if ui.button("-").clicked()
            && let Some(index) = state.selected
        {
            list.remove(index);
            let _ = list.save(&path);
        }
    });
    if ui.button(model.t("dialog.config.cancel")).clicked() {
        return DialogAction::Close;
    }
    action
}

/// "Dangerous" page: factory resets, each behind an explicit confirmation.
///
/// The encrypted credential store cannot be recovered without its master
/// passphrase, so this page is the documented way out of a forgotten
/// passphrase: it drops the store and everything in it.
fn dangerous_page(ui: &mut egui::Ui, model: &mut Model, state: &mut OptionsState) {
    let palette = crate::theme::Palette::for_model(model);
    ui.label(
        egui::RichText::new(model.t("reset.warning"))
            .color(palette.warning)
            .strong(),
    );
    ui.add_space(4.0);

    if let Some(scope) = state.pending_reset {
        let label = model.t(scope.label_key());
        ui.label(
            egui::RichText::new(model.tf("reset.confirm", &[("action", &label)]))
                .color(palette.warning)
                .strong(),
        );
        ui.horizontal(|ui| {
            if ui.button(model.t("reset.confirm_yes")).clicked() {
                let report = model.reset(scope);
                if !state.applied_resets.contains(&scope) {
                    state.applied_resets.push(scope);
                }
                state.pending_reset = None;
                // A settings reset replaces the model settings, so the draft the
                // dialog is editing has to follow or OK would undo the reset.
                if matches!(scope, ResetScope::Settings | ResetScope::Everything) {
                    state.draft = model.settings.clone();
                    state.language_choice = model.settings.language.clone();
                    state.shortcuts_edit = state
                        .draft
                        .shortcuts
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                    state.shortcuts_edit.sort();
                }
                let message = if report.is_empty() {
                    model.t("reset.nothing_to_do")
                } else {
                    let count = report.removed_files.to_string();
                    model.tf("reset.done", &[("count", &count)])
                };
                model.report(message);
            }
            if ui.button(model.t("reset.cancel")).clicked() {
                state.pending_reset = None;
            }
        });
        ui.separator();
    }

    egui::ScrollArea::vertical()
        .max_height(200.0)
        .id_salt("dangerous_actions")
        .show(ui, |ui| {
            for scope in ResetScope::all() {
                ui.horizontal(|ui| {
                    let label = model.t(scope.label_key());
                    let done = state.applied_resets.contains(&scope);
                    let text = if done {
                        format!("{} ({})", label, model.t("reset.done_mark"))
                    } else {
                        label
                    };
                    if ui
                        .button(
                            egui::RichText::new(text).color(if scope.destroys_credentials() {
                                palette.warning
                            } else {
                                palette.foreground
                            }),
                        )
                        .clicked()
                    {
                        state.pending_reset = Some(scope);
                    }
                    ui.label(egui::RichText::new(model.t(scope.hint_key())).color(palette.hidden));
                });
            }
        });
}

/// Colors page: pick a theme from the theme directory, edit every role and see a
/// live preview next to it.
///
/// The actions sit in the first row, above the scrolling parts, so they stay
/// reachable no matter how long the role list or the theme names get.
fn colors_page(ui: &mut egui::Ui, model: &mut Model, state: &mut OptionsState) {
    let current = state.draft.colors.theme.clone();
    ui.horizontal_wrapped(|ui| {
        ui.label(model.t("theme.name"));
        egui::ComboBox::from_id_salt("theme_choice")
            .selected_text(model.theme_display_name(&current))
            .width(130.0)
            .show_ui(ui, |ui| {
                for name in model.theme_names() {
                    let label = model.theme_display_name(&name);
                    if ui
                        .selectable_label(name.eq_ignore_ascii_case(&current), label)
                        .clicked()
                    {
                        state.draft.colors.theme = name.clone();
                        state.theme_edit = model.active_theme_for_editing_named(&name);
                        state.theme_name = state.theme_edit.meta.name.clone();
                        state.theme_status.clear();
                    }
                }
            });
        if ui.button(model.t("theme.reload")).clicked() {
            model.load_themes();
            state.theme_status = model.t("theme.reloaded");
        }
        if ui.button(model.t("theme.save")).clicked() {
            let mut theme = state.theme_edit.clone();
            theme.meta.name = state.theme_name.trim().to_string();
            if theme.meta.name.is_empty() {
                state.theme_status = model.t("theme.name_required");
            } else {
                match model.save_theme(theme) {
                    Ok(name) => {
                        state.draft.colors.theme = name.clone();
                        state.theme_status = model.tf("theme.saved", &[("name", &name)]);
                    }
                    Err(message) => state.theme_status = message,
                }
            }
        }
        if ui.button(model.t("theme.delete")).clicked() {
            let name = state.theme_name.clone();
            match model.delete_theme(&name) {
                Ok(true) => {
                    state.theme_status = model.tf("theme.deleted", &[("name", &name)]);
                    state.draft.colors.theme = model.settings.colors.theme.clone();
                    state.theme_edit =
                        model.active_theme_for_editing_named(&state.draft.colors.theme);
                }
                Ok(false) => state.theme_status = model.t("theme.nothing_deleted"),
                Err(message) => state.theme_status = message,
            }
        }
    });
    ui.horizontal(|ui| {
        ui.label(model.t("theme.save_as"));
        ui.add(egui::TextEdit::singleline(&mut state.theme_name).desired_width(140.0));
        if !state.theme_status.is_empty() {
            ui.label(egui::RichText::new(&state.theme_status).small());
        }
    });

    ui.horizontal_top(|ui| {
        egui::ScrollArea::vertical()
            .max_height(170.0)
            .id_salt("theme_roles")
            .show(ui, |ui| {
                egui::Grid::new("theme_roles_grid")
                    .num_columns(2)
                    .striped(true)
                    .show(ui, |ui| {
                        for role in rc_core::theme::Role::ALL {
                            ui.label(model.t(&format!("theme.role.{}", role.name())));
                            let mut colour = parse_ui_color(
                                state
                                    .theme_edit
                                    .colors
                                    .get(role.name())
                                    .map(|s| s.as_str())
                                    .unwrap_or("#000000"),
                            );
                            if ui.color_edit_button_srgb(&mut colour).changed() {
                                state.theme_edit.colors.insert(
                                    role.name().to_string(),
                                    format!("#{:02x}{:02x}{:02x}", colour[0], colour[1], colour[2]),
                                );
                            }
                            ui.end_row();
                        }
                    });
            });
        ui.separator();
        ui.vertical(|ui| {
            let resolved = preview_resolved(state);
            let preview = crate::theme::Palette::from_resolved(&resolved);
            theme_preview(ui, &preview);
            for (front, back, ratio) in resolved.contrast_warnings() {
                let front_name = model.t(&format!("theme.role.{}", front.name()));
                let back_name = model.t(&format!("theme.role.{}", back.name()));
                let ratio = format!("{ratio:.1}");
                let text = model.tf(
                    "theme.contrast_warning",
                    &[
                        ("front", &front_name),
                        ("back", &back_name),
                        ("ratio", &ratio),
                    ],
                );
                ui.label(egui::RichText::new(text).color(preview.warning).small());
            }
        });
    });

    for problem in model.theme_problems() {
        ui.label(
            egui::RichText::new(problem.clone()).color(egui::Color32::from_rgb(0xb0, 0x20, 0x20)),
        );
    }
}

/// Resolve the theme being edited against the built-in base it inherits from.
fn preview_resolved(state: &OptionsState) -> rc_core::theme::Resolved {
    let base_name = state.theme_edit.meta.base.clone();
    let base = rc_core::theme::Resolved::builtin(&base_name)
        .unwrap_or_else(rc_core::theme::Resolved::light);
    state.theme_edit.resolve(&base)
}

/// A small sample panel painted with the preview palette.
fn theme_preview(ui: &mut egui::Ui, palette: &crate::theme::Palette) {
    let rows: [(&str, egui::Color32, Option<egui::Color32>); 4] = [
        ("readme.txt", palette.foreground, None),
        ("Documents", palette.directory, Some(palette.row_alternate)),
        ("hidden.log", palette.hidden, None),
        (
            "readonly.txt",
            palette.readonly,
            Some(palette.row_alternate),
        ),
    ];
    let row_height = ui.spacing().interact_size.y.max(18.0);
    let width = ui.available_width().min(360.0);
    for (index, (text, colour, background)) in rows.iter().enumerate() {
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(width, row_height), egui::Sense::hover());
        let painter = ui.painter();
        painter.rect_filled(rect, 0, background.unwrap_or(palette.background));
        painter.rect_stroke(
            rect,
            0,
            egui::Stroke::new(1.0, palette.panel_border),
            egui::StrokeKind::Inside,
        );
        // The first row shows the cursor colours, the second a marked row.
        if index == 0 {
            painter.rect_filled(rect, 0, palette.cursor_background);
        } else if index == 4 {
            painter.rect_filled(rect, 0, palette.selected_background);
        }
        let text_colour = if index == 0 {
            palette.cursor_foreground
        } else {
            *colour
        };
        painter.text(
            rect.left_center() + egui::vec2(6.0, 0.0),
            egui::Align2::LEFT_CENTER,
            *text,
            egui::FontId::proportional(13.0),
            text_colour,
        );
        response.on_hover_text(*text);
    }
}

fn parse_ui_color(text: &str) -> [u8; 3] {
    match rc_core::theme::Rgb::parse(text) {
        Ok(rgb) => [rgb.r, rgb.g, rgb.b],
        Err(_) => [0, 0, 0],
    }
}

/// The font page: three roles, each with a family and a size, and a live sample.
///
/// The three roles exist because three kinds of text need different faces. Nothing here touches
/// the panels directly: the page edits the draft, and accepting the dialog reinstalls the fonts.
fn fonts_page(ui: &mut egui::Ui, model: &mut Model, state: &mut OptionsState) {
    let palette = crate::theme::Palette::for_model(model);
    ui.label(
        egui::RichText::new(model.t("fonts.help"))
            .small()
            .color(palette.hidden),
    );
    ui.separator();

    // The scan is done on first use and kept; a rescan is one click for a just-installed font.
    let body_size = state.draft.display.font_size;
    let mono_choices = model.font_choices_for("mono");
    let all_choices = model.font_choices_for("body");
    let mut rescan = false;
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(
                model.tf("fonts.found", &[("count", &all_choices.len().to_string())]),
            )
            .small()
            .color(palette.hidden),
        );
        if ui.button(model.t("fonts.rescan")).clicked() {
            rescan = true;
        }
    });
    if rescan {
        let count = model.rescan_fonts();
        let text = model.tf("fonts.rescanned", &[("count", &count.to_string())]);
        model.report(text);
    }

    // Independent AI workspace typography: never changes the file panels above.
    ui.separator();
    ui.label(egui::RichText::new(model.t("fonts.ai.title")).strong());
    ui.label(
        egui::RichText::new(model.t("fonts.ai.help"))
            .small()
            .color(palette.hidden),
    );
    for (role, label_key, size_label) in [
        ("ai-text", "fonts.ai.text", "fonts.ai.text.size"),
        ("ai-code", "fonts.ai.code", "fonts.ai.code.size"),
        ("ai-activity", "fonts.ai.activity", "fonts.ai.activity.size"),
    ] {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(model.t(label_key)).strong());
            let choices: &[rc_core::font::FontFile] = if role == "ai-text" {
                &all_choices
            } else {
                &mono_choices
            };
            let (current_family, inherited_family, current_size, inherited_size, effective) =
                match role {
                    "ai-text" => (
                        state.draft.fonts.ai.text_family.clone(),
                        state.draft.fonts.body_family.clone(),
                        state.draft.fonts.ai.text_size,
                        state.draft.display.font_size,
                        state
                            .draft
                            .fonts
                            .ai
                            .effective_text_size(state.draft.display.font_size),
                    ),
                    "ai-code" => (
                        state.draft.fonts.ai.code_family.clone(),
                        state.draft.fonts.mono_family.clone(),
                        state.draft.fonts.ai.code_size,
                        state.draft.fonts.mono_size,
                        state
                            .draft
                            .fonts
                            .ai
                            .effective_code_size(state.draft.fonts.mono_size),
                    ),
                    _ => (
                        state.draft.fonts.ai.activity_family.clone(),
                        state.draft.fonts.ai.code_family.clone(),
                        state.draft.fonts.ai.activity_size,
                        state.draft.fonts.mono_size,
                        state
                            .draft
                            .fonts
                            .ai
                            .effective_activity_size(state.draft.fonts.mono_size),
                    ),
                };
            let shown = if current_family.trim().is_empty() {
                format!(
                    "{} ({})",
                    model.t("fonts.ai.inherit"),
                    if inherited_family.trim().is_empty() {
                        model.t("fonts.default.body")
                    } else {
                        inherited_family.clone()
                    }
                )
            } else {
                current_family.clone()
            };
            egui::ComboBox::from_id_salt(("font-ai", role))
                .selected_text(shown)
                .width(240.0)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(
                            current_family.trim().is_empty(),
                            model.t("fonts.ai.inherit"),
                        )
                        .clicked()
                    {
                        set_ai_family(&mut state.draft.fonts, role, String::new());
                    }
                    for font in choices {
                        if ui
                            .selectable_label(current_family == font.family, font.label())
                            .clicked()
                        {
                            set_ai_family(&mut state.draft.fonts, role, font.family.clone());
                        }
                    }
                });
            let mut inherit_size = current_size.is_none();
            if ui
                .checkbox(&mut inherit_size, model.t("fonts.ai.inherit_size"))
                .changed()
            {
                set_ai_size(
                    &mut state.draft.fonts,
                    role,
                    if inherit_size { None } else { Some(effective) },
                );
            }
            if let Some(size) = match role {
                "ai-text" => state.draft.fonts.ai.text_size.as_mut(),
                "ai-code" => state.draft.fonts.ai.code_size.as_mut(),
                _ => state.draft.fonts.ai.activity_size.as_mut(),
            } {
                ui.add(egui::DragValue::new(size).range(8.0..=48.0).suffix(" pt"));
            } else {
                ui.label(
                    egui::RichText::new(model.tf(
                        "fonts.ai.inherited_size",
                        &[("size", &inherited_size.to_string())],
                    ))
                    .small()
                    .color(palette.hidden),
                );
            }
            if ui.small_button(model.t("fonts.ai.reset")).clicked() {
                set_ai_family(&mut state.draft.fonts, role, String::new());
                set_ai_size(&mut state.draft.fonts, role, None);
            }
            ui.label(
                egui::RichText::new(model.t(size_label))
                    .small()
                    .color(palette.hidden),
            );
        });
    }

    // One row per role: family picker, then the size that belongs to it.
    for (role, label_key) in [
        ("body", "fonts.body"),
        ("heading", "fonts.heading"),
        ("mono", "fonts.mono"),
    ] {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(model.t(label_key)).strong());
            let choices: &[rc_core::font::FontFile] = if role == "mono" {
                &mono_choices
            } else {
                &all_choices
            };
            let current = match role {
                "body" => state.draft.fonts.body_family.clone(),
                "heading" => state.draft.fonts.heading_family.clone(),
                _ => state.draft.fonts.mono_family.clone(),
            };
            let shown = if current.trim().is_empty() {
                model.t(match role {
                    "mono" => "fonts.default.mono",
                    "heading" => "fonts.default.heading",
                    _ => "fonts.default.body",
                })
            } else {
                current.clone()
            };
            egui::ComboBox::from_id_salt(("font", role))
                .selected_text(shown)
                .width(260.0)
                .show_ui(ui, |ui| {
                    let builtin = match role {
                        "mono" => model.t("fonts.default.mono"),
                        "heading" => model.t("fonts.default.heading"),
                        _ => model.t("fonts.default.body"),
                    };
                    if ui
                        .selectable_label(current.trim().is_empty(), builtin)
                        .clicked()
                    {
                        set_family(&mut state.draft.fonts, role, String::new());
                    }
                    for font in choices {
                        if ui
                            .selectable_label(current == font.family, font.label())
                            .clicked()
                        {
                            set_family(&mut state.draft.fonts, role, font.family.clone());
                        }
                    }
                });
            match role {
                "body" => {
                    ui.add(
                        egui::DragValue::new(&mut state.draft.display.font_size)
                            .range(8.0..=28.0)
                            .suffix(" pt"),
                    );
                }
                "heading" => {
                    ui.add(
                        egui::DragValue::new(&mut state.draft.fonts.heading_size)
                            .range(8.0..=48.0)
                            .suffix(" pt"),
                    );
                }
                _ => {
                    ui.add(
                        egui::DragValue::new(&mut state.draft.fonts.mono_size)
                            .range(8.0..=48.0)
                            .suffix(" pt"),
                    );
                }
            }
        });
    }

    ui.separator();
    ui.label(
        egui::RichText::new(model.t("fonts.sample"))
            .small()
            .color(palette.hidden),
    );
    // The sample uses the draft sizes, so the effect is visible before accepting.
    ui.label(
        egui::RichText::new(model.t("fonts.sample.heading"))
            .size(state.draft.fonts.heading_size.clamp(8.0, 48.0)),
    );
    ui.label(egui::RichText::new(model.t("fonts.sample.body")).size(body_size.clamp(8.0, 28.0)));
    ui.label(
        egui::RichText::new(model.t("fonts.sample.mono"))
            .monospace()
            .size(state.draft.fonts.mono_size.clamp(8.0, 48.0)),
    );
    ui.separator();
    ui.label(
        egui::RichText::new(model.t("fonts.sample.ai"))
            .small()
            .color(palette.hidden),
    );
    let ai_size = state
        .draft
        .fonts
        .ai
        .effective_text_size(state.draft.display.font_size);
    let ai_code = state
        .draft
        .fonts
        .ai
        .effective_code_size(state.draft.fonts.mono_size);
    ui.label(egui::RichText::new(model.t("fonts.sample.ai.text")).size(ai_size));
    ui.label(
        egui::RichText::new("fn main() { println!(\"Ahoj\\n\"); }")
            .monospace()
            .size(ai_code),
    );
    ui.label(
        egui::RichText::new(model.t("fonts.ai.note"))
            .small()
            .italics()
            .color(palette.hidden),
    );
    if !model.font_problems.is_empty() {
        ui.separator();
        for problem in &model.font_problems {
            ui.label(egui::RichText::new(problem).color(palette.warning).small());
        }
    }
    ui.label(
        egui::RichText::new(model.t("fonts.note"))
            .small()
            .italics()
            .color(palette.hidden),
    );
}

fn set_ai_family(fonts: &mut rc_core::config::Fonts, role: &str, family: String) {
    match role {
        "ai-text" => fonts.ai.text_family = family,
        "ai-code" => fonts.ai.code_family = family,
        _ => fonts.ai.activity_family = family,
    }
}

fn set_ai_size(fonts: &mut rc_core::config::Fonts, role: &str, size: Option<f32>) {
    match role {
        "ai-text" => fonts.ai.text_size = size,
        "ai-code" => fonts.ai.code_size = size,
        _ => fonts.ai.activity_size = size,
    }
}

fn set_family(fonts: &mut rc_core::config::Fonts, role: &str, family: String) {
    match role {
        "body" => fonts.body_family = family,
        "heading" => fonts.heading_family = family,
        _ => fonts.mono_family = family,
    }
}

/// The prompt page: the catalogue on the left, the editor on the right.
///
/// A built-in prompt cannot be edited in place — an upgrade would overwrite it — so editing one
/// starts by copying it into the user's own file under the same id, which makes the copy an
/// *override*. *Reset* deletes that override and the shipped text applies again. That is the whole
/// trick: one mechanism for "change a system prompt" and for "change it back".
fn soul_page(ui: &mut egui::Ui, model: &mut Model, state: &mut OptionsState) {
    use rc_core::agent_soul::{FACTORY_SOUL_ID, SOUL_BOUNDARY};
    let palette = crate::theme::Palette::for_model(model);
    model.soul_editor_ensure_loaded(&mut state.soul);
    ui.separator();
    ui.heading(model.t("soul.heading"));
    ui.label(
        egui::RichText::new(model.t("soul.page.help"))
            .small()
            .color(palette.hidden),
    );
    let profiles = model.soul_profiles(&state.soul.owner);
    let selected_label = profiles
        .iter()
        .find(|profile| profile.id == state.soul.profile_id)
        .map(|profile| format!("{} ({})", profile.name, profile.id))
        .unwrap_or_else(|| state.soul.profile_id.clone());
    let mut chosen: Option<String> = None;
    egui::ComboBox::from_id_salt("soul_profile_select")
        .selected_text(selected_label)
        .width(320.0)
        .show_ui(ui, |ui| {
            for profile in &profiles {
                let label = if profile.is_factory() {
                    format!("{} [factory]", profile.name)
                } else {
                    profile.name.clone()
                };
                if ui
                    .selectable_label(profile.id == state.soul.profile_id, label)
                    .clicked()
                {
                    chosen = Some(profile.id.clone());
                }
            }
        });
    if let Some(id) = chosen {
        model.soul_editor_select(&mut state.soul, &id);
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(model.t("soul.owner"));
        ui.monospace(state.soul.owner.clone());
        ui.label(model.t("soul.agent"));
        ui.add(
            egui::TextEdit::singleline(&mut state.soul.agent)
                .desired_width(160.0)
                .hint_text("chat"),
        );
        if state.soul.profile_id == FACTORY_SOUL_ID {
            ui.label(
                egui::RichText::new(model.t("soul.factory_badge"))
                    .small()
                    .color(palette.hidden),
            );
        }
    });
    ui.label(model.t("soul.name"));
    ui.add(egui::TextEdit::singleline(&mut state.soul.name).desired_width(380.0));
    ui.label(model.t("soul.role"));
    ui.add(
        egui::TextEdit::multiline(&mut state.soul.professional_role)
            .desired_rows(2)
            .desired_width(f32::INFINITY),
    );
    ui.label(model.t("soul.personality"));
    ui.add(
        egui::TextEdit::multiline(&mut state.soul.personality)
            .desired_rows(3)
            .desired_width(f32::INFINITY),
    );
    ui.label(model.t("soul.values"));
    ui.add(
        egui::TextEdit::multiline(&mut state.soul.values)
            .desired_rows(5)
            .desired_width(f32::INFINITY),
    );
    ui.horizontal_wrapped(|ui| {
        if ui.button(model.t("soul.duplicate")).clicked() {
            model.soul_editor_duplicate(&mut state.soul);
        }
        if ui.button(model.t("soul.save")).clicked() {
            model.soul_editor_save(&mut state.soul);
        }
        if ui.button(model.t("soul.set_default")).clicked() {
            model.soul_editor_set_default(&mut state.soul);
        }
        if ui.button(model.t("soul.select_agent")).clicked() {
            model.soul_editor_select_for_agent(&mut state.soul);
        }
        if ui.button(model.t("soul.restore_selection")).clicked() {
            model.soul_editor_restore_factory(&mut state.soul);
        }
        if ui.button(model.t("soul.reset_values")).clicked() {
            model.soul_editor_reset_values(&mut state.soul);
        }
        if state.soul.profile_id != FACTORY_SOUL_ID && ui.button(model.t("soul.delete")).clicked() {
            model.soul_editor_delete(&mut state.soul);
        }
    });
    if !state.soul.status.is_empty() {
        let color = if state.soul.status_ok {
            palette.foreground
        } else {
            palette.warning
        };
        ui.label(
            egui::RichText::new(state.soul.status.clone())
                .small()
                .color(color),
        );
    }
    ui.checkbox(
        &mut state.soul.compact_preview,
        model.t("soul.compact_preview"),
    );
    let draft = state.soul.draft_profile();
    let preview = draft.render(state.soul.compact_preview);
    let cost = rc_core::agent_soul::SoulPromptCost {
        full_chars: draft.render(false).chars().count(),
        full_estimated_tokens: draft.estimated_tokens(false),
        compact_chars: draft.render(true).chars().count(),
        compact_estimated_tokens: draft.estimated_tokens(true),
        memory_scope: rc_core::agent_soul::AgentSoulStore::memory_scope(
            &state.soul.owner,
            state.soul.agent.trim(),
        ),
    };
    ui.label(model.t("soul.effective_prompt"));
    ui.label(
        egui::RichText::new(format!(
            "{} {} · {} {} / {} {}",
            model.t("soul.cost.full"),
            cost.full_estimated_tokens,
            model.t("soul.cost.compact"),
            cost.compact_estimated_tokens,
            model.t("soul.cost.chars"),
            cost.full_chars
        ))
        .small()
        .color(palette.hidden),
    );
    egui::ScrollArea::vertical()
        .max_height(170.0)
        .id_salt("soul_effective_preview")
        .show(ui, |ui| {
            ui.add(egui::Label::new(egui::RichText::new(preview).monospace().small()).wrap());
        });
    ui.label(
        egui::RichText::new(model.t("soul.memory_note"))
            .small()
            .color(palette.hidden),
    );
    let _ = SOUL_BOUNDARY;
}

fn prompts_page(ui: &mut egui::Ui, model: &mut Model) {
    use rc_core::prompt::Category;
    let palette = crate::theme::Palette::for_model(model);
    // The catalogue is read on first use, so a startup that never opens this page pays nothing.
    let _ = model.prompts();
    ui.label(
        egui::RichText::new(model.t("prompt.page.help"))
            .small()
            .color(palette.hidden),
    );
    let problems: Vec<String> = model.prompts().problems().to_vec();
    for problem in problems {
        ui.label(egui::RichText::new(problem).color(palette.warning).small());
    }
    ui.separator();

    // ---- category tabs and the list -------------------------------------
    ui.horizontal_wrapped(|ui| {
        for category in Category::ALL {
            let label = model.t(category.label_key());
            let chosen = model.prompt_picker.category == Some(category);
            if ui.selectable_label(chosen, label).clicked() {
                model.prompt_picker.category = Some(category);
            }
        }
        if ui
            .selectable_label(
                model.prompt_picker.category.is_none(),
                model.t("prompt.all"),
            )
            .clicked()
        {
            model.prompt_picker.category = None;
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button(model.t("prompt.new")).clicked() {
                let category = model.prompt_picker.category.unwrap_or(Category::General);
                model.new_prompt(category);
            }
        });
    });

    let entries = model.visible_prompts();
    let mut selected: Option<String> = None;
    let mut copy: Option<String> = None;
    let mut reset: Option<String> = None;
    let mut delete: Option<String> = None;
    let current = model.prompt_editor.id.clone();
    egui::ScrollArea::vertical()
        .max_height(150.0)
        .auto_shrink([false, true])
        .id_salt("prompt_editor_list")
        .show(ui, |ui| {
            for entry in &entries {
                let id = entry.prompt.id.clone();
                let overridden = model.prompts().is_overridden(&id);
                let mut label = entry.prompt.title.clone();
                if !entry.builtin {
                    label.push_str(&format!("  ({})", model.t("prompt.badge.mine")));
                } else if overridden {
                    label.push_str(&format!("  ({})", model.t("prompt.badge.edited")));
                }
                if ui
                    .selectable_label(current.as_deref() == Some(id.as_str()), label)
                    .clicked()
                {
                    selected = Some(id.clone());
                }
                ui.horizontal(|ui| {
                    if entry.builtin {
                        if ui.small_button(model.t("prompt.copy")).clicked() {
                            copy = Some(id.clone());
                        }
                    } else {
                        if ui.small_button(model.t("prompt.reset")).clicked() {
                            reset = Some(id.clone());
                        }
                        if ui.small_button(model.t("prompt.delete")).clicked() {
                            delete = Some(id.clone());
                        }
                    }
                });
            }
        });
    if let Some(id) = selected {
        model.edit_prompt(&id);
    }
    if let Some(id) = copy
        && let Err(error) = model.copy_prompt_to_mine(&id)
    {
        model.report_error(error);
    }
    if let Some(id) = reset
        && let Err(error) = model.reset_prompt(&id)
    {
        model.report_error(error);
    }
    if let Some(id) = delete
        && let Err(error) = model.delete_prompt(&id)
    {
        model.report_error(error);
    }

    ui.separator();
    // ---- the editor ------------------------------------------------------
    if model.prompt_editor.id.is_none() {
        ui.label(
            egui::RichText::new(model.t("prompt.editor.none"))
                .italics()
                .color(palette.hidden),
        );
        return;
    }
    ui.label(
        egui::RichText::new(model.t("prompt.editor.title"))
            .strong()
            .color(palette.accent),
    );
    egui::Grid::new("prompt_editor_grid")
        .num_columns(2)
        .show(ui, |ui| {
            ui.label(model.t("prompt.field.title"));
            ui.add(egui::TextEdit::singleline(&mut model.prompt_editor.title).desired_width(340.0));
            ui.end_row();
            ui.label(model.t("prompt.field.about"));
            ui.add(egui::TextEdit::singleline(&mut model.prompt_editor.about).desired_width(340.0));
            ui.end_row();
            if model.prompt_editor.creating {
                ui.label(model.t("prompt.field.category"));
                egui::ComboBox::from_id_salt("prompt_editor_category")
                    .selected_text(model.t(model.prompt_editor.category.label_key()))
                    .show_ui(ui, |ui| {
                        for category in Category::ALL {
                            let label = model.t(category.label_key());
                            ui.selectable_value(&mut model.prompt_editor.category, category, label);
                        }
                    });
                ui.end_row();
            }
        });
    ui.label(model.t("prompt.field.text"));
    ui.add(
        egui::TextEdit::multiline(&mut model.prompt_editor.text)
            .desired_rows(5)
            .desired_width(f32::INFINITY),
    );
    // What the variables will be replaced with, so nobody has to guess.
    ui.label(
        egui::RichText::new(model.t("prompt.field.variables"))
            .small()
            .color(palette.hidden),
    );
    let variables = rc_core::prompt::variables(&model.prompt_editor.text);
    if variables.is_empty() {
        ui.label(egui::RichText::new(model.t("prompt.field.variables.none")).small());
    } else {
        let values = model.prompt_values();
        for name in variables {
            let value = values
                .get(&name)
                .cloned()
                .unwrap_or_else(|| model.t("prompt.field.variables.missing").to_string());
            ui.label(
                egui::RichText::new(format!("{{{{{name}}}}} → {value}"))
                    .small()
                    .monospace(),
            );
        }
    }
    if let Some(target) = model.prompt_reset_target() {
        ui.separator();
        ui.label(
            egui::RichText::new(model.t("prompt.editor.original"))
                .small()
                .color(palette.hidden),
        );
        ui.label(egui::RichText::new(&target.text).small().italics());
    }
    if !model.prompt_editor.status.is_empty() {
        ui.label(
            egui::RichText::new(&model.prompt_editor.status)
                .small()
                .color(palette.accent),
        );
    }
    ui.horizontal(|ui| {
        if ui.button(model.t("prompt.save")).clicked() {
            match model.save_edited_prompt() {
                Ok(_) => {}
                Err(error) => model.report_error(error),
            }
        }
        if ui.button(model.t("dialog.config.cancel")).clicked() {
            model.clear_prompt_editor();
        }
    });
    ui.label(
        egui::RichText::new(model.t("prompt.page.where"))
            .small()
            .italics()
            .color(palette.hidden),
    );
}

/// The security page: who may do what, what is pre-approved, and what the log says.
///
/// Everything on the page is a *policy* control, so it applies to the agent — not to the human
/// using the panels. The two live controls (revoking session approvals and the audit state) act on
/// the running model, because a safety button that waits for OK would be useless.
/// The plugin manager: what is installed, what each one may do, and which are on.
///
/// The page answers the three questions a user actually has, in that order: *what did I install*,
/// *what is it allowed to do*, and *is it running*. Switching one off is immediate — the source is
/// unregistered, so its panels and its capabilities disappear rather than waiting for a restart.
/// The model registry page: connections, egress and what was discovered (Phase 16.20).
///
/// Everything here edits the dialog's draft, so a cancelled options dialog changes nothing. The
/// models themselves stay read-only: price, locality and quotas are owner decisions that the
/// catalogue file owns today, and a page that half-edited them would be worse than none.
/// The rescue-model selector, writing the dialog's draft rather than the live settings.
fn rescue_model_selector(ui: &mut egui::Ui, model: &mut Model, state: &mut OptionsState) {
    let palette = crate::theme::Palette::for_model(model);
    let current = state.draft.agent.rescue_model.clone().unwrap_or_default();
    // The candidates are collected first so the closure does not borrow the draft it is editing.
    let candidates: Vec<String> = state
        .draft
        .agent
        .model_catalog
        .models
        .iter()
        .filter(|profile| profile.enabled)
        .map(|profile| profile.id.clone())
        .collect();
    let selected = if current.is_empty() {
        model.t("ai.rescue.none")
    } else {
        current.clone()
    };
    ui.horizontal(|ui| {
        ui.label(model.t("ai.rescue.label"));
        // Named for assistive technology as well as captioned visibly (Phase 43.2).
        egui::ComboBox::new("ai.rescue.model", model.t("ai.rescue.label"))
            .selected_text(selected)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(current.is_empty(), model.t("ai.rescue.none"))
                    .clicked()
                {
                    state.draft.agent.rescue_model = None;
                }
                for id in &candidates {
                    if ui.selectable_label(current == *id, id).clicked() {
                        state.draft.agent.rescue_model = Some(id.clone());
                    }
                }
            });
    });
    ui.label(
        egui::RichText::new(model.t("ai.rescue.hint"))
            .small()
            .color(palette.hidden),
    );
}

fn refresh_provider_key_statuses(model: &mut Model, state: &mut OptionsState) {
    let slots: Vec<(String, String)> = state
        .draft
        .agent
        .model_catalog
        .connections
        .iter()
        .map(|connection| {
            (
                connection.id.clone(),
                connection.provider_secret_id().unwrap_or_default(),
            )
        })
        .collect();
    if state.provider_key_slots == slots
        && state.provider_key_generation == model.provider_key_generation()
    {
        return;
    }
    let connections = &state.draft.agent.model_catalog.connections;
    model.refresh_provider_key_statuses(connections);
    state.provider_key_generation = model.provider_key_generation();
    state.provider_key_statuses = connections
        .iter()
        .filter_map(|connection| {
            model
                .provider_key_status(&connection.id)
                .map(|status| (connection.id.clone(), status))
        })
        .collect();
    state.provider_key_slots = slots;
}

fn models_page(ui: &mut egui::Ui, model: &mut Model, state: &mut OptionsState) -> DialogAction {
    let palette = crate::theme::Palette::for_model(model);
    refresh_provider_key_statuses(model, state);
    if model.secrets_unlocked() && state.routing_status == model.t("dialog.secrets.pending") {
        // The form that was opened for this notice has finished the job.
        state.routing_status.clear();
    }
    let mut open_wallet = false;
    let mut wallet_reason: Option<&'static str> = None;
    ui.label(
        egui::RichText::new(model.catalogue_summary_for(&state.draft.agent.model_catalog))
            .small()
            .color(palette.hidden),
    );
    ui.add_space(6.0);
    let mut allow_remote = state.draft.agent.allow_remote_models;
    if ui
        .checkbox(&mut allow_remote, model.t("ai.route.allow_remote"))
        .changed()
    {
        state.draft.agent.allow_remote_models = allow_remote;
    }
    ui.add_space(8.0);
    ui.label(
        egui::RichText::new(model.t("settings.technical.title"))
            .strong()
            .color(palette.accent),
    );
    ui.label(
        egui::RichText::new(model.t("settings.technical.help"))
            .small()
            .color(palette.hidden),
    );
    {
        let tech = &mut state.draft.agent.technical_compression;
        ui.checkbox(&mut tech.enabled, model.t("settings.technical.enabled"));
        ui.add_enabled_ui(tech.enabled, |ui| {
            ui.horizontal(|ui| {
                ui.label(model.t("settings.technical.trigger"));
                let mut trigger = u32::from(tech.trigger_percent);
                if ui
                    .add(
                        egui::DragValue::new(&mut trigger)
                            .range(2..=100)
                            .suffix(" %"),
                    )
                    .changed()
                {
                    tech.trigger_percent = trigger.min(100) as u8;
                    if tech.target_percent >= tech.trigger_percent {
                        tech.target_percent = tech.trigger_percent.saturating_sub(1).max(1);
                    }
                }
                ui.label(model.t("settings.technical.target"));
                let mut target = u32::from(tech.target_percent);
                if ui
                    .add(egui::DragValue::new(&mut target).range(1..=99).suffix(" %"))
                    .changed()
                {
                    tech.target_percent =
                        target.min(u32::from(tech.trigger_percent.saturating_sub(1).max(1))) as u8;
                }
            });
        });
    }
    // The optional rescue worker: a model that may summarise an interrupted workload and suggest the
    // next executable step. "None" is the normal setting — every recovery fact is durable and the
    // deterministic proposal always exists — and a selector is the only way to choose one without
    // editing the settings file by hand.
    ui.add_space(6.0);
    rescue_model_selector(ui, model, state);
    ui.add_space(8.0);
    ui.label(
        egui::RichText::new(model.t("ai.route.connections"))
            .strong()
            .color(palette.accent),
    );
    if state.draft.agent.model_catalog.connections.is_empty() {
        ui.label(
            egui::RichText::new(model.t("ai.route.no_connections"))
                .small()
                .color(palette.hidden),
        );
    }
    // Collected first: the rows need the model for translations while the draft is
    // borrowed mutably for the text fields.
    let labels = [
        model.t("ai.route.enabled"),
        model.t("ai.route.id"),
        model.t("ai.route.base_url"),
        model.t("ai.route.account"),
        model.t("ai.route.discover"),
        model.t("ai.route.remove"),
    ];
    let definition_catalog = model.provider_definitions();
    let generic_labels = [
        model.t("ai.generic.display_name"),
        model.t("ai.generic.test_connection"),
        model.t("ai.generic.advanced"),
        model.t("ai.generic.model_id"),
        model.t("ai.generic.manual_models_hint"),
        model.t("ai.generic.add_model"),
        model.t("ai.generic.timeout"),
        model.t("ai.generic.generation_timeout"),
        model.t("ai.generic.dynamic_models"),
        model.t("ai.generic.supports_streaming"),
        model.t("ai.generic.requires_auth"),
        model.t("ai.generic.manual_models"),
        model.t("ai.generic.definition_missing"),
        model.t("ai.generic.definition_disabled"),
        model.t("ai.generic.definition_incompatible"),
    ];
    let mut remove: Option<String> = None;
    let mut discover: Option<String> = None;
    let mut test_connection: Option<rc_core::providers::ProviderConnection> = None;
    let mut add_manual_model: Option<(String, String)> = None;
    let mut add_definition: Option<String> = None;
    use rc_core::providers::ProviderKind;
    let mut add = None;
    let mut remember_key = None;
    let mut read_balance: Option<String> = None;
    let mut detect_localmaxxer: Option<(usize, rc_core::providers::ProviderConnection)> = None;
    let mut rebound_connections = Vec::new();
    for index in 0..state.draft.agent.model_catalog.connections.len() {
        let connection = &mut state.draft.agent.model_catalog.connections[index];
        let previous_id = connection.id.clone();
        let previous_url = connection.base_url.clone();
        let previous_executable = connection.executable.clone();
        let previous_models_dir = connection.models_dir.clone();
        let previous_account = connection.account.clone();
        ui.horizontal(|ui| {
            ui.checkbox(&mut connection.enabled, &labels[0]);
            ui.add(
                egui::TextEdit::singleline(&mut connection.id)
                    .hint_text(&labels[1])
                    .desired_width(110.0)
                    .id_salt(format!("conn-id-{index}")),
            );
            ui.label(egui::RichText::new(connection.kind.label()).small());
            if connection.kind == ProviderKind::LocalMaxxer {
                let mut executable = connection.executable.clone().unwrap_or_default();
                ui.label(model.t("ai.localmaxxer.executable"));
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut executable)
                            .desired_width(240.0)
                            .id_salt(format!("conn-executable-{index}")),
                    )
                    .changed()
                {
                    connection.executable = Some(executable).filter(|text| !text.trim().is_empty());
                }
                if ui.small_button(model.t("ai.localmaxxer.detect")).clicked() {
                    detect_localmaxxer = Some((index, connection.clone()));
                }
            } else {
                ui.add(
                    egui::TextEdit::singleline(&mut connection.base_url)
                        .hint_text(&labels[2])
                        .desired_width(220.0)
                        .id_salt(format!("conn-url-{index}")),
                );
            }
            let mut account = connection.account.clone().unwrap_or_default();
            if ui
                .add(
                    egui::TextEdit::singleline(&mut account)
                        .hint_text(&labels[3])
                        .desired_width(90.0)
                        .id_salt(format!("conn-account-{index}")),
                )
                .changed()
            {
                connection.account = Some(account).filter(|text| !text.trim().is_empty());
            }
            if ui.small_button(&labels[4]).clicked() {
                discover = Some(connection.id.clone());
            }
            if ui.small_button(&labels[5]).clicked() {
                remove = Some(connection.id.clone());
            }
        });
        if connection.kind == ProviderKind::LocalMaxxer {
            ui.horizontal(|ui| {
                let mut models_dir = connection.models_dir.clone().unwrap_or_default();
                ui.label(model.t("ai.localmaxxer.models_dir"));
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut models_dir)
                            .desired_width(360.0)
                            .id_salt(format!("conn-models-dir-{index}")),
                    )
                    .changed()
                {
                    connection.models_dir = Some(models_dir).filter(|text| !text.trim().is_empty());
                }
                ui.label(
                    egui::RichText::new(model.t("ai.localmaxxer.hint"))
                        .small()
                        .color(palette.hidden),
                );
            });
        }
        if connection.kind == ProviderKind::OpenAiCompatible {
            ui.horizontal_wrapped(|ui| {
                let mut display_name = connection.display_name.clone().unwrap_or_default();
                ui.label(egui::RichText::new(generic_labels[0].clone()).small());
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut display_name)
                            .desired_width(150.0)
                            .id_salt(format!("conn-display-name-{index}")),
                    )
                    .changed()
                {
                    connection.display_name =
                        Some(display_name).filter(|text| !text.trim().is_empty());
                }
                if let Some(definition_id) = &connection.definition_id {
                    match definition_catalog.find(definition_id) {
                        None => {
                            ui.label(
                                egui::RichText::new(
                                    model.tf(
                                        "ai.generic.definition_missing",
                                        &[("id", definition_id)],
                                    ),
                                )
                                .small()
                                .color(palette.warning),
                            );
                        }
                        Some(loaded)
                            if !rc_core::provider_definition::integration(&loaded.definition)
                                .is_usable() =>
                        {
                            ui.label(
                                egui::RichText::new(model.tf(
                                    "ai.generic.definition_incompatible",
                                    &[("id", definition_id)],
                                ))
                                .small()
                                .color(palette.warning),
                            );
                        }
                        Some(_) => {
                            if !state.draft.plugins.is_enabled(
                                &rc_core::provider_definition::definition_plugin_id(definition_id),
                            ) {
                                ui.label(
                                    egui::RichText::new(model.tf(
                                        "ai.generic.definition_disabled",
                                        &[("id", definition_id)],
                                    ))
                                    .small()
                                    .color(palette.warning),
                                );
                            } else {
                                ui.label(
                                    egui::RichText::new(format!("· {definition_id}"))
                                        .small()
                                        .color(palette.hidden),
                                );
                            }
                        }
                    }
                }
                if ui.small_button(&generic_labels[1]).clicked() {
                    test_connection = Some(connection.clone());
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new(generic_labels[3].clone()).small());
                let mut manual = state
                    .manual_model_inputs
                    .get(&connection.id)
                    .cloned()
                    .unwrap_or_default();
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut manual)
                            .hint_text(&generic_labels[4])
                            .desired_width(200.0)
                            .id_salt(format!("conn-manual-model-{index}")),
                    )
                    .changed()
                {
                    state
                        .manual_model_inputs
                        .insert(connection.id.clone(), manual.clone());
                }
                if ui
                    .add_enabled(
                        !manual.trim().is_empty(),
                        egui::Button::new(&generic_labels[5]),
                    )
                    .clicked()
                {
                    add_manual_model = Some((connection.id.clone(), manual.trim().to_string()));
                }
            });
            egui::CollapsingHeader::new(&generic_labels[2])
                .id_salt(format!("generic-advanced-{index}"))
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let mut timeout = connection.timeout_seconds.unwrap_or(0);
                        ui.label(egui::RichText::new(generic_labels[6].clone()).small());
                        if ui
                            .add(
                                egui::DragValue::new(&mut timeout)
                                    .range(0..=3600)
                                    .suffix(" s"),
                            )
                            .changed()
                        {
                            connection.timeout_seconds = (timeout > 0).then_some(timeout);
                        }
                        let mut generation = connection.generation_timeout_seconds.unwrap_or(0);
                        ui.label(egui::RichText::new(generic_labels[7].clone()).small());
                        if ui
                            .add(
                                egui::DragValue::new(&mut generation)
                                    .range(0..=7200)
                                    .suffix(" s"),
                            )
                            .changed()
                        {
                            connection.generation_timeout_seconds =
                                (generation > 0).then_some(generation);
                        }
                    });
                    let mut dynamic = connection.dynamic_model_discovery();
                    if ui.checkbox(&mut dynamic, &generic_labels[8]).changed() {
                        connection.dynamic_models = Some(dynamic);
                    }
                    let mut streaming = connection.streaming_enabled();
                    if ui.checkbox(&mut streaming, &generic_labels[9]).changed() {
                        connection.supports_streaming = Some(streaming);
                    }
                    let mut requires_auth = connection.requires_auth.unwrap_or(false);
                    if ui
                        .checkbox(&mut requires_auth, &generic_labels[10])
                        .changed()
                    {
                        connection.requires_auth = Some(requires_auth);
                    }
                    let mut manual_models = connection.manual_models.join(", ");
                    ui.label(egui::RichText::new(generic_labels[11].clone()).small());
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut manual_models)
                                .hint_text(&generic_labels[4])
                                .desired_width(360.0)
                                .id_salt(format!("conn-manual-models-{index}")),
                        )
                        .changed()
                    {
                        connection.manual_models = manual_models
                            .split([',', '\n'])
                            .map(str::trim)
                            .filter(|id| !id.is_empty())
                            .map(str::to_string)
                            .collect();
                    }
                });
        }
        let wants_key = (connection.kind == ProviderKind::Strata && connection.looks_local())
            || connection.kind == ProviderKind::DeepSeek
            || connection.kind == ProviderKind::OllamaCloud
            || connection.kind == ProviderKind::OpenAiCompatible;
        if wants_key {
            ui.horizontal_wrapped(|ui| {
                let key_slot = ui.make_persistent_id((
                    "strata_password",
                    index,
                    &connection.id,
                    &connection.base_url,
                ));
                let mut key = ui
                    .data_mut(|data| data.remove_temp::<String>(key_slot))
                    .unwrap_or_default();
                let label = ui.label(model.t("ai.strata.key"));
                ui.add(
                    egui::TextEdit::singleline(&mut key)
                        .password(true)
                        .desired_width(140.0),
                )
                .labelled_by(label.id);
                if ui
                    .add_enabled(
                        !key.is_empty(),
                        egui::Button::new(model.t("ai.strata.save_key")),
                    )
                    .clicked()
                {
                    remember_key = Some((connection.clone(), key));
                } else if !key.is_empty() {
                    ui.data_mut(|data| data.insert_temp(key_slot, key));
                }
                let status = state
                    .provider_key_statuses
                    .get(&connection.id)
                    .copied()
                    .unwrap_or(super::super::model::ProviderKeyStatus::Missing);
                match status {
                    super::super::model::ProviderKeyStatus::Locked => {
                        ui.label(
                            egui::RichText::new(model.t(status.key()))
                                .small()
                                .color(palette.warning),
                        );
                        if ui
                            .small_button(model.t(model.wallet_action_key()))
                            .clicked()
                        {
                            open_wallet = true;
                            wallet_reason = Some("wallet.reason.provider_key");
                        }
                    }
                    other => {
                        let colour = match other {
                            super::super::model::ProviderKeyStatus::Stored => palette.accent,
                            super::super::model::ProviderKeyStatus::Missing => palette.hidden,
                            _ => palette.warning,
                        };
                        ui.label(
                            egui::RichText::new(model.t(other.key()))
                                .small()
                                .color(colour),
                        );
                    }
                }
            });
        }
        if connection.kind == ProviderKind::DeepSeek {
            // Read-only evidence: the provider's own balance, never a token allowance and never a
            // purchase. The call is bounded and says so before it is pressed.
            ui.horizontal_wrapped(|ui| {
                if ui.button(model.t("ai.deepseek.balance_read")).clicked() {
                    read_balance = Some(connection.id.clone());
                }
                ui.label(
                    egui::RichText::new(model.t("ai.deepseek.balance_hint"))
                        .small()
                        .color(palette.hidden),
                );
            });
        }
        if previous_id != connection.id
            || previous_account != connection.account
            || previous_executable != connection.executable
            || previous_models_dir != connection.models_dir
            || (previous_url != connection.base_url
                && rc_core::providers::normalize_base_url(&previous_url)
                    != rc_core::providers::normalize_base_url(&connection.base_url))
        {
            rebound_connections.push(previous_id);
        }
    }
    if let Some((index, connection)) = detect_localmaxxer {
        match model.detect_localmaxxer(&connection) {
            Ok((executable, models_dir, summary)) => {
                if let Some(slot) = state.draft.agent.model_catalog.connections.get_mut(index) {
                    if slot
                        .executable
                        .as_deref()
                        .is_none_or(|path| path.trim().is_empty())
                    {
                        slot.executable = executable;
                    }
                    if slot
                        .models_dir
                        .as_deref()
                        .is_none_or(|path| path.trim().is_empty())
                    {
                        slot.models_dir = models_dir;
                    }
                }
                state.routing_status = summary;
            }
            Err(message) => state.routing_status = message,
        }
    }
    let had_rebound = !rebound_connections.is_empty();
    for id in rebound_connections {
        state.draft.agent.model_catalog.retire_listed_context(&id);
    }
    if let Some(connection_id) = read_balance {
        state.routing_status = match model.read_provider_balance(&connection_id) {
            Ok(note) | Err(note) => note,
        };
    }
    if let Some((connection, key)) = remember_key {
        let result = model.remember_provider_key(&connection, &key);
        let needs_wallet = result.is_ok() && !model.secrets_unlocked();
        state.routing_status = match result {
            Ok(note) | Err(note) => note,
        };
        refresh_provider_key_statuses(model, state);
        if needs_wallet {
            open_wallet = true;
            wallet_reason = Some("wallet.reason.provider_key");
        }
    }
    if let Some(connection) = test_connection {
        state.routing_status = match model.test_provider_connection(&connection) {
            Ok(count) => model.tf("ai.generic.connection_ok", &[("count", &count.to_string())]),
            Err(message) => message,
        };
    }
    if let Some((connection_id, model_id)) = add_manual_model {
        state.routing_status = match model.add_manual_model_to(
            &mut state.draft.agent.model_catalog,
            &connection_id,
            &model_id,
            true,
        ) {
            Ok(id) => {
                state.manual_model_inputs.remove(&connection_id);
                model.tf("ai.generic.model_added", &[("model", &id)])
            }
            Err(message) => message,
        };
    }
    if had_rebound {
        refresh_provider_key_statuses(model, state);
    }
    ui.horizontal_wrapped(|ui| {
        if ui.button(model.t("ai.route.add_connection")).clicked() {
            add = Some(ProviderKind::Ollama);
        }
        if ui.button(model.t("ai.strata.add_connection")).clicked() {
            add = Some(ProviderKind::Strata);
        }
        // The hosted connection kind (priority 4): a dedicated connection, not a Strata server
        // pointed at another URL.
        if ui.button(model.t("ai.deepseek.add_connection")).clicked() {
            add = Some(ProviderKind::DeepSeek);
        }
        // Ollama Cloud is its own connection kind, not a local server pointed at a hosted address.
        if ui
            .button(model.t("ai.ollama_cloud.add_connection"))
            .clicked()
        {
            add = Some(ProviderKind::OllamaCloud);
        }
        if ui
            .button(model.t("ai.localmaxxer.add_connection"))
            .clicked()
        {
            add = Some(ProviderKind::LocalMaxxer);
        }
    });
    ui.add_space(4.0);
    ui.label(
        egui::RichText::new(model.t("ai.generic.heading"))
            .strong()
            .color(palette.accent),
    );
    ui.horizontal_wrapped(|ui| {
        if ui.button(model.t("ai.generic.add_connection")).clicked() {
            add = Some(ProviderKind::OpenAiCompatible);
        }
        let usable_definitions: Vec<&rc_core::provider_definition::LoadedDefinition> =
            definition_catalog
                .definitions
                .iter()
                .filter(|loaded| {
                    rc_core::provider_definition::integration(&loaded.definition).is_usable()
                        && state.draft.plugins.is_enabled(
                            &rc_core::provider_definition::definition_plugin_id(
                                &loaded.definition.id,
                            ),
                        )
                })
                .collect();
        if usable_definitions.is_empty() {
            ui.label(
                egui::RichText::new(model.t("ai.generic.no_definitions"))
                    .small()
                    .color(palette.hidden),
            );
        } else {
            if !usable_definitions
                .iter()
                .any(|loaded| loaded.definition.id == state.provider_definition_choice)
            {
                state.provider_definition_choice = usable_definitions[0].definition.id.clone();
            }
            let selected = definition_catalog
                .find(&state.provider_definition_choice)
                .map(|loaded| loaded.definition.display_name.clone())
                .unwrap_or_default();
            egui::ComboBox::from_label(model.t("ai.generic.definition_choice"))
                .selected_text(selected)
                .width(180.0)
                .show_ui(ui, |ui| {
                    for loaded in &usable_definitions {
                        let definition = &loaded.definition;
                        let current = state.provider_definition_choice == definition.id;
                        if ui
                            .selectable_label(current, &definition.display_name)
                            .on_hover_text(
                                definition
                                    .description
                                    .clone()
                                    .unwrap_or_else(|| definition.base_url.clone()),
                            )
                            .clicked()
                        {
                            state.provider_definition_choice = definition.id.clone();
                        }
                    }
                });
            if ui
                .button(model.t("ai.generic.add_from_definition"))
                .clicked()
            {
                add_definition = Some(state.provider_definition_choice.clone());
            }
        }
    });
    for problem in &definition_catalog.problems {
        ui.label(
            egui::RichText::new(model.tf(
                "ai.generic.definition_problem",
                &[("file", &problem.file), ("reason", &problem.reason)],
            ))
            .small()
            .color(palette.warning),
        );
    }
    if let Some(id) = add_definition {
        let outcome = definition_catalog
            .find(&id)
            .cloned()
            .ok_or_else(|| model.tf("ai.generic.definition_missing", &[("id", &id)]))
            .and_then(|loaded| {
                model.add_definition_connection(
                    &mut state.draft.agent.model_catalog,
                    &loaded.definition,
                )
            });
        state.routing_status = match outcome {
            Ok(connection) => model.tf(
                "ai.generic.connection_added",
                &[("name", connection.label())],
            ),
            Err(message) => message,
        };
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(model.t("ai.hf.source"));
        if ui.button(model.t("ai.hf.open_browser")).clicked() {
            model.open_hf_browser();
        }
        if ui.button(model.t("ai.hf.open_storage")).clicked() {
            model.open_hf_storage();
        }
    });
    if let Some(kind) = add {
        let connection = model.new_connection_of_kind(&state.draft.agent.model_catalog, kind);
        match model.add_connection_to(&mut state.draft.agent.model_catalog, connection) {
            Ok(()) => state.routing_status.clear(),
            Err(message) => state.routing_status = message,
        }
    }
    if let Some(id) = remove {
        Model::remove_connection_from(&mut state.draft.agent.model_catalog, &id);
        state.routing_status.clear();
    }
    if let Some(id) = discover {
        match model.discover_connection_in(&mut state.draft.agent.model_catalog, &id) {
            Ok(note) => state.routing_status = note,
            Err(message) => state.routing_status = message,
        }
    }
    if !state.routing_status.is_empty() {
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new(&state.routing_status)
                .small()
                .color(palette.accent),
        );
    }
    if let Some(issue) = state.draft.agent.model_catalog.validate().err() {
        let reason = format!("{issue:?}");
        let text = model.tf("ai.route.issue", &[("reason", &reason)]);
        ui.label(egui::RichText::new(text).small().color(palette.warning));
    }
    ui.add_space(10.0);
    ui.label(
        egui::RichText::new(model.t("ai.route.models_heading"))
            .strong()
            .color(palette.accent),
    );
    ui.label(
        egui::RichText::new(model.t("ai.route.hint"))
            .small()
            .color(palette.hidden),
    );
    model_rows(ui, model, state, &palette);
    quota_rows(ui, model, state, &palette);
    route_rows(ui, model, state, &palette);
    if open_wallet {
        DialogAction::OpenWallet(wallet_reason)
    } else {
        DialogAction::None
    }
}

/// Everything the page can change about the catalogue, applied after the widgets are drawn.
///
/// The widgets edit copies so the rows can borrow the draft immutably while egui draws; every
/// edit then goes through the validating setters in `model::routing`, so an impossible catalogue
/// is refused instead of stored.
enum CatalogueEdit {
    ModelEnabled(String, bool),
    ModelPrice(String, Option<u8>),
    ModelContext(String, Option<u64>),
    ModelQuotas(String, String),
    Quota(
        String,
        u64,
        rc_core::model_catalog::QuotaPeriod,
        rc_core::model_catalog::QuotaWindow,
    ),
    RouteModels(String, String),
    RouteAction(String, rc_core::model_catalog::ExhaustedAction),
    RouteEquivalent(String, bool),
}

/// The model list: classification, limits and the quotas each model draws on.
fn model_rows(
    ui: &mut egui::Ui,
    model: &mut Model,
    state: &mut OptionsState,
    palette: &crate::theme::Palette,
) {
    ui.add_space(10.0);
    ui.label(
        egui::RichText::new(model.t("ai.route.models_heading"))
            .strong()
            .color(palette.accent),
    );
    if state.draft.agent.model_catalog.models.is_empty() {
        ui.label(
            egui::RichText::new(model.t("ai.route.no_models"))
                .small()
                .color(palette.hidden),
        );
        return;
    }
    let labels = [
        model.t("ai.route.enabled"),
        model.t("ai.route.local"),
        model.t("ai.route.remote"),
        model.t("ai.route.unpriced"),
        model.t("ai.route.quotas"),
        model.t("ai.route.no_limit"),
    ];
    let entries: Vec<ModelRow> = state
        .draft
        .agent
        .model_catalog
        .models
        .iter()
        .map(|entry| ModelRow::of(entry, &state.draft.agent.model_catalog))
        .collect();
    let mut edits: Vec<CatalogueEdit> = Vec::new();
    for row in entries {
        ui.horizontal(|ui| {
            let mut enabled = row.enabled;
            if ui.checkbox(&mut enabled, &labels[0]).changed() {
                edits.push(CatalogueEdit::ModelEnabled(row.id.clone(), enabled));
            }
            // Derived, shown, and not editable here: where inference runs is a fact about the endpoint and
            // the provider's own answers, not a preference. The advanced rationale is on hover.
            let locality = ui.label(RichText::new(model.t(row.locality)).small());
            if let Some(note) = &row.locality_note {
                locality.on_hover_text(note);
            }
            // Price class 0..=5, or unclassified. It is evidence about cost, never a currency
            // estimate, and it never reorders a route.
            let selected = row
                .price
                .map(|price| price.to_string())
                .unwrap_or_else(|| labels[3].clone());
            egui::ComboBox::new(format!("price-{}", row.id), model.t("ai.model.price_role"))
                .selected_text(selected)
                .width(90.0)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(row.price.is_none(), labels[3].clone())
                        .clicked()
                    {
                        edits.push(CatalogueEdit::ModelPrice(row.id.clone(), None));
                    }
                    for class in 0..=5u8 {
                        if ui
                            .selectable_label(row.price == Some(class), class.to_string())
                            .clicked()
                        {
                            edits.push(CatalogueEdit::ModelPrice(row.id.clone(), Some(class)));
                        }
                    }
                });
            ui.label(&row.id);
            ui.label(egui::RichText::new(&row.provider_model).monospace().small());
            let limits = model.tf(
                "ai.route.limits",
                &[
                    ("context", &row.context_text(&labels[5])),
                    ("output", &row.output_text(&labels[5])),
                ],
            );
            ui.label(egui::RichText::new(limits).small().color(palette.hidden));
            ui.label(
                egui::RichText::new(format!("{} f", row.features))
                    .small()
                    .color(palette.hidden),
            );
        });
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(&labels[4]).small());
            let mut text = row.quotas.clone();
            if ui
                .add(
                    egui::TextEdit::singleline(&mut text)
                        .hint_text("pool, shared-hour")
                        .desired_width(220.0)
                        .id_salt(format!("quotas-{}", row.id)),
                )
                .changed()
            {
                edits.push(CatalogueEdit::ModelQuotas(row.id.clone(), text));
            }
        });
        model_context_control(ui, model, palette, &row, &mut edits);
    }
    apply_edits(model, state, edits);
}

fn model_context_control(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &crate::theme::Palette,
    row: &ModelRow,
    edits: &mut Vec<CatalogueEdit>,
) {
    const PRESETS_K: [u64; 10] = [4, 8, 16, 32, 64, 128, 256, 512, 1024, 2048];
    let tokens = |context: u64| {
        model.tf(
            "ai.route.context_tokens",
            &[("tokens", &context.to_string())],
        )
    };
    let auto = row.reported_context.map_or_else(
        || model.t("ai.route.context_auto"),
        |context| {
            model.tf(
                "ai.route.context_recommended",
                &[("limit", &tokens(context))],
            )
        },
    );
    let selected = row.context.map_or_else(|| auto.clone(), tokens);
    let mut choice = row.context;
    ui.horizontal_wrapped(|ui| {
        let label = ui.label(model.t("ai.route.context_maximum"));
        if let Some(window) = row.remote_window {
            ui.label(tokens(window));
            return;
        }
        egui::ComboBox::from_id_salt(("model-context", &row.id))
            .selected_text(selected)
            .height(320.0)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut choice, None, auto);
                for size in PRESETS_K {
                    let context = size * 1024;
                    let label = format!("{size}K ({})", tokens(context));
                    ui.selectable_value(&mut choice, Some(context), label);
                }
            })
            .response
            .labelled_by(label.id);
        if let Some((owner, reported)) = row.context.zip(row.reported_context)
            && owner > reported
        {
            let warning = model.tf("ai.route.context_clamped", &[("limit", &tokens(reported))]);
            ui.label(RichText::new(warning).small().color(palette.warning));
        } else if row.context.is_some() && row.reported_context.is_none() {
            ui.label(RichText::new(model.t("ai.route.context_assumed")).small());
        }
    });
    // Where the recommendation comes from, and how old it is. This is the evidence the plan asks
    // the catalogue to keep beside the number: the provider's own listing (with its date) and a
    // separately recorded cap are different facts, and an owner deciding whether to trust a
    // recommendation needs to see which one is in play. The effective/warning line above still
    // decides what applies; this line only names the source.
    let mut evidence = Vec::new();
    if let Some(tokens) = row.listed_context {
        evidence.push(match row.listed_at {
            Some(at) => model.tf(
                "ai.route.context_listed",
                &[("tokens", &tokens.to_string()), ("date", &date_text(at))],
            ),
            None => model.tf(
                "ai.route.context_listed_undated",
                &[("tokens", &tokens.to_string())],
            ),
        });
    }
    if let Some(cap) = row.recorded_cap
        && Some(cap) != row.listed_context
    {
        evidence.push(model.tf("ai.route.context_cap", &[("tokens", &cap.to_string())]));
    }
    if !evidence.is_empty() {
        ui.label(
            RichText::new(evidence.join(" · "))
                .small()
                .color(palette.hidden),
        );
    }
    // What an explicit check measured, with the date it ran. This is the only place the
    // architecture maximum can come from: the provider's listing does not state it, and the
    // catalogue must not call the provider just to draw a row. A check that reported nothing is
    // still shown, because "checked, nothing known" is not "never checked".
    if let Some(probed) = &row.probed {
        let mut parts = Vec::new();
        if let Some(tokens) = probed.architecture_context {
            parts.push(model.tf(
                "ai.route.probed_architecture",
                &[("tokens", &tokens.to_string())],
            ));
        }
        if let Some(tokens) = probed.effective_context {
            parts.push(model.tf(
                "ai.route.probed_effective",
                &[("tokens", &tokens.to_string())],
            ));
        }
        if let Some(tokens) = probed.max_generated {
            parts.push(model.tf("ai.route.probed_output", &[("tokens", &tokens.to_string())]));
        }
        if parts.is_empty() {
            parts.push(model.t("ai.route.probed_nothing"));
        }
        let checked = model.tf(
            "ai.route.probed_checked",
            &[("date", &date_text(probed.probed_at))],
        );
        ui.label(
            RichText::new(format!("{checked} {}", parts.join(" · ")))
                .small()
                .color(palette.hidden),
        );
    }
    if row.remote_window.is_some() {
        return;
    }
    egui::CollapsingHeader::new(model.t("ai.route.context_custom"))
        .id_salt(("custom-model-context", &row.id))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                let id = ui.make_persistent_id(("exact-model-context", &row.id));
                let mut exact = ui
                    .data_mut(|data| data.get_temp::<String>(id))
                    .unwrap_or_default();
                let label = ui.label(model.t("ai.route.context_exact"));
                ui.add(
                    egui::TextEdit::singleline(&mut exact)
                        .desired_width(135.0)
                        .id(id),
                )
                .labelled_by(label.id);
                // Settings use signed TOML integers.
                let value = exact.trim().parse::<i64>().ok().filter(|n| *n > 0);
                if ui
                    .add_enabled(
                        value.is_some(),
                        egui::Button::new(model.t("ai.route.context_set")),
                    )
                    .clicked()
                {
                    choice = value.map(|n| n as u64);
                }
                if !exact.is_empty() && value.is_none() {
                    ui.label(
                        RichText::new(model.t("ai.route.context_invalid"))
                            .small()
                            .color(palette.warning),
                    );
                }
                ui.data_mut(|data| data.insert_temp(id, exact));
            });
        });
    if choice != row.context {
        edits.push(CatalogueEdit::ModelContext(row.id.clone(), choice));
    }
}

/// One model as the page shows it, copied out so the draft can stay borrowed immutably.
struct ModelRow {
    id: String,
    provider_model: String,
    enabled: bool,
    /// Localisation key of the *derived* locality, and the bounded note behind it.
    ///
    /// There is no checkbox: RCommander determines the technical fact, and the owner is shown it. An
    /// explicit override is honoured where one exists, and the note says so.
    locality: &'static str,
    locality_note: Option<String>,
    price: Option<u8>,
    context: Option<u64>,
    remote_window: Option<u64>,
    reported_context: Option<u64>,
    effective_context: Option<u64>,
    /// The window the provider's own listing stated, and when it said so.
    ///
    /// Kept apart from [`Self::reported_context`] because the two answer different questions:
    /// this is the evidence the owner can check, while the effective figure may also be bounded
    /// by a separately recorded provider cap. `None` means no listing was ever read.
    listed_context: Option<u64>,
    listed_at: Option<i64>,
    /// A provider cap recorded outside the listing, with no date of its own.
    recorded_cap: Option<u64>,
    /// What the last explicit capability check measured, when one has run.
    probed: Option<rc_core::model_catalog::ProbedCapacity>,
    output: Option<u64>,
    quotas: String,
    features: usize,
}

impl ModelRow {
    fn of(
        entry: &rc_core::model_catalog::ModelProfile,
        catalogue: &rc_core::model_catalog::ModelCatalog,
    ) -> ModelRow {
        let evidence = rc_core::providers::model_locality(catalogue, entry);
        let remote_window = rc_core::ai_configuration::remote_chat_window(catalogue, entry);
        let listed_context = entry
            .observed
            .as_ref()
            .and_then(|observed| observed.context_tokens)
            .map(std::num::NonZeroU64::get);
        ModelRow {
            id: entry.id.clone(),
            provider_model: entry.model_id.clone(),
            enabled: entry.enabled,
            locality: evidence.locality.label_key(),
            locality_note: evidence.detail.clone(),
            price: entry.price_class,
            context: entry.context_tokens,
            remote_window,
            reported_context: entry.reported_context_tokens(),
            effective_context: remote_window.or_else(|| entry.effective_context_tokens()),
            listed_context,
            listed_at: entry
                .observed
                .as_ref()
                .map(|observed| observed.observed_at)
                .filter(|at| *at > 0),
            recorded_cap: entry.provider_context_tokens,
            probed: entry.probed.clone(),
            output: entry.max_output_tokens,
            quotas: entry.quota_ids.join(", "),
            features: entry
                .observed
                .as_ref()
                .map(|observed| observed.capabilities.len() + observed.unmapped.len())
                .unwrap_or(0),
        }
    }

    fn context_text(&self, unstated: &str) -> String {
        self.effective_context
            .map(|value| value.to_string())
            .unwrap_or_else(|| unstated.to_string())
    }

    fn output_text(&self, unstated: &str) -> String {
        self.output
            .map(|value| value.to_string())
            .unwrap_or_else(|| unstated.to_string())
    }
}

/// The configured limits, with their period and reset semantics.
fn quota_rows(
    ui: &mut egui::Ui,
    model: &mut Model,
    state: &mut OptionsState,
    palette: &crate::theme::Palette,
) {
    ui.add_space(10.0);
    ui.label(
        egui::RichText::new(model.t("ai.route.quotas_heading"))
            .strong()
            .color(palette.accent),
    );
    let quotas: Vec<rc_core::model_catalog::TokenQuota> =
        state.draft.agent.model_catalog.quotas.clone();
    let mut edits: Vec<CatalogueEdit> = Vec::new();
    let mut remove: Option<String> = None;
    for quota in quotas {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(&quota.id).monospace());
            let mut tokens = quota.tokens;
            if ui
                .add(
                    egui::DragValue::new(&mut tokens)
                        .range(1..=100_000_000u64)
                        .speed(1_000.0),
                )
                .changed()
            {
                edits.push(CatalogueEdit::Quota(
                    quota.id.clone(),
                    tokens,
                    quota.period,
                    quota.window,
                ));
            }
            ui.label(egui::RichText::new(model.t("ai.route.tokens")).small());
            let mut period = quota.period;
            egui::ComboBox::new(
                format!("period-{}", quota.id),
                model.t("ai.quota.period_role"),
            )
            .selected_text(period_label(period))
            .width(90.0)
            .show_ui(ui, |ui| {
                for choice in [
                    rc_core::model_catalog::QuotaPeriod::Hour,
                    rc_core::model_catalog::QuotaPeriod::Day,
                    rc_core::model_catalog::QuotaPeriod::Week,
                    rc_core::model_catalog::QuotaPeriod::Month,
                ] {
                    if ui
                        .selectable_label(period == choice, period_label(choice))
                        .clicked()
                    {
                        period = choice;
                        edits.push(CatalogueEdit::Quota(
                            quota.id.clone(),
                            tokens,
                            choice,
                            quota.window,
                        ));
                    }
                }
            });
            let mut window = quota.window;
            egui::ComboBox::new(
                format!("window-{}", quota.id),
                model.t("ai.quota.window_role"),
            )
            .selected_text(window_label(window))
            .width(110.0)
            .show_ui(ui, |ui| {
                for choice in [
                    rc_core::model_catalog::QuotaWindow::Rolling,
                    rc_core::model_catalog::QuotaWindow::Calendar,
                    rc_core::model_catalog::QuotaWindow::ProviderDefined,
                ] {
                    if ui
                        .selectable_label(window == choice, window_label(choice))
                        .clicked()
                    {
                        window = choice;
                        edits.push(CatalogueEdit::Quota(
                            quota.id.clone(),
                            tokens,
                            quota.period,
                            choice,
                        ));
                    }
                }
            });
            if ui.small_button(model.t("ai.route.remove")).clicked() {
                remove = Some(quota.id.clone());
            }
        });
    }
    if ui.button(model.t("ai.route.add_quota")).clicked() {
        model.add_quota(&mut state.draft.agent.model_catalog);
        state.routing_status.clear();
    }
    if let Some(id) = remove {
        Model::remove_quota(&mut state.draft.agent.model_catalog, &id);
        state.routing_status.clear();
    }
    apply_edits(model, state, edits);
}

/// The routes: which models, in which order, and what happens when nothing is eligible.
fn route_rows(
    ui: &mut egui::Ui,
    model: &mut Model,
    state: &mut OptionsState,
    palette: &crate::theme::Palette,
) {
    ui.add_space(10.0);
    ui.horizontal_wrapped(|ui| {
        ui.label(
            egui::RichText::new(model.t("ai.route.routes_heading"))
                .strong()
                .color(palette.accent),
        );
        // The one action that moves the complexity from the owner to the application (39.10): propose an
        // assignment of the available models to the responsibilities, for review. Nothing is written
        // here — the review is where it is confirmed or discarded.
        if ui
            .button(model.t("assignment.select_automatically"))
            .on_hover_text(model.t("assignment.select_automatically.hint"))
            .clicked()
            && let CommandOutcome::Failed(message) = model.open_assignment_review()
        {
            state.routing_status = message;
        }
    });
    let routes: Vec<rc_core::model_catalog::RoutingPreference> =
        state.draft.agent.model_catalog.routes.clone();
    let labels = [
        model.t("ai.route.preferred"),
        model.t("ai.route.on_exhausted"),
        model.t("ai.route.prefer_equivalent"),
    ];
    let mut edits: Vec<CatalogueEdit> = Vec::new();
    let mut remove: Option<String> = None;
    for route in routes {
        ui.horizontal(|ui| {
            // A route an automatic proposal wrote is keyed by a responsibility, so the owner sees
            // "Programming" rather than "programming"; a hand-typed route keeps its own name.
            let title = match rc_core::model_assignment::Responsibility::from_code(&route.task) {
                Some(role) => ui
                    .label(egui::RichText::new(model.t(role.label_key())).strong())
                    .on_hover_text(egui::RichText::new(&route.task).monospace()),
                None => ui.label(egui::RichText::new(&route.task).monospace().strong()),
            };
            let _ = title;
            ui.label(egui::RichText::new(&labels[0]).small());
            let mut text = route.model_ids.join(", ");
            if ui
                .add(
                    egui::TextEdit::singleline(&mut text)
                        .hint_text("local, remote")
                        .desired_width(240.0)
                        .id_salt(format!("route-models-{}", route.task)),
                )
                .changed()
            {
                edits.push(CatalogueEdit::RouteModels(route.task.clone(), text));
            }
            let mut prefer = route.prefer_equivalent;
            if ui.checkbox(&mut prefer, &labels[2]).changed() {
                edits.push(CatalogueEdit::RouteEquivalent(route.task.clone(), prefer));
            }
            if ui.small_button(model.t("ai.route.remove")).clicked() {
                remove = Some(route.task.clone());
            }
        });
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(&labels[1]).small());
            for choice in [
                rc_core::model_catalog::ExhaustedAction::Ask,
                rc_core::model_catalog::ExhaustedAction::Wait,
                rc_core::model_catalog::ExhaustedAction::Fallback,
            ] {
                if ui
                    .selectable_label(route.on_exhausted == choice, action_label(choice))
                    .clicked()
                {
                    edits.push(CatalogueEdit::RouteAction(route.task.clone(), choice));
                }
            }
        });
    }
    if ui.button(model.t("ai.route.add_route")).clicked() {
        // A new route starts named after the workload most installations need first.
        let outcome = model.add_route(&mut state.draft.agent.model_catalog, "chat");
        if let Err(message) = outcome {
            state.routing_status = message;
        } else {
            state.routing_status.clear();
        }
    }
    if let Some(task) = remove {
        Model::remove_route(&mut state.draft.agent.model_catalog, &task);
        state.routing_status.clear();
    }
    apply_edits(model, state, edits);
    // The wizard's "why": what the router would do for each route right now.
    //
    // The allowance lives behind the lock a generating worker holds between admission and settlement,
    // so it is read with `try_lock` and never waited for: a settings page that freezes while a model is
    // thinking is the defect this exists to prevent. When the ledger is busy, the honest answer is that
    // the quota-dependent part is temporarily unavailable — not a preview computed from an empty ledger,
    // which would advertise an allowance nobody has.
    let shared = model.quota_ledger().ok().flatten();
    let handled = shared.as_ref().and_then(|ledger| match ledger.try_lock() {
        Ok(guard) => Some(guard),
        Err(std::sync::TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    });
    let catalogue = state.draft.agent.model_catalog.clone();
    match handled {
        Some(ledger) => {
            let previews: Vec<(String, String)> = catalogue
                .routes
                .iter()
                .map(|route| {
                    (
                        route.task.clone(),
                        model.preview_line(&catalogue, Some(&ledger), &route.task),
                    )
                })
                .collect();
            // Released before anything is drawn: the guard is a guard, and a label does not need it.
            drop(ledger);
            for (task, preview) in previews {
                ui.label(
                    egui::RichText::new(format!("{task}: {preview}"))
                        .small()
                        .color(palette.hidden),
                );
            }
        }
        None => {
            if !catalogue.routes.is_empty() {
                let text = model.t("ai.route.preview_busy");
                ui.add(egui::Label::new(RichText::new(text).small().color(palette.warning)).wrap())
                    .on_hover_text(model.t("ai.route.preview_busy.hint"));
            }
        }
    }
}

/// Apply the collected edits, reporting the first refusal on the page.
fn apply_edits(model: &Model, state: &mut OptionsState, edits: Vec<CatalogueEdit>) {
    let mut catalogue = std::mem::take(&mut state.draft.agent.model_catalog);
    for edit in edits {
        let outcome = match edit {
            CatalogueEdit::ModelEnabled(id, enabled) => {
                model.set_model_enabled(&mut catalogue, &id, enabled)
            }

            CatalogueEdit::ModelPrice(id, price) => {
                model.set_model_price(&mut catalogue, &id, price)
            }
            CatalogueEdit::ModelContext(id, context) => {
                let output = catalogue
                    .models
                    .iter()
                    .find(|row| row.id == id)
                    .and_then(|row| row.max_output_tokens);
                model.set_model_limits(&mut catalogue, &id, context, output)
            }
            CatalogueEdit::ModelQuotas(id, text) => {
                model.set_model_quotas(&mut catalogue, &id, &text)
            }
            CatalogueEdit::Quota(id, tokens, period, window) => {
                model.set_quota(&mut catalogue, &id, tokens, period, window)
            }
            CatalogueEdit::RouteModels(task, text) => {
                model.set_route_models(&mut catalogue, &task, &text)
            }
            CatalogueEdit::RouteAction(task, action) => {
                Model::set_route_action(&mut catalogue, &task, action);
                Ok(())
            }
            CatalogueEdit::RouteEquivalent(task, prefer) => {
                Model::set_route_prefer_equivalent(&mut catalogue, &task, prefer);
                Ok(())
            }
        };
        if let Err(message) = outcome {
            state.routing_status = message;
        }
    }
    state.draft.agent.model_catalog = catalogue;
}

fn period_label(period: rc_core::model_catalog::QuotaPeriod) -> String {
    use rc_core::model_catalog::QuotaPeriod;
    match period {
        QuotaPeriod::Hour => "hour".into(),
        QuotaPeriod::Day => "day".into(),
        QuotaPeriod::Week => "week".into(),
        QuotaPeriod::Month => "month".into(),
    }
}

fn window_label(window: rc_core::model_catalog::QuotaWindow) -> String {
    use rc_core::model_catalog::QuotaWindow;
    match window {
        QuotaWindow::Rolling => "rolling".into(),
        QuotaWindow::Calendar => "calendar".into(),
        QuotaWindow::ProviderDefined => "provider".into(),
    }
}

fn action_label(action: rc_core::model_catalog::ExhaustedAction) -> String {
    use rc_core::model_catalog::ExhaustedAction;
    match action {
        ExhaustedAction::Ask => "ask".into(),
        ExhaustedAction::Wait => "wait".into(),
        ExhaustedAction::Fallback => "fallback".into(),
    }
}

/// The MCP catalogue: what each server publishes and how much it is trusted (Phase 16.31).
///
/// Read from the remembered catalogue rather than from a live connection, so the page opens
/// instantly and a server that is not running still shows what it published last time — with the
/// reason it cannot be reached now. The trust level is the page's real control; the per-tool
/// answers below it are the finer-grained one.
fn mcp_page(ui: &mut egui::Ui, model: &mut Model, state: &mut OptionsState) -> Option<String> {
    let palette = crate::theme::Palette::for_model(model);
    let live_sessions = model.mcp_sessions();
    let mut end = None;
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .id_salt("mcp_page_scroll")
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(model.t("mcp.page.hint"))
                    .small()
                    .color(palette.hidden),
            );
            ui.add_space(6.0);
            let servers = model.mcp_servers();
            if servers.is_empty() {
                ui.label(
                    egui::RichText::new(model.t("mcp.servers.empty"))
                        .small()
                        .color(palette.hidden),
                );
                return;
            }
            let levels = [
                (
                    rc_core::mcptools::TrustLevel::ReadOnly,
                    model.t("mcp.level.read_only"),
                ),
                (rc_core::mcptools::TrustLevel::Ask, model.t("mcp.level.ask")),
                (
                    rc_core::mcptools::TrustLevel::Trusted,
                    model.t("mcp.level.trusted"),
                ),
            ];
            if servers
                .iter()
                .any(|server| model.mcp_catalogue(&server.server).is_some())
            {
                let word = crate::model::policy::CONFIRM_WORD;
                let prompt = ui.label(model.tf("mcp.level.confirm.word", &[("word", word)]));
                ui.add(
                    egui::TextEdit::singleline(&mut state.mcp_confirmation)
                        .desired_width(90.0)
                        .hint_text(word),
                )
                .labelled_by(prompt.id);
            }
            let mut change: Option<(String, rc_core::mcptools::TrustLevel)> = None;
            let mut tool_change: Option<(String, String, rc_core::mcptools::ToolTrust)> = None;
            let mut discover: Option<String> = None;
            for server in servers {
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(&server.server)
                            .strong()
                            .color(palette.accent),
                    );
                    if model.mcp_catalogue(&server.server).is_some() {
                        for (level, label) in &levels {
                            if ui.selectable_label(server.trust == *level, label).clicked()
                                && server.trust != *level
                            {
                                change = Some((server.server.clone(), *level));
                            }
                        }
                    }
                    if ui.button(model.t("mcp.discover.button")).clicked() {
                        discover = Some(server.server.clone());
                    }
                    if live_sessions
                        .iter()
                        .any(|session| session.server == server.server)
                        && ui.button(model.t("mcp.session.end")).clicked()
                    {
                        end = Some(server.server.clone());
                    }
                });
                ui.label(
                    egui::RichText::new(model.mcp_server_summary(&server))
                        .small()
                        .color(palette.hidden),
                );
                if server.tools.iter().any(|tool| {
                    rc_core::mcptools::craft::GatewayTool::from_name(&tool.name).is_some()
                }) {
                    ui.hyperlink_to(
                        egui::RichText::new(model.t("mcp.craft.credit")).small(),
                        rc_core::mcptools::craft::PROJECT_URL,
                    );
                }
                for tool in &server.tools {
                    ui.horizontal(|ui| {
                        use rc_core::mcptools::{ToolTrust, craft::GatewayTool};
                        let (danger, effective_trust) = tool.dispatch_policy(server.trust);
                        let gateway_tool = GatewayTool::from_name(&tool.name);
                        ui.label(egui::RichText::new(&tool.name).monospace().small());
                        ui.label(
                            egui::RichText::new(model.mcp_danger_label(danger))
                                .small()
                                .color(palette.hidden),
                        )
                        .on_hover_text(tool.dispatch_reason());
                        // Why the estimate came out the way it did, so an unrecognised tool is
                        // described honestly instead of being presented as harmless.
                        if gateway_tool.is_none()
                            && danger.needs_confirmation()
                            && !tool.reason.is_empty()
                        {
                            ui.label(
                                egui::RichText::new(format!("({})", tool.reason))
                                    .small()
                                    .color(palette.warning),
                            );
                        }
                        for (trust, label) in [
                            (ToolTrust::Allow, model.t("mcp.trust.allow")),
                            (ToolTrust::Ask, model.t("mcp.trust.ask")),
                            (ToolTrust::Deny, model.t("mcp.trust.deny")),
                        ] {
                            if gateway_tool
                                .is_some_and(|gateway| !gateway.supports_standing_trust(trust))
                            {
                                continue;
                            }
                            if ui
                                .selectable_label(effective_trust == trust, label)
                                .clicked()
                                && effective_trust != trust
                            {
                                tool_change =
                                    Some((server.server.clone(), tool.name.clone(), trust));
                            }
                        }
                    });
                }
                if !server.resources.is_empty() {
                    let names: Vec<&str> = server
                        .resources
                        .iter()
                        .map(|resource| resource.uri.as_str())
                        .collect();
                    ui.label(
                        egui::RichText::new(
                            model.tf("mcp.server.resources", &[("names", &names.join(", "))]),
                        )
                        .small()
                        .color(palette.hidden),
                    );
                }
                if !server.prompts.is_empty() {
                    let names: Vec<&str> = server
                        .prompts
                        .iter()
                        .map(|prompt| prompt.name.as_str())
                        .collect();
                    ui.label(
                        egui::RichText::new(
                            model.tf("mcp.server.prompts", &[("names", &names.join(", "))]),
                        )
                        .small()
                        .color(palette.hidden),
                    );
                }
            }
            if let Some(server) = discover {
                // A live connection, made on this thread; the result is the catalogue or the
                // reason it could not be read.
                let outcome = model.discover_mcp_server(&server);
                state.routing_status = match outcome {
                    crate::model::CommandOutcome::Ok => String::new(),
                    _ => model.last_error.clone().unwrap_or_default(),
                };
            }
            if let Some((server, level)) = change {
                let typed = std::mem::take(&mut state.mcp_confirmation);
                let outcome = model.set_mcp_server_trust(&server, level, &typed);
                state.routing_status = match outcome {
                    Ok(_) => String::new(),
                    Err(message) => message,
                };
            }
            if let Some((server, tool, trust)) = tool_change {
                let typed = std::mem::take(&mut state.mcp_confirmation);
                let outcome = model.set_mcp_tool_trust(&server, &tool, trust, &typed);
                state.routing_status = match outcome {
                    Ok(_) => String::new(),
                    Err(message) => message,
                };
            }
            if !state.routing_status.is_empty() {
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(&state.routing_status)
                        .small()
                        .color(palette.warning),
                );
            }
        });
    end
}

fn plugins_page(ui: &mut egui::Ui, model: &mut Model) {
    let palette = crate::theme::Palette::for_model(model);
    let mut toggle: Option<(String, bool)> = None;
    ui.label(
        egui::RichText::new(model.t("plugins.heading"))
            .strong()
            .color(palette.accent),
    );
    ui.label(
        egui::RichText::new(model.t("plugins.hint"))
            .small()
            .color(palette.hidden),
    );
    ui.add_space(6.0);
    if model.plugin_entries().is_empty() {
        ui.label(model.t("plugins.none"));
    }
    // Collected first: the list borrows the model that the toggle needs.
    struct Row {
        id: String,
        name: String,
        version: String,
        description: String,
        enabled: bool,
        read_only: bool,
        backend: String,
        credits: Vec<rc_core::plugin::Credit>,
    }
    let entries: Vec<Row> = model
        .plugin_entries()
        .iter()
        .map(|plugin| Row {
            id: plugin.id.clone(),
            name: plugin.name.clone(),
            version: plugin.version.clone(),
            description: plugin.description.clone(),
            enabled: plugin.enabled,
            read_only: plugin.is_read_only(),
            backend: plugin.backend.to_string(),
            credits: plugin.credits.clone(),
        })
        .collect();
    for Row {
        id,
        name,
        version,
        description,
        enabled,
        read_only,
        backend,
        credits,
    } in entries
    {
        ui.separator();
        ui.horizontal(|ui| {
            let mut on = enabled;
            // A checkbox, because the question is yes/no and the answer takes effect now.
            if ui.checkbox(&mut on, model.t("plugins.enabled")).changed() {
                toggle = Some((id.clone(), on));
            }
            ui.label(egui::RichText::new(&name).strong());
            ui.label(
                egui::RichText::new(format!("{id}://"))
                    .small()
                    .color(palette.hidden),
            );
            if !version.trim().is_empty() {
                ui.label(
                    egui::RichText::new(format!("v{version}"))
                        .small()
                        .color(palette.hidden),
                );
            }
            ui.label(egui::RichText::new(backend).small().color(palette.hidden));
        });
        if !description.trim().is_empty() {
            ui.label(egui::RichText::new(description).small());
        }
        // What the place allows, said in words before the switch is touched.
        let capabilities = if read_only {
            model.t("plugins.capabilities.readonly")
        } else {
            model.t("plugins.capabilities.writable")
        };
        ui.label(
            egui::RichText::new(capabilities)
                .small()
                .color(if read_only {
                    palette.hidden
                } else {
                    palette.readonly
                }),
        );
        // The work this plugin is built on, named by the plugin itself and linked to the project's
        // own page. A credit is inert data from the manifest: it is shown or refused when the
        // manifest is read, never fetched, and it claims nothing the author did not write.
        if !credits.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    egui::RichText::new(model.t("plugins.credits"))
                        .small()
                        .color(palette.hidden),
                );
                for credit in &credits {
                    ui.hyperlink_to(
                        egui::RichText::new(format!("{} — {}", credit.name, credit.author)).small(),
                        &credit.url,
                    );
                    // The two facts STAB.6's record shape adds, each shown only when the plugin's
                    // own manifest states it. The licence stays a label the author wrote; the
                    // provenance is a second link, so it is easy to see which revision is meant.
                    if let Some(license) = &credit.license {
                        ui.label(
                            egui::RichText::new(format!("· {license}"))
                                .small()
                                .color(palette.hidden),
                        );
                    }
                    if let Some(provenance) = &credit.provenance {
                        ui.hyperlink_to(
                            egui::RichText::new(format!("· {}", model.t("plugins.credit.source")))
                                .small(),
                            provenance,
                        )
                        .on_hover_text(provenance);
                    }
                }
            });
        }
    }
    // A manifest that did not load is worth showing here: this is the page where somebody
    // would come to look for the plugin that "does not appear".
    if !model.plugin_problems.is_empty() {
        ui.separator();
        ui.label(
            egui::RichText::new(model.t("plugins.problems"))
                .strong()
                .color(palette.readonly),
        );
        for problem in &model.plugin_problems {
            ui.label(
                egui::RichText::new(problem.to_string())
                    .small()
                    .color(palette.readonly),
            );
        }
    }
    if let Some((id, enabled)) = toggle {
        let summary = model.set_plugin_enabled(&id, enabled);
        model.report(summary);
    }
}

/// The credential wallet page: create/unlock/lock plus direct ways to the places whose secrets it
/// protects, so the wallet is in one place in Settings without hiding the accounts that use it.
fn wallet_page(ui: &mut egui::Ui, model: &mut Model, state: &mut OptionsState) -> DialogAction {
    let palette = crate::theme::Palette::for_model(model);
    let mut action = DialogAction::None;
    ui.label(
        egui::RichText::new(model.t("wallet.section.title"))
            .strong()
            .color(palette.accent),
    );
    ui.add(
        egui::Label::new(
            egui::RichText::new(model.t("wallet.section.help"))
                .small()
                .color(palette.hidden),
        )
        .wrap(),
    );
    ui.add_space(4.0);
    let unlocked = model.secrets_unlocked();
    let state_key = if unlocked {
        "wallet.state.unlocked"
    } else if model.wallet_locked() {
        "wallet.state.locked"
    } else {
        "wallet.state.not_initialized"
    };
    let text = if unlocked {
        model.tf(state_key, &[("count", &model.secrets_count().to_string())])
    } else {
        model.t(state_key).to_string()
    };
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new(text).strong().color(if unlocked {
            palette.accent
        } else {
            palette.warning
        }));
        if unlocked {
            if ui.button(model.t("wallet.action.lock")).clicked() {
                model.lock_secrets();
            }
        } else {
            let label = model.t(model.wallet_action_key());
            if ui.button(label).clicked() {
                action = DialogAction::OpenWallet(None);
            }
        }
    });
    if !unlocked {
        ui.add(
            egui::Label::new(
                egui::RichText::new(model.t("wallet.page.needed"))
                    .small()
                    .color(palette.warning),
            )
            .wrap(),
        );
    }
    ui.separator();
    ui.label(
        egui::RichText::new(model.t("wallet.page.used_by"))
            .strong()
            .color(palette.accent),
    );
    ui.add(
        egui::Label::new(
            egui::RichText::new(model.t("wallet.page.used_by.help"))
                .small()
                .color(palette.hidden),
        )
        .wrap(),
    );
    ui.horizontal_wrapped(|ui| {
        if ui.button(model.t("wallet.page.link.models")).clicked() {
            state.tab = OptionsTab::Models;
        }
        if ui.button(model.t("wallet.page.link.github")).clicked() {
            state.tab = OptionsTab::GitHub;
        }
        if ui.button(model.t("wallet.page.link.ftp")).clicked() {
            state.tab = OptionsTab::Ftp;
        }
        if ui
            .button(model.t("wallet.page.link.hf"))
            .on_hover_text(model.t("hf.browser.open.hint"))
            .clicked()
        {
            model.open_hf_browser();
        }
    });
    ui.separator();
    ui.add(
        egui::Label::new(
            egui::RichText::new(model.t("wallet.page.where"))
                .small()
                .color(palette.hidden),
        )
        .wrap(),
    );
    action
}

fn security_page(ui: &mut egui::Ui, model: &mut Model, state: &mut OptionsState) -> DialogAction {
    let palette = crate::theme::Palette::for_model(model);
    let action = DialogAction::None;
    // ---- the wallet page owns the wallet controls; this is the link to it ---
    ui.horizontal_wrapped(|ui| {
        ui.label(
            egui::RichText::new(model.t("agent.security.wallet_link"))
                .small()
                .color(palette.hidden),
        );
        if ui.button(model.t("agent.security.wallet_open")).clicked() {
            state.tab = OptionsTab::Wallet;
        }
    });
    ui.separator();
    // ---- the profile ----------------------------------------------------
    ui.label(
        egui::RichText::new(model.t("agent.security.profile"))
            .strong()
            .color(palette.accent),
    );
    ui.horizontal_wrapped(|ui| {
        for (name, key) in [
            ("sandbox", "agent.profile.sandbox"),
            ("user", "agent.profile.user"),
            ("privileged", "agent.profile.privileged"),
        ] {
            if ui
                .selectable_label(state.draft.agent.profile == name, model.t(key))
                .clicked()
            {
                state.draft.agent.profile = name.to_string();
            }
        }
    });
    let profile_key = match state.draft.agent.profile.as_str() {
        "user" => "agent.security.profile.user.help",
        "privileged" => "agent.security.profile.privileged.help",
        _ => "agent.security.profile.sandbox.help",
    };
    ui.label(
        egui::RichText::new(model.t(profile_key))
            .small()
            .color(palette.hidden),
    );
    ui.separator();

    // ---- what needs an approval -----------------------------------------
    ui.label(
        egui::RichText::new(model.t("agent.security.approvals"))
            .strong()
            .color(palette.accent),
    );
    ui.label(
        egui::RichText::new(model.t("agent.security.approvals.help"))
            .small()
            .color(palette.hidden),
    );
    for operation in [
        rc_core::policy::Operation::Execute,
        rc_core::policy::Operation::Publish,
        rc_core::policy::Operation::Network,
        rc_core::policy::Operation::Privileged,
        rc_core::policy::Operation::Delete,
        rc_core::policy::Operation::Write,
    ] {
        let name = crate::model::policy::operation_name(operation);
        let mut checked = state
            .draft
            .agent
            .require_approval
            .iter()
            .any(|entry| entry == name);
        if ui
            .checkbox(&mut checked, model.t(operation.key()))
            .changed()
        {
            state
                .draft
                .agent
                .require_approval
                .retain(|entry| entry != name);
            if checked {
                state.draft.agent.require_approval.push(name.to_string());
            }
        }
    }
    ui.separator();

    // ---- permanent pre-approvals ----------------------------------------
    ui.label(
        egui::RichText::new(model.t("agent.security.always"))
            .strong()
            .color(palette.accent),
    );
    ui.label(
        egui::RichText::new(model.t("agent.security.always.help"))
            .small()
            .color(palette.hidden),
    );
    if state.draft.agent.preapproved.is_empty() {
        ui.label(
            egui::RichText::new(model.t("agent.security.always.none"))
                .italics()
                .color(palette.hidden),
        );
    }
    let mut revoke: Option<String> = None;
    for entry in &state.draft.agent.preapproved {
        ui.horizontal(|ui| {
            let name = rc_core::policy::parse_operation(&entry.operation)
                .map(|operation| model.t(operation.key()))
                .unwrap_or_else(|| entry.operation.clone());
            ui.label(egui::RichText::new(name).strong());
            if !entry.label.is_empty() {
                ui.label(
                    egui::RichText::new(&entry.label)
                        .small()
                        .color(palette.hidden),
                );
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .button(
                        egui::RichText::new(model.t("agent.security.always.revoke"))
                            .color(palette.warning),
                    )
                    .clicked()
                {
                    revoke = Some(entry.operation.clone());
                }
                if entry.created > 0 {
                    ui.label(
                        egui::RichText::new(date_text(entry.created))
                            .small()
                            .color(palette.hidden),
                    );
                }
            });
        });
    }
    if let Some(operation) = revoke {
        state
            .draft
            .agent
            .preapproved
            .retain(|entry| entry.operation != operation);
        model.settings.agent.preapproved = state.draft.agent.preapproved.clone();
        if let Some(parsed) = rc_core::policy::parse_operation(&operation) {
            model.revoke_preapproval(parsed);
        }
    }
    ui.separator();

    // ---- provider tool permissions (2C.1) --------------------------------
    // Every grant is explicit: the owner selects the permissions, the connections and the
    // agent(s). Existing grants are shown with their effective scope, expiry and status and are
    // revoked individually or together; nothing is ever widened automatically.
    ui.label(
        egui::RichText::new(model.t("agent.security.provider_tools"))
            .strong()
            .color(palette.accent),
    );
    ui.label(
        egui::RichText::new(model.t("agent.security.provider_tools.help"))
            .small()
            .color(palette.hidden),
    );
    let now = chrono::Local::now().timestamp();
    let grants = model.agent_tool_grants();
    if grants.is_empty() {
        ui.label(
            egui::RichText::new(model.t("agent.tools.grants.none"))
                .italics()
                .color(palette.hidden),
        );
    }
    let mut revoke_grant: Option<String> = None;
    let mut revoke_all = false;
    for grant in &grants {
        let status_key = if grant.revoked {
            "agent.tools.grant.status.revoked"
        } else if grant.expires.is_some_and(|expires| now >= expires) {
            "agent.tools.grant.status.expired"
        } else {
            "agent.tools.grant.status.active"
        };
        let permissions: Vec<String> = grant
            .permissions
            .iter()
            .map(|permission| model.t(permission.label_key()).to_string())
            .collect();
        let header = format!(
            "{} — {} — {} — {} — {}",
            permissions.join(" + "),
            grant_connections_text(model, grant),
            grant_agents_text(model, grant),
            expiry_text(model, grant.expires),
            model.t(status_key)
        );
        egui::CollapsingHeader::new(header)
            .id_salt(("agent-grant", grant.id.as_str()))
            .default_open(false)
            .show(ui, |ui| {
                ui.label(format!(
                    "{}: {}",
                    model.t("agent.tools.grant.column.permissions"),
                    permissions.join(", ")
                ));
                ui.label(format!(
                    "{}: {}",
                    model.t("agent.tools.grant.column.connections"),
                    grant_connections_text(model, grant)
                ));
                ui.label(format!(
                    "{}: {}",
                    model.t("agent.tools.grant.column.agents"),
                    grant_agents_text(model, grant)
                ));
                ui.label(format!(
                    "{}: {}",
                    model.t("agent.tools.grant.column.expires"),
                    expiry_text(model, grant.expires)
                ));
                ui.label(format!(
                    "{}: {}",
                    model.t("agent.tools.grant.column.status"),
                    model.t(status_key)
                ));
                ui.label(egui::RichText::new(&grant.id).small().color(palette.hidden));
                if !grant.revoked
                    && ui
                        .button(
                            egui::RichText::new(model.t("agent.security.provider_tools.revoke"))
                                .color(palette.warning),
                        )
                        .clicked()
                {
                    revoke_grant = Some(grant.id.clone());
                }
            });
    }
    if grants.iter().any(|grant| grant.is_active(now))
        && ui
            .button(
                egui::RichText::new(model.t("agent.security.provider_tools.revoke_all"))
                    .color(palette.warning),
            )
            .clicked()
    {
        revoke_all = true;
    }
    if let Some(id) = revoke_grant {
        model.revoke_agent_tool_grant(&id);
        state.draft.agent.agent_tool_grants = model.settings.agent.agent_tool_grants.clone();
    }
    if revoke_all {
        model.revoke_all_agent_tool_grants();
        state.draft.agent.agent_tool_grants = model.settings.agent.agent_tool_grants.clone();
    }

    // Progressive disclosure: the ordinary form asks what/where/who; expiry and the effective
    // scope summary live under Advanced.
    let available_connections: Vec<(String, String)> = state
        .draft
        .agent
        .model_catalog
        .connections
        .iter()
        .map(|connection| {
            let label = match &connection.account {
                Some(account) if !account.trim().is_empty() => {
                    format!("{} ({})", connection.id, account)
                }
                _ => connection.id.clone(),
            };
            (connection.id.clone(), label)
        })
        .collect();
    let mut create_request: Option<crate::model::agent_provider_tools::AgentToolGrantRequest> =
        None;
    let form = &mut state.provider_tool_form;
    egui::CollapsingHeader::new(model.t("agent.tools.grant.title"))
        .id_salt("agent-grant-form")
        .default_open(false)
        .show(ui, |ui| {
            ui.label(egui::RichText::new(model.t("agent.tools.grant.permissions")).strong());
            for permission in rc_core::agent_tools::AgentToolPermission::READ_ONLY {
                let mut checked = form.permissions.contains(&permission);
                if ui
                    .checkbox(&mut checked, model.t(permission.label_key()))
                    .on_hover_text(model.t(permission.help_key()))
                    .changed()
                {
                    if checked {
                        form.permissions.insert(permission);
                    } else {
                        form.permissions.remove(&permission);
                    }
                }
            }
            ui.separator();
            ui.label(egui::RichText::new(model.t("agent.tools.grant.connections")).strong());
            ui.checkbox(
                &mut form.all_connections,
                model.t("agent.tools.scope.all_connections"),
            );
            if !form.all_connections {
                if available_connections.is_empty() {
                    ui.label(
                        egui::RichText::new(model.t("agent.tools.grant.no_connections"))
                            .small()
                            .color(palette.hidden),
                    );
                } else {
                    for (id, label) in &available_connections {
                        let mut checked = form.connections.contains(id);
                        if ui
                            .checkbox(&mut checked, format!("{label} ({id})"))
                            .changed()
                        {
                            if checked {
                                form.connections.insert(id.clone());
                            } else {
                                form.connections.remove(id);
                            }
                        }
                    }
                }
            }
            ui.separator();
            ui.label(egui::RichText::new(model.t("agent.tools.grant.agents")).strong());
            ui.checkbox(
                &mut form.all_agents,
                model.t("agent.tools.scope.all_agents"),
            );
            if !form.all_agents {
                let known = [
                    (
                        rc_core::agent_soul::CHAT_AGENT_ID,
                        model.t("agent.tools.agent.chat").to_string(),
                    ),
                    (
                        rc_runtime::bootstrap_agent::BOOTSTRAP_AGENT_QUALIFICATION,
                        model.t("agent.tools.agent.bootstrap").to_string(),
                    ),
                ];
                for (agent_id, label) in &known {
                    let mut checked = form.agents.contains(*agent_id);
                    if ui
                        .checkbox(&mut checked, format!("{label} ({agent_id})"))
                        .changed()
                    {
                        if checked {
                            form.agents.insert((*agent_id).to_string());
                        } else {
                            form.agents.remove(*agent_id);
                        }
                    }
                }
                for agent in form.agents.clone() {
                    if known.iter().any(|(id, _)| *id == agent) {
                        continue;
                    }
                    let mut checked = true;
                    if ui.checkbox(&mut checked, &agent).changed() && !checked {
                        form.agents.remove(&agent);
                    }
                }
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut form.custom_agent)
                            .hint_text(model.t("agent.tools.grant.custom_agent.hint"))
                            .desired_width(200.0),
                    );
                    if ui.button(model.t("agent.tools.grant.add_agent")).clicked() {
                        let value = form.custom_agent.trim().to_string();
                        if !value.is_empty() && !value.chars().any(|c| c.is_control()) {
                            form.agents.insert(value);
                            form.custom_agent.clear();
                        }
                    }
                });
            }
            egui::CollapsingHeader::new(model.t("agent.tools.grant.advanced"))
                .id_salt("agent-grant-advanced")
                .default_open(false)
                .show(ui, |ui| {
                    ui.label(model.t("agent.tools.grant.expiry"));
                    ui.horizontal_wrapped(|ui| {
                        for (hours, key) in [
                            (0u64, "agent.tools.grant.expiry.never"),
                            (1, "agent.tools.grant.expiry.hour"),
                            (24, "agent.tools.grant.expiry.day"),
                            (168, "agent.tools.grant.expiry.week"),
                        ] {
                            if ui
                                .selectable_label(form.expiry_hours == hours, model.t(key))
                                .clicked()
                            {
                                form.expiry_hours = hours;
                            }
                        }
                    });
                    ui.label(format!(
                        "{}: {} · {}: {}",
                        model.t("agent.tools.grant.summary.permissions"),
                        form.permissions.len(),
                        model.t("agent.tools.grant.summary.scope"),
                        if form.all_connections && form.all_agents {
                            model.t("agent.tools.grant.summary.broad")
                        } else {
                            model.t("agent.tools.grant.summary.narrow")
                        }
                    ));
                });
            if ui.button(model.t("agent.tools.grant.create")).clicked() {
                let expires = if form.expiry_hours == 0 {
                    None
                } else {
                    Some(
                        now + i64::try_from(form.expiry_hours)
                            .unwrap_or(0)
                            .saturating_mul(3600),
                    )
                };
                create_request = Some(crate::model::agent_provider_tools::AgentToolGrantRequest {
                    permissions: form.permissions.iter().copied().collect(),
                    any_connection: form.all_connections,
                    connections: form.connections.iter().cloned().collect(),
                    any_agent: form.all_agents,
                    agents: form.agents.iter().cloned().collect(),
                    expires,
                    label: String::new(),
                });
            }
        });
    if let Some(request) = create_request {
        match model.grant_agent_tool_scope(&request) {
            Ok(_) => {
                state.draft.agent.agent_tool_grants =
                    model.settings.agent.agent_tool_grants.clone();
                state.provider_tool_form.permissions.clear();
                state.provider_tool_form.connections.clear();
                state.provider_tool_form.agents.clear();
                state.provider_tool_form.all_connections = false;
                state.provider_tool_form.all_agents = false;
                state.provider_tool_form.expiry_hours = 0;
                state.provider_tool_form.status = model.t("agent.tools.grant.created").to_string();
                state.provider_tool_form.status_ok = true;
            }
            Err(key) => {
                state.provider_tool_form.status = model.t(key).to_string();
                state.provider_tool_form.status_ok = false;
            }
        }
    }
    ui.separator();

    // ---- human review of agent repair proposals (2C.1) -------------------
    ui.label(
        egui::RichText::new(model.t("agent.proposals.title"))
            .strong()
            .color(palette.accent),
    );
    ui.label(
        egui::RichText::new(model.t("agent.proposals.help"))
            .small()
            .color(palette.hidden),
    );
    if let Some(failure) = model.durable_storage_failure() {
        ui.label(
            egui::RichText::new(model.tf(
                "agent.proposals.storage.failure_banner",
                &[("code", failure.code.as_str())],
            ))
            .color(palette.warning),
        );
    }
    let notices: std::collections::BTreeMap<
        String,
        crate::model::durable_proposals::DurableProposalNotice,
    > = model
        .durable_proposal_notices()
        .into_iter()
        .map(|notice| (notice.item.id.clone(), notice))
        .collect();
    let recovered_notices: Vec<_> = notices
        .values()
        .filter(|notice| notice.recovered_from_earlier_session)
        .collect();
    if !recovered_notices.is_empty() {
        ui.label(
            egui::RichText::new(model.t("agent.proposals.recovered.title"))
                .strong()
                .color(palette.accent),
        );
        for notice in recovered_notices.iter().take(4) {
            ui.label(
                egui::RichText::new(format!(
                    "{}: {}",
                    notice.item.id,
                    durable_notice_text(model, &notice.item)
                ))
                .small()
                .color(palette.hidden),
            );
        }
        ui.separator();
    }
    let proposals = model.agent_repair_proposals();
    if proposals.is_empty() {
        ui.label(
            egui::RichText::new(model.t("agent.proposals.none"))
                .italics()
                .color(palette.hidden),
        );
    }
    let mut approve_id: Option<String> = None;
    let mut reject_id: Option<String> = None;
    let mut revert_id: Option<String> = None;
    let mut open_tab: Option<OptionsTab> = None;
    for stored in &proposals {
        let proposal = &stored.proposal;
        let notice = notices.get(&proposal.proposal.id);
        let state_key = proposal_state_key(&stored.state);
        let review = if matches!(
            stored.state,
            rc_runtime::agent_provider_tools::AgentProposalState::Pending
        ) {
            Some(model.review_agent_repair_proposal(proposal))
        } else {
            None
        };
        let header = format!(
            "{} — {}{} — {}",
            model.t(proposal.proposal.kind.title_key()),
            proposal.binding.connection_id,
            proposal
                .binding
                .model_id
                .as_deref()
                .map(|model_id| format!(" / {model_id}"))
                .unwrap_or_default(),
            model.t(state_key)
        );
        egui::CollapsingHeader::new(header)
            .id_salt(("agent-proposal", proposal.proposal.id.as_str()))
            .default_open(matches!(review, Some(Err(_))))
            .show(ui, |ui| {
                if let Some(notice) = notice
                    && (notice.recovered_from_earlier_session
                        || notice.item.requires_reconciliation)
                {
                    ui.label(
                        egui::RichText::new(durable_notice_text(model, &notice.item)).color(
                            if notice.item.requires_reconciliation
                                || !notice.item.recovery_state.is_valid()
                            {
                                palette.warning
                            } else {
                                palette.accent
                            },
                        ),
                    );
                }
                ui.label(format!(
                    "{}: {}",
                    model.t("agent.proposals.prepared_by"),
                    proposal.binding.agent_id
                ));
                ui.label(format!(
                    "{}: {}",
                    model.t("agent.proposals.serving_model"),
                    proposal.binding.serving_model_id
                ));
                ui.label(format!(
                    "{}: {}",
                    model.t("agent.proposals.connection"),
                    proposal.binding.connection_id
                ));
                if let Some(model_id) = &proposal.binding.model_id {
                    ui.label(format!(
                        "{}: {}",
                        model.t("agent.proposals.model"),
                        model_id
                    ));
                }
                ui.label(model.t(&proposal.proposal.problem_key));
                for evidence in &proposal.proposal.evidence {
                    ui.label(format!("• {}", model.t(evidence)));
                }
                for assumption in &proposal.proposal.assumptions {
                    ui.label(format!("• {}", model.t(assumption)));
                }
                if let Some(patch) = &proposal.proposal.config_patch {
                    let step_label = rc_runtime::configuration::find_step(&patch.step_id)
                        .map(|step| model.t(step.title_key).to_string())
                        .unwrap_or_else(|| patch.step_id.clone());
                    ui.label(format!(
                        "{}: {} ({})",
                        model.t("agent.proposals.setting"),
                        step_label,
                        patch.step_id
                    ));
                    let current = rc_runtime::configuration::read_value(
                        &model.settings,
                        &patch.step_id,
                        patch.target.as_deref(),
                    )
                    .map(|value| config_value_display(model, &value))
                    .unwrap_or_else(|_| model.t("agent.proposals.current_unknown").to_string());
                    ui.label(format!(
                        "{}: {}",
                        model.t("agent.proposals.current_value"),
                        current
                    ));
                    ui.label(format!(
                        "{}: {}",
                        model.t("agent.proposals.proposed_value"),
                        config_value_display(model, &patch.value)
                    ));
                    ui.label(format!(
                        "{}: {}",
                        model.t("agent.proposals.target"),
                        patch.target.as_deref().unwrap_or("-")
                    ));
                } else {
                    ui.label(model.t("agent.proposals.action_only"));
                }
                ui.label(format!(
                    "{}: {}",
                    model.t("setup.repair.expected"),
                    model.t(&proposal.proposal.expected_outcome_key)
                ));
                ui.label(format!(
                    "{}: {}",
                    model.t("setup.repair.reversible"),
                    if proposal.proposal.reversible {
                        model.t("setup.yes")
                    } else {
                        model.t("setup.no")
                    }
                ));
                ui.label(format!(
                    "{}: {}",
                    model.t("setup.repair.verify_step"),
                    proposal.proposal.verify_step
                ));
                if let Some(Err(problem)) = &review {
                    ui.label(
                        egui::RichText::new(model.t("agent.tool.repair.stale"))
                            .color(palette.warning),
                    );
                    ui.label(
                        egui::RichText::new(proposal_problem_text(model, *problem))
                            .small()
                            .color(palette.hidden),
                    );
                }
                if let Some(receipt) = stored.state.receipt() {
                    ui.label(format!(
                        "{}: {}",
                        model.t("agent.proposals.receipt"),
                        receipt.step_id
                    ));
                }
                ui.horizontal_wrapped(|ui| {
                    let pending = matches!(
                        stored.state,
                        rc_runtime::agent_provider_tools::AgentProposalState::Pending
                    );
                    let can_apply = pending && review.as_ref().is_some_and(|result| result.is_ok());
                    if ui
                        .add_enabled(
                            can_apply,
                            egui::Button::new(model.t("agent.proposals.approve")),
                        )
                        .clicked()
                    {
                        approve_id = Some(proposal.proposal.id.clone());
                    }
                    if ui
                        .add_enabled(
                            pending,
                            egui::Button::new(model.t("agent.proposals.reject")),
                        )
                        .clicked()
                    {
                        reject_id = Some(proposal.proposal.id.clone());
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
                    let receipt_present = stored.state.receipt().is_some();
                    let can_revert = receipt_present
                        && notice
                            .map(|notice| notice.item.revert_available)
                            .unwrap_or(true);
                    if receipt_present && !can_revert {
                        ui.label(
                            egui::RichText::new(model.t("agent.proposals.revert_unavailable"))
                                .small()
                                .color(palette.warning),
                        );
                    }
                    if receipt_present
                        && ui
                            .add_enabled(
                                can_revert,
                                egui::Button::new(model.t("agent.proposals.revert")),
                            )
                            .clicked()
                    {
                        revert_id = Some(proposal.proposal.id.clone());
                    }
                });
            });
    }
    if let Some(tab) = open_tab {
        state.tab = tab;
    }
    if let Some(id) = approve_id {
        match model.approve_agent_repair_proposal(&id) {
            Ok(Some(_)) => {
                state.provider_tool_form.status = model.t("agent.proposals.applied").to_string();
                state.provider_tool_form.status_ok = true;
            }
            Ok(None) => {
                state.provider_tool_form.status =
                    model.t("agent.proposals.action_reviewed").to_string();
                state.provider_tool_form.status_ok = true;
            }
            Err(rc_runtime::agent_provider_tools::ProposalReviewError::Invalid(problem)) => {
                state.provider_tool_form.status =
                    format!("{} ({})", model.t(problem.message_key()), problem.code());
                state.provider_tool_form.status_ok = false;
            }
            Err(rc_runtime::agent_provider_tools::ProposalReviewError::Config(error)) => {
                state.provider_tool_form.status = error.to_string();
                state.provider_tool_form.status_ok = false;
            }
            Err(rc_runtime::agent_provider_tools::ProposalReviewError::Storage(failure)) => {
                state.provider_tool_form.status = format!(
                    "{} ({})",
                    model.t("agent.proposals.storage_failure"),
                    failure.code
                );
                state.provider_tool_form.status_ok = false;
            }
        }
    }
    if let Some(id) = reject_id
        && model.reject_agent_repair_proposal(&id)
    {
        state.provider_tool_form.status = model.t("agent.proposals.rejected").to_string();
        state.provider_tool_form.status_ok = true;
    }
    if let Some(id) = revert_id {
        match model.revert_agent_repair_proposal(&id) {
            Ok(()) => {
                state.provider_tool_form.status = model.t("agent.proposals.reverted").to_string();
                state.provider_tool_form.status_ok = true;
            }
            Err(rc_runtime::agent_provider_tools::ProposalReviewError::Invalid(problem)) => {
                state.provider_tool_form.status =
                    format!("{} ({})", model.t(problem.message_key()), problem.code());
                state.provider_tool_form.status_ok = false;
            }
            Err(rc_runtime::agent_provider_tools::ProposalReviewError::Config(error)) => {
                state.provider_tool_form.status = error.to_string();
                state.provider_tool_form.status_ok = false;
            }
            Err(rc_runtime::agent_provider_tools::ProposalReviewError::Storage(failure)) => {
                state.provider_tool_form.status = format!(
                    "{} ({})",
                    model.t("agent.proposals.storage_failure"),
                    failure.code
                );
                state.provider_tool_form.status_ok = false;
            }
        }
    }
    if !state.provider_tool_form.status.is_empty() {
        ui.label(
            egui::RichText::new(&state.provider_tool_form.status)
                .small()
                .color(if state.provider_tool_form.status_ok {
                    palette.accent
                } else {
                    palette.warning
                }),
        );
    }
    ui.separator();

    // ---- the live controls ----------------------------------------------
    ui.label(
        egui::RichText::new(model.t("agent.security.session"))
            .strong()
            .color(palette.accent),
    );
    let session: Vec<String> = [
        rc_core::policy::Operation::Read,
        rc_core::policy::Operation::Write,
        rc_core::policy::Operation::Create,
        rc_core::policy::Operation::Delete,
        rc_core::policy::Operation::Rename,
        rc_core::policy::Operation::Execute,
        rc_core::policy::Operation::Publish,
        rc_core::policy::Operation::Network,
        rc_core::policy::Operation::Privileged,
    ]
    .into_iter()
    .filter(|operation| model.policy().is_approved_this_session(*operation))
    .map(|operation| model.t(operation.key()))
    .collect();
    if session.is_empty() {
        ui.label(
            egui::RichText::new(model.t("agent.security.session.none"))
                .italics()
                .color(palette.hidden),
        );
    } else {
        ui.horizontal_wrapped(|ui| {
            for name in &session {
                ui.label(egui::RichText::new(name).strong());
            }
        });
    }
    // The exact targets approved for this session, one line each and revocable one at a time:
    // they are narrower than an operation approval, and losing all of them to take back one is a
    // worse answer than showing what was approved. Each line names the gateway too: with two
    // gateways configured the same target can be approved through one and not the other, and the
    // target itself stays exactly as the tool printed it.
    let targets: Vec<(String, String)> = model
        .policy()
        .scope_approvals()
        .map(|key| (key.server.clone(), key.scope.clone()))
        .collect();
    if !targets.is_empty() {
        ui.label(
            egui::RichText::new(model.t("agent.security.scopes"))
                .strong()
                .color(palette.accent),
        );
        let mut revoke: Option<(String, String)> = None;
        for (server, scope) in &targets {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(server).small().color(palette.hidden));
                ui.label(egui::RichText::new(scope).monospace());
                if ui
                    .button(
                        egui::RichText::new(model.t("agent.security.scopes.revoke"))
                            .color(palette.warning),
                    )
                    .clicked()
                {
                    revoke = Some((server.clone(), scope.clone()));
                }
            });
        }
        if let Some((server, scope)) = revoke {
            model.revoke_agent_scope(&server, &scope);
        }
    }
    ui.horizontal(|ui| {
        if ui
            .button(
                egui::RichText::new(model.t("agent.security.session.revoke"))
                    .color(palette.warning),
            )
            .clicked()
        {
            let count = model.revoke_agent_grants();
            let text = model.tf(
                "agent.security.session.revoked",
                &[("count", &count.to_string())],
            );
            model.report(text);
        }
        ui.checkbox(
            &mut state.draft.agent.audit,
            model.t("agent.security.audit"),
        );
    });
    ui.separator();

    // ---- the audit trail -------------------------------------------------
    ui.label(
        egui::RichText::new(model.t("agent.security.log"))
            .strong()
            .color(palette.accent),
    );
    let chain = model.audit_state();
    let events = model.audit().read();
    ui.label(
        egui::RichText::new(model.tf(
            "agent.security.log.events",
            &[("count", &events.len().to_string())],
        ))
        .small()
        .color(palette.hidden),
    );
    let (text, colour) = match chain {
        rc_core::audit::ChainState::Intact { events } => (
            model.tf("agent.security.log.ok", &[("count", &events.to_string())]),
            palette.foreground,
        ),
        rc_core::audit::ChainState::Broken { line } => (
            model.tf("agent.security.log.broken", &[("line", &line.to_string())]),
            palette.warning,
        ),
        rc_core::audit::ChainState::Empty => {
            (model.t("agent.security.log.missing"), palette.hidden)
        }
    };
    ui.label(egui::RichText::new(text).color(colour));
    if let Some(event) = events.last() {
        ui.label(
            egui::RichText::new(format!(
                "{} · {} · {} · {}",
                date_text(event.time),
                event.origin,
                event.operation,
                event.verdict.as_str()
            ))
            .small()
            .monospace()
            .color(palette.hidden),
        );
    }
    action
}

/// A short local date for the audit and pre-approval rows.
fn grant_connections_text(model: &Model, grant: &rc_core::agent_tools::AgentToolGrant) -> String {
    if grant.allow_any_connection {
        model.t("agent.tools.scope.all_connections").to_string()
    } else if grant.connections.is_empty() {
        model.t("agent.tools.scope.no_connections").to_string()
    } else {
        grant.connections.join(", ")
    }
}

fn grant_agents_text(model: &Model, grant: &rc_core::agent_tools::AgentToolGrant) -> String {
    if grant.allow_any_agent {
        model.t("agent.tools.scope.all_agents").to_string()
    } else if grant.agents.is_empty() {
        model.t("agent.tools.scope.no_agents").to_string()
    } else {
        grant.agents.join(", ")
    }
}

fn expiry_text(model: &Model, expires: Option<i64>) -> String {
    match expires {
        None => model.t("agent.tools.grant.expiry.never").to_string(),
        Some(timestamp) => date_text(timestamp),
    }
}

/// URL credentials, query strings and fragments are never shown in the proposal review UI.
/// Shared with the Setup Guide assistant cards so both owner surfaces present values and states
/// alike.
#[allow(unused_imports)]
pub(crate) use super::agent_proposal_view::{
    config_value_display, durable_notice_text, mask_sensitive_text, proposal_problem_text,
    proposal_state_key,
};

fn date_text(unix_seconds: i64) -> String {
    match chrono::DateTime::from_timestamp(unix_seconds, 0) {
        Some(utc) => utc
            .with_timezone(&chrono::Local)
            .format("%Y-%m-%d %H:%M")
            .to_string(),
        None => String::new(),
    }
}

fn settings_size(available: egui::Vec2) -> egui::Vec2 {
    egui::vec2(
        (available.x - 48.0).clamp(1.0, 960.0),
        (available.y - 64.0).clamp(1.0, 620.0),
    )
}

#[derive(Clone, Copy)]
struct SettingsKeys {
    enter: bool,
    escape: bool,
    popup: bool,
}

impl SettingsKeys {
    fn capture(ctx: &Context) -> Self {
        let pressed = |wanted| {
            ctx.input(|i| {
                i.events.iter().any(|event| {
                    matches!(event, egui::Event::Key {
                    key, pressed: true, repeat: false, modifiers, ..
                } if *key == wanted && modifiers.is_none())
                })
            })
        };
        Self {
            enter: pressed(egui::Key::Enter),
            escape: pressed(egui::Key::Escape),
            popup: egui::Popup::is_any_open(ctx),
        }
    }

    fn decisions(self, focused: bool, popup_now: bool) -> (bool, bool) {
        if self.popup || popup_now {
            return (false, false);
        }
        // Focused controls own Enter, including multiline text and buttons.
        // A single-line editor which releases focus can submit.
        (self.enter && !focused && !self.escape, self.escape)
    }

    fn resolve(self, ui: &egui::Ui) -> (bool, bool) {
        self.decisions(
            ui.memory(|m| m.focused()).is_some(),
            egui::Popup::is_any_open(ui.ctx()),
        )
    }
}

fn settings_body(ui: &mut egui::Ui, id: &str, content: impl FnOnce(&mut egui::Ui)) {
    let footer = ui.spacing().interact_size.y + 3.0 * ui.spacing().item_spacing.y + 8.0;
    let height = (ui.available_height() - footer).max(1.0);
    let width = ui.available_width();
    egui::ScrollArea::both()
        .id_salt(id)
        .auto_shrink([false, false])
        .max_height(height)
        .show(ui, |ui| {
            ui.set_max_width(width);
            content(ui);
        });
    ui.separator();
}

fn settings_buttons(ui: &mut egui::Ui, model: &Model, keys: SettingsKeys) -> (bool, bool) {
    let mut ok = false;
    let mut cancel = false;
    ui.horizontal(|ui| {
        ok = ui.button(model.t("dialog.config.ok")).clicked();
        cancel = ui.button(model.t("dialog.config.cancel")).clicked();
    });
    let (enter, escape) = keys.resolve(ui);
    (ok || enter, cancel || escape)
}

fn github_draft(state: &OptionsState) -> rc_research::ConnectionDraft {
    let repositories = state
        .github_repositories
        .split(['\n', ',', ';'])
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect();
    let api_base = state.github_api_base.trim();
    let token_account = state.github_token_account.trim();
    rc_research::ConnectionDraft {
        label: state.github_label.trim().to_string(),
        api_base: (!api_base.is_empty()).then(|| api_base.to_string()),
        repositories,
        reads: state.github_reads.iter().copied().collect(),
        token_account: (!token_account.is_empty()).then(|| token_account.to_string()),
    }
}

fn github_page(ui: &mut egui::Ui, model: &mut Model, state: &mut OptionsState) -> DialogAction {
    let palette = crate::theme::Palette::for_model(model);
    let mut open_wallet = false;
    if state.github_view.is_none()
        && let Ok(view) = model.github_connection_view()
    {
        state.github_view = view;
        state
            .draft
            .agent
            .research
            .clone_from(&model.settings.agent.research);
    }
    // A wallet unlocked while this page stayed open above it can read a token that
    // looked missing a moment ago.
    if model.secrets_unlocked()
        && state
            .github_view
            .as_ref()
            .is_some_and(|view| view.token_account.is_some() && !view.token_configured)
        && let Ok(Some(view)) = model.github_connection_view()
    {
        state.github_view = Some(view);
    }
    ui.add(
        egui::Label::new(
            RichText::new(model.t("connections.github.hint"))
                .small()
                .color(palette.hidden),
        )
        .wrap(),
    );
    if !model.secrets_unlocked() {
        ui.horizontal_wrapped(|ui| {
            let state_key = if model.wallet_locked() {
                "wallet.state.locked"
            } else {
                "wallet.state.not_initialized"
            };
            ui.label(
                RichText::new(model.t(state_key))
                    .small()
                    .color(palette.warning),
            );
            if ui
                .small_button(model.t(model.wallet_action_key()))
                .clicked()
            {
                open_wallet = true;
            }
        });
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(model.tf(
                "connections.github.owner",
                &[("owner", model.github_connection_owner())],
            ))
            .small(),
        );
        if let Some(view) = &state.github_view {
            let status_key = if view.status == rc_research::ConnectionStatus::MissingToken
                && model.wallet_locked()
                && view.token_account.is_some()
            {
                "connections.github.status.wallet_locked"
            } else {
                view.status.key()
            };
            let status = model.t(status_key);
            ui.label(
                RichText::new(model.tf(
                    "connections.github.status_line",
                    &[
                        ("status", &status),
                        ("revision", &view.revision.to_string()),
                    ],
                ))
                .small(),
            );
        }
    });
    egui::Grid::new("github_connection_grid")
        .num_columns(2)
        .show(ui, |ui| {
            ui.label(model.t("connections.github.label"));
            ui.add(
                egui::TextEdit::singleline(&mut state.github_label)
                    .hint_text("GitHub")
                    .desired_width(320.0),
            );
            ui.end_row();
            ui.label(model.t("connections.github.endpoint"));
            ui.add(
                egui::TextEdit::singleline(&mut state.github_api_base)
                    .hint_text("https://api.github.com")
                    .desired_width(320.0),
            );
            ui.end_row();
            ui.label(model.t("connections.github.repositories"));
            ui.add(
                egui::TextEdit::multiline(&mut state.github_repositories)
                    .hint_text("owner/repository")
                    .desired_rows(3)
                    .desired_width(320.0),
            );
            ui.end_row();
            ui.label(model.t("connections.github.token_account"));
            ui.add(
                egui::TextEdit::singleline(&mut state.github_token_account)
                    .hint_text("github/work")
                    .desired_width(320.0),
            );
            ui.end_row();
            ui.label(model.t("connections.github.token"));
            ui.add(
                egui::TextEdit::singleline(&mut state.github_token)
                    .password(true)
                    .hint_text(model.t("connections.github.token_hint"))
                    .desired_width(320.0),
            );
            ui.end_row();
        });
    ui.label(model.t("connections.github.permitted_reads"));
    ui.horizontal_wrapped(|ui| {
        for read in rc_core::github_connection::GitHubRead::ALL {
            let mut checked = state.github_reads.contains(&read);
            if ui.checkbox(&mut checked, model.t(read.key())).changed() {
                if checked {
                    state.github_reads.insert(read);
                } else {
                    state.github_reads.remove(&read);
                }
            }
        }
    });
    ui.horizontal_wrapped(|ui| {
        if ui.button(model.t("connections.github.save")).clicked() {
            state
                .draft
                .agent
                .research
                .clone_from(&model.settings.agent.research);
            model.settings.agent.research = state.draft.agent.research.clone();
            let draft = github_draft(state);
            let token =
                (!state.github_token.trim().is_empty()).then_some(state.github_token.as_str());
            let had_token = token.is_some();
            let result = model.github_connection_save(draft, token);
            let needs_wallet = result.is_ok() && had_token && !model.secrets_unlocked();
            state.github_status = match result {
                Ok(view) => {
                    state.github_token.clear();
                    state.github_view = Some(view);
                    state
                        .draft
                        .agent
                        .research
                        .clone_from(&model.settings.agent.research);
                    model.t("connections.github.saved").to_string()
                }
                Err(error) => error,
            };
            if needs_wallet {
                open_wallet = true;
            }
        }
        if ui.button(model.t("connections.github.check")).clicked() {
            if model.secrets_unlocked() {
                state
                    .draft
                    .agent
                    .research
                    .clone_from(&model.settings.agent.research);
                model.settings.agent.research = state.draft.agent.research.clone();
                state.github_status = match model.github_connection_check() {
                    Ok(view) => {
                        state.github_view = Some(view);
                        model.t("connections.github.checked").to_string()
                    }
                    Err(error) => error,
                };
            } else {
                open_wallet = true;
            }
        }
        let can_revoke = state
            .github_view
            .as_ref()
            .is_some_and(|view| view.status != rc_research::ConnectionStatus::Revoked);
        if ui
            .add_enabled(
                can_revoke,
                egui::Button::new(model.t("connections.github.revoke")),
            )
            .clicked()
        {
            let now = chrono::Local::now().timestamp();
            state.github_status = match model.github_connection_revoke(now) {
                Ok(view) => {
                    state.github_view = Some(view);
                    state
                        .draft
                        .agent
                        .research
                        .clone_from(&model.settings.agent.research);
                    model.t("connections.github.revoked").to_string()
                }
                Err(error) => error,
            };
        }
        let can_reconnect = state
            .github_view
            .as_ref()
            .is_some_and(|view| view.status == rc_research::ConnectionStatus::Revoked);
        if ui
            .add_enabled(
                can_reconnect,
                egui::Button::new(model.t("connections.github.reconnect")),
            )
            .clicked()
        {
            if model.secrets_unlocked() {
                state.github_status = match model.github_connection_reconnect() {
                    Ok(view) => {
                        state.github_view = Some(view);
                        state
                            .draft
                            .agent
                            .research
                            .clone_from(&model.settings.agent.research);
                        model.t("connections.github.reconnected").to_string()
                    }
                    Err(error) => error,
                };
            } else {
                open_wallet = true;
            }
        }
    });
    if let Some(view) = &state.github_view {
        ui.add(
            egui::Label::new(
                RichText::new(model.tf(
                    "connections.github.details",
                    &[
                        ("account", view.token_account.as_deref().unwrap_or("-")),
                        ("token", if view.token_configured { "✓" } else { "-" }),
                        ("revision", &view.revision.to_string()),
                    ],
                ))
                .small(),
            )
            .wrap(),
        );
        if let Some(revoked_at) = view.revoked_at {
            ui.label(
                RichText::new(model.tf(
                    "connections.github.revoked_at",
                    &[("time", &revoked_at.to_string())],
                ))
                .small()
                .color(palette.warning),
            );
        }
    }
    if !state.github_status.is_empty() {
        ui.add(
            egui::Label::new(
                RichText::new(&state.github_status)
                    .small()
                    .color(palette.warning),
            )
            .wrap(),
        );
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(model.t("connections.github.attribution")).small());
        ui.hyperlink_to("GitHub", "https://github.com/");
    });
    if open_wallet {
        DialogAction::OpenWallet(Some("wallet.reason.github"))
    } else {
        DialogAction::None
    }
}

fn proxy_page(ui: &mut egui::Ui, model: &Model, state: &mut OptionsState) {
    let palette = crate::theme::Palette::for_model(model);
    ui.add(
        egui::Label::new(
            RichText::new(model.t("settings.proxy.hint"))
                .small()
                .color(palette.hidden),
        )
        .wrap(),
    );
    egui::ComboBox::from_label(model.t("settings.proxy.mode"))
        .selected_text(model.t(state.proxy_mode.key()))
        .show_ui(ui, |ui| {
            for mode in [
                crate::model::dialogs::ProxyMode::System,
                crate::model::dialogs::ProxyMode::Environment,
                crate::model::dialogs::ProxyMode::Direct,
                crate::model::dialogs::ProxyMode::Manual,
            ] {
                ui.selectable_value(&mut state.proxy_mode, mode, model.t(mode.key()));
            }
        });
    if state.proxy_mode == crate::model::dialogs::ProxyMode::Manual {
        egui::Grid::new("proxy_grid").num_columns(2).show(ui, |ui| {
            ui.label(model.t("settings.proxy.endpoint"));
            ui.add(
                egui::TextEdit::singleline(&mut state.proxy_endpoint)
                    .hint_text("http://proxy.company:8080")
                    .desired_width(320.0),
            );
            ui.end_row();
            ui.label(model.t("settings.proxy.bypass"));
            ui.add(
                egui::TextEdit::singleline(&mut state.proxy_bypass)
                    .hint_text("localhost, .internal.company")
                    .desired_width(320.0),
            );
            ui.end_row();
        });
        ui.add(
            egui::Label::new(
                RichText::new(model.t("settings.proxy.manual_note"))
                    .small()
                    .color(palette.hidden),
            )
            .wrap(),
        );
    }
    ui.separator();
    ui.label(
        RichText::new(model.t("settings.proxy.system_status"))
            .strong()
            .color(palette.accent),
    );
    match rc_network::proxy::inspect_system() {
        Ok(report) => {
            let auto = match report.auto {
                rc_network::proxy::AutoProxy::None => model.t("settings.proxy.auto.none"),
                rc_network::proxy::AutoProxy::PacConfigured => model.t("settings.proxy.auto.pac"),
                rc_network::proxy::AutoProxy::WpadEnabled => model.t("settings.proxy.auto.wpad"),
            };
            let http = report
                .http
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_else(|| model.t("settings.proxy.none"));
            let https = report
                .https
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_else(|| model.t("settings.proxy.none"));
            ui.label(
                RichText::new(model.tf(
                    "settings.proxy.system_values",
                    &[
                        ("http", &http),
                        ("https", &https),
                        ("auto", &auto),
                        ("bypass", &report.bypass),
                    ],
                ))
                .small(),
            );
            for note in &report.notes {
                ui.add(egui::Label::new(RichText::new(note).small()).wrap());
            }
        }
        Err(error) => {
            ui.add(
                egui::Label::new(
                    RichText::new(model.tf(
                        "settings.proxy.system_unavailable",
                        &[("detail", &error.to_string())],
                    ))
                    .small()
                    .color(palette.warning),
                )
                .wrap(),
            );
        }
    }
    if let Ok(environment) = rc_network::proxy::Environment::current() {
        let report = environment.report();
        if !report.is_empty() {
            let http = report
                .http
                .unwrap_or_else(|| model.t("settings.proxy.none"));
            let https = report
                .https
                .unwrap_or_else(|| model.t("settings.proxy.none"));
            ui.label(
                RichText::new(model.tf(
                    "settings.proxy.environment_values",
                    &[
                        ("http", &http),
                        ("https", &https),
                        ("bypass", &report.bypass),
                    ],
                ))
                .small(),
            );
            if !report.valid {
                ui.add(
                    egui::Label::new(
                        RichText::new(model.t("settings.proxy.environment_invalid"))
                            .small()
                            .color(palette.warning),
                    )
                    .wrap(),
                );
            }
        }
    }
    if !state.proxy_status.is_empty() {
        ui.add(
            egui::Label::new(
                RichText::new(&state.proxy_status)
                    .small()
                    .color(palette.warning),
            )
            .wrap(),
        );
    }
    if ui
        .button(model.t("settings.proxy.test"))
        .on_hover_text(model.t("settings.proxy.test_hint"))
        .clicked()
    {
        let probe = match state.proxy_mode {
            crate::model::dialogs::ProxyMode::Manual => rc_core::network::ProxySettings::manual(
                state.proxy_endpoint.trim(),
                state.proxy_bypass.trim(),
            ),
            crate::model::dialogs::ProxyMode::System => Ok(rc_core::network::ProxySettings::System),
            crate::model::dialogs::ProxyMode::Environment => {
                Ok(rc_core::network::ProxySettings::Environment)
            }
            crate::model::dialogs::ProxyMode::Direct => Ok(rc_core::network::ProxySettings::Direct),
        };
        state.proxy_status = match probe {
            Err(_) => model.t("settings.proxy.invalid").to_string(),
            Ok(settings) => match rc_network::proxy::inspect_system() {
                Ok(report) if settings == rc_core::network::ProxySettings::System => {
                    let endpoint = report
                        .https
                        .or(report.http)
                        .map(|endpoint| endpoint.to_string())
                        .unwrap_or_else(|| model.t("settings.proxy.none"));
                    model.tf("settings.proxy.test_result", &[("target", &endpoint)])
                }
                _ => model.t("settings.proxy.test_ready").to_string(),
            },
        };
    }
}

fn options(
    ui: &mut egui::Ui,
    model: &mut Model,
    state: &mut OptionsState,
    keys: SettingsKeys,
) -> DialogAction {
    let palette = crate::theme::Palette::for_model(model);
    let mut end_mcp_session = None;
    let mut page_action = DialogAction::None;
    let mut ok = false;
    let mut cancel = false;
    let nav_width = (ui.available_width() * 0.24).clamp(168.0, 210.0);
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(
            egui::vec2(nav_width, ui.available_height()),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                ui.set_width(nav_width);
                let nav_height = (ui.available_height() - 128.0).max(80.0);
                egui::ScrollArea::vertical()
                    .id_salt("settings_nav")
                    .auto_shrink([false, false])
                    .max_height(nav_height)
                    .show(ui, |ui| {
                        for (group_key, tabs) in OptionsTab::GROUPS {
                            ui.add_space(4.0);
                            ui.label(
                                egui::RichText::new(model.t(group_key))
                                    .small()
                                    .strong()
                                    .color(palette.hidden),
                            );
                            for &tab in *tabs {
                                if ui
                                    .selectable_label(state.tab == tab, model.t(tab.key()))
                                    .clicked()
                                {
                                    state.tab = tab;
                                }
                            }
                        }
                    });
                ui.separator();
                // The wallet is always one glance and, when locked, one click away from any page.
                let unlocked = model.secrets_unlocked();
                let wallet_state = if unlocked {
                    model.tf(
                        "wallet.sidebar.unlocked",
                        &[("count", &model.secrets_count().to_string())],
                    )
                } else if model.wallet_locked() {
                    model.t("wallet.sidebar.locked").to_string()
                } else {
                    model.t("wallet.sidebar.not_initialized").to_string()
                };
                let title = model.t("wallet.sidebar.title");
                if ui
                    .selectable_label(
                        state.tab == OptionsTab::Wallet,
                        format!("{title}: {wallet_state}"),
                    )
                    .on_hover_text(model.t("wallet.page.where"))
                    .clicked()
                {
                    state.tab = OptionsTab::Wallet;
                }
            },
        );
        ui.separator();
        ui.vertical(|ui| {
            ui.set_min_width(ui.available_width());
            settings_body(ui, state.tab.key(), |ui| match state.tab {
                OptionsTab::Display => {
                    ui.checkbox(
                        &mut state.draft.display.show_hidden,
                        model.t("settings.show_hidden"),
                    );
                    ui.checkbox(
                        &mut state.draft.display.dirs_first,
                        model.t("settings.dirs_first"),
                    );
                    ui.checkbox(
                        &mut state.draft.display.natural_sort,
                        model.t("settings.natural_sort"),
                    );
                    ui.add(
                        egui::Slider::new(&mut state.draft.display.font_size, 8.0..=28.0)
                            .text(model.t("settings.font_size")),
                    );
                    ui.separator();
                    ui.label(
                        egui::RichText::new(model.t("sounds.title"))
                            .strong()
                            .color(palette.accent),
                    );
                    ui.label(
                        egui::RichText::new(model.t("sounds.help"))
                            .small()
                            .color(palette.hidden),
                    );
                    ui.checkbox(&mut state.draft.sounds.enabled, model.t("sounds.enabled"));
                    ui.add_enabled_ui(state.draft.sounds.enabled, |ui| {
                        ui.checkbox(&mut state.draft.sounds.on_error, model.t("sounds.error"));
                        ui.checkbox(
                            &mut state.draft.sounds.on_disconnect,
                            model.t("sounds.disconnect"),
                        );
                        ui.checkbox(
                            &mut state.draft.sounds.on_agent_done,
                            model.t("sounds.agent_done"),
                        );
                    });
                    if state.draft.sounds.enabled && ui.button(model.t("sounds.test")).clicked() {
                        // The test button is the only honest way to answer "will I hear it?": it plays
                        // exactly what an error would play.
                        crate::system_open::play_sound(rc_core::desktop::Sound::Problem);
                    }
                    ui.add(
                        egui::Slider::new(&mut state.draft.display.row_height, 14.0..=40.0)
                            .text(model.t("settings.row_height")),
                    );
                }
                OptionsTab::Language => {
                    let mut codes: Vec<String> = vec!["en".to_string()];
                    if let Ok(locales) = rc_i18n::Translator::load_dir(&crate::paths::locales_dir())
                    {
                        for locale in &locales {
                            let code = locale.code().to_string();
                            if !codes.contains(&code) {
                                codes.push(code);
                            }
                        }
                    }
                    codes.sort();
                    egui::ComboBox::from_label(model.t("dialog.config.language"))
                        .selected_text(state.language_choice.clone())
                        .show_ui(ui, |ui| {
                            for code in &codes {
                                ui.selectable_value(&mut state.language_choice, code.clone(), code);
                            }
                        });
                }
                OptionsTab::Colors => {
                    colors_page(ui, model, state);
                }
                OptionsTab::Fonts => {
                    fonts_page(ui, model, state);
                }
                OptionsTab::Editor => {
                    ui.add(
                        egui::Slider::new(&mut state.draft.editor.font_size, 8.0..=28.0)
                            .text(model.t("settings.font_size")),
                    );
                    ui.checkbox(&mut state.draft.editor.word_wrap, model.t("viewer.wrap"));
                    ui.add(
                        egui::Slider::new(&mut state.draft.editor.tab_width, 1..=8)
                            .text(model.t("settings.tab_width")),
                    );
                }
                OptionsTab::Packer => {
                    egui::ComboBox::from_label(model.t("archive.format"))
                        .selected_text(state.draft.packer.default_type.clone())
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut state.draft.packer.default_type,
                                "zip".to_string(),
                                "zip",
                            );
                            ui.selectable_value(
                                &mut state.draft.packer.default_type,
                                "tar.gz".to_string(),
                                "tar.gz",
                            );
                        });
                    ui.add(
                        egui::Slider::new(&mut state.draft.packer.level, 0..=9)
                            .text(model.t("archive.level")),
                    );
                }
                OptionsTab::Ftp => {
                    ui.checkbox(&mut state.draft.ftp.passive_mode, model.t("ftp.passive"));
                    ui.checkbox(&mut state.draft.ftp.use_mlsd, model.t("ftp.use_mlsd"));
                    ui.add(
                        egui::DragValue::new(&mut state.draft.ftp.timeout_seconds)
                            .range(5..=600)
                            .prefix(format!("{} ", model.t("ftp.timeout"))),
                    );
                    ui.separator();
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(model.t("settings.ftp.saved_help"))
                                .small()
                                .color(palette.hidden),
                        )
                        .wrap(),
                    );
                    ui.horizontal_wrapped(|ui| {
                        if ui.button(model.t("ftp.saved_manage")).clicked() {
                            // Stacked above Options: cancelling the connection dialog returns here.
                            page_action = DialogAction::OpenFtpConnect;
                        }
                        if ui.button(model.t("agent.security.wallet_open")).clicked() {
                            state.tab = OptionsTab::Wallet;
                        }
                    });
                }
                OptionsTab::Agent => {
                    ui.checkbox(
                        &mut state.draft.agent.server_enabled,
                        model.t("agent.server_enabled"),
                    );
                    ui.checkbox(
                        &mut state.draft.agent.require_confirmation,
                        model.t("agent.ask"),
                    );
                    ui.horizontal(|ui| {
                        ui.label(model.t("agent.transport"));
                        ui.radio_value(
                            &mut state.draft.agent.server_transport,
                            "stdio".to_string(),
                            "stdio",
                        );
                        ui.radio_value(
                            &mut state.draft.agent.server_transport,
                            "http".to_string(),
                            "http",
                        );
                    });
                    ui.add(
                        egui::DragValue::new(&mut state.draft.agent.server_port)
                            .range(0..=65535)
                            .prefix(format!("{} ", model.t("ftp.port"))),
                    );
                    soul_page(ui, model, state);
                }
                OptionsTab::Proxy => {
                    proxy_page(ui, model, state);
                }
                OptionsTab::GitHub => {
                    page_action = github_page(ui, model, state);
                }
                OptionsTab::Wallet => {
                    page_action = wallet_page(ui, model, state);
                }
                OptionsTab::Security => {
                    page_action = security_page(ui, model, state);
                }
                OptionsTab::Prompts => {
                    prompts_page(ui, model);
                }
                OptionsTab::Plugins => {
                    plugins_page(ui, model);
                }
                OptionsTab::Models => {
                    page_action = models_page(ui, model, state);
                }
                OptionsTab::Mcp => {
                    end_mcp_session = mcp_page(ui, model, state);
                }
                OptionsTab::Dangerous => {
                    dangerous_page(ui, model, state);
                }
                OptionsTab::Shortcuts => {
                    ui.label(model.t("dialog.config.shortcuts"));
                    egui::ScrollArea::vertical()
                        .max_height(220.0)
                        .id_salt("shortcut_scroll")
                        .show(ui, |ui| {
                            for (shortcut, command) in state.shortcuts_edit.iter_mut() {
                                ui.horizontal(|ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(shortcut).desired_width(140.0),
                                    );
                                    ui.add(
                                        egui::TextEdit::singleline(command).desired_width(220.0),
                                    );
                                });
                            }
                        });
                }
            });
            let (button_ok, button_cancel) = settings_buttons(ui, model, keys);
            ok = button_ok;
            cancel = button_cancel;
        });
    });
    if !matches!(page_action, DialogAction::None) {
        return page_action;
    }
    if let Some(server) = end_mcp_session {
        return DialogAction::EndMcpSession(server);
    }
    if cancel {
        return DialogAction::Close;
    }
    if ok {
        if let Err(key) = state.commit_proxy() {
            state.proxy_status = model.t(key).to_string();
            state.tab = OptionsTab::Proxy;
            return DialogAction::None;
        }
        if let Err(issue) = state.draft.agent.model_catalog.validate() {
            state.routing_status = model.tf("ai.route.issue", &[("reason", &format!("{issue:?}"))]);
            state.tab = OptionsTab::Models;
            return DialogAction::None;
        }
        if let Err(error) = state.draft.agent.technical_compression.validate() {
            state.routing_status = error.to_string();
            state.tab = OptionsTab::Models;
            return DialogAction::None;
        }
        state.commit_shortcuts();
        let language = state.language_choice.clone();
        // Discovery and trust edits update the live catalogue while this dialog is open.
        state
            .draft
            .agent
            .mcp_servers
            .clone_from(&model.settings.agent.mcp_servers);
        state
            .draft
            .agent
            .chat_model
            .clone_from(&model.settings.agent.chat_model);
        state
            .draft
            .agent
            .remote_chat_model
            .clone_from(&model.settings.agent.remote_chat_model);
        model.settings = state.draft.clone();
        // The ledger holds the limits it was loaded with and the catalogue just changed, so it is
        // re-read — in place. Dropping the handle instead would leave a worker settling into an old
        // instance while the window loaded a second one over the same file: two writers, one file.
        let ledger_error = model.reload_quota_ledger().err();
        model.set_language(&language);
        model.keymap = {
            let mut km = rc_core::keymap::KeyMap::defaults();
            km.apply_overrides(&model.settings.shortcuts);
            km
        };
        model.settings.fonts.sanitise();
        if let Some(error) = ledger_error {
            // The settings were saved; what could not be re-read is the allowance, and saying so is
            // better than pretending the new limits are in force.
            model.report_error(error);
        }
        model.dialogs.clear();
        // A changed profile or pre-approval list has to take effect now, not after a restart.
        model.refresh_policy();
        return DialogAction::Close;
    }
    DialogAction::None
}

fn ftp(ui: &mut egui::Ui, model: &mut Model, state: &mut FtpConnectState) -> DialogAction {
    if state.password_session.is_some() {
        return ftp_password(ui, model, state);
    }
    // Switching the protocol moves the port to that protocol's default, but only
    // while the shown port is still a default itself.
    let mut protocol_choice: Option<&'static str> = None;
    ui.horizontal(|ui| {
        ui.label(model.t("ftp.protocol"));
        if ui
            .selectable_label(state.connection.protocol == "ftp", "FTP")
            .clicked()
        {
            protocol_choice = Some("ftp");
        }
        if ui
            .selectable_label(state.connection.protocol == "sftp", "SFTP")
            .clicked()
        {
            protocol_choice = Some("sftp");
        }
        // Show what will be used, so nobody has to guess the default.
        ui.label(
            egui::RichText::new(format!(
                "{}:{}",
                state.connection.host,
                SavedConnection::default_port(&state.connection.protocol)
            ))
            .small(),
        );
    });
    if let Some(protocol) = protocol_choice {
        state.set_protocol(protocol);
    }
    sessions_section(ui, model, state);
    egui::Grid::new("ftp_grid").num_columns(2).show(ui, |ui| {
        ui.label(model.t("ftp.host"));
        ui.add(
            egui::TextEdit::singleline(&mut state.connection.host)
                .hint_text("localhost")
                .desired_width(220.0),
        );
        ui.end_row();
        ui.label(model.t("ftp.port"));
        ui.horizontal(|ui| {
            // `default_port` is pre-selected, so connecting to a local server
            // needs no port at all; the hint names the default for the protocol.
            let default_port = SavedConnection::default_port(&state.connection.protocol);
            ui.add(egui::DragValue::new(&mut state.connection.port).range(0..=65535))
                .on_hover_text(default_port.to_string());
            if ui
                .small_button(format!("{default_port}"))
                .on_hover_text(model.t("ftp.port_default"))
                .clicked()
            {
                state.connection.port = default_port;
            }
        });
        ui.end_row();
        ui.label(model.t("ftp.user"));
        ui.add(
            egui::TextEdit::singleline(&mut state.connection.user)
                .hint_text(model.t("ftp.user_hint"))
                .desired_width(220.0),
        );
        ui.end_row();
        ui.label(model.t("ftp.password"));
        ui.add(
            egui::TextEdit::singleline(&mut state.connection.password)
                .password(true)
                .hint_text(model.t("ftp.password_hint"))
                .desired_width(220.0),
        );
        ui.end_row();
        ui.label(model.t("ftp.remote_dir"));
        ui.add(
            egui::TextEdit::singleline(&mut state.connection.remote_dir)
                .hint_text("/")
                .desired_width(220.0),
        );
        ui.end_row();
        if state.is_ssh() {
            ui.label(model.t("ftp.authentication"));
            ui.horizontal(|ui| {
                ui.selectable_value(
                    &mut state.connection.auth_method,
                    "password".to_string(),
                    model.t("ftp.password"),
                );
                ui.selectable_value(
                    &mut state.connection.auth_method,
                    "key".to_string(),
                    model.t("ftp.key_file"),
                );
                ui.selectable_value(
                    &mut state.connection.auth_method,
                    "agent".to_string(),
                    "ssh-agent",
                );
            });
            ui.end_row();
            if state.connection.auth_method == "key" {
                ui.label(model.t("ftp.key_file"));
                ui.add(
                    egui::TextEdit::singleline(&mut state.connection.key_path)
                        .desired_width(220.0)
                        .hint_text("~/.ssh/id_ed25519"),
                );
                ui.end_row();
                ui.label(model.t("ftp.key_passphrase"));
                ui.add(
                    egui::TextEdit::singleline(&mut state.connection.key_passphrase)
                        .password(true)
                        .desired_width(220.0),
                );
                ui.end_row();
            }
            ui.label(model.t("ftp.host_key"));
            ui.horizontal(|ui| {
                ui.selectable_value(
                    &mut state.connection.host_key_policy,
                    "interactive".to_string(),
                    model.t("ftp.host_key.interactive"),
                );
                ui.selectable_value(
                    &mut state.connection.host_key_policy,
                    "tofu".to_string(),
                    model.t("ftp.host_key.tofu"),
                );
                ui.selectable_value(
                    &mut state.connection.host_key_policy,
                    "strict".to_string(),
                    model.t("ftp.host_key.strict"),
                );
                ui.selectable_value(
                    &mut state.connection.host_key_policy,
                    "ignore".to_string(),
                    model.t("ftp.host_key.ignore"),
                );
            });
            ui.end_row();
        }
    });
    ui.checkbox(&mut state.connection.passive, model.t("ftp.passive"));
    ui.checkbox(&mut state.save_password, model.t("ftp.remember_password"));
    ui.label(state.summary());
    if !state.status.is_empty() {
        ui.label(&state.status);
    }
    ftp_submit(ui, model, state)
}

fn ftp_password(ui: &mut egui::Ui, model: &mut Model, state: &mut FtpConnectState) -> DialogAction {
    ui.label(egui::RichText::new(&state.session_name).strong());
    ui.label(state.summary());
    if !state.password_rejected && model.secrets_exist() && !model.secrets_unlocked() {
        if state.wallet_passphrase.is_none()
            && ui.button(model.t("session.wallet_unlock")).clicked()
        {
            state.wallet_passphrase = Some(String::new());
        }
        if let Some(passphrase) = &mut state.wallet_passphrase {
            ui.label(model.t("dialog.secrets.passphrase"));
            let field = ui.add(egui::TextEdit::singleline(passphrase).password(true));
            let enter = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            let mut unlock = enter;
            let mut dismiss = false;
            ui.horizontal(|ui| {
                unlock |= ui.button(model.t("session.wallet_unlock")).clicked();
                dismiss = ui.button(model.t("dialog.config.cancel")).clicked();
            });
            if dismiss {
                state.wallet_passphrase = None;
            } else if unlock {
                let mut secret = std::mem::take(passphrase);
                let result = model.unlock_existing_secrets(&secret);
                secret.clear();
                match result {
                    Ok(()) => {
                        state.wallet_passphrase = None;
                        state.status = model.t(
                            if state
                                .password_session
                                .as_ref()
                                .is_some_and(|profile| model.saved_login_available(profile))
                            {
                                "session.wallet_ready"
                            } else {
                                "session.wallet_no_password"
                            },
                        );
                    }
                    Err(message) => state.status = message,
                }
            }
            // Enter in the wallet field must never submit the connection form.
            if !state.status.is_empty() {
                ui.label(&state.status);
            }
            if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                state.wallet_passphrase = None;
            }
            return DialogAction::None;
        }
    }
    if !state.password_rejected
        && state
            .password_session
            .as_ref()
            .is_some_and(|profile| model.saved_login_available(profile))
        && ui.button(model.t("session.wallet_use_password")).clicked()
    {
        let session = state.profile_for_connect();
        let connection = session.to_connection();
        let side = state.target_side.unwrap_or(model.focus);
        match model.start_saved_session_connection(&connection, &session, false, side) {
            CommandOutcome::Ok => {
                state.connection.password.clear();
                return DialogAction::Close;
            }
            CommandOutcome::Failed(message) => state.status = message,
            _ => {}
        }
    }
    ui.label(model.t("ftp.password"));
    let response = ui.add(
        egui::TextEdit::singleline(&mut state.connection.password)
            .password(true)
            .hint_text(model.t("ftp.password_hint"))
            .desired_width(260.0),
    );
    ui.checkbox(&mut state.save_password, model.t("ftp.remember_password"));
    if !state.status.is_empty() {
        ui.label(&state.status);
    }
    // A single secret field should allow keyboard submission as well.
    let enter = response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
    let escape = ui.input(|input| input.key_pressed(egui::Key::Escape));
    let (ok, cancel) = buttons(ui, model);
    if cancel || escape {
        state.connection.password.clear();
        return DialogAction::Close;
    }
    if ok || enter {
        return ftp_start(model, state);
    }
    DialogAction::None
}

fn ftp_submit(ui: &mut egui::Ui, model: &mut Model, state: &mut FtpConnectState) -> DialogAction {
    let (ok, cancel) = buttons(ui, model);
    if cancel {
        return DialogAction::Close;
    }
    if ok {
        return ftp_start(model, state);
    }
    DialogAction::None
}

fn ftp_start(model: &mut Model, state: &mut FtpConnectState) -> DialogAction {
    if let Err(message) = state.validate() {
        let message = if message == "session.password_required" {
            model.t(&message)
        } else {
            message
        };
        state.status = message.clone();
        model.report_error(message);
        return DialogAction::None;
    }
    let mut connection = state.connection_for_connect();
    let session = state.profile_for_connect();
    let outcome = if state.password_session.is_some() {
        let side = state.target_side.unwrap_or(model.focus);
        model.start_saved_session_connection(&connection, &session, state.save_password, side)
    } else {
        model.start_connect_with_remember(&connection, &session, state.save_password)
    };
    connection.password.clear();
    connection.key_passphrase.clear();
    match outcome {
        crate::model::CommandOutcome::Ok => {
            state.connection.password.clear();
            state.connection.key_passphrase.clear();
            if state.password_session.is_none() {
                model.close_dialogs();
            }
            DialogAction::Close
        }
        crate::model::CommandOutcome::Failed(message) => {
            state.status = message.clone();
            model.report_error(message);
            DialogAction::None
        }
        _ => DialogAction::None,
    }
}

/// The saved-session list inside the connect dialog: load, save, delete and
/// import from an OpenSSH `ssh_config` file.
fn sessions_section(ui: &mut egui::Ui, model: &mut Model, state: &mut FtpConnectState) {
    let names = model.session_names();
    egui::CollapsingHeader::new(model.t("ftp.sessions"))
        .default_open(!names.is_empty())
        .id_salt("ftp_sessions")
        .show(ui, |ui| {
            if names.is_empty() {
                ui.label(egui::RichText::new(model.t("ftp.sessions.none")).small());
            } else {
                // A long list would push the buttons off the dialog, so it gets
                // its own scroller.
                egui::ScrollArea::vertical()
                    .max_height(110.0)
                    .id_salt("ftp_session_list")
                    .show(ui, |ui| {
                        for name in &names {
                            if let Some(session) = model.session(name) {
                                let selected = state.session_choice == *name;
                                let response = ui
                                    .selectable_label(selected, session.summary())
                                    .on_hover_text(session.address());
                                if response.clicked() {
                                    state.session_choice = name.clone();
                                    state.session_name = name.clone();
                                    state.connection = session.to_connection();
                                    state.status = String::new();
                                }
                            }
                        }
                    });
                ui.horizontal(|ui| {
                    if ui.button(model.t("ftp.sessions.load")).clicked()
                        && let Some(session) = model.session(&state.session_choice).cloned()
                    {
                        state.connection = session.to_connection();
                        state.session_name = session.name.clone();
                        state.session_status =
                            model.tf("ftp.sessions.loaded", &[("name", &session.name)]);
                    }
                    if ui
                        .add_enabled(
                            !state.session_choice.is_empty(),
                            egui::Button::new(model.t("ftp.sessions.delete")),
                        )
                        .clicked()
                    {
                        let name = state.session_choice.clone();
                        match model.delete_session(&name) {
                            Ok(true) => {
                                state.session_choice.clear();
                                state.session_status =
                                    model.tf("ftp.sessions.deleted", &[("name", &name)]);
                            }
                            Ok(false) => {}
                            Err(message) => state.session_status = message,
                        }
                    }
                });
            }
            ui.separator();
            ui.horizontal(|ui| {
                ui.label(model.t("ftp.sessions.name"));
                ui.add(
                    egui::TextEdit::singleline(&mut state.session_name)
                        .hint_text(state.connection.host.clone())
                        .desired_width(180.0),
                );
                if ui.button(model.t("ftp.sessions.save")).clicked() {
                    if let Err(message) = state.validate() {
                        state.session_status = message;
                    } else {
                        let connection = state.connection.clone();
                        match model.save_current_as_session(&state.session_name, &connection) {
                            Ok(name) => {
                                state.session_choice = name.clone();
                                state.session_name = name.clone();
                                state.session_status =
                                    model.tf("ftp.sessions.saved", &[("name", &name)]);
                            }
                            Err(message) => state.session_status = message,
                        }
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut state.ssh_config_path)
                        .desired_width(220.0)
                        .hint_text("~/.ssh/config"),
                );
                if ui.button(model.t("ftp.sessions.import")).clicked() {
                    let path = std::path::PathBuf::from(state.ssh_config_path.trim());
                    match model.import_ssh_config(&path) {
                        Ok(count) => {
                            let count = count.to_string();
                            state.session_status =
                                model.tf("ftp.sessions.imported", &[("count", &count)]);
                        }
                        Err(message) => state.session_status = message,
                    }
                }
            });
            if !state.session_status.is_empty() {
                ui.label(egui::RichText::new(&state.session_status).small());
            }
        });
}

fn history(ui: &mut egui::Ui, model: &mut Model, state: &mut HistoryState) -> DialogAction {
    if state.is_empty() {
        ui.label(model.t("panel.empty"));
        if ui.button(model.t("dialog.config.ok")).clicked() {
            return DialogAction::Close;
        }
        return DialogAction::None;
    }
    let mut action = DialogAction::None;
    egui::ScrollArea::vertical()
        .max_height(260.0)
        .id_salt("history_scroll")
        .show(ui, |ui| {
            for (index, row) in state.entries.iter().enumerate() {
                let selected = state.selected == Some(index);
                if ui.selectable_label(selected, &row.path).clicked() {
                    state.selected = Some(index);
                    action = DialogAction::Run;
                }
            }
        });
    if action == DialogAction::Run {
        if let Some(index) = state.selected
            && let Some(row) = state.entries.get(index)
            && let Ok(location) = rc_core::location::Location::parse(&row.path)
            && let Err(e) = model.navigate(location)
        {
            model.report_error(e.to_string());
        }
        return DialogAction::Close;
    }
    if ui.button(model.t("dialog.config.cancel")).clicked() {
        return DialogAction::Close;
    }
    DialogAction::None
}

fn mask_prompt(ui: &mut egui::Ui, model: &mut Model, state: &mut MaskPromptState) -> DialogAction {
    ui.label(model.t("dialog.search.name"));
    let response = ui.add(egui::TextEdit::singleline(&mut state.mask).desired_width(f32::INFINITY));
    response.request_focus();
    ui.checkbox(&mut state.hide_non_matching, model.t("panel.all_files"));
    let (ok, cancel) = buttons(ui, model);
    if cancel {
        return DialogAction::Close;
    }
    if ok {
        let state = state.clone();
        if let crate::model::CommandOutcome::Failed(message) = model.apply_mask(&state) {
            model.report_error(message);
        }
        return DialogAction::Close;
    }
    DialogAction::None
}

fn compare(ui: &mut egui::Ui, model: &mut Model, state: &mut CompareState) -> DialogAction {
    ui.label(model.tf(
        "dialog.compare.summary",
        &[
            ("count", &state.different().to_string()),
            ("total", &state.rows.len().to_string()),
        ],
    ));
    egui::ScrollArea::vertical()
        .max_height(280.0)
        .id_salt("compare_scroll")
        .show(ui, |ui| {
            egui::Grid::new("compare_grid")
                .striped(true)
                .num_columns(4)
                .show(ui, |ui| {
                    ui.label(model.t("col.name"));
                    ui.label(model.t("panel.source"));
                    ui.label(model.t("panel.target"));
                    ui.label("");
                    ui.end_row();
                    for row in state.rows.iter().take(500) {
                        ui.label(&row.name);
                        ui.label(
                            row.left_size
                                .map(rc_core::format::format_size_bytes)
                                .unwrap_or_else(|| "-".to_string()),
                        );
                        ui.label(
                            row.right_size
                                .map(rc_core::format::format_size_bytes)
                                .unwrap_or_else(|| "-".to_string()),
                        );
                        ui.label(&row.status);
                        ui.end_row();
                    }
                });
        });
    if ui.button(model.t("dialog.config.ok")).clicked() {
        return DialogAction::Close;
    }
    DialogAction::None
}

fn tree(ui: &mut egui::Ui, model: &mut Model, state: &mut TreeState) -> DialogAction {
    ui.label(&state.root);
    let mut action = DialogAction::None;
    egui::ScrollArea::vertical()
        .max_height(300.0)
        .id_salt("tree_scroll")
        .show(ui, |ui| {
            for (index, path) in state.entries.iter().enumerate() {
                let selected = state.selected == Some(index);
                if ui.selectable_label(selected, path).clicked() {
                    state.selected = Some(index);
                    action = DialogAction::Run;
                }
            }
        });
    if action == DialogAction::Run {
        if let Some(index) = state.selected
            && let Some(path) = state.entries.get(index)
            && let Ok(location) = rc_core::location::Location::parse(path)
        {
            let other = model.focus.other();
            if let Err(e) = model.open_in(other, location) {
                model.report_error(e.to_string());
            }
        }
        return DialogAction::Close;
    }
    ui.horizontal(|ui| {
        if ui.button(model.t("panel.source")).clicked() {
            action = DialogAction::Command("rc_TreeToSource".to_string());
        }
        if ui.button(model.t("dialog.config.cancel")).clicked() {
            action = DialogAction::Close;
        }
    });
    action
}

fn button_bar(
    ui: &mut egui::Ui,
    model: &mut Model,
    state: &mut ButtonBarState,
    keys: SettingsKeys,
) -> DialogAction {
    settings_body(ui, "button_bar_body", |ui| {
        let buttons = model.settings.button_bar.buttons.clone();
        ui.label(model.t("cmd.button_bar"));
        egui::ScrollArea::vertical()
            .max_height(200.0)
            .id_salt("buttonbar_scroll")
            .show(ui, |ui| {
                for (index, button) in buttons.iter().enumerate() {
                    let selected = state.selected == Some(index);
                    if ui
                        .selectable_label(
                            selected,
                            format!(
                                "{} — {}",
                                crate::model::actions::button_caption(model, button),
                                button.command
                            ),
                        )
                        .clicked()
                    {
                        state.edit(index, button);
                    }
                }
            });
        ui.separator();
        ui.menu_button(model.t("toolbar.choose_action"), |ui| {
            egui::ScrollArea::vertical()
                .max_height(360.0)
                .show(ui, |ui| {
                    for &(group, actions) in crate::model::actions::ACTION_GROUPS {
                        ui.collapsing(model.t(group), |ui| {
                            for &(command, key) in actions {
                                if ui.button(model.t(key)).clicked() {
                                    state.edit_command = command.to_owned();
                                    state.edit_caption.clear();
                                    state.edit_parameters.clear();
                                    ui.close();
                                }
                            }
                        });
                    }
                });
        });
        egui::Grid::new("buttonbar_grid")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(model.t("toolbar.caption"));
                ui.add(egui::TextEdit::singleline(&mut state.edit_caption).desired_width(260.0));
                ui.end_row();
                ui.label(model.t("toolbar.command"));
                ui.add(
                    egui::TextEdit::singleline(&mut state.edit_command)
                        .desired_width(260.0)
                        .hint_text("cm_Copy"),
                );
                ui.end_row();
                ui.label(model.t("toolbar.parameters"));
                ui.add(
                    egui::TextEdit::singleline(&mut state.edit_parameters)
                        .desired_width(260.0)
                        .hint_text("%P %N"),
                );
                ui.end_row();
            });
        ui.horizontal(|ui| {
            if ui.button("+").clicked() {
                state.start_add();
            }
            if ui.button(model.t("toolbar.apply")).clicked() {
                let mut snapshot = state.clone();
                if let crate::model::CommandOutcome::Failed(message) =
                    model.apply_button_bar(&mut snapshot)
                {
                    model.report_error(message);
                }
                *state = snapshot;
            }
            if ui.button(model.t("toolbar.remove")).clicked() {
                let mut snapshot = state.clone();
                let _ = model.remove_button_bar(&mut snapshot);
                *state = snapshot;
            }
            if ui.button(model.t("toolbar.up")).clicked() {
                let mut snapshot = state.clone();
                let _ = model.move_button_bar(&mut snapshot, true);
                *state = snapshot;
            }
            if ui.button(model.t("toolbar.down")).clicked() {
                let mut snapshot = state.clone();
                let _ = model.move_button_bar(&mut snapshot, false);
                *state = snapshot;
            }
        });
        ui.horizontal_wrapped(|ui| {
            if ui.button(model.t("toolbar.save_custom")).clicked() {
                model.save_custom_button_bar();
            }
            if ui.button(model.t("toolbar.reset_default")).clicked() {
                model.reset_button_bar();
                *state = ButtonBarState::new();
            }
            let restore = model.t("toolbar.restore_custom");
            if ui
                .add_enabled(
                    model.settings.button_bar_custom.is_some(),
                    egui::Button::new(restore),
                )
                .clicked()
            {
                model.restore_custom_button_bar();
                *state = ButtonBarState::new();
            }
        });
    });
    let (ok, cancel) = settings_buttons(ui, model, keys);
    if cancel {
        return DialogAction::Close;
    }
    if ok {
        model
            .settings
            .save(&rc_core::config::default_config_path())
            .unwrap_or_else(|e| model.report_error(e));
        return DialogAction::Close;
    }
    DialogAction::None
}

fn view_modes(
    ui: &mut egui::Ui,
    model: &mut Model,
    state: &mut ViewModeDialogState,
    keys: SettingsKeys,
) -> DialogAction {
    settings_body(ui, "view_modes_body", |ui| {
        ui.label(model.t("cmd.custom_column_view"));
        // --- the active column list -------------------------------------
        let columns = model.settings.display.columns.clone();
        ui.horizontal_wrapped(|ui| {
            for spec in &columns {
                let label = spec
                    .label_key()
                    .map(|k| model.t(k))
                    .unwrap_or_else(|| spec.id.clone());
                if ui
                    .button(format!("{label} ×"))
                    .on_hover_text(format!("{} — {} pt", spec.id, spec.width))
                    .clicked()
                {
                    let _ = model.remove_column(&spec.id);
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            for id in rc_core::config::ColumnSpec::known_ids() {
                if columns.iter().any(|c| c.id == id) {
                    continue;
                }
                if ui.small_button(format!("+ {id}")).clicked()
                    && let crate::model::CommandOutcome::Failed(message) = model.add_column(id)
                {
                    model.report_error(message);
                }
            }
        });
        ui.separator();
        // --- saved view modes -------------------------------------------
        let modes = model.settings.display.view_modes.clone();
        egui::ScrollArea::vertical()
            .max_height(140.0)
            .id_salt("viewmode_scroll")
            .show(ui, |ui| {
                for (index, mode) in modes.iter().enumerate() {
                    ui.horizontal(|ui| {
                        if ui
                            .selectable_label(
                                state.selected_mode == Some(index),
                                format!("{} ({})", mode.name, mode.kind),
                            )
                            .clicked()
                        {
                            *state = ViewModeDialogState::from_mode(mode, index);
                        }
                        if ui.small_button(model.t("dialog.config.apply")).clicked() {
                            let _ = model.apply_view_mode(&mode.name);
                        }
                        if ui.small_button("×").clicked() {
                            let _ = model.remove_view_mode(&mode.name);
                        }
                    });
                }
                if modes.is_empty() {
                    ui.label(model.t("panel.empty"));
                }
            });
        egui::Grid::new("viewmode_grid")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(model.t("col.name"));
                ui.add(egui::TextEdit::singleline(&mut state.name).desired_width(200.0));
                ui.end_row();
                ui.label(model.t("dialog.viewmode.kind"));
                egui::ComboBox::from_id_salt("viewmode_kind")
                    .selected_text(model.t(match state.kind.as_str() {
                        "brief" => "cmd.view_short",
                        "full" => "cmd.view_long",
                        "comments" => "dialog.viewmode.comments",
                        "thumbnails" => "toolbar.thumbnails",
                        "tree" => "cmd.tree",
                        _ => "dialog.viewmode.kind",
                    }))
                    .show_ui(ui, |ui| {
                        for kind in ["brief", "full", "comments", "thumbnails", "tree"] {
                            ui.selectable_value(
                                &mut state.kind,
                                kind.to_string(),
                                model.t(match kind {
                                    "brief" => "cmd.view_short",
                                    "full" => "cmd.view_long",
                                    "comments" => "dialog.viewmode.comments",
                                    "thumbnails" => "toolbar.thumbnails",
                                    "tree" => "cmd.tree",
                                    _ => "dialog.viewmode.kind",
                                }),
                            );
                        }
                    });
                ui.end_row();
                ui.label(model.t("dialog.viewmode.mask"));
                ui.add(egui::TextEdit::singleline(&mut state.mask).desired_width(200.0));
                ui.end_row();
                ui.label(model.t("dialog.viewmode.sort"));
                egui::ComboBox::from_id_salt("viewmode_sort")
                    .selected_text(model.t(match state.sort_field.as_str() {
                        "name" => "cmd.sort_name",
                        "ext" => "cmd.sort_ext",
                        "size" => "cmd.sort_size",
                        "date" => "cmd.sort_date",
                        _ => "cmd.sort_unsorted",
                    }))
                    .show_ui(ui, |ui| {
                        for field in ["name", "ext", "size", "date", "unsorted"] {
                            ui.selectable_value(
                                &mut state.sort_field,
                                field.to_string(),
                                model.t(match field {
                                    "name" => "cmd.sort_name",
                                    "ext" => "cmd.sort_ext",
                                    "size" => "cmd.sort_size",
                                    "date" => "cmd.sort_date",
                                    _ => "cmd.sort_unsorted",
                                }),
                            );
                        }
                    });
                ui.end_row();
            });
        ui.checkbox(
            &mut state.sort_reversed,
            model.t("dialog.viewmode.reversed"),
        );
        if ui.button(model.t("dialog.config.apply")).clicked() {
            match model.save_view_mode(state) {
                crate::model::CommandOutcome::Failed(message) => model.report_error(message),
                _ => model.report(model.t("status.done")),
            }
        }
    });
    let clicked = ui.button(model.t("dialog.config.ok")).clicked();
    let (enter, escape) = keys.resolve(ui);
    if clicked || enter || escape {
        DialogAction::Close
    } else {
        DialogAction::None
    }
}

fn split(ui: &mut egui::Ui, model: &mut Model, state: &mut SplitState) -> DialogAction {
    ui.label(&state.source);
    ui.horizontal(|ui| {
        ui.label(model.t("col.size"));
        ui.add(
            egui::DragValue::new(&mut state.part_size)
                .range(1024..=u32::MAX as u64)
                .speed(1024.0),
        );
        ui.label(state.size_label());
    });
    ui.horizontal(|ui| {
        ui.label(model.t("dialog.copy.to"));
        ui.add(egui::TextEdit::singleline(&mut state.destination).desired_width(f32::INFINITY));
    });
    if state.parts_created > 0 {
        ui.label(model.tf(
            "status.done",
            &[("count", &state.parts_created.to_string())],
        ));
    }
    let mut action = DialogAction::None;
    ui.horizontal(|ui| {
        if ui.button(model.t("dialog.config.apply")).clicked() {
            action = DialogAction::Command("rc_RunSplit".to_string());
        }
        if ui.button(model.t("dialog.config.cancel")).clicked() {
            action = DialogAction::Close;
        }
    });
    action
}

fn combine(ui: &mut egui::Ui, model: &mut Model, state: &mut CombineState) -> DialogAction {
    ui.label(&state.first_part);
    if state.discovered > 0 {
        ui.label(model.tf(
            "dialog.combine.parts",
            &[("count", &state.discovered.to_string())],
        ));
    }
    ui.horizontal(|ui| {
        ui.label(model.t("dialog.copy.to"));
        ui.add(egui::TextEdit::singleline(&mut state.destination).desired_width(f32::INFINITY));
    });
    let mut action = DialogAction::None;
    ui.horizontal(|ui| {
        if ui.button(model.t("dialog.config.apply")).clicked() {
            action = DialogAction::Command("rc_RunCombine".to_string());
        }
        if ui.button(model.t("dialog.config.cancel")).clicked() {
            action = DialogAction::Close;
        }
    });
    action
}

fn checksum(ui: &mut egui::Ui, model: &mut Model, state: &mut ChecksumState) -> DialogAction {
    ui.label(model.tf(
        "panel.selected",
        &[("count", &state.sources.len().to_string())],
    ));
    ui.horizontal(|ui| {
        ui.label(model.t("dialog.algorithm"));
        egui::ComboBox::from_id_salt("checksum_algo")
            .selected_text(state.algorithm.clone())
            .show_ui(ui, |ui| {
                for id in ["md5", "sha1", "sha256", "crc32"] {
                    ui.selectable_value(&mut state.algorithm, id.to_string(), id);
                }
            });
        ui.add(egui::TextEdit::singleline(&mut state.file_name).desired_width(200.0));
    });
    ui.label(&state.base);
    let mut action = DialogAction::None;
    ui.horizontal(|ui| {
        if ui.button(model.t("dialog.config.apply")).clicked() {
            action = DialogAction::Command("rc_RunChecksum".to_string());
        }
        if ui.button(model.t("dialog.config.cancel")).clicked() {
            action = DialogAction::Close;
        }
    });
    action
}

fn verify_checksum(
    ui: &mut egui::Ui,
    model: &mut Model,
    state: &mut VerifyChecksumState,
) -> DialogAction {
    ui.label(&state.checksum_file);
    ui.horizontal(|ui| {
        ui.label(model.t("panel.path"));
        ui.add(egui::TextEdit::singleline(&mut state.base).desired_width(f32::INFINITY));
    });
    if state.checked > 0 {
        ui.label(state.summary());
        egui::ScrollArea::vertical()
            .max_height(160.0)
            .id_salt("verify_scroll")
            .show(ui, |ui| {
                for (name, problem) in &state.failures {
                    ui.label(
                        egui::RichText::new(format!("{name}: {problem}"))
                            .color(egui::Color32::from_rgb(0xa0, 0x00, 0x00)),
                    );
                }
            });
    }
    let mut action = DialogAction::None;
    ui.horizontal(|ui| {
        if ui.button(model.t("dialog.config.apply")).clicked() {
            action = DialogAction::Command("rc_RunVerify".to_string());
        }
        if ui.button(model.t("dialog.config.cancel")).clicked() {
            action = DialogAction::Close;
        }
    });
    action
}

fn compare_files(
    ui: &mut egui::Ui,
    model: &mut Model,
    state: &mut CompareFilesState,
) -> DialogAction {
    ui.horizontal(|ui| {
        ui.label(model.t("panel.source"));
        ui.add(egui::TextEdit::singleline(&mut state.left).desired_width(f32::INFINITY));
    });
    ui.horizontal(|ui| {
        ui.label(model.t("panel.target"));
        ui.add(egui::TextEdit::singleline(&mut state.right).desired_width(f32::INFINITY));
    });
    ui.label(state.result_text());
    let mut action = DialogAction::None;
    ui.horizontal(|ui| {
        if ui.button(model.t("dialog.config.apply")).clicked() {
            action = DialogAction::Command("rc_RunCompareFiles".to_string());
        }
        if ui.button(model.t("dialog.config.cancel")).clicked() {
            action = DialogAction::Close;
        }
    });
    action
}

fn duplicates(ui: &mut egui::Ui, model: &mut Model, state: &mut DuplicatesState) -> DialogAction {
    ui.horizontal(|ui| {
        ui.label(model.t("panel.path"));
        ui.add(egui::TextEdit::singleline(&mut state.root).desired_width(f32::INFINITY));
    });
    ui.horizontal(|ui| {
        ui.label(model.t("col.size"));
        ui.add(egui::DragValue::new(&mut state.min_size).range(0..=u32::MAX as u64));
        ui.label(model.t("dialog.algorithm"));
        egui::ComboBox::from_id_salt("dupe_algo")
            .selected_text(state.algorithm.clone())
            .show_ui(ui, |ui| {
                for id in ["md5", "sha1", "sha256", "crc32"] {
                    ui.selectable_value(&mut state.algorithm, id.to_string(), id);
                }
            });
        ui.checkbox(&mut state.include_hidden, model.t("panel.all_files"));
    });
    if state.scanned > 0 || !state.groups.is_empty() {
        ui.label(state.summary());
        egui::ScrollArea::vertical()
            .max_height(220.0)
            .id_salt("dupe_scroll")
            .show(ui, |ui| {
                for group in &state.groups {
                    ui.label(
                        egui::RichText::new(rc_core::format::format_size_unit(group.size)).strong(),
                    );
                    for path in &group.paths {
                        ui.label(format!("  {}", path.display()));
                    }
                    ui.separator();
                }
            });
    }
    let mut action = DialogAction::None;
    ui.horizontal(|ui| {
        if ui.button(model.t("dialog.search.start")).clicked() {
            action = DialogAction::Command("rc_RunDuplicates".to_string());
        }
        if ui.button(model.t("dialog.config.cancel")).clicked() {
            action = DialogAction::Close;
        }
    });
    action
}

fn encode_dialog(ui: &mut egui::Ui, model: &mut Model, state: &mut EncodeState) -> DialogAction {
    ui.label(model.tf(
        "panel.selected",
        &[("count", &state.sources.len().to_string())],
    ));
    ui.horizontal(|ui| {
        ui.label(model.t("viewer.encoding"));
        for id in ["MIME", "UUE", "XXE"] {
            ui.selectable_value(&mut state.encoding, id.to_string(), id);
        }
    });
    let mut action = DialogAction::None;
    ui.horizontal(|ui| {
        if ui.button(model.t("dialog.config.apply")).clicked() {
            action = DialogAction::Command("rc_RunEncode".to_string());
        }
        if ui.button(model.t("dialog.config.cancel")).clicked() {
            action = DialogAction::Close;
        }
    });
    action
}

fn decode_dialog(ui: &mut egui::Ui, model: &mut Model, state: &mut DecodeState) -> DialogAction {
    ui.label(&state.source);
    ui.horizontal(|ui| {
        ui.label(model.t("dialog.target_name"));
        ui.add(
            egui::TextEdit::singleline(&mut state.target_name)
                .desired_width(280.0)
                .hint_text(model.t("dialog.decode.envelope")),
        );
    });
    if state.decoded_bytes > 0 {
        ui.label(model.tf(
            "status.done",
            &[("count", &state.decoded_bytes.to_string())],
        ));
    }
    let mut action = DialogAction::None;
    ui.horizontal(|ui| {
        if ui.button(model.t("dialog.config.apply")).clicked() {
            action = DialogAction::Command("rc_RunDecode".to_string());
        }
        if ui.button(model.t("dialog.config.cancel")).clicked() {
            action = DialogAction::Close;
        }
    });
    action
}

fn save_selection(
    ui: &mut egui::Ui,
    model: &mut Model,
    state: &mut SaveSelectionState,
) -> DialogAction {
    ui.label(model.tf("panel.selected", &[("count", &state.count.to_string())]));
    ui.horizontal(|ui| {
        ui.label(model.t("col.name"));
        ui.add(egui::TextEdit::singleline(&mut state.file_name).desired_width(260.0));
    });
    let mut action = DialogAction::None;
    ui.horizontal(|ui| {
        if ui.button(model.t("dialog.config.apply")).clicked() {
            action = DialogAction::Command("rc_RunSaveSelection".to_string());
        }
        if ui.button(model.t("dialog.config.cancel")).clicked() {
            action = DialogAction::Close;
        }
    });
    action
}

fn load_selection(
    ui: &mut egui::Ui,
    model: &mut Model,
    state: &mut LoadSelectionState,
) -> DialogAction {
    ui.horizontal(|ui| {
        ui.label(model.t("col.name"));
        ui.add(egui::TextEdit::singleline(&mut state.file_name).desired_width(260.0));
    });
    if state.loaded > 0 {
        ui.label(model.tf(
            "panel.selection_of",
            &[("count", &state.loaded.to_string())],
        ));
    }
    let mut action = DialogAction::None;
    ui.horizontal(|ui| {
        if ui.button(model.t("dialog.config.apply")).clicked() {
            action = DialogAction::Command("rc_RunLoadSelection".to_string());
        }
        if ui.button(model.t("dialog.config.cancel")).clicked() {
            action = DialogAction::Close;
        }
    });
    action
}

fn secrets_validation_text(model: &Model, message: &str) -> String {
    if message == "the passphrase must not be empty" {
        model.t("dialog.secrets.error.empty").to_string()
    } else if message == "the two passphrases differ" {
        model.t("dialog.secrets.error.mismatch").to_string()
    } else if message.starts_with("use at least") {
        model.tf(
            "dialog.secrets.error.min_length",
            &[("count", &UnlockSecretsState::MIN_LENGTH.to_string())],
        )
    } else {
        message.to_string()
    }
}

fn unlock_secrets(
    ui: &mut egui::Ui,
    model: &mut Model,
    state: &mut UnlockSecretsState,
) -> DialogAction {
    if let Some(reason) = state.reason {
        ui.label(model.t(reason));
        ui.add_space(4.0);
    }
    ui.label(model.t(state.title()));
    if state.is_create() && state.existing {
        ui.label(egui::RichText::new(model.t("dialog.secrets.start_over_warning")).small());
    }

    // Passphrase. Enter in the first field moves to the confirmation field when
    // creating, otherwise it submits.
    ui.label(model.t("dialog.secrets.passphrase"));
    let first = ui.add(
        egui::TextEdit::singleline(&mut state.passphrase)
            .password(true)
            .desired_width(f32::INFINITY)
            .hint_text(model.t("dialog.secrets.passphrase")),
    );
    if first.gained_focus() || state.passphrase.is_empty() {
        first.request_focus();
    }

    let mut submit = false;
    if state.is_create() {
        ui.label(model.t("dialog.secrets.confirm"));
        let second = ui.add(
            egui::TextEdit::singleline(&mut state.confirm)
                .password(true)
                .desired_width(f32::INFINITY)
                .hint_text(model.t("dialog.secrets.confirm")),
        );
        if second.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            submit = true;
        }
        if first.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            // Move the focus to the confirmation field instead of submitting.
            second.request_focus();
        }
        ui.label(egui::RichText::new(model.t("dialog.secrets.warning")).small());
    } else if first.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
        submit = true;
    }

    if let Some(error) = &state.error {
        ui.label(egui::RichText::new(error).color(egui::Color32::from_rgb(0xa0, 0x00, 0x00)));
    }

    let mut action = DialogAction::None;
    ui.horizontal(|ui| {
        if ui.button(model.t("dialog.config.ok")).clicked() {
            submit = true;
        }
        if ui.button(model.t("dialog.config.cancel")).clicked() {
            action = DialogAction::Close;
        }
        if state.existing
            && !state.force_create
            && ui.button(model.t("dialog.secrets.start_over")).clicked()
        {
            state.start_over();
        }
    });
    if action == DialogAction::Close {
        return action;
    }
    if submit {
        if let Err(message) = state.validate() {
            state.error = Some(secrets_validation_text(model, &message));
            return DialogAction::None;
        }
        let passphrase = state.passphrase.clone();
        // "Start over" means: remove the old encrypted file first.
        if state.force_create && state.existing {
            model.reset_secret_store();
        }
        // An existing wallet is opened without ever creating or resetting it here;
        // only the create mode writes a fresh file. The top dialog closes (not the
        // whole stack) so the page that opened this form is still there afterwards.
        let result = if state.existing && !state.force_create {
            model.unlock_existing_secrets(&passphrase)
        } else {
            model.unlock_secrets(&passphrase)
        };
        match result {
            Ok(()) => return DialogAction::Close,
            Err(message) => {
                model.report_error(&message);
                state.error = Some(message);
                return DialogAction::None;
            }
        }
    }
    DialogAction::None
}

/// Pick the model the agent talks to.
fn ai_model(ui: &mut egui::Ui, model: &mut Model, state: &mut AiModelState) -> DialogAction {
    let palette = crate::theme::Palette::for_model(model);
    let url = model.settings.agent.provider_url.clone();
    ui.horizontal(|ui| {
        ui.label(model.t("ai.provider"));
        ui.label(
            egui::RichText::new(format!("{} · {url}", model.settings.agent.provider_kind))
                .small()
                .color(palette.hidden),
        );
        if ui.button(model.t("ai.refresh")).clicked() {
            model.refresh_ai_models();
        }
    });

    let wait_label = model.t("ai.wait.interval");
    ui.horizontal(|ui| {
        ui.label(wait_label);
        if ui
            .add(
                egui::DragValue::new(&mut model.settings.agent.response_wait_seconds)
                    .range(1..=3600)
                    .suffix(" s"),
            )
            .changed()
        {
            model.mark_settings_dirty();
        }
    });
    let models = model.ai_models().to_vec();
    let current = model.ai_model().map(|name| name.to_string());
    ui.label(model.t("ai.test.description"));
    if let Some(error) = model.ai_models.error.clone() {
        ui.label(egui::RichText::new(error).color(palette.warning));
    }
    egui::ScrollArea::vertical()
        .max_height(220.0)
        .id_salt("ai_models")
        .show(ui, |ui| {
            if models.is_empty() {
                ui.label(model.t("ai.models.none"));
            }
            for (index, entry) in models.iter().enumerate() {
                let chosen = current.as_deref() == Some(entry.id.as_str());
                let marker = if chosen { "✓ " } else { "" };
                let label = format!("{marker}{}", entry.describe());
                if ui
                    .selectable_label(state.selected == Some(index), label)
                    .clicked()
                {
                    state.selected = Some(index);
                }
            }
        });
    if let Some(reply) = model.last_ai_reply.clone() {
        ui.separator();
        ui.label(
            egui::RichText::new(model.tf("ai.last_reply", &[("model", &reply.model)]))
                .small()
                .color(palette.hidden),
        );
        ui.label(
            egui::RichText::new(reply.content.trim())
                .italics()
                .color(palette.foreground),
        );
    }
    if let Some((target, progress, seconds)) = model.ai_test_progress() {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(model.tf(
                "ai.test.progress",
                &[("model", target), ("seconds", &seconds.to_string())],
            ));
        });
        ui.label(model.t(crate::model::ai::verification_progress_key(progress)));
    } else if let Some(error) = &model.last_ai_test_error {
        ui.colored_label(ui.visuals().error_fg_color, error);
    }
    if !state.status.is_empty() {
        ui.label(egui::RichText::new(&state.status).color(palette.warning));
    }
    let mut action = DialogAction::None;
    ui.horizontal_wrapped(|ui| {
        let picked = state
            .selected
            .and_then(|index| models.get(index))
            .map(|entry| entry.id.clone());
        if ui
            .add_enabled(picked.is_some(), egui::Button::new(model.t("ai.use")))
            .clicked()
            && let Some(name) = picked.as_deref()
        {
            if model.select_ai_model(name) {
                state.status = model.tf("ai.selected", &[("model", name)]);
            } else {
                state.status = model.tf("ai.model.unknown", &[("model", name)]);
            }
        }
        let target = picked.as_deref().or(current.as_deref());
        if ui
            .add_enabled(
                target.is_some() && !model.is_testing_model(),
                egui::Button::new(model.t("ai.test")),
            )
            .clicked()
            && let Some(name) = target
        {
            state.status.clear();
            model.test_ai_model_named(name);
        }
        if model.is_testing_model() && ui.button(model.t("ai.test.cancel")).clicked() {
            model.cancel_ai_test();
        }
        if model.last_ai_test_error.is_some()
            && ui.button(model.t("ai.quick.open_settings")).clicked()
        {
            action = DialogAction::OpenOptions(OptionsTab::Models);
        }
        if ui.button(model.t("dialog.config.ok")).clicked() {
            action = DialogAction::Close;
        }
    });
    action
}

/// Ask the user to allow one side-effecting operation.
fn agent_approval(
    ui: &mut egui::Ui,
    model: &mut Model,
    state: &mut AgentApprovalState,
) -> DialogAction {
    let palette = crate::theme::Palette::for_model(model);
    let pending = state.pending.clone();
    ui.label(
        egui::RichText::new(model.tf("agent.approval.origin", &[("origin", &pending.origin)]))
            .strong(),
    );
    if state.bridge_id.is_some() {
        // A blocked agent is worth saying out loud: the user may not know anything is waiting.
        ui.label(
            egui::RichText::new(model.t("agent.bridge.waiting"))
                .small()
                .color(palette.accent),
        );
    }
    egui::Grid::new("agent_approval_grid")
        .num_columns(2)
        .show(ui, |ui| {
            ui.label(model.t("agent.approval.operation"));
            ui.label(
                egui::RichText::new(model.t(operation_key(pending.operation)))
                    .color(palette.accent)
                    .strong(),
            );
            ui.end_row();
            ui.label(model.t("agent.approval.target"));
            ui.label(egui::RichText::new(&pending.target).monospace().small());
            ui.end_row();
            if !pending.destination.is_empty() {
                ui.label(model.t("agent.approval.destination"));
                ui.label(
                    egui::RichText::new(&pending.destination)
                        .monospace()
                        .small(),
                );
                ui.end_row();
            }
        });
    if !pending.explanation.is_empty() {
        ui.separator();
        ui.label(model.t("agent.approval.why"));
        ui.label(egui::RichText::new(&pending.explanation).italics());
    }

    // What saying yes actually permits, in plain words.
    ui.separator();
    ui.label(model.t("agent.approval.consequences"));
    let consequences = if state.chat_tool.is_some() {
        // Tool trust applies to one reviewed tool, not every operation of
        // this kind. External tools do not guarantee a backup or read-only
        // behavior merely by declaring a danger class.
        let mut keys = vec!["agent.tool.scope"];
        if pending.operation == rc_core::policy::Operation::Read {
            keys.push("agent.tool.declared_read");
        } else if pending.operation == rc_core::policy::Operation::Network {
            keys.push("agent.tool.network");
        } else {
            keys.push("agent.tool.effects");
        }
        if pending.irreversible {
            keys.push("agent.risk.irreversible");
        }
        keys
    } else {
        pending.consequence_keys()
    };
    for key in consequences {
        let colour = if key == "agent.risk.irreversible" {
            palette.warning
        } else {
            palette.foreground
        };
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new("•").color(palette.hidden));
            ui.label(egui::RichText::new(model.t(key)).color(colour));
        });
    }

    if state.confirming_always {
        return always_confirmation(ui, model, state, &palette);
    }

    if !state.status.is_empty() {
        ui.label(egui::RichText::new(&state.status).color(palette.warning));
    }
    ui.separator();
    let mut action = DialogAction::None;
    ui.horizontal(|ui| {
        if ui
            .add(egui::Button::new(model.t("agent.approval.allow_once")).fill(palette.accent))
            .clicked()
        {
            model.approve_pending_with(crate::model::policy::ApprovalDecision::Once, "");
            action = DialogAction::Close;
        }
        // Chat tools do not yet have a revocable session-scoped grant store.
        if state.chat_tool.is_none() && ui.button(model.t("agent.approval.allow_session")).clicked()
        {
            model.approve_pending_with(crate::model::policy::ApprovalDecision::Session, "");
            action = DialogAction::Close;
        }
        // The permanent answer is the red one: it is the only click that changes the settings.
        // A gateway question is answered for one exact target and for this session only, so the
        // button says that instead of promising a permanent setting.
        let always_key = if state.task_scope {
            "agent.approval.allow_target_session"
        } else {
            "agent.approval.allow_always"
        };
        if state.allow_always
            && ui
                .add(
                    egui::Button::new(
                        egui::RichText::new(model.t(always_key)).color(palette.warning),
                    )
                    .fill(palette.status_background),
                )
                .clicked()
        {
            state.confirming_always = true;
            state.typed.clear();
        }
        if ui.button(model.t("agent.approval.refuse")).clicked() {
            model.refuse_pending();
            action = DialogAction::Close;
        }
    });
    action
}

/// Review a recovery proposal for interrupted work (priority 3).
///
/// The surface says what the record establishes, which is the authoritative half and exists with no
/// model at all, and then the proposal, which is a suggestion checked against that record. The
/// difference is stated rather than implied: a model's summary never appears without the provenance
/// line beside it, and a refusal is shown as the reason the record's own version is what stands.
fn workload_rescue(
    ui: &mut egui::Ui,
    model: &mut Model,
    state: &mut crate::model::dialogs::WorkloadRescueState,
) -> DialogAction {
    use rc_runtime::workload_rescue::Source;
    let palette = crate::theme::Palette::for_model(model);
    let inspection = state.inspection.clone();
    let outcome = state.outcome.clone();
    egui::ScrollArea::vertical()
        .max_height(380.0)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new(model.t("workload.field.assignment")).small());
                ui.label(egui::RichText::new(&state.workload).strong());
                if let Some(provider) = &inspection.provider {
                    ui.label(egui::RichText::new(model.t("workload.field.provider")).small());
                    ui.label(egui::RichText::new(provider));
                }
            });
            if let Some(pause) = &inspection.capacity_pause {
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new(model.t("workload.field.suspension")).small());
                    ui.label(
                        egui::RichText::new(model.t(pause.kind().label_key()))
                            .color(palette.warning),
                    );
                });
                if let Some(detail) = &pause.reason.detail {
                    ui.label(egui::RichText::new(detail).small().color(palette.hidden));
                }
            }
            ui.separator();
            // The authoritative half: what the durable record says, with no model involved.
            ui.label(
                egui::RichText::new(model.t("workload.rescue.field.record"))
                    .strong()
                    .color(palette.accent),
            );
            if inspection.confirmed.is_empty() {
                ui.label(egui::RichText::new(model.t("workload.rescue.none_confirmed")).small());
            }
            for done in &inspection.confirmed {
                ui.label(
                    egui::RichText::new(model.tf(
                        "workload.rescue.confirmed",
                        &[
                            ("step", &done.step),
                            ("outcome", done.outcome.as_deref().unwrap_or("—")),
                        ],
                    ))
                    .small()
                    .color(palette.directory),
                );
            }
            if !inspection.unfinished.is_empty() {
                ui.label(egui::RichText::new(model.t("workload.rescue.field.outstanding")).small());
                for open in &inspection.unfinished {
                    ui.label(
                        egui::RichText::new(model.tf(
                            "workload.rescue.outstanding",
                            &[
                                ("step", &open.step),
                                ("state", open.state.name()),
                                ("why", open.blocked_by.as_deref().unwrap_or("—")),
                            ],
                        ))
                        .small(),
                    );
                }
            }
            if !inspection.unresolved.is_empty() {
                ui.label(
                    egui::RichText::new(model.t("workload.rescue.field.uncertain"))
                        .small()
                        .color(palette.warning),
                );
                for unresolved in &inspection.unresolved {
                    ui.label(
                        egui::RichText::new(model.tf(
                            "workload.rescue.uncertain",
                            &[
                                ("step", &unresolved.step),
                                ("operation", &unresolved.operation),
                                ("intent", &unresolved.intent),
                            ],
                        ))
                        .small()
                        .color(palette.warning),
                    );
                }
                ui.label(
                    egui::RichText::new(model.t("workload.rescue.never_replay"))
                        .small()
                        .color(palette.hidden),
                );
            }
            ui.separator();
            // The advisory half, with its provenance stated first.
            let source = match &outcome.source {
                Source::Model { model_id } => {
                    model.tf("workload.rescue.source_model", &[("model", model_id)])
                }
                Source::Deterministic => model.t("workload.rescue.source_record"),
                Source::AfterModelFailure { reason } => model.tf(
                    "workload.rescue.source_after_failure",
                    &[("reason", reason)],
                ),
            };
            ui.label(
                egui::RichText::new(model.t("workload.rescue.field.proposal"))
                    .strong()
                    .color(palette.accent),
            );
            ui.label(egui::RichText::new(&source).small().color(palette.hidden));
            ui.label(egui::RichText::new(&outcome.proposal.summary));
            match &outcome.proposal.next_step {
                Some(next) => {
                    ui.label(egui::RichText::new(
                        model.tf("workload.rescue.next", &[("step", next)]),
                    ));
                }
                None => {
                    ui.label(egui::RichText::new(model.t("workload.rescue.no_next")).small());
                }
            }
            for blocker in &outcome.proposal.blockers {
                ui.label(
                    egui::RichText::new(model.tf("workload.rescue.blocker", &[("text", blocker)]))
                        .small()
                        .color(palette.warning),
                );
            }
            if let Some(refusal) = &outcome.proposal.refused {
                ui.label(
                    egui::RichText::new(model.tf(
                        "workload.rescue.refused",
                        &[("reason", &format!("{refusal:?}"))],
                    ))
                    .small()
                    .color(palette.warning),
                );
            }
            ui.label(
                egui::RichText::new(model.t("workload.rescue.suggestion_hint"))
                    .small()
                    .color(palette.hidden),
            );
        });
    ui.separator();
    let mut action = DialogAction::None;
    ui.horizontal_wrapped(|ui| {
        // The actions are the owner's, and neither of them replays an uncertain effect: continuing
        // runs the executor's own reconciliation first, and reviewing alternatives shows what a move
        // would choose without moving anything.
        if ui
            .add(egui::Button::new(model.t("workload.action.resume")).fill(palette.accent))
            .clicked()
        {
            let workload = state.workload.clone();
            match model.start_workload(&workload) {
                Ok(result) => {
                    let text = model.describe_start(&result);
                    model.report(text);
                }
                Err(reason) => model.report(reason),
            }
            action = DialogAction::Close;
        }
        if ui.button(model.t("workload.action.review")).clicked() {
            let workload = state.workload.clone();
            match model.review_workload_replacements(&workload) {
                Ok(crate::model::workloadpane::WorkloadActionResult::Reviewed(candidates)) => {
                    let text = crate::ui::workload_view::describe_review_for(model, &candidates);
                    model.report(text);
                }
                Ok(_) => {}
                Err(reason) => model.report(reason),
            }
        }
        if ui.button(model.t("dialog.config.cancel")).clicked() {
            action = DialogAction::Close;
        }
    });
    action
}

/// Describe the result the owner wants, review the proposal, then decide (priority 2).
///
/// The review is the Manager's, and the four answers are the owner's: accept the revised assignment,
/// edit it, use the original wording despite the recommendations, or cancel. The dialog shows the
/// *complete* assignment rather than a list of diffs, and it never substitutes its own idea of the
/// product: the owner's sentence is what the workload records as the original.
fn new_workload(
    ui: &mut egui::Ui,
    model: &mut Model,
    state: &mut crate::model::dialogs::NewWorkloadState,
) -> DialogAction {
    let palette = crate::theme::Palette::for_model(model);
    if let Some(id) = &state.created {
        ui.label(
            egui::RichText::new(
                model.tf("workload.proposal.created", &[("id", id), ("count", "…")]),
            )
            .strong()
            .color(palette.directory),
        );
        ui.label(model.t("workload.proposal.created_hint"));
        ui.separator();
        if ui.button(model.t("dialog.config.cancel")).clicked() {
            return DialogAction::Close;
        }
        return DialogAction::None;
    }
    match state.proposal.clone() {
        None => {
            ui.label(model.t("workload.proposal.what"));
            ui.add(
                egui::TextEdit::multiline(&mut state.objective)
                    .desired_rows(4)
                    .desired_width(f32::INFINITY)
                    .hint_text(model.t("workload.proposal.hint")),
            );
            if model.proposing_workload() {
                ui.label(
                    egui::RichText::new(model.t("workload.proposal.thinking"))
                        .small()
                        .color(palette.hidden),
                );
            }
            if !state.status.is_empty() {
                ui.label(egui::RichText::new(&state.status).color(palette.warning));
            }
            ui.separator();
            let mut action = DialogAction::None;
            ui.horizontal(|ui| {
                let ready = !state.objective.trim().is_empty() && !model.proposing_workload();
                if ui
                    .add_enabled(
                        ready,
                        egui::Button::new(model.t("workload.proposal.review")).fill(palette.accent),
                    )
                    .clicked()
                    && let Err(reason) = model.propose_workload(&state.objective)
                {
                    state.status = reason;
                }
                if ui.button(model.t("dialog.config.cancel")).clicked() {
                    action = DialogAction::Close;
                }
            });
            action
        }
        Some(proposal) => new_workload_proposal(ui, model, state, &proposal),
    }
}

/// The review stage: what the plan is, what it needs, and the four answers.
fn new_workload_proposal(
    ui: &mut egui::Ui,
    model: &mut Model,
    state: &mut crate::model::dialogs::NewWorkloadState,
    proposal: &rc_runtime::workload_proposal::Proposal,
) -> DialogAction {
    use rc_core::workload::AssignmentDecision;
    let palette = crate::theme::Palette::for_model(model);
    egui::ScrollArea::vertical()
        .max_height(360.0)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.label(model.t("workload.proposal.field.original"));
            ui.label(egui::RichText::new(&proposal.original).italics());
            ui.add_space(6.0);
            if !proposal.review.concerns.is_empty() {
                ui.label(
                    egui::RichText::new(model.t("workload.proposal.field.concerns"))
                        .strong()
                        .color(palette.warning),
                );
                for concern in &proposal.review.concerns {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(egui::RichText::new("•").color(palette.warning));
                        ui.label(
                            egui::RichText::new(model.tf(
                                "workload.proposal.concern",
                                &[
                                    ("kind", concern.kind.as_str()),
                                    ("why", &concern.explanation),
                                ],
                            ))
                            .small(),
                        );
                    });
                    ui.label(
                        egui::RichText::new(model.tf(
                            "workload.proposal.concern_instead",
                            &[("text", &concern.proposal)],
                        ))
                        .small()
                        .color(palette.hidden),
                    );
                }
                ui.add_space(6.0);
                ui.label(model.t("workload.proposal.field.assignment"));
                ui.add(
                    egui::TextEdit::multiline(&mut state.edited)
                        .desired_rows(4)
                        .desired_width(f32::INFINITY),
                );
                ui.label(
                    egui::RichText::new(model.t("workload.proposal.edit_hint"))
                        .small()
                        .color(palette.hidden),
                );
            }
            ui.add_space(6.0);
            ui.label(model.t("workload.proposal.field.plan"));
            for step in &proposal.steps {
                ui.label(
                    egui::RichText::new(model.tf(
                        "workload.proposal.step",
                        &[
                            ("id", &step.id),
                            ("objective", &step.objective),
                            ("acceptance", &step.acceptance.join(", ")),
                        ],
                    ))
                    .small(),
                );
            }
            if !proposal.capabilities.is_empty() {
                ui.label(model.t("workload.proposal.field.capabilities"));
                ui.label(egui::RichText::new(proposal.capabilities.join(", ")).small());
            }
            if !proposal.prerequisites.is_empty() {
                ui.label(model.t("workload.proposal.field.prerequisites"));
                for item in &proposal.prerequisites {
                    ui.label(egui::RichText::new(format!("• {item}")).small());
                }
            }
            if !proposal.limits.is_empty() {
                ui.label(model.t("workload.proposal.field.limits"));
                for item in &proposal.limits {
                    ui.label(egui::RichText::new(format!("• {item}")).small());
                }
            }
            ui.label(
                egui::RichText::new(model.t("workload.proposal.field.expected"))
                    .small()
                    .color(palette.hidden),
            );
            ui.label(egui::RichText::new(&proposal.expected_result).small());
        });
    if !state.status.is_empty() {
        ui.label(egui::RichText::new(&state.status).color(palette.warning));
    }
    ui.separator();
    let mut action = DialogAction::None;
    ui.horizontal_wrapped(|ui| {
        let decided =
            |model: &mut Model, decision: AssignmentDecision, edited: Option<&str>| match model
                .create_workload(decision, edited)
            {
                Ok(id) => {
                    if let Some(state) = model.new_workload_state_mut() {
                        state.created = Some(id);
                    }
                    DialogAction::None
                }
                Err(reason) => {
                    if let Some(state) = model.new_workload_state_mut() {
                        state.status = reason;
                    }
                    DialogAction::None
                }
            };
        if ui
            .add(egui::Button::new(model.t("workload.proposal.accept")).fill(palette.accent))
            .clicked()
        {
            let decision = if proposal.review.concerns.is_empty() {
                // Nothing to revise: accepting is keeping the owner's own wording.
                AssignmentDecision::Original
            } else {
                AssignmentDecision::AcceptedRevision
            };
            action = decided(model, decision, None);
        }
        if ui
            .button(model.t("workload.proposal.use_original"))
            .clicked()
        {
            action = decided(model, AssignmentDecision::Original, None);
        }
        if !proposal.review.concerns.is_empty() {
            let edited = state.edited.clone();
            if ui.button(model.t("workload.proposal.use_edited")).clicked() {
                action = decided(model, AssignmentDecision::Edited, Some(&edited));
            }
        }
        if ui.button(model.t("dialog.config.cancel")).clicked() {
            action = DialogAction::Close;
        }
    });
    action
}

/// Draw one shared Agent Inbox question and send the owner's natural-language reply.
///
/// Interpretation and authorization stay in `AgentInbox`: this view only displays the
/// durable request and passes the text to `Model::answer_agent_inbox`.
fn agent_inbox(
    ui: &mut egui::Ui,
    model: &mut Model,
    state: &mut crate::model::dialogs::AgentInboxState,
) -> DialogAction {
    let palette = crate::theme::Palette::for_model(model);
    let request = state.request.clone();
    egui::Grid::new("agent_inbox_grid")
        .num_columns(2)
        .spacing([12.0, 4.0])
        .show(ui, |ui| {
            for (label, value) in [
                ("inbox.field.agent", request.agent_id.clone()),
                ("inbox.field.project", request.project_id.clone()),
                ("inbox.field.task", request.task_id.clone()),
                ("inbox.field.checkpoint", request.checkpoint.clone()),
                ("inbox.kind", request.kind.name().to_string()),
                ("inbox.priority", request.priority.to_string()),
            ] {
                ui.label(
                    egui::RichText::new(model.t(label))
                        .small()
                        .color(palette.hidden),
                );
                ui.label(egui::RichText::new(value).monospace().small());
                ui.end_row();
            }
        });
    ui.separator();
    ui.label(egui::RichText::new(&request.prompt).strong());
    if !request.description.is_empty() {
        ui.label(egui::RichText::new(&request.description).italics());
    }
    if !request.options.is_empty() {
        ui.separator();
        ui.label(model.t("inbox.options"));
        for (index, option) in request.options.iter().enumerate() {
            ui.label(format!("{}. {}", index + 1, option.label));
        }
    }
    if !request.permission_scope.is_empty() {
        ui.label(
            egui::RichText::new(request.permission_scope.join(", "))
                .small()
                .color(palette.hidden),
        );
    }
    ui.separator();
    ui.label(model.t("inbox.field.reply"));
    ui.add(
        egui::TextEdit::multiline(&mut state.reply)
            .desired_rows(3)
            .desired_width(f32::INFINITY)
            .hint_text(model.t("inbox.reply_hint")),
    );
    if !state.status.is_empty() {
        ui.label(egui::RichText::new(&state.status).color(palette.warning));
    }
    ui.separator();
    let mut action = DialogAction::None;
    ui.horizontal(|ui| {
        if ui
            .add(egui::Button::new(model.t("inbox.send")).fill(palette.accent))
            .clicked()
        {
            match model.answer_agent_inbox(
                &state.workload,
                &state.request.id,
                &state.reply,
                state.request.task_revision,
                &state.request.scope_digest,
            ) {
                crate::model::CommandOutcome::Ok => action = DialogAction::Close,
                crate::model::CommandOutcome::Failed(message) => {
                    state.status = message;
                }
                _ => {}
            }
        }
        if ui.button(model.t("dialog.config.cancel")).clicked() {
            action = DialogAction::Close;
        }
    });
    action
}

/// Ask the owner to allow one consequential operation of a running workload.
///
/// The question is the runtime's own structured request: what will run, where, under which
/// permission, what it can affect, and whether this application can undo it. Three answers are
/// offered, and none of them is silence: closing the window or letting the question expire is a
/// deferral, which pauses the work durably rather than approving anything.
fn workload_approval(
    ui: &mut egui::Ui,
    model: &mut Model,
    state: &mut crate::model::dialogs::WorkloadApprovalState,
) -> DialogAction {
    // The runtime's own decision type: this dialog answers a workload question, not a policy one.
    use rc_runtime::workload_approval::{ApprovalDecision, ApprovalScope};
    let palette = crate::theme::Palette::for_model(model);
    let request = state.request.clone();
    egui::Grid::new("workload_approval_grid")
        .num_columns(2)
        .spacing([12.0, 4.0])
        .show(ui, |ui| {
            for (label, value) in [
                ("workload.approval.field.workload", request.workload.clone()),
                ("workload.approval.field.step", request.step.clone()),
                (
                    "workload.approval.field.operation",
                    request.operation.clone(),
                ),
                (
                    "workload.approval.field.capability",
                    request.capability.clone(),
                ),
                (
                    "workload.approval.field.permission",
                    request.permission.clone(),
                ),
                ("workload.approval.field.target", request.target.clone()),
            ] {
                ui.label(
                    egui::RichText::new(model.t(label))
                        .small()
                        .color(palette.hidden),
                );
                ui.label(egui::RichText::new(value).monospace().small());
                ui.end_row();
            }
        });
    ui.separator();
    ui.label(model.t("workload.approval.what"));
    ui.label(egui::RichText::new(&request.intent).italics());
    ui.separator();
    ui.label(model.t("workload.approval.consequences"));
    for key in &request.consequences {
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new("•").color(palette.hidden));
            ui.label(egui::RichText::new(model.t(key)));
        });
    }
    if !request.reversible {
        ui.label(
            egui::RichText::new(model.t("workload.approval.irreversible")).color(palette.warning),
        );
    }
    ui.label(
        egui::RichText::new(model.tf(
            "workload.approval.scope_hint",
            &[("directory", &request.target)],
        ))
        .small()
        .color(palette.hidden),
    );
    if !state.status.is_empty() {
        ui.label(egui::RichText::new(&state.status).color(palette.warning));
    }
    ui.separator();
    let mut answered = None;
    ui.horizontal(|ui| {
        if ui
            .add(egui::Button::new(model.t("workload.approval.allow_once")).fill(palette.accent))
            .clicked()
        {
            answered = Some(ApprovalDecision::Approve(ApprovalScope::Once));
        }
        if ui
            .button(model.t("workload.approval.allow_session"))
            .clicked()
        {
            answered = Some(ApprovalDecision::Approve(ApprovalScope::Session));
        }
        if ui
            .add(
                egui::Button::new(
                    egui::RichText::new(model.t("workload.approval.defer")).color(palette.warning),
                )
                .fill(palette.status_background),
            )
            .clicked()
        {
            answered = Some(ApprovalDecision::Defer);
        }
        if ui.button(model.t("workload.approval.deny")).clicked() {
            answered = Some(ApprovalDecision::Deny);
        }
    });
    match answered {
        Some(decision) => {
            model.answer_workload_approval(state.id, decision);
            DialogAction::Close
        }
        None => DialogAction::None,
    }
}

/// The second window of "allow always": the exact scope, and a word the user has to type.
fn always_confirmation(
    ui: &mut egui::Ui,
    model: &mut Model,
    state: &mut AgentApprovalState,
    palette: &crate::theme::Palette,
) -> DialogAction {
    let pending = state.pending.clone();
    ui.separator();
    ui.label(
        egui::RichText::new(model.t("agent.always.title"))
            .strong()
            .color(palette.warning),
    );
    if state.task_scope {
        // One target, this session, memory only: say exactly that, because the permanent wording
        // below would be a promise this answer does not make.
        for key in [
            "agent.always.scope_target_session",
            "agent.always.persistence_session",
            "agent.always.revocable_session",
        ] {
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new("•").color(palette.hidden));
                ui.label(model.t(key));
            });
        }
    } else {
        let scope_key = if state.chat_tool.is_some() {
            "agent.tool.always_scope"
        } else {
            pending.always_scope_key()
        };
        for key in [scope_key, "agent.always.persistence"] {
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new("•").color(palette.hidden));
                ui.label(model.t(key));
            });
        }
        ui.label(
            egui::RichText::new(model.t("agent.always.revocable"))
                .small()
                .color(palette.hidden),
        );
    }
    ui.separator();
    ui.label(
        egui::RichText::new(model.tf(
            "agent.always.type_word",
            &[("word", crate::model::policy::CONFIRM_WORD)],
        ))
        .strong(),
    );
    let confirmed = crate::model::policy::confirms_always(&state.typed);
    let field = ui.add(
        egui::TextEdit::singleline(&mut state.typed)
            .desired_width(200.0)
            .hint_text(crate::model::policy::CONFIRM_WORD),
    );
    field.request_focus();
    if !state.status.is_empty() {
        ui.label(egui::RichText::new(&state.status).color(palette.warning));
    }
    let mut action = DialogAction::None;
    ui.horizontal(|ui| {
        let send = ui.add_enabled(
            confirmed,
            egui::Button::new(
                egui::RichText::new(model.t("agent.always.send")).color(palette.warning),
            ),
        );
        if send.clicked()
            || (confirmed && field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
        {
            model
                .approve_pending_with(crate::model::policy::ApprovalDecision::Always, &state.typed);
            action = DialogAction::Close;
        }
        if ui.button(model.t("dialog.config.cancel")).clicked() {
            state.confirming_always = false;
            state.typed.clear();
            state.status.clear();
        }
    });
    action
}

/// Localisation key of an operation name, for the dialog.
fn operation_key(operation: rc_core::policy::Operation) -> &'static str {
    operation.key()
}

/// Clone a remote into the panel's directory.
fn git_clone(ui: &mut egui::Ui, model: &mut Model, state: &mut GitCloneState) -> DialogAction {
    let palette = crate::theme::Palette::for_model(model);
    ui.label(model.t("git.clone.url"));
    ui.add(
        egui::TextEdit::singleline(&mut state.url)
            .desired_width(f32::INFINITY)
            .hint_text("https://github.com/owner/repo.git"),
    );
    ui.horizontal(|ui| {
        ui.label(model.t("git.clone.into"));
        ui.add(egui::TextEdit::singleline(&mut state.target).desired_width(220.0));
    });
    ui.horizontal(|ui| {
        ui.label(model.t("git.clone.folder"));
        ui.add(
            egui::TextEdit::singleline(&mut state.folder)
                .desired_width(180.0)
                .hint_text(crate::model::dialogs::folder_name(&state.url)),
        );
    });
    ui.label(
        egui::RichText::new(state.destination().display().to_string())
            .small()
            .color(palette.hidden),
    );
    if !state.status.is_empty() {
        ui.label(egui::RichText::new(&state.status).color(palette.warning));
    }
    let mut action = DialogAction::None;
    ui.horizontal(|ui| {
        if ui.button(model.t("git.clone.do")).clicked() {
            if state.url.trim().is_empty() {
                state.status = model.t("git.clone.url_required");
            } else {
                let destination = state.destination();
                match model.start_clone(&state.url, &destination) {
                    crate::model::CommandOutcome::Ok => action = DialogAction::Close,
                    crate::model::CommandOutcome::Failed(error) => state.status = error,
                    _ => {}
                }
            }
        }
        if ui.button(model.t("dialog.config.cancel")).clicked() {
            action = DialogAction::Close;
        }
    });
    action
}

/// Fetch, pull, push and merge for the panel's repository.
fn git_remote(ui: &mut egui::Ui, model: &mut Model, state: &mut GitRemoteState) -> DialogAction {
    let palette = crate::theme::Palette::for_model(model);
    ui.horizontal(|ui| {
        ui.label(model.t("git.remote.branch"));
        ui.label(egui::RichText::new(&state.branch).strong());
        if !state.upstream.is_empty() {
            ui.label(
                egui::RichText::new(format!("→ {}", state.upstream))
                    .small()
                    .color(palette.hidden),
            );
        }
    });
    ui.label(
        egui::RichText::new(model.tf(
            "git.remote.tracking",
            &[
                ("ahead", &state.ahead.to_string()),
                ("behind", &state.behind.to_string()),
            ],
        ))
        .small(),
    );
    ui.separator();
    let mut action = DialogAction::None;
    ui.horizontal_wrapped(|ui| {
        if ui.button(model.t("git.remote.fetch")).clicked() {
            model.git_fetch();
            state.status = model.t("git.working");
        }
        if ui.button(model.t("git.remote.pull")).clicked() {
            model.git_pull();
            state.status = model.t("git.working");
        }
        if ui.button(model.t("git.remote.push")).clicked() {
            model.git_push();
            state.status = model.t("git.working");
        }
        if ui.button(model.t("dialog.config.cancel")).clicked() {
            action = DialogAction::Close;
        }
    });
    ui.separator();
    ui.horizontal(|ui| {
        ui.label(model.t("git.remote.merge"));
        ui.add(egui::TextEdit::singleline(&mut state.merge_from).desired_width(140.0));
        if ui.button(model.t("git.remote.merge_do")).clicked() {
            let name = state.merge_from.trim().to_string();
            if name.is_empty() {
                state.status = model.t("git.branches.name_required");
            } else {
                match model.git_merge(&name) {
                    crate::model::CommandOutcome::Ok => {
                        state.status = model.status.clone();
                    }
                    crate::model::CommandOutcome::Failed(error) => state.status = error,
                    _ => {}
                }
            }
        }
    });
    if !state.status.is_empty() {
        ui.label(egui::RichText::new(&state.status).small());
    }
    action
}

/// Pick a branch of the panel's repository, or create a new one.
fn git_branches(
    ui: &mut egui::Ui,
    model: &mut Model,
    state: &mut GitBranchesState,
) -> DialogAction {
    let palette = crate::theme::Palette::for_model(model);
    ui.label(
        egui::RichText::new(state.root.display().to_string())
            .small()
            .color(palette.hidden),
    );
    if state.dirty {
        ui.label(
            egui::RichText::new(model.t("git.branches.dirty"))
                .color(palette.warning)
                .small(),
        );
    }
    egui::ScrollArea::vertical()
        .max_height(180.0)
        .id_salt("git_branches")
        .show(ui, |ui| {
            for (index, name) in state.branches.iter().enumerate() {
                let current = *name == state.current;
                let label = if current {
                    format!("{name}  ✓")
                } else {
                    name.clone()
                };
                if ui
                    .selectable_label(state.selected == Some(index), label)
                    .clicked()
                {
                    state.selected = Some(index);
                }
            }
        });
    ui.separator();
    let mut created = false;
    ui.horizontal(|ui| {
        ui.label(model.t("git.branches.new"));
        ui.add(egui::TextEdit::singleline(&mut state.new_branch).desired_width(140.0));
        if ui.button(model.t("git.branches.create")).clicked() {
            let name = state.new_branch.trim().to_string();
            if name.is_empty() {
                state.status = model.t("git.branches.name_required");
            } else {
                match model.git_create_branch(&name) {
                    crate::model::CommandOutcome::Ok => created = true,
                    crate::model::CommandOutcome::Failed(error) => state.status = error,
                    _ => {}
                }
            }
        }
    });
    if created {
        model.close_dialogs();
        return DialogAction::Close;
    }
    if !state.status.is_empty() {
        ui.label(
            egui::RichText::new(&state.status)
                .color(palette.warning)
                .small(),
        );
    }
    let chosen = state.chosen().cloned();
    let mut action = DialogAction::None;
    ui.horizontal(|ui| {
        if ui
            .add_enabled(
                chosen.is_some(),
                egui::Button::new(model.t("git.branches.switch")),
            )
            .clicked()
            && let Some(name) = chosen.clone()
        {
            let allow_dirty = state.allow_dirty;
            match model.git_checkout(&name, allow_dirty) {
                crate::model::CommandOutcome::Ok => action = DialogAction::Close,
                crate::model::CommandOutcome::Failed(error) => state.status = error,
                _ => {}
            }
        }
        if state.dirty {
            ui.checkbox(&mut state.allow_dirty, model.t("git.branches.force"));
        }
        if ui.button(model.t("dialog.config.cancel")).clicked() {
            action = DialogAction::Close;
        }
    });
    action
}

/// Offer to commit the file the editor just saved, and optionally push it.
fn git_commit(ui: &mut egui::Ui, model: &mut Model, state: &mut GitCommitState) -> DialogAction {
    let palette = crate::theme::Palette::for_model(model);
    ui.label(model.tf("git.commit.file", &[("name", &state.description())]));
    ui.label(
        egui::RichText::new(state.root.display().to_string())
            .small()
            .color(palette.hidden),
    );
    ui.label(model.t("git.commit.message"));
    ui.add(
        egui::TextEdit::singleline(&mut state.message)
            .desired_width(f32::INFINITY)
            .hint_text(model.t("git.commit.message")),
    );
    ui.checkbox(&mut state.push, model.t("git.commit.push"));
    ui.checkbox(&mut state.remember, model.t("git.commit.remember"));
    if !state.status.is_empty() {
        ui.label(egui::RichText::new(&state.status).color(palette.warning));
    }
    let mut action = DialogAction::None;
    ui.horizontal(|ui| {
        if ui.button(model.t("git.commit.do")).clicked() {
            if state.message.trim().is_empty() {
                state.status = model.t("git.commit.message_required");
            } else {
                if state.remember {
                    model.settings.git.commit_on_save = "always".to_string();
                    model.mark_settings_dirty();
                }
                let push = state.push;
                model.settings.git.push_after_commit = push;
                let root = state.root.clone();
                let paths = state.paths.clone();
                let message = state.message.clone();
                match model.commit_and_push(&root, &paths, &message) {
                    crate::model::CommandOutcome::Ok => action = DialogAction::Close,
                    crate::model::CommandOutcome::Failed(error) => state.status = error,
                    _ => {}
                }
            }
        }
        if ui.button(model.t("git.commit.skip")).clicked() {
            action = DialogAction::Close;
        }
        if ui.button(model.t("git.commit.never")).clicked() {
            model.settings.git.commit_on_save = "never".to_string();
            model.mark_settings_dirty();
            action = DialogAction::Close;
        }
    });
    action
}

/// Ask whether the machine's Git configuration may be read, and show exactly what
/// was found — without any password.
fn git_config(ui: &mut egui::Ui, model: &mut Model, state: &mut GitConfigState) -> DialogAction {
    let palette = crate::theme::Palette::for_model(model);
    let mut answer: Option<DialogAction> = None;
    if state.is_asking() {
        ui.label(model.t("git.ask"));
    } else {
        ui.label(egui::RichText::new(model.t("git.active")).color(palette.archive));
    }
    ui.add_space(2.0);
    egui::ScrollArea::vertical()
        .max_height(180.0)
        .id_salt("git_config_lines")
        .show(ui, |ui| {
            let lines = state.lines();
            if lines.is_empty() {
                ui.label(model.t("git.nothing_found"));
            }
            for line in lines {
                let (key, value) = line.split_once('|').unwrap_or(("", ""));
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new(model.t(key)).strong());
                    ui.label(
                        egui::RichText::new(value).color(if key.starts_with("git.problem") {
                            palette.warning
                        } else {
                            palette.foreground
                        }),
                    );
                });
            }
        });
    ui.label(egui::RichText::new(model.t("git.no_secrets")).small());
    if !state.status.is_empty() {
        ui.label(egui::RichText::new(&state.status).color(palette.warning));
    }
    ui.checkbox(&mut state.remember, model.t("git.remember"));
    ui.horizontal(|ui| {
        if ui.button(model.t("git.allow")).clicked() {
            let config = state.config.clone();
            let remember = state.remember;
            model.accept_git_config(config, remember);
            answer = Some(DialogAction::Close);
        }
        if ui.button(model.t("git.deny")).clicked() {
            let remember = state.remember;
            model.deny_git_config(remember);
            answer = Some(DialogAction::Close);
        }
    });
    if let Some(action) = answer {
        model.close_dialogs();
        return action;
    }
    if !state.is_asking() && ui.button(model.t("git.forget")).clicked() {
        model.forget_git_config();
        model.close_dialogs();
        return DialogAction::Close;
    }
    DialogAction::None
}

fn sync(ui: &mut egui::Ui, model: &mut Model, state: &mut SyncState) -> DialogAction {
    ui.horizontal(|ui| {
        ui.label(model.t("panel.source"));
        ui.add(egui::TextEdit::singleline(&mut state.left).desired_width(200.0));
    });
    ui.horizontal(|ui| {
        ui.label(model.t("panel.target"));
        ui.add(egui::TextEdit::singleline(&mut state.right).desired_width(200.0));
    });
    ui.checkbox(&mut state.ignore_dates, model.t("dialog.sync.ignore_dates"));
    ui.checkbox(&mut state.by_content, model.t("cmd.compare_by_content"));
    ui.checkbox(&mut state.dry_run, model.t("dialog.sync.dry_run"));
    let mut action = DialogAction::None;
    if ui.button(model.t("cmd.compare_dirs")).clicked() {
        if let Err(message) = state.validate() {
            model.report_error(message);
        } else {
            action = DialogAction::Command("rc_RunSync".to_string());
        }
    }
    if ui.button(model.t("cmd.sync_dirs")).clicked() {
        action = DialogAction::Command("rc_ExecuteSync".to_string());
    }
    if !state.rows.is_empty() {
        ui.separator();
        egui::ScrollArea::vertical()
            .max_height(200.0)
            .id_salt("sync_rows")
            .show(ui, |ui| {
                for row in &state.rows {
                    let left = row
                        .left_size
                        .map(rc_core::format::format_size_bytes)
                        .unwrap_or_else(|| "-".to_string());
                    let right = row
                        .right_size
                        .map(rc_core::format::format_size_bytes)
                        .unwrap_or_else(|| "-".to_string());
                    ui.label(format!(
                        "{}  {left:>10}  {right:>10}  {}",
                        row.status, row.name
                    ));
                }
            });
    }
    if ui.button(model.t("dialog.config.cancel")).clicked() {
        return DialogAction::Close;
    }
    action
}

fn about(ui: &mut egui::Ui, model: &mut Model) -> DialogAction {
    ui.heading("RCommander");
    ui.label(model.tf("app.version", &[("version", crate::VERSION)]));
    ui.label(model.tf(
        "app.build",
        &[
            ("label", &crate::build_info::BUILD.label()),
            ("commit", &crate::build_info::BUILD.short_commit()),
        ],
    ));
    ui.label(model.t("about.description"));
    ui.label(model.t("about.independent"));
    ui.separator();
    ui.label(model.t("about.license"));
    ui.label(egui::RichText::new(model.t("about.fonts")).small());
    if ui.button(model.t("dialog.config.ok")).clicked() {
        return DialogAction::Close;
    }
    DialogAction::None
}

/// The server-identity question.
///
/// This is the one dialog in the application that a *worker thread is blocked on*, and
/// it is also the point where the owner's rule applies most directly: the program cannot
/// know whether a new key belongs to the server the user means to reach, so it explains
/// what it observed and lets the person decide. Nothing is pre-selected that would
/// accept a *changed* key, and closing the window answers "cancel" rather than being
/// silently ignored.
fn host_trust(
    ui: &mut egui::Ui,
    model: &mut Model,
    state: &mut crate::model::dialogs::HostTrustState,
) -> DialogAction {
    let request = &state.request;
    ui.label(model.tf("trust.endpoint", &[("endpoint", &request.endpoint)]));
    ui.separator();
    ui.label(model.t(state.body_key()));
    ui.add_space(4.0);
    egui::Grid::new("host_trust_facts")
        .num_columns(2)
        .spacing([12.0, 4.0])
        .show(ui, |ui| {
            ui.label(model.t("trust.host"));
            ui.label(format!("{}:{}", request.host, request.port));
            ui.end_row();
            ui.label(model.t("trust.algorithm"));
            ui.label(&request.algorithm);
            ui.end_row();
            ui.label(model.t("trust.fingerprint"));
            // Monospace: a fingerprint is compared character by character.
            ui.label(RichText::new(&request.fingerprint).monospace());
            ui.end_row();
            if let rc_remote::HostTrustSituation::Changed {
                algorithm,
                trusted_fingerprint,
            } = &request.situation
            {
                ui.label(model.t("trust.previous_algorithm"));
                ui.label(algorithm);
                ui.end_row();
                ui.label(model.t("trust.previous_fingerprint"));
                ui.label(RichText::new(trusted_fingerprint).monospace());
                ui.end_row();
            }
            if let rc_remote::HostTrustSituation::NewKeyType { known_algorithms } =
                &request.situation
            {
                ui.label(model.t("trust.known_algorithms"));
                ui.label(RichText::new(known_algorithms.join(", ")).monospace());
                ui.end_row();
            }
        });
    ui.add_space(4.0);
    if request.situation.is_frightening() {
        ui.label(RichText::new(model.t("trust.warning.changed")).strong());
    }
    ui.add_space(8.0);

    let mut result = DialogAction::None;
    ui.horizontal(|ui| {
        let remember = model.t("trust.remember");
        let once = model.t("trust.once");
        let cancel = model.t("trust.cancel");
        if ui.button(remember).clicked() {
            model.answer_host_trust(rc_remote::HostTrustDecision::TrustAndRemember);
            result = DialogAction::Close;
        }
        if ui
            .button(once)
            .on_hover_text(model.t("trust.once.hint"))
            .clicked()
        {
            model.answer_host_trust(rc_remote::HostTrustDecision::TrustOnce);
            result = DialogAction::Close;
        }
        if ui.button(cancel).clicked() {
            model.answer_host_trust(rc_remote::HostTrustDecision::Cancel);
            result = DialogAction::Close;
        }
    });
    result
}

fn developer_scope_review(
    ui: &mut egui::Ui,
    model: &Model,
    review: &crate::model::developer::DeveloperScopeReview,
) -> DialogAction {
    let binding = review.binding();
    ui.label(model.tf(
        "dev.scope.review_details",
        &[
            ("folder", &review.folder().display().to_string()),
            ("model", binding.name()),
            ("provider", binding.provider()),
            ("endpoint", binding.endpoint()),
        ],
    ));
    if let Some(connection) = binding.connection() {
        ui.label(model.tf("dev.scope.connection", &[("connection", connection)]));
    }
    if review.remote() {
        ui.label(
            egui::RichText::new(model.t("dev.scope.remote_warning"))
                .color(ui.visuals().warn_fg_color),
        );
    }
    if review.creates() {
        ui.label(model.t("dev.scope.create_note"));
    }
    ui.label(model.t("dev.scope.limits"));
    let mut result = DialogAction::None;
    ui.horizontal_wrapped(|ui| {
        if ui.button(model.t("dialog.cancel")).clicked() {
            result = DialogAction::Close;
        }
        let approve = if review.creates() {
            model.t("dev.scope.create_approve")
        } else {
            model.t("dev.scope.approve")
        };
        if ui.button(approve).clicked() {
            result = DialogAction::ConfirmDeveloperScope;
        }
    });
    result
}

fn mcp_session_end(ui: &mut egui::Ui, model: &Model, action: &McpSessionEnd) -> DialogAction {
    let target = match action {
        McpSessionEnd::Server(server) => model.tf("mcp.session.end.server", &[("server", server)]),
        McpSessionEnd::RefreshCraft(offer) => {
            model.tf("mcp.craft.refresh_session", &[("server", &offer.server)])
        }
        McpSessionEnd::ClearChat => model.t("mcp.session.end.clear"),
        McpSessionEnd::Quit => model.t("mcp.session.end.quit"),
    };
    ui.label(target);
    ui.label(model.t("mcp.session.end.unsaved"));
    let mut result = DialogAction::None;
    ui.horizontal_wrapped(|ui| {
        if ui.button(model.t("mcp.session.end.keep")).clicked() {
            result = DialogAction::Close;
        }
        if ui.button(model.t("mcp.session.end.confirm")).clicked() {
            result = DialogAction::ConfirmMcpSessionEnd;
        }
    });
    result
}

fn confirm(
    ui: &mut egui::Ui,
    model: &mut Model,
    message: &str,
    action: ConfirmAction,
) -> DialogAction {
    ui.label(message);
    let mut result = DialogAction::None;
    // Approving a command is one decision; letting RCommander start it again without asking is another,
    // so it is a separate explicit choice rather than a hidden consequence of the first.
    if action == ConfirmAction::StartLocalService {
        let mut automatic = model.service_review_asks_automatic();
        let hint = model.t("service.confirm.automatic.hint");
        if ui
            .checkbox(&mut automatic, model.t("service.confirm.automatic"))
            .on_hover_text(hint)
            .changed()
        {
            model.set_service_review_automatic(automatic);
        }
    }
    ui.horizontal(|ui| {
        if ui.button(model.t("dialog.yes")).clicked() {
            result = match action {
                ConfirmAction::Quit => DialogAction::Command("rc_Quit".to_string()),
                ConfirmAction::DeletePermanent => DialogAction::Run,
                ConfirmAction::Overwrite => DialogAction::Run,
                ConfirmAction::CloseWithTransfers => DialogAction::Command("rc_Quit".to_string()),
                ConfirmAction::SaveSettings => DialogAction::Command("cm_SaveSettings".to_string()),
                ConfirmAction::DiscardEditorChanges => DialogAction::Run,
                ConfirmAction::MakeChatPublic => {
                    DialogAction::Command("cm_ChatPublicContext".to_string())
                }
                // The reviewed command starts on the same worker-task path every other long
                // operation uses; the view never spawns anything itself (LIS.4).
                ConfirmAction::StartLocalService => {
                    DialogAction::Command("cm_StartLocalService".to_string())
                }
            };
        }
        if ui.button(model.t("dialog.no")).clicked() {
            result = DialogAction::Close;
        }
    });
    result
}

fn progress(ui: &mut egui::Ui, model: &mut Model, state: &mut ProgressState) -> DialogAction {
    let bar = egui::ProgressBar::new(state.fraction()).text(format!("{}%", state.percent()));
    ui.add(bar);
    ui.label(&state.current_file);
    if state.cancellable && ui.button(model.t("dialog.cancel")).clicked() {
        return DialogAction::Close;
    }
    DialogAction::None
}

/// Bold heading used by several dialogs.
pub fn heading(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).strong());
}

// Regression: a real Czech language pack must not show literal {name}/{count}.
#[cfg(test)]
mod delete_confirmation_tests {
    use super::*;
    use crate::i18n::TranslatorStrings;
    use rc_core::config::Settings;
    use rc_core::location::Location;

    #[test]
    fn delete_question_uses_filename_or_selected_count() {
        let locales = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../locales");
        let mut model = Model::for_test(
            Settings::default(),
            Location::local("/"),
            Location::local("/"),
        );
        model.strings = Box::new(TranslatorStrings::discover(&locales, "cs"));

        let single = DeleteState::new(vec!["/tmp/žluťoučký.txt".into()], false);
        assert_eq!(
            delete_confirmation_text(&model, &single),
            "Smazat žluťoučký.txt?"
        );

        let multiple =
            DeleteState::new(vec!["/tmp/první.txt".into(), "/tmp/druhý.txt".into()], true);
        assert_eq!(
            delete_confirmation_text(&model, &multiple),
            "Smazat 2 vybraných položek?"
        );
    }

    #[test]
    fn settings_geometry_is_bounded_by_the_viewport() {
        assert_eq!(
            settings_size(egui::vec2(1920.0, 1080.0)),
            egui::vec2(960.0, 620.0)
        );
        assert_eq!(
            settings_size(egui::vec2(640.0, 480.0)),
            egui::vec2(592.0, 416.0)
        );
    }

    #[test]
    fn settings_keys_respect_focus_popups_and_cancel_priority() {
        let enter = SettingsKeys {
            enter: true,
            escape: false,
            popup: false,
        };
        assert_eq!(enter.decisions(false, false), (true, false));
        assert_eq!(enter.decisions(true, false), (false, false));
        assert_eq!(enter.decisions(false, true), (false, false));
        let escape = SettingsKeys {
            enter: false,
            escape: true,
            popup: false,
        };
        assert_eq!(escape.decisions(true, false), (false, true));
        assert_eq!(
            SettingsKeys {
                popup: true,
                ..escape
            }
            .decisions(false, false),
            (false, false)
        );
        assert_eq!(
            SettingsKeys {
                enter: true,
                ..escape
            }
            .decisions(false, false),
            (false, true)
        );
    }
}
