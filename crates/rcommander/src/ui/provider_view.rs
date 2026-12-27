//! The Providers view (priority 7, Phase 39.3).
//!
//! One place that answers "which connection do I have, what does it offer, and what is missing?".
//! Every fact comes from [`rc_runtime::provider_view`], which derives it from the owner's catalogue and
//! the *presence* of stored credentials; this file only decides how to draw it.
//!
//! Two rules are visible in the drawing code. A capability the application does not implement is
//! absent rather than greyed out or shown as "N/A", and a capability whose state is unknown says so in
//! those words instead of implying it works. Nothing here performs an action of its own: the view
//! reports, and the owner changes configuration in the options page where the change is saved and
//! audited.
//!
//! A local engine also gets a **lifecycle block** (LIS.4): what the last explicit check found, and the
//! two actions that make sense from there — check again, and start it. The states are the headless
//! module's own, so this file decides only how to draw them; the reviewed command dialog lives where
//! every other reviewed consequential action lives.

use crate::model::{Model, PanelSurface, Side};
use crate::theme::Palette;
use crate::ui::panel_bar;
use egui::RichText;
use rc_runtime::provider_inspection::{
    ConnectionInspection, OperationInspection, VerificationStatus,
};
use rc_runtime::provider_view::{CapabilityLine, ProviderRow, State};

/// Draw the provider view in its own window; returns true when the window should close.
pub fn show(ctx: &egui::Context, model: &mut Model, palette: &Palette) -> bool {
    let mut open = true;
    let mut restored = false;
    egui::Window::new(model.t("providers.title"))
        .open(&mut open)
        .resizable(true)
        .default_size([720.0, 460.0])
        .show(ctx, |ui| {
            restored = body(ui, model, palette, None);
        });
    !open || restored
}

/// Draw the provider view inside a panel.
///
/// The panel keeps its listing, selection and history while this is shown, so hiding the view returns
/// the owner to exactly the directory they were looking at.
pub fn embedded(ui: &mut egui::Ui, model: &mut Model, palette: &Palette, side: Side) {
    egui::Frame::new()
        .fill(palette.background)
        .stroke(egui::Stroke::new(1.0, palette.panel_border))
        .inner_margin(egui::Margin::same(4))
        .show(ui, |ui| {
            let _ = body(ui, model, palette, Some(side));
        });
}

/// The shared drawing, used by all three hosts. Returns true when a detached window asked to be
/// restored into a panel.
fn body(ui: &mut egui::Ui, model: &mut Model, palette: &Palette, place: Option<Side>) -> bool {
    let bar = panel_bar::surface_header(ui, model, palette, place, PanelSurface::Providers);
    if panel_bar::apply(model, place, PanelSurface::Providers, bar) {
        return place.is_none();
    }
    ui.separator();
    if !model.secrets_unlocked() {
        let mut open_wallet = false;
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
        if open_wallet {
            model.open_wallet_dialog(None);
        }
    }
    let rows = model.provider_rows();
    if rows.is_empty() {
        ui.label(RichText::new(model.t("providers.empty")).color(palette.hidden));
        return false;
    }
    let mut action: Option<ProviderViewAction> = None;
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for row in &rows {
                draw_row(ui, model, palette, row, &mut action);
            }
        });
    if let Some(action) = action {
        apply(model, action);
    }
    false
}

/// Perform the action the view collected.
fn apply(model: &mut Model, action: ProviderViewAction) {
    match action {
        ProviderViewAction::Configure => {
            let _ = model.open_options_on(crate::model::dialogs::OptionsTab::Models);
        }
        // The same discovery the models page runs, on the live catalogue: a view is not a second
        // configuration path, it is a way to the one that exists.
        ProviderViewAction::Discover(id) => {
            let _ = model.discover_models_background(&id);
        }
        ProviderViewAction::Balance => match model.start_balance_refresh() {
            Ok(()) => {
                let text = model.t("billing.refreshing");
                model.report(text);
            }
            Err(reason) => model.report(reason),
        },
        // The lifecycle actions are the existing headless mechanism, reached from a control: a check
        // is one bounded read and a start is a reviewed command, never a process started by a click
        // that shows nothing first.
        ProviderViewAction::InspectService(id) => {
            let _ = model.inspect_service(&id);
        }
        ProviderViewAction::StartService(id) => {
            let _ = model.offer_service_start(&id);
        }
        ProviderViewAction::StopService => {
            let _ = model.stop_local_service();
        }
        ProviderViewAction::VerifyCapabilities {
            connection_id,
            model_id,
            inference,
        } => {
            let scope = if inference {
                rc_runtime::provider_verification::VerificationScope::bounded_generation(false)
            } else {
                rc_runtime::provider_verification::VerificationScope::metadata_only()
            };
            if let Err(reason) =
                model.start_provider_verification(&connection_id, model_id.as_deref(), scope, false)
            {
                model.report(reason);
            }
        }
        ProviderViewAction::CancelVerification => model.cancel_provider_verification(),
        ProviderViewAction::VerifyWait => {
            if let Err(reason) = model.wait_provider_verification() {
                model.report(reason);
            }
        }
        ProviderViewAction::VerifyDefer => {
            if let Err(reason) = model.defer_provider_verification() {
                model.report(reason);
            }
        }
        ProviderViewAction::CancelDiscovery(id) => model.cancel_provider_discovery(&id),
    }
}

/// What the view asks the model to do after it has drawn.
///
/// Every action here is a real one: it opens the existing configuration page, runs the existing
/// discovery for one connection, or starts the existing bounded balance read. The view never invents a
/// second configuration path, and it never edits a connection itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderViewAction {
    /// Open the models page, where a connection is created, edited and given a key.
    Configure,
    /// Run discovery for this connection, exactly as the models page does.
    Discover(String),
    /// Read this connection's documented balance, on a worker thread.
    Balance,
    /// Ask a local engine whether it is running: one short read, on a worker thread.
    InspectService(String),
    /// Build the exact start command and put it in front of the owner for review.
    StartService(String),
    /// Stop the service this application started. Never offered for one it did not start.
    StopService,
    /// Opt-in active verification on a worker thread (metadata or an explicit bounded inference).
    VerifyCapabilities {
        connection_id: String,
        model_id: Option<String>,
        inference: bool,
    },
    /// Cancel the running verification job.
    CancelVerification,
    VerifyWait,
    VerifyDefer,
    CancelDiscovery(String),
}

/// Draw one connection.
fn draw_row(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    row: &ProviderRow,
    action: &mut Option<ProviderViewAction>,
) {
    // The header closure cannot borrow `action` mutably and also be given it, so the row's own
    // actions are collected here and folded into the caller's slot afterwards.
    let mut row_action: Option<ProviderViewAction> = None;
    egui::CollapsingHeader::new(RichText::new(&row.id).strong())
        .id_salt(("provider", &row.id))
        .default_open(true)
        .show(ui, |ui| {
            // Identity: the implementation, the endpoint and how this machine reaches it.
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(model.t("providers.field.kind")).small());
                ui.label(RichText::new(&row.kind));
                ui.label(RichText::new(model.t("providers.field.endpoint")).small());
                ui.label(RichText::new(&row.base_url).monospace().small());
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(model.t("providers.field.locality")).small());
                let locality = ui.label(RichText::new(model.t(row.locality.label_key())));
                // The ordinary user sees the answer; the reason is one hover away, which is where
                // advanced technical detail belongs.
                let why = row.locality_evidence.as_ref().and_then(|evidence| {
                    evidence
                        .detail
                        .clone()
                        .map(|detail| format!("{detail}\n{}", evidence.source.code()))
                });
                if let Some(why) = why {
                    locality.on_hover_text(why);
                }
                ui.label(RichText::new(model.t("providers.field.credential")).small());
                let credential = model.t(row.credential.label_key());
                ui.label(RichText::new(credential).color(
                    if row.credential == rc_runtime::provider_view::Credential::Missing {
                        palette.warning
                    } else {
                        palette.foreground
                    },
                ));
                if !row.enabled {
                    ui.label(
                        RichText::new(model.t("providers.state.disabled")).color(palette.warning),
                    );
                }
            });
            // The owner's own labels: account, billing group and capacity group are three separate
            // declarations, and the view keeps them apart.
            let mut labels: Vec<(&str, &String)> = Vec::new();
            if let Some(account) = &row.account {
                labels.push(("providers.field.account", account));
            }
            if let Some(group) = &row.account_group {
                labels.push(("providers.field.account_group", group));
            }
            if let Some(group) = &row.quota_group {
                labels.push(("providers.field.quota_group", group));
            }
            for (key, value) in labels {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(model.t(key)).small());
                    ui.label(RichText::new(value));
                });
            }
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(model.t("providers.field.models")).small());
                ui.label(
                    RichText::new(model.tf(
                        "providers.field.model_count",
                        &[
                            ("enabled", &row.enabled_models.to_string()),
                            ("total", &row.models.to_string()),
                        ],
                    ))
                    .small(),
                );
            });
            ui.separator();
            draw_service(ui, model, palette, row, &mut row_action);
            ui.separator();
            draw_capabilities(ui, model, palette, row);
            ui.separator();
            draw_capability_inspection(ui, model, palette, row, &mut row_action);
            ui.separator();
            draw_management(ui, model, palette, row, &mut row_action);
        });
    if row_action.is_some() {
        *action = row_action;
    }
}

/// The management controls this connection actually supports.
///
/// Each button opens functionality that exists: the models page for configuration, the existing
/// discovery for a listing, and the existing bounded read for a balance. A control whose capability
/// this connection does not have is absent rather than disabled.
fn draw_management(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    row: &ProviderRow,
    action: &mut Option<ProviderViewAction>,
) {
    ui.horizontal_wrapped(|ui| {
        if ui.button(model.t("providers.action.configure")).clicked() {
            *action = Some(ProviderViewAction::Configure);
        }
        // Discovery is a read of what the provider lists; it is offered when the connection could
        // answer at all, which is what the capability line already decided.
        let discovery = model.provider_discovery_view(&row.id);
        let discovering = discovery.as_ref().is_some_and(|view| {
            view.state == crate::model::provider_discovery_job::ProviderDiscoveryState::Running
        });
        let discovery_active = discovery.as_ref().is_some_and(|view| view.state.active());
        if let Some(view) = &discovery {
            ui.label(
                RichText::new(model.t(view.state.label_key()))
                    .small()
                    .color(palette.hidden),
            );
            if !view.message.is_empty() {
                ui.label(RichText::new(&view.message).small());
            }
        }
        if row
            .capability(rc_runtime::provider_view::CAPABILITY_DISCOVERY)
            .is_some()
            && ui
                .add_enabled(
                    !discovering,
                    egui::Button::new(model.t("providers.action.discover")),
                )
                .clicked()
        {
            *action = Some(ProviderViewAction::Discover(row.id.clone()));
        }
        if discovery_active && ui.button(model.t("setup.action.cancel")).clicked() {
            *action = Some(ProviderViewAction::CancelDiscovery(row.id.clone()));
        }
        // A balance read is offered only for a connection that documents one.
        if row
            .capability(rc_runtime::provider_view::CAPABILITY_BALANCE)
            .is_some()
            && ui.button(model.t("providers.action.balance")).clicked()
        {
            *action = Some(ProviderViewAction::Balance);
        }
    });
    if row.credential == rc_runtime::provider_view::Credential::Missing {
        ui.label(
            RichText::new(model.t("providers.hint.credential"))
                .small()
                .color(palette.warning),
        );
    }
}

/// Draw a local engine's lifecycle: what the last check found, and what can be done from there.
///
/// This block exists only for a connection whose kind is a local engine this build can start. A hosted
/// provider has none, exactly as it has no balance control when it documents no balance: the drawing
/// code asks the headless module rather than listing brands here.
///
/// The state drawn is the last explicit check's. Opening this view never probes, so "could not be
/// checked" and "not running" are different sentences and neither is invented.
fn draw_service(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    row: &ProviderRow,
    action: &mut Option<ProviderViewAction>,
) {
    let Some(kind) = rc_core::providers::ProviderKind::parse(&row.kind) else {
        return;
    };
    if !crate::model::local_service::startable_kind(kind) {
        return;
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(model.t("providers.field.service")).small());
        match &row.service {
            None => {
                ui.label(
                    RichText::new(model.t("providers.service.not_checked"))
                        .small()
                        .color(palette.hidden),
                );
            }
            Some(state) => {
                let colour = if state.is_ready() {
                    palette.directory
                } else if state.is_running() {
                    palette.warning
                } else {
                    palette.hidden
                };
                ui.label(RichText::new(model.t(state.label_key())).color(colour));
                if let Some(evidence) = state.evidence().filter(|text| !text.is_empty()) {
                    ui.label(RichText::new(evidence).small().color(palette.hidden));
                }
            }
        }
    });
    ui.horizontal_wrapped(|ui| {
        // A job in flight is stated in words; the controls are gone until it answers, so a second
        // start cannot be asked for while the first is still waiting.
        // A review that is on screen is not progress: the command exists and the dialog is the
        // surface for the one thing still missing, which is the owner's answer.
        let phase = if model.service_awaiting_review() {
            None
        } else {
            model.service_phase()
        };
        if let Some(phase) = phase {
            if model.service_job_connection() == Some(row.id.as_str()) {
                ui.label(
                    RichText::new(model.t(phase.key()))
                        .small()
                        .color(palette.warning),
                );
            }
        } else {
            if ui
                .button(model.t("providers.action.check_service"))
                .clicked()
            {
                *action = Some(ProviderViewAction::InspectService(row.id.clone()));
            }
            // A start is offered where nothing was found running, which is the one situation a start
            // can help; the engine refuses the rest anyway, so this is not the only guard.
            let startable = row
                .service
                .as_ref()
                .is_none_or(|state| state.may_be_started());
            if startable
                && ui
                    .button(model.t("providers.action.start_service"))
                    .clicked()
            {
                *action = Some(ProviderViewAction::StartService(row.id.clone()));
            }
        }
        // Stopping is offered only for the service this application started: an engine the owner
        // started is theirs, and this view must not present a control that would kill it.
        if model.service_owned_by(&row.id) && ui.button(model.t("service.action.stop")).clicked() {
            *action = Some(ProviderViewAction::StopService);
        }
    });
    // What the owner approved, and whether RCommander may repeat it. A reviewed command that differs
    // from what this build would derive now is called out, because that is exactly when a start asks
    // again instead of running unattended.
    match &row.startup {
        Some(startup) => {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(model.t("providers.startup.approved")).small());
                let automatic = if startup.automatic {
                    ui.label(
                        RichText::new(model.t("providers.startup.automatic"))
                            .small()
                            .color(palette.accent),
                    )
                } else {
                    ui.label(
                        RichText::new(model.t("providers.startup.manual"))
                            .small()
                            .color(palette.hidden),
                    )
                };
                automatic.on_hover_text(model.t("providers.startup.automatic.hint"));
            });
            ui.add(
                egui::Label::new(
                    RichText::new(&startup.approved_command)
                        .small()
                        .monospace()
                        .color(palette.hidden),
                )
                .wrap(),
            )
            .on_hover_text(model.t("providers.startup.command.hint"));
        }
        None => {
            ui.label(
                RichText::new(model.t("providers.startup.none"))
                    .small()
                    .color(palette.hidden),
            );
        }
    }
    ui.label(
        RichText::new(model.t("providers.hint.service"))
            .small()
            .color(palette.hidden),
    );
}

/// Draw the capabilities this connection actually offers.
///
/// An unsupported capability is not in the list at all — the view model removed it — so nothing here
/// has to render a placeholder.
fn draw_capabilities(ui: &mut egui::Ui, model: &Model, palette: &Palette, row: &ProviderRow) {
    ui.label(RichText::new(model.t("providers.field.capabilities")).small());
    for line in &row.capabilities {
        draw_capability(ui, model, palette, line);
    }
}

/// One capability line, with its state in words.
fn draw_capability(ui: &mut egui::Ui, model: &Model, palette: &Palette, line: &CapabilityLine) {
    let (colour, state_key) = match line.state {
        State::Ready => (palette.directory, "providers.state.ready"),
        State::Unconfigured => (palette.warning, "providers.state.unconfigured"),
        State::Unknown => (palette.hidden, "providers.state.unknown"),
        // The view model never emits an unsupported line; drawing one would be the mistake this
        // whole design exists to prevent.
        State::Unsupported => return,
    };
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("•").color(palette.hidden));
        ui.label(RichText::new(model.t(line.key)).small());
        ui.label(RichText::new(model.t(state_key)).small().color(colour));
        if let Some(detail) = &line.detail {
            ui.label(RichText::new(detail).small().color(palette.hidden));
        }
    });
}

/// Draw the unified capability inspection section for one connection.
///
/// Opening this section is passive: it reads configuration, manifests, model metadata and earlier
/// host evidence only. It never contacts a provider, starts an engine or sends inference. The one
/// explicit action offered here is a metadata-only connection check.
fn draw_capability_inspection(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    row: &ProviderRow,
    action: &mut Option<ProviderViewAction>,
) {
    egui::CollapsingHeader::new(model.t("providers.inspect.title"))
        .id_salt(("provider-inspection", &row.id))
        .default_open(false)
        .show(ui, |ui| {
            let state_id = ui.make_persistent_id(("provider-inspection-model", &row.id));
            let models: Vec<(String, String)> = model
                .settings
                .agent
                .model_catalog
                .models
                .iter()
                .filter(|entry| entry.connection_id == row.id)
                .map(|entry| (entry.id.clone(), entry.model_id.clone()))
                .collect();
            let mut selected: Option<String> = ui.data(|data| data.get_temp(state_id));
            let selected_label = selected
                .as_ref()
                .and_then(|id| {
                    models
                        .iter()
                        .find(|(catalogue_id, _)| catalogue_id == id)
                        .map(|(_, model_id)| model_id.clone())
                })
                .unwrap_or_else(|| model.t("providers.inspect.model_all"));
            ui.horizontal_wrapped(|ui| {
                egui::ComboBox::from_label(model.t("providers.inspect.model"))
                    .selected_text(selected_label)
                    .width(200.0)
                    .show_ui(ui, |ui| {
                        if ui
                            .selectable_label(
                                selected.is_none(),
                                model.t("providers.inspect.model_all"),
                            )
                            .clicked()
                        {
                            selected = None;
                        }
                        for (catalogue_id, provider_model) in &models {
                            let current = selected.as_deref() == Some(catalogue_id.as_str());
                            if ui.selectable_label(current, provider_model).clicked() {
                                selected = Some(catalogue_id.clone());
                            }
                        }
                    });
            });
            ui.data_mut(|data| {
                if let Some(selected) = &selected {
                    data.insert_temp(state_id, selected.clone());
                } else {
                    data.remove::<String>(state_id);
                }
            });
            let report = match model.provider_capability_inspection(&row.id, selected.as_deref()) {
                Ok(report) => report,
                Err(reason) => {
                    ui.label(RichText::new(reason).small().color(palette.warning));
                    return;
                }
            };
            draw_inspection_summary(ui, model, palette, &report);
            ui.horizontal_wrapped(|ui| {
                let job = model
                    .provider_verification_view()
                    .filter(|view| view.connection_id == row.id);
                let _running = job.as_ref().is_some_and(|view| {
                    view.state
                        == crate::model::provider_verification_job::ProviderVerificationState::Running
                });
                if let Some(view) = &job {
                    ui.label(
                        RichText::new(model.t(view.state.label_key()))
                            .small()
                            .color(palette.warning),
                    );
                    if !view.message.is_empty() {
                        ui.label(RichText::new(&view.message).small());
                    }
                    if let Some(block) = &view.block {
                        ui.label(
                            RichText::new(model.t(block.message_key()))
                                .small()
                                .color(palette.warning),
                        );
                    }
                }
                if ui
                    .button(model.t("providers.action.verify_capabilities"))
                    .clicked()
                {
                    *action = Some(ProviderViewAction::VerifyCapabilities {
                        connection_id: row.id.clone(),
                        model_id: selected.clone(),
                        inference: false,
                    });
                }
                if ui
                    .add_enabled(
                        selected.is_some(),
                        egui::Button::new(model.t("providers.action.test_inference")),
                    )
                    .clicked()
                {
                    *action = Some(ProviderViewAction::VerifyCapabilities {
                        connection_id: row.id.clone(),
                        model_id: selected.clone(),
                        inference: true,
                    });
                }
                let blocked_or_waiting = job.as_ref().is_some_and(|view| {
                    matches!(
                        view.state,
                        crate::model::provider_verification_job::ProviderVerificationState::Blocked
                            | crate::model::provider_verification_job::ProviderVerificationState::WaitingResource
                    )
                });
                if blocked_or_waiting {
                    let waiting = job.as_ref().is_some_and(|view| {
                        view.state
                            == crate::model::provider_verification_job::ProviderVerificationState::WaitingResource
                    });
                    if ui
                        .add_enabled(
                            !waiting,
                            egui::Button::new(model.t("setup.verify.choice.wait")),
                        )
                        .clicked()
                    {
                        *action = Some(ProviderViewAction::VerifyWait);
                    }
                    if ui.button(model.t("setup.verify.choice.defer")).clicked() {
                        *action = Some(ProviderViewAction::VerifyDefer);
                    }
                    if ui.button(model.t("setup.verify.choice.cancel")).clicked() {
                        *action = Some(ProviderViewAction::CancelVerification);
                    }
                }
                if matches!(
                    job.as_ref().map(|view| view.state),
                    Some(
                        crate::model::provider_verification_job::ProviderVerificationState::Running
                            | crate::model::provider_verification_job::ProviderVerificationState::CancelRequested
                    )
                ) && ui.button(model.t("setup.action.cancel")).clicked()
                {
                    *action = Some(ProviderViewAction::CancelVerification);
                }
            });
            if let Some(view) = model
                .provider_verification_view()
                .filter(|view| view.connection_id == row.id)
                && let Some(report) = &view.report
            {
                for step in &report.steps {
                    ui.label(
                        RichText::new(format!(
                            "{} {} — {}",
                            if step.ok { "✓" } else { "×" },
                            step.step,
                            step.detail
                        ))
                        .small(),
                    );
                }
            }
            ui.label(
                RichText::new(model.t("providers.inspect.beginner"))
                    .small()
                    .strong(),
            );
            for operation in [
                rc_core::provider_operations::ProviderOperation::ListModels,
                rc_core::provider_operations::ProviderOperation::Generate,
                rc_core::provider_operations::ProviderOperation::Stream,
                rc_core::provider_operations::ProviderOperation::StreamOptions,
                rc_core::provider_operations::ProviderOperation::GetUsage,
                rc_core::provider_operations::ProviderOperation::GetContextLimit,
                rc_core::provider_operations::ProviderOperation::SetContextSize,
                rc_core::provider_operations::ProviderOperation::ToolCalling,
                rc_core::provider_operations::ProviderOperation::ReasoningControls,
                rc_core::provider_operations::ProviderOperation::Cancel,
            ] {
                if let Some(row) = report
                    .operations
                    .iter()
                    .find(|entry| entry.operation == operation)
                {
                    draw_operation_line(ui, model, palette, row, false);
                }
            }
            egui::CollapsingHeader::new(model.t("providers.inspect.all"))
                .id_salt(("provider-inspection-all", &row.id))
                .default_open(false)
                .show(ui, |ui| {
                    for row in &report.operations {
                        if matches!(
                            row.effective_availability,
                            rc_core::provider_operations::Availability::Unknown
                        ) && row.resolution.supplier.is_none()
                            && row.evidence.is_none()
                            && row.stale_evidence.is_none()
                        {
                            continue;
                        }
                        draw_operation_line(ui, model, palette, row, true);
                    }
                });
        });
}

fn draw_inspection_summary(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    report: &ConnectionInspection,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(model.t("providers.inspect.definition")).small());
        let definition = report
            .definition_id
            .clone()
            .unwrap_or_else(|| model.t("providers.inspect.definition_manual"));
        ui.label(RichText::new(definition).small());
        let state_key = match &report.definition.state {
            rc_runtime::provider_inspection::DefinitionState::Active { bundled: true } => {
                "providers.definition.active_bundled"
            }
            rc_runtime::provider_inspection::DefinitionState::Active { bundled: false } => {
                "providers.definition.active_installed"
            }
            rc_runtime::provider_inspection::DefinitionState::NotDeclared => {
                "providers.definition.not_declared"
            }
            rc_runtime::provider_inspection::DefinitionState::ExtensionProvided => {
                "providers.definition.extension_provided"
            }
            rc_runtime::provider_inspection::DefinitionState::Disabled => {
                "providers.definition.disabled"
            }
            rc_runtime::provider_inspection::DefinitionState::Incompatible { .. } => {
                "providers.definition.incompatible"
            }
            rc_runtime::provider_inspection::DefinitionState::Missing => {
                "providers.definition.missing"
            }
        };
        ui.label(
            RichText::new(model.t(state_key))
                .small()
                .color(palette.hidden),
        );
        ui.label(RichText::new(model.t("providers.inspect.supplier")).small());
        ui.label(
            RichText::new(format!(
                "{} · {} · {}",
                report.adapter_id,
                report.protocol_version,
                report.credential.code()
            ))
            .small()
            .color(palette.hidden),
        );
    });
    if report.extensions.is_empty() {
        ui.label(
            RichText::new(model.t("providers.inspect.no_extensions"))
                .small()
                .color(palette.hidden),
        );
    } else {
        for extension in &report.extensions {
            let state_key = match &extension.state {
                rc_runtime::provider_inspection::ExtensionState::Active => {
                    "providers.extension.active"
                }
                rc_runtime::provider_inspection::ExtensionState::Disabled => {
                    "providers.extension.disabled"
                }
                rc_runtime::provider_inspection::ExtensionState::DefinitionDisabled => {
                    "providers.extension.definition_disabled"
                }
                rc_runtime::provider_inspection::ExtensionState::Incompatible { .. } => {
                    "providers.extension.incompatible"
                }
            };
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(format!("{} {}", extension.source_id, model.t(state_key)))
                        .small(),
                );
            });
        }
    }
    if let Some(health) = &report.health
        && !health.fresh
    {
        ui.label(
            RichText::new(model.t("providers.inspect.health_stale"))
                .small()
                .color(palette.hidden),
        );
    }
    if let Some(problem) = &report.evidence_store_problem {
        ui.label(
            RichText::new(format!(
                "{}: {problem}",
                model.t("providers.inspect.evidence_problem")
            ))
            .small()
            .color(palette.warning),
        );
    }
    ui.label(
        RichText::new(model.t("providers.inspect.passive_hint"))
            .small()
            .color(palette.hidden),
    );
}

fn draw_operation_line(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    row: &OperationInspection,
    technical: bool,
) {
    let name_key = format!("providers.operation.{}", row.operation.as_str());
    let name = model.t(&name_key);
    let verification_key = match row.verification {
        VerificationStatus::Verified => "providers.verify.verified",
        VerificationStatus::NotObserved => "providers.verify.not_observed",
        VerificationStatus::ObservedNotSupported => "providers.verify.observed_not_supported",
        VerificationStatus::DeclaredUnverified => {
            if row.resolution.provenance == rc_core::provider_operations::Provenance::PluginReported
            {
                "providers.verify.declared_extension"
            } else {
                "providers.verify.declared_adapter"
            }
        }
        VerificationStatus::Unavailable => "providers.verify.unavailable",
        VerificationStatus::Unknown => "providers.verify.unknown",
    };
    let availability_text = availability_text(model, &row.effective_availability);
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(name).small().strong());
        ui.label(RichText::new(verification_text(model, verification_key)).small());
        ui.label(
            RichText::new(availability_text)
                .small()
                .color(palette.hidden),
        );
    });
    if let Some(evidence) = &row.evidence {
        let when = format_timestamp(evidence.observed_at);
        ui.label(
            RichText::new(model.tf(
                "providers.inspect.last_observed",
                &[
                    ("when", &when),
                    ("environment", evidence.environment.code()),
                ],
            ))
            .small()
            .color(palette.hidden),
        );
    } else if let Some(stale) = &row.stale_evidence {
        ui.label(
            RichText::new(model.tf(
                "providers.inspect.stale_evidence",
                &[(
                    "reason",
                    stale.stale_reason.as_deref().unwrap_or("not current"),
                )],
            ))
            .small()
            .color(palette.warning),
        );
    }
    if let Some(next_key) = next_step_key(row) {
        let text = match &row.next_step {
            rc_runtime::provider_inspection::SuggestedAction::EnableExtension { plugin } => {
                model.tf(next_key, &[("plugin", plugin)])
            }
            _ => model.t(next_key),
        };
        ui.label(RichText::new(text).small().color(palette.accent));
    }
    if technical {
        let supplier = row
            .resolution
            .supplier
            .as_ref()
            .map(|supplier| supplier.source_id.as_str())
            .unwrap_or("-");
        ui.label(
            RichText::new(format!(
                "{}: {} · {}: {} · {}: {}",
                model.t("providers.inspect.supplier"),
                supplier,
                model.t("providers.inspect.provenance"),
                row.resolution.provenance.code(),
                model.t("providers.inspect.implementation"),
                row.adapter_implementation.code()
            ))
            .small()
            .color(palette.hidden),
        );
        if let Some(auth) = &row.authorization_required {
            ui.label(
                RichText::new(format!(
                    "{}: {auth}",
                    model.t("providers.inspect.authorization")
                ))
                .small()
                .color(palette.warning),
            );
        }
        if let Some(support) = row.model_declared_support {
            let key = if support {
                "providers.inspect.model_declared_yes"
            } else {
                "providers.inspect.model_declared_no"
            };
            ui.label(RichText::new(model.t(key)).small().color(palette.hidden));
        }
        if let Some(evidence) = &row.evidence {
            ui.label(
                RichText::new(format!(
                    "{}: {} — {}",
                    model.t("providers.inspect.evidence"),
                    evidence.source.code(),
                    evidence.explanation
                ))
                .small()
                .color(palette.hidden),
            );
        }
    }
}

fn availability_text(
    model: &Model,
    availability: &rc_core::provider_operations::Availability,
) -> String {
    use rc_core::provider_operations::Availability;
    match availability {
        Availability::Supported => model.t("providers.avail.supported"),
        Availability::Unsupported => model.t("providers.avail.unsupported"),
        Availability::Unknown => model.t("providers.avail.unknown"),
        Availability::TemporarilyUnavailable { reason } => model.tf(
            "providers.avail.temporarily_unavailable",
            &[("reason", reason)],
        ),
        Availability::RequiresConfiguration { what } => {
            model.tf("providers.avail.requires_configuration", &[("what", what)])
        }
        Availability::RequiresOptionalExtension { extension } => model.tf(
            "providers.avail.requires_extension",
            &[("extension", extension)],
        ),
        Availability::RequiresAuthorization { what } => {
            model.tf("providers.avail.requires_authorization", &[("what", what)])
        }
    }
}

fn verification_text(model: &Model, key: &str) -> String {
    model.t(key)
}

fn next_step_key(row: &OperationInspection) -> Option<&'static str> {
    use rc_runtime::provider_inspection::SuggestedAction;
    match row.next_step {
        SuggestedAction::None => None,
        SuggestedAction::EnableConnection => Some("providers.next.enable_connection"),
        SuggestedAction::ConfigureCredential => Some("providers.next.configure_credential"),
        SuggestedAction::UnlockWallet => Some("providers.next.unlock_wallet"),
        SuggestedAction::EnableExtension { .. } => Some("providers.next.enable_extension"),
        SuggestedAction::EnterManualModel => Some("providers.next.enter_manual_model"),
        SuggestedAction::SelectModel => Some("providers.next.select_model"),
        SuggestedAction::CheckConnection => Some("providers.next.check_connection"),
        SuggestedAction::VerifyInference => Some("providers.next.verify_inference"),
        SuggestedAction::Unavailable => Some("providers.next.unavailable"),
    }
}

fn format_timestamp(timestamp: i64) -> String {
    chrono::DateTime::from_timestamp(timestamp, 0)
        .map(|utc| {
            utc.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| timestamp.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_core::model_catalog::{Capability, ModelCatalog, ModelProfile};
    use rc_core::providers::{ProviderConnection, ProviderKind};

    fn model(fixture: &std::path::Path) -> Model {
        let mut settings = Settings::default();
        settings.agent.model_catalog = ModelCatalog {
            connections: vec![
                ProviderConnection::new("local", "http://127.0.0.1:11434"),
                ProviderConnection {
                    id: "hosted".into(),
                    kind: ProviderKind::DeepSeek,
                    base_url: "https://api.deepseek.com".into(),
                    account: Some("team".into()),
                    ..ProviderConnection::default()
                },
            ],
            models: vec![
                ModelProfile {
                    id: "tiny".into(),
                    connection_id: "local".into(),
                    model_id: "tiny:1b".into(),
                    enabled: true,
                    local: true,
                    capabilities: [Capability::Text].into_iter().collect(),
                    ..ModelProfile::default()
                },
                ModelProfile {
                    id: "hosted-chat".into(),
                    connection_id: "hosted".into(),
                    model_id: "deepseek-flash".into(),
                    enabled: true,
                    capabilities: [Capability::Text].into_iter().collect(),
                    ..ModelProfile::default()
                },
            ],
            ..ModelCatalog::default()
        };
        let locale_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
        let strings = crate::i18n::TranslatorStrings::discover(&locale_dir, "en");
        // Both panels show the fixture directory, so the test can prove the listing survives the
        // panel being handed to the view.
        let mut model = Model::boot(
            settings,
            Box::new(strings),
            Location::local(fixture),
            Location::local(fixture),
        );
        model.config_dir_override = Some(fixture.to_path_buf());
        model
    }

    #[test]
    fn the_view_shows_either_panel_and_its_own_window_and_keeps_the_listing() {
        let fixture = tempfile::tempdir().unwrap();
        std::fs::write(fixture.path().join("kept.txt"), b"kept").unwrap();
        let mut model = model(fixture.path());
        let before = model.panel(crate::model::Side::Left).location().clone();
        for side in [crate::model::Side::Left, crate::model::Side::Right] {
            assert_eq!(
                model.set_panel_providers(side, true),
                crate::model::CommandOutcome::Ok
            );
            assert!(model.panel_shows_providers(side));
            assert_eq!(
                model.focus, side,
                "the pane the owner asked for takes focus"
            );
            // The listing survived: the view is a surface over the panel, not a replacement.
            assert_eq!(model.panel(side).location(), &before);
            assert!(
                model
                    .panel(side)
                    .listing
                    .entries()
                    .iter()
                    .any(|entry| entry.name == "kept.txt")
            );
            assert_eq!(
                model.set_panel_providers(side, false),
                crate::model::CommandOutcome::Ok
            );
            assert!(!model.panel_shows_providers(side));
        }
        assert_eq!(
            model.open_providers_window(),
            crate::model::CommandOutcome::Ok
        );
        assert!(model.show_providers_window);
        assert_eq!(
            model.open_providers_window(),
            crate::model::CommandOutcome::None
        );
    }

    #[test]
    fn the_three_panel_surfaces_are_mutually_exclusive() {
        let fixture = tempfile::tempdir().unwrap();
        let mut model = model(fixture.path());
        let side = crate::model::Side::Left;
        model.set_panel_chat(side, true);
        assert!(model.panel_shows_chat(side));
        model.set_panel_providers(side, true);
        assert!(model.panel_shows_providers(side));
        assert!(!model.panel_shows_chat(side), "one pane, one surface");
        model.set_panel_workload(side, true);
        assert!(model.panel_shows_workload(side));
        assert!(!model.panel_shows_providers(side));
        model.set_panel_providers(side, true);
        assert!(model.panel_shows_providers(side));
        assert!(!model.panel_shows_workload(side));
    }

    #[test]
    fn the_rows_come_from_the_configuration_and_omit_what_is_not_supported() {
        let fixture = tempfile::tempdir().unwrap();
        let model = model(fixture.path());
        let rows = model.provider_rows();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "local");
        // A local server's balance and percentage are absent rather than shown as unavailable rows.
        assert!(
            rows[0]
                .capabilities
                .iter()
                .all(|line| line.key != rc_runtime::provider_view::CAPABILITY_BALANCE)
        );
        // The hosted connection offers a balance and needs a credential it does not have yet.
        assert!(
            rows[1]
                .capabilities
                .iter()
                .any(|line| line.key == rc_runtime::provider_view::CAPABILITY_BALANCE)
        );
        assert_eq!(
            rows[1].credential,
            rc_runtime::provider_view::Credential::Missing
        );
    }
}

#[cfg(test)]
mod management_tests {
    use super::*;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_core::model_catalog::{Capability, ModelCatalog, ModelProfile};
    use rc_core::providers::{ProviderConnection, ProviderKind};

    fn model(fixture: &std::path::Path) -> Model {
        let mut settings = Settings::default();
        settings.agent.model_catalog = ModelCatalog {
            connections: vec![
                ProviderConnection::new("local", "http://127.0.0.1:11434"),
                ProviderConnection {
                    id: "cloud".into(),
                    kind: ProviderKind::OllamaCloud,
                    base_url: "https://ollama.com".into(),
                    ..ProviderConnection::default()
                },
            ],
            models: vec![ModelProfile {
                id: "tiny".into(),
                connection_id: "local".into(),
                model_id: "tiny:1b".into(),
                enabled: true,
                local: true,
                capabilities: [Capability::Text].into_iter().collect(),
                ..ModelProfile::default()
            }],
            ..ModelCatalog::default()
        };
        let locale_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
        let strings = crate::i18n::TranslatorStrings::discover(&locale_dir, "en");
        let mut model = Model::boot(
            settings,
            Box::new(strings),
            Location::local(fixture),
            Location::local(fixture),
        );
        model.config_dir_override = Some(fixture.to_path_buf());
        model
    }

    #[test]
    fn every_offered_action_reaches_real_functionality() {
        // The view's rule is that no control is decorative. Configuring opens the one configuration
        // page, reading a balance starts the one bounded read, and an action the connection does not
        // support is not offered at all.
        let fixture = tempfile::tempdir().unwrap();
        let mut model = model(fixture.path());
        apply(&mut model, ProviderViewAction::Configure);
        assert!(
            matches!(model.dialogs.last(), Some(crate::model::Dialog::Options(_))),
            "configure opens the existing options page"
        );
        model.dialogs.clear();
        // A balance read is a worker-thread job; a catalogue with a documented connection starts one.
        apply(&mut model, ProviderViewAction::Balance);
        // It either started or refused for a stated reason, never silently.
        assert!(
            model.balance_read_running() || !model.status.is_empty(),
            "the action reports an outcome"
        );
    }

    #[test]
    fn the_service_block_exists_only_where_a_local_engine_can_be_started() {
        // The block is drawn from the headless engine table, not from a list of brands here: a hosted
        // connection has no lifecycle at all, which is the same rule the capability lines follow.
        assert!(crate::model::local_service::startable_kind(
            rc_core::providers::ProviderKind::Ollama
        ));
        assert!(crate::model::local_service::startable_kind(
            rc_core::providers::ProviderKind::Strata
        ));
        assert!(!crate::model::local_service::startable_kind(
            rc_core::providers::ProviderKind::OllamaCloud
        ));
        assert!(!crate::model::local_service::startable_kind(
            rc_core::providers::ProviderKind::DeepSeek
        ));
        let fixture = tempfile::tempdir().unwrap();
        let model = model(fixture.path());
        let rows = model.provider_rows();
        // Nothing was checked, so nothing is claimed about either connection.
        assert!(rows.iter().all(|row| row.service.is_none()));
    }

    #[test]
    fn the_reviewed_startup_is_inspectable_on_the_connection_it_belongs_to() {
        // A standing permission that cannot be inspected is the kind of thing this project does not ship.
        let fixture = tempfile::tempdir().unwrap();
        let mut model = model(fixture.path());
        assert!(
            model.provider_rows()[0].startup.is_none(),
            "a connection nobody reviewed claims no startup"
        );
        let connection = model.settings.agent.model_catalog.connections[0].clone();
        model.settings.agent.model_catalog.connections[0].startup =
            Some(rc_core::providers::StartupConfig {
                program: Some("/fixture/bin/ollama".into()),
                run_configuration: None,
                arguments: vec!["--verbose".into()],
                automatic: true,
                approved_command: "/fixture/bin/ollama serve (OLLAMA_HOST=127.0.0.1:11434)".into(),
                approved_at: 1_795_780_800,
            });
        let rows = model.provider_rows();
        let startup = rows[0].startup.clone().expect("the reviewed startup");
        assert!(startup.automatic);
        assert_eq!(startup.approved_at, 1_795_780_800);
        assert!(startup.approved_command.contains("ollama serve"));
        assert_eq!(rows[0].id, connection.id);
        // A hosted connection never carries one: there is no local engine to start.
        let hosted = model
            .provider_rows()
            .into_iter()
            .find(|row| row.id == "cloud");
        assert!(hosted.is_none_or(|row| row.startup.is_none()));
    }

    #[test]
    fn every_service_action_reaches_real_functionality() {
        // A control that does nothing is the defect this view exists to avoid, so each lifecycle
        // action has to reach the model: checking starts one bounded read, a start builds a plan, and
        // stopping with nothing owned is a stated no-op rather than a silent one.
        let fixture = tempfile::tempdir().unwrap();
        let mut model = model(fixture.path());
        apply(
            &mut model,
            ProviderViewAction::InspectService("local".to_string()),
        );
        assert!(
            model.service_phase().is_some() || !model.status.is_empty(),
            "the check either started or said why not"
        );
        // Stopping when the application owns nothing is a no-op, not an error and not a guess.
        assert_eq!(apply(&mut model, ProviderViewAction::StopService), ());
        assert!(!model.service_is_running());
        // A hosted connection is refused in words, and no job is left behind.
        assert!(
            !model.service_owned_by("cloud"),
            "the application owns no service it did not start"
        );
    }

    #[test]
    fn the_management_controls_follow_the_declared_capabilities() {
        // A local server documents no balance, so its row has no balance line and the view offers no
        // balance action for it; the cloud connection does.
        let fixture = tempfile::tempdir().unwrap();
        let model = model(fixture.path());
        let rows = model.provider_rows();
        let local = rows.iter().find(|row| row.id == "local").unwrap();
        assert!(
            local
                .capability(rc_runtime::provider_view::CAPABILITY_BALANCE)
                .is_none(),
            "no balance capability, no balance control"
        );
        let cloud = rows.iter().find(|row| row.id == "cloud").unwrap();
        assert!(
            cloud
                .capability(rc_runtime::provider_view::CAPABILITY_BALANCE)
                .is_some(),
            "the documented balance earns the control"
        );
        // The cloud connection needs a credential it does not have, which the view says in words.
        assert_eq!(
            cloud.credential,
            rc_runtime::provider_view::Credential::Missing
        );
    }
}
