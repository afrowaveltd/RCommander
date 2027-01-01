//! CORE.UX.1 native agent activity area, internal read-only terminal views and structured dialogs.
//!
//! The terminal views render only actual bounded events recorded by `rc_runtime::agent_activity`.
//! Operations that expose only events or a final result carry a visible limitation label instead
//! of fabricated output. Permission and user-question requests are presented in ordinary
//! RCommander dialogs; the user never types directly into an agent's terminal.

use crate::model::{Model, PanelSurface, Side};
use crate::theme::Palette;
use egui::RichText;
use rc_runtime::agent_activity::{ActivityOutputMode, ActivityState, ActivityStream};

enum Action {
    Select(String),
    OpenLeft(String),
    OpenRight(String),
    OpenWindow(String),
    CloseView(String),
    ClosePanel(Side),
    CloseWindow,
    Refresh,
    ToggleRequestForm,
    RequestOperation,
    ResolvePermission(String, bool),
    AnswerQuestion(String),
    CancelProcess(String),
    RestoreWindow,
    ShowObservedDemo(ActivityOutputMode),
}

fn state_label(model: &Model, state: ActivityState) -> String {
    model.t(state.label_key()).to_string()
}

fn output_mode_label(model: &Model, mode: ActivityOutputMode) -> String {
    model.t(mode.label_key()).to_string()
}

fn stream_label(model: &Model, stream: ActivityStream) -> String {
    let key = format!("activity.stream.{}", stream.code());
    model.t(&key).to_string()
}

fn state_color(palette: &Palette, state: ActivityState) -> egui::Color32 {
    match state {
        ActivityState::Running => palette.accent,
        ActivityState::WaitingForDependency
        | ActivityState::WaitingForUserAnswer
        | ActivityState::WaitingForPermission
        | ActivityState::Paused => palette.warning,
        ActivityState::Completed => palette.directory,
        ActivityState::Failed => palette.warning,
        ActivityState::Cancelled => palette.hidden,
    }
}

/// Compact activity strip drawn at the bottom of the application. It lists individually
/// identifiable agent processes and offers to open one in either panel or its own window.
pub fn strip(ui: &mut egui::Ui, model: &mut Model, palette: &Palette) {
    let mut actions: Vec<Action> = Vec::new();
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(model.t("activity.area")).small().strong());
        if model.activity.processes.is_empty() {
            ui.label(
                RichText::new(model.t("activity.none"))
                    .small()
                    .color(palette.hidden),
            );
        }
        let processes = model.activity.processes.clone();
        for process in processes.iter().take(8) {
            let selected = model.activity.selected_id.as_deref() == Some(process.id.as_str());
            let text = format!(
                "{} · {} · {}",
                process.agent_id,
                state_label(model, process.state),
                clip_text(&process.objective, 48)
            );
            let response = ui
                .selectable_label(
                    selected,
                    RichText::new(text).color(state_color(palette, process.state)),
                )
                .on_hover_text(format!(
                    "{}: {}\n{}",
                    model.t("activity.id"),
                    process.id,
                    process.objective
                ));
            if response.clicked() {
                actions.push(Action::Select(process.id.clone()));
            }
            if selected {
                if ui.small_button(model.t("activity.open_left")).clicked() {
                    actions.push(Action::OpenLeft(process.id.clone()));
                }
                if ui.small_button(model.t("activity.open_right")).clicked() {
                    actions.push(Action::OpenRight(process.id.clone()));
                }
                if ui.small_button(model.t("activity.open_window")).clicked() {
                    actions.push(Action::OpenWindow(process.id.clone()));
                }
            }
        }
        if model.activity.permission_prompt.is_some() {
            ui.label(
                RichText::new(model.t("activity.permission_pending"))
                    .small()
                    .color(palette.warning),
            );
        }
        if ui.small_button(model.t("activity.start")).clicked() {
            actions.push(Action::ToggleRequestForm);
        }
    });
    for action in actions {
        dispatch_action(model, action);
    }
}

/// Detached activity window. Closing the window only hides the view; the process keeps running.
pub fn window(ctx: &egui::Context, model: &mut Model, palette: &Palette) {
    if !model.show_activity_window {
        return;
    }
    let mut open = true;
    let mut action: Option<Action> = None;
    let process_id = model
        .activity_window_process
        .clone()
        .or_else(|| model.activity.selected_id.clone());
    egui::Window::new(model.t("activity.window_title"))
        .open(&mut open)
        .resizable(true)
        .default_size([720.0, 460.0])
        .show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button(model.t("activity.restore")).clicked() {
                    action = Some(Action::RestoreWindow);
                }
                if ui.button(model.t("activity.close_view")).clicked() {
                    action = Some(Action::CloseWindow);
                }
                if ui.button(model.t("cmd.refresh")).clicked() {
                    action = Some(Action::Refresh);
                }
                ui.label(model.t("activity.data_only_note"));
            });
            ui.separator();
            if let Some(process_id) = &process_id {
                process_body(ui, model, palette, process_id, &mut action);
            } else {
                ui.label(model.t("activity.none"));
            }
        });
    if !open {
        action = Some(Action::CloseWindow);
    }
    if let Some(action) = action {
        dispatch_action(model, action);
    }
}

/// Embedded activity view inside a panel (left or right).
pub fn embedded(ui: &mut egui::Ui, model: &mut Model, palette: &Palette, side: Side) {
    let header = crate::ui::panel_bar::surface_header(
        ui,
        model,
        palette,
        Some(side),
        PanelSurface::Activity,
    );
    if crate::ui::panel_bar::apply(model, Some(side), PanelSurface::Activity, header) {
        return;
    }
    let mut action: Option<Action> = None;
    let process_id = model.panel(side).activity_process.clone();
    ui.horizontal_wrapped(|ui| {
        if ui.button(model.t("activity.close_view")).clicked() {
            action = Some(Action::ClosePanel(side));
        }
        if ui.button(model.t("cmd.refresh")).clicked() {
            action = Some(Action::Refresh);
        }
        ui.label(
            RichText::new(model.t("activity.data_only_note"))
                .small()
                .color(palette.hidden),
        );
    });
    ui.separator();
    if let Some(process_id) = &process_id {
        process_body(ui, model, palette, process_id, &mut action);
    } else {
        ui.label(model.t("activity.none"));
    }
    if let Some(action) = action {
        dispatch_action(model, action);
    }
}

fn process_body(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    process_id: &str,
    action: &mut Option<Action>,
) {
    let Some(process) = model.activity_process(process_id).cloned() else {
        ui.label(model.t("activity.process_missing"));
        return;
    };
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(format!(
                "{} · {}",
                process.agent_id,
                state_label(model, process.state)
            ))
            .strong()
            .color(state_color(palette, process.state)),
        );
        ui.label(
            RichText::new(format!(
                "{}: {}",
                model.t("activity.output_mode"),
                output_mode_label(model, process.output_mode)
            ))
            .small(),
        );
    });
    ui.label(&process.objective);
    ui.label(
        RichText::new(model.t(process.output_mode.limitation_key()))
            .small()
            .color(palette.hidden),
    );
    ui.horizontal_wrapped(|ui| {
        ui.label(format!("{}: {}", model.t("activity.id"), process.id));
        if let Some(pid) = process.pid {
            ui.label(format!("PID: {pid}"));
        }
        if let Some(exit_code) = process.exit_code {
            ui.label(format!("exit: {exit_code}"));
        }
        if let Some(error) = &process.error_code {
            ui.label(RichText::new(format!("error: {error}")).color(palette.warning));
        }
    });
    if let Some(reason) = &process.waiting_reason {
        let key = if process.state == ActivityState::WaitingForUserAnswer {
            "activity.waiting_answer_hint"
        } else if process.state == ActivityState::WaitingForPermission {
            "activity.waiting_permission_hint"
        } else {
            "activity.waiting_reason"
        };
        ui.label(RichText::new(format!("{}: {reason}", model.t(key))).color(palette.warning));
    }
    if let Some(result) = &process.result_summary {
        ui.label(format!("{}: {result}", model.t("activity.result")));
    }
    ui.horizontal_wrapped(|ui| {
        if !process.state.is_terminal()
            && ui
                .small_button(model.t("activity.cancel_process"))
                .clicked()
        {
            *action = Some(Action::CancelProcess(process.id.clone()));
        }
        if ui.small_button(model.t("activity.close_view")).clicked() {
            *action = Some(Action::CloseView(process.id.clone()));
        }
        if ui.small_button(model.t("activity.open_left")).clicked() {
            *action = Some(Action::OpenLeft(process.id.clone()));
        }
        if ui.small_button(model.t("activity.open_right")).clicked() {
            *action = Some(Action::OpenRight(process.id.clone()));
        }
        if ui.small_button(model.t("activity.open_window")).clicked() {
            *action = Some(Action::OpenWindow(process.id.clone()));
        }
    });
    ui.separator();
    ui.label(RichText::new(model.t("activity.terminal")).strong());
    let events = model.activity_events(process_id);
    if events.is_empty() {
        ui.label(
            RichText::new(model.t("activity.terminal_empty"))
                .small()
                .color(palette.hidden),
        );
        return;
    }
    egui::ScrollArea::vertical()
        .id_salt(("activity_terminal", process_id))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for event in events
                .iter()
                .rev()
                .take(240)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
            {
                let color = match event.stream {
                    ActivityStream::Stderr | ActivityStream::Error => palette.warning,
                    ActivityStream::Permission => palette.warning,
                    ActivityStream::Result | ActivityStream::State => palette.directory,
                    _ => palette.foreground,
                };
                ui.label(
                    RichText::new(format!(
                        "[{}] {}",
                        stream_label(model, event.stream),
                        event.text
                    ))
                    .monospace()
                    .small()
                    .color(color),
                );
            }
        });
}

/// Structured permission dialog. Only explicit permission requests trigger this dialog; terminal
/// output and document content never do. Uses ordinary RCommander buttons, no terminal input.
pub fn permission_dialog(ctx: &egui::Context, model: &mut Model, palette: &Palette) {
    let Some(process_id) = model.activity.permission_prompt.clone() else {
        return;
    };
    let Some(process) = model.activity_process(&process_id).cloned() else {
        return;
    };
    let Some(permission) = process.pending_permission.clone() else {
        return;
    };
    let mut action: Option<Action> = None;
    egui::Window::new(model.t("activity.permission_title"))
        .collapsible(false)
        .resizable(false)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            ui.label(
                RichText::new(format!(
                    "{}: {}",
                    model.t("activity.agent"),
                    process.agent_id
                ))
                .strong(),
            );
            ui.label(format!(
                "{}: {}",
                model.t("activity.objective"),
                process.objective
            ));
            ui.label(format!(
                "{}: {}",
                model.t("activity.operation"),
                permission.operation
            ));
            ui.label(format!(
                "{}: {}",
                model.t("activity.command"),
                permission.command_preview
            ));
            ui.label(format!(
                "{}: {}",
                model.t("activity.workspace"),
                permission.workspace
            ));
            ui.label(RichText::new(&permission.consequence).color(palette.warning));
            ui.label(model.t("activity.permission_data_only"));
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                if ui.button(model.t("activity.allow_once")).clicked() {
                    action = Some(Action::ResolvePermission(process_id.clone(), true));
                }
                if ui.button(model.t("activity.deny")).clicked() {
                    action = Some(Action::ResolvePermission(process_id.clone(), false));
                }
            });
        });
    if let Some(action) = action {
        dispatch_action(model, action);
    }
}

/// Structured user-question dialog (e.g. an agent asks which toolchain to use). The answer field
/// belongs to this RCommander dialog, not to the agent's terminal.
pub fn question_dialog(ctx: &egui::Context, model: &mut Model, palette: &Palette) {
    let Some(process_id) = model.activity.question_prompt.clone() else {
        return;
    };
    let Some(process) = model.activity_process(&process_id).cloned() else {
        return;
    };
    let mut action: Option<Action> = None;
    egui::Window::new(model.t("activity.question_title"))
        .collapsible(false)
        .resizable(false)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            ui.label(format!(
                "{}: {}",
                model.t("activity.agent"),
                process.agent_id
            ));
            ui.label(
                RichText::new(
                    process
                        .waiting_reason
                        .clone()
                        .unwrap_or_else(|| model.t("activity.question_generic").to_string()),
                )
                .strong(),
            );
            ui.label(
                RichText::new(model.t("activity.question_data_only"))
                    .small()
                    .color(palette.hidden),
            );
            let hint = model.t("activity.answer_hint").to_string();
            ui.add(
                egui::TextEdit::singleline(&mut model.activity.answer_text)
                    .desired_width(360.0)
                    .hint_text(hint),
            );
            if ui.button(model.t("activity.send_answer")).clicked() {
                action = Some(Action::AnswerQuestion(process_id.clone()));
            }
        });
    if let Some(action) = action {
        dispatch_action(model, action);
    }
}

/// Request form for demonstrating a real broker-approved local developer operation.
pub fn request_window(ctx: &egui::Context, model: &mut Model, palette: &Palette) {
    if !model.activity.show_request_form {
        return;
    }
    model.activity_ensure_form_defaults();
    let mut open = true;
    let mut action: Option<Action> = None;
    egui::Window::new(model.t("activity.request_title"))
        .open(&mut open)
        .resizable(false)
        .show(ctx, |ui| {
            ui.label(model.t("activity.request_help"));
            ui.horizontal(|ui| {
                ui.label(model.t("activity.agent"));
                ui.add(
                    egui::TextEdit::singleline(&mut model.activity.request_agent)
                        .desired_width(160.0),
                );
            });
            ui.horizontal(|ui| {
                ui.label(model.t("activity.operation"));
                egui::ComboBox::from_label(model.t("activity.operation"))
                    .selected_text(model.activity.request_operation.clone())
                    .show_ui(ui, |ui| {
                        for spec in Model::activity_operations() {
                            ui.selectable_value(
                                &mut model.activity.request_operation,
                                spec.id.to_string(),
                                format!("{} — {}", spec.id, spec.description),
                            );
                        }
                    });
            });
            ui.horizontal(|ui| {
                ui.label(model.t("activity.workspace"));
                ui.add(
                    egui::TextEdit::singleline(&mut model.activity.request_workspace)
                        .desired_width(420.0),
                );
            });
            ui.label(model.t("activity.request_permission_note"));
            if let Some(notice) = &model.activity.notice {
                ui.label(RichText::new(notice).color(palette.warning));
            }
            ui.horizontal(|ui| {
                if ui.button(model.t("activity.request_send")).clicked() {
                    action = Some(Action::RequestOperation);
                }
                if ui
                    .button(model.t("activity.observed_events_demo"))
                    .clicked()
                {
                    action = Some(Action::ShowObservedDemo(ActivityOutputMode::EventsOnly));
                }
                if ui.button(model.t("activity.observed_final_demo")).clicked() {
                    action = Some(Action::ShowObservedDemo(
                        ActivityOutputMode::FinalResultOnly,
                    ));
                }
            });
        });
    if !open {
        model.activity.show_request_form = false;
    }
    if let Some(action) = action {
        dispatch_action(model, action);
    }
    let _ = palette;
}

fn clip_text(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        return value.to_string();
    }
    let mut out: String = value.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// The single action dispatcher used by every GUI activity control. Tests exercise this path
/// instead of calling model methods directly where practical.
fn dispatch_action(model: &mut Model, action: Action) {
    match action {
        Action::Select(id) => model.activity_select(&id),
        Action::OpenLeft(id) => model.activity_open_in_panel(Side::Left, &id),
        Action::OpenRight(id) => model.activity_open_in_panel(Side::Right, &id),
        Action::OpenWindow(id) => model.activity_open_window(&id),
        Action::CloseView(id) => model.activity_close_view(&id),
        Action::ClosePanel(side) => model.activity_close_panel(side),
        Action::CloseWindow => model.activity_close_window(),
        Action::Refresh => {
            model.activity_refresh();
        }
        Action::ToggleRequestForm => {
            model.activity.show_request_form = !model.activity.show_request_form;
            model.activity_ensure_form_defaults();
        }
        Action::RequestOperation => {
            let agent = model.activity.request_agent.trim().to_string();
            let operation = model.activity.request_operation.trim().to_string();
            let workspace = model.activity.request_workspace.trim().to_string();
            model.activity_request_operation(&agent, &operation, &workspace);
            model.activity.show_request_form = false;
        }
        Action::ResolvePermission(id, approve) => {
            model.activity_resolve_permission(&id, approve);
        }
        Action::AnswerQuestion(id) => {
            let answer = model.activity.answer_text.clone();
            model.activity_answer_question(&id, &answer);
        }
        Action::CancelProcess(id) => {
            model.activity_cancel_process(&id);
        }
        Action::RestoreWindow => {
            let _ = model.restore_panel_surface(PanelSurface::Activity);
        }
        Action::ShowObservedDemo(mode) => {
            model.activity_record_observed_demo(mode);
            model.activity.show_request_form = false;
        }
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
    use std::time::{Duration, Instant};

    fn fixture() -> (tempfile::TempDir, Model) {
        let dir = tempfile::tempdir().unwrap();
        let files = dir.path().join("files");
        let other = dir.path().join("other");
        std::fs::create_dir_all(&files).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let locale_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
        let mut model = Model::boot(
            Settings::default(),
            Box::new(crate::i18n::TranslatorStrings::discover(&locale_dir, "en")),
            Location::local(&files),
            Location::local(&other),
        );
        let profile = dir.path().join("profile");
        std::fs::create_dir_all(&profile).unwrap();
        model.config_dir_override = Some(profile.clone());
        let store = SqliteTaskStore::open_for_profile(
            profile.join(SESSION_DATABASE_FILE),
            &profile_identity(&profile),
        )
        .unwrap();
        model.durable_task_store = Some(store);
        (dir, model)
    }

    #[test]
    fn activity_dispatcher_opens_independent_panels_detaches_restores_and_closes_without_cancelling()
     {
        let (dir, mut model) = fixture();
        let workspace = dir.path().join("files");
        // Request a real local developer operation as an agent: it waits for the permission dialog
        // and nothing is spawned.
        assert!(model.activity_request_operation(
            "agent:qwen",
            "rustc_version",
            &workspace.to_string_lossy()
        ));
        model.activity_refresh();
        let first = model.activity.processes[0].clone();
        assert_eq!(first.state, ActivityState::WaitingForPermission);
        // A second observed operation-only process is observable independently.
        model.activity_record_observed_demo(ActivityOutputMode::FinalResultOnly);
        model.activity_refresh();
        let processes = model.activity.processes.clone();
        assert_eq!(processes.len(), 2);
        let second = processes
            .iter()
            .find(|row| row.id != first.id)
            .cloned()
            .unwrap();
        assert_eq!(second.output_mode, ActivityOutputMode::FinalResultOnly);
        // Open first in left panel, second in right panel: independent views.
        dispatch_action(&mut model, Action::OpenLeft(first.id.clone()));
        dispatch_action(&mut model, Action::OpenRight(second.id.clone()));
        assert_eq!(
            model.panel_surface(Side::Left),
            Some(PanelSurface::Activity)
        );
        assert_eq!(
            model.panel_surface(Side::Right),
            Some(PanelSurface::Activity)
        );
        assert_eq!(
            model.panel(Side::Left).activity_process.as_deref(),
            Some(first.id.as_str())
        );
        assert_eq!(
            model.panel(Side::Right).activity_process.as_deref(),
            Some(second.id.as_str())
        );
        let left_location = model.panel(Side::Left).location().clone();
        // Closing a view returns the panel's previous folder/listing state and never cancels the
        // process: it is still waiting for permission.
        dispatch_action(&mut model, Action::ClosePanel(Side::Left));
        assert_eq!(model.panel_surface(Side::Left), None);
        assert_eq!(model.panel(Side::Left).location(), &left_location);
        model.activity_refresh();
        assert_eq!(
            model.activity_process(&first.id).map(|row| row.state),
            Some(ActivityState::WaitingForPermission)
        );
        // Detach the right panel view into its own window; panel gets its files back.
        dispatch_action(&mut model, Action::OpenRight(first.id.clone()));
        let detached = model.detach_panel_surface(Side::Right);
        assert_eq!(detached, crate::model::CommandOutcome::Ok);
        assert_eq!(model.panel_surface(Side::Right), None);
        assert!(model.show_activity_window);
        assert_eq!(
            model.activity_window_process.as_deref(),
            Some(first.id.as_str())
        );
        // Restore brings the activity view back into a free panel with its process reference
        // intact.
        dispatch_action(&mut model, Action::RestoreWindow);
        assert!(!model.show_activity_window);
        let restored_side = [Side::Left, Side::Right]
            .into_iter()
            .find(|side| model.panel_surface(*side) == Some(PanelSurface::Activity))
            .unwrap();
        assert_eq!(
            model.panel(restored_side).activity_process.as_deref(),
            Some(first.id.as_str())
        );
        // The permission dialog resolves through the real dispatcher: approving starts the real
        // broker-approved local process; wait for completion and verify actual output events.
        dispatch_action(
            &mut model,
            Action::ResolvePermission(first.id.clone(), true),
        );
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            model.activity_refresh();
            if model
                .activity_process(&first.id)
                .is_some_and(|row| row.state.is_terminal())
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "real local process did not finish"
            );
            std::thread::sleep(Duration::from_millis(30));
        }
        let finished = model.activity_process(&first.id).cloned().unwrap();
        assert_eq!(finished.state, ActivityState::Completed, "{finished:?}");
        let events = model.activity_events(&first.id);
        assert!(
            events
                .iter()
                .any(|event| event.stream == ActivityStream::Stdout)
        );
        assert!(events.iter().any(|event| event.text.contains("rustc")));
        // Events for the two processes stay separate.
        let other_events = model.activity_events(&second.id);
        assert!(
            !other_events
                .iter()
                .any(|event| event.stream == ActivityStream::Stdout)
        );
    }

    #[test]
    fn permission_dialog_denial_is_structured_and_leaves_no_output() {
        let (dir, mut model) = fixture();
        let workspace = dir.path().join("files");
        assert!(model.activity_request_operation(
            "agent:qwen",
            "cargo_version",
            &workspace.to_string_lossy()
        ));
        model.activity_refresh();
        let process = model.activity.processes[0].clone();
        assert!(model.activity.permission_prompt.is_some());
        assert!(model.activity_permission_for(&process.id).is_some());
        dispatch_action(
            &mut model,
            Action::ResolvePermission(process.id.clone(), false),
        );
        model.activity_refresh();
        let denied = model.activity_process(&process.id).cloned().unwrap();
        assert_eq!(denied.state, ActivityState::Cancelled);
        assert_eq!(denied.error_code.as_deref(), Some("permission_denied"));
        let events = model.activity_events(&process.id);
        assert!(
            events
                .iter()
                .any(|event| event.stream == ActivityStream::Permission
                    && event.text == "permission_denied")
        );
        assert!(
            !events
                .iter()
                .any(|event| event.stream == ActivityStream::Stdout)
        );
    }
}
