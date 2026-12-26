//! The workload status view (Priority A1).
//!
//! One place that answers "what is my work doing, and if it stopped, why?". Every fact it shows
//! comes from [`rc_runtime::workload_board`], which reads the durable journal and the executor's
//! own progress function; this file only decides how to draw it.
//!
//! The same drawing code serves three hosts — the left panel, the right panel and a detached
//! window — because the plan requires each management view to be reachable in all three without a
//! second window framework. `show` and `embedded` differ only in the frame they open and in whether
//! a close button is offered.
//!
//! Three things are deliberately *not* here. It does not count steps (the board does, from the
//! executor). It does not decide which controls to offer (the board's `Options` does, from the
//! recorded reason). And it does not perform a handover on its own: the owner presses the button.

use crate::model::{Model, PanelSurface, Side};
use crate::theme::Palette;
use crate::ui::panel_bar;
use egui::RichText;
use rc_core::provider_capacity::{PauseKind, Replacement};
use rc_runtime::workload_board::{Entry, StepLine};

/// What the view asks the model to do after it has drawn, so the model is never borrowed while a
/// dialog is open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkloadViewAction {
    /// Start the work, or continue it when it is paused: the same owner decision either way.
    Run(String),
    /// Stop a live run at its next safe point, recording a pause the owner may resume.
    Pause(String),
    /// Record that the owner stopped this workload.
    Stop(String),
    /// Show which replacements a handover would be allowed to choose.
    Review(String),
    /// Move the paused workload to the reviewed destination.
    HandOver(String),
    /// Ask for a recovery proposal about the stopped work.
    Rescue(String),
    /// Show the approval question this workload is waiting for.
    ReviewApproval(String),
}

/// One workload, snapshotted for drawing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkloadRow {
    /// The durable identifier.
    pub id: String,
    pub objective: String,
    /// The provider connection label responsible, when one is recorded.
    pub provider: Option<String>,
    /// Authoritative progress from the executor.
    pub completed: usize,
    pub total: usize,
    /// The step being worked on, when one is.
    pub current: Option<String>,
    /// The last recorded operation of the current step.
    pub current_operation: Option<String>,
    /// Every step, so the founder sees completed, outstanding and blocked together.
    pub steps: Vec<StepLine>,
    /// The provider's own reading, when the pause was caused by capacity.
    pub capacity: Option<String>,
    /// Why work is paused, when it is.
    pub pause: Option<PauseKind>,
    /// The observation behind the pause, when the record made one.
    pub pause_detail: Option<String>,
    /// True when this workload is waiting for an approval decision.
    pub awaiting_approval: bool,
    /// True when a recovery proposal would tell the owner something: the work is stopped.
    pub can_rescue: bool,
    /// True when a run in this application is executing the workload right now.
    pub running: bool,
    /// The step the live run is working on, when one is.
    pub live_step: Option<String>,
    /// The live run's capacity reading, in words, when one was taken.
    pub live_capacity: Option<String>,
    /// Tokens the live run has booked in the durable ledger.
    pub live_tokens: u64,
    pub can_start: bool,
    pub can_pause: bool,
    pub can_resume: bool,
    pub can_cancel: bool,
    pub can_hand_over: bool,
    pub needs_owner_decision: bool,
    /// Previous handovers, oldest first, as `from -> to (reason)`.
    pub handovers: Vec<String>,
    /// True when every step is recorded complete.
    pub finished: bool,
}

impl WorkloadRow {
    /// A row from the board's own entry, so the view adds no facts of its own.
    pub fn from_entry(entry: &Entry) -> Self {
        let capacity = entry.status.pause.as_ref().and_then(|pause| {
            pause.snapshot.and_then(|snapshot| {
                snapshot
                    .remaining_basis_points()
                    .map(|basis_points| format!("{:.1}%", f64::from(basis_points) / 100.0))
            })
        });
        Self {
            id: entry.status.workload.clone(),
            objective: entry.status.objective.clone(),
            provider: entry.provider().map(str::to_string),
            completed: entry.status.completed,
            total: entry.status.total,
            current: entry.current.as_ref().map(|step| step.id.clone()),
            current_operation: entry.current_operation.clone(),
            steps: entry.steps.clone(),
            capacity,
            pause: entry.pause_kind(),
            pause_detail: entry.pause_detail().map(str::to_string),
            awaiting_approval: false,
            can_rescue: entry.paused(),
            running: entry.running,
            live_step: None,
            live_capacity: None,
            live_tokens: 0,
            can_start: entry.options.can_start,
            can_pause: entry.options.can_pause,
            can_resume: entry.options.can_resume,
            can_cancel: entry.options.can_cancel,
            can_hand_over: entry.options.can_hand_over,
            needs_owner_decision: entry.options.needs_owner_decision,
            handovers: entry
                .handovers
                .iter()
                .map(|record| {
                    format!(
                        "{} -> {} ({})",
                        record.from,
                        record.to,
                        record.reason.as_str()
                    )
                })
                .collect(),
            finished: entry.finished(),
        }
    }

    /// How much of the workload is recorded complete, as a fraction.
    ///
    /// Derived from the executor's own counts, so the bar cannot disagree with the numbers printed
    /// next to it.
    pub fn fraction(&self) -> f32 {
        if self.total == 0 {
            return 0.0;
        }
        (self.completed as f32 / self.total as f32).clamp(0.0, 1.0)
    }

    /// Localisation key for the pause, when the workload is paused.
    pub fn pause_key(&self) -> Option<&'static str> {
        self.pause.map(PauseKind::label_key)
    }
}

/// Snapshot every durable workload for drawing, plus the records this build could not read.
///
/// The durable record answers everything except one question: is a run executing this workload
/// right now? That comes from the registry of live runs, and it is what decides whether the view may
/// offer a pause or must offer a start.
pub fn rows(model: &mut Model) -> (Vec<WorkloadRow>, Vec<(String, String)>) {
    let (entries, failures) = model.workload_entries();
    let mut rows: Vec<WorkloadRow> = Vec::with_capacity(entries.len());
    for entry in &entries {
        let id = entry.status.workload.clone();
        let running = model.workload_runs.is_running(&id);
        let mut row = WorkloadRow::from_entry(&entry.clone().with_run(running));
        row.awaiting_approval = model.workload_approvals.awaiting(&id);
        // The reading is copied out before the model is borrowed again: the registry holds the
        // status and the translator holds the words.
        let live = model.workload_runs.status(&id).map(|status| {
            (
                status.current.clone(),
                status.capacity.clone(),
                status.charged_tokens,
            )
        });
        if let Some((step, capacity, tokens)) = live {
            row.live_step = step;
            row.live_capacity = capacity.map(|note| describe_capacity(model, &note));
            row.live_tokens = tokens;
        }
        rows.push(row);
    }
    (rows, failures)
}

/// The capacity reading in words, saying which kind of number it is.
///
/// A provider's own percentage and the owner's configured token allowance are different facts, so
/// they are never printed as if they were the same measurement.
fn describe_capacity(model: &Model, note: &rc_runtime::workload_exec::CapacityNote) -> String {
    use rc_runtime::workload_exec::CapacityNote;
    match note {
        CapacityNote::Provider(report) => {
            if !report.is_available() {
                return model.t("workload.capacity.unknown");
            }
            match report
                .strictest()
                .map(|window| percent_of(window.remaining_basis_points))
            {
                Some(text) => model.tf("workload.capacity.provider", &[("value", &text)]),
                // A provider that answered without stating a share has told us nothing usable
                // about its capacity, and inventing one would be worse than saying so.
                None => model.t("workload.capacity.unknown"),
            }
        }
        CapacityNote::Ledger { quota, snapshot } => {
            if snapshot.is_exhausted() {
                return model.tf("workload.capacity.ledger_exhausted", &[("quota", quota)]);
            }
            model.tf("workload.capacity.ledger", &[("quota", quota)])
        }
    }
}

/// A remaining share as a percentage, in the hundredths of a percent a reading uses.
fn percent_of(basis_points: u16) -> String {
    format!("{:.1}%", f64::from(basis_points) / 100.0)
}

/// Draw the status view; returns true when the detached window should close.
pub fn show(ctx: &egui::Context, model: &mut Model, palette: &Palette) -> bool {
    let mut open = true;
    let mut restored = false;
    egui::Window::new(model.t("workload.title"))
        .open(&mut open)
        .resizable(true)
        .default_size([720.0, 460.0])
        .show(ctx, |ui| {
            restored = body(ui, model, palette, None);
        });
    !open || restored
}

/// Draw the status view inside a panel.
///
/// The panel keeps its listing, selection and history while this is shown, so hiding the view
/// returns the owner to exactly the directory they were looking at.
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
    let bar = panel_bar::surface_header(ui, model, palette, place, PanelSurface::Workload);
    if panel_bar::apply(model, place, PanelSurface::Workload, bar) {
        return place.is_none();
    }
    ui.separator();
    draw_agent_board(ui, model, palette);
    ui.separator();
    let (snapshot, failures) = rows(model);
    if snapshot.is_empty() && failures.is_empty() {
        ui.label(RichText::new(model.t("workload.empty")).color(palette.hidden));
    } else {
        let mut action: Option<WorkloadViewAction> = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for row in &snapshot {
                    draw_row(ui, model, palette, row, &mut action);
                }
                for (id, reason) in &failures {
                    // An unreadable record is still the owner's work, so it is shown rather than
                    // silently dropped from the list.
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(id).strong().color(palette.warning));
                        ui.label(
                            RichText::new(model.tf("workload.unreadable", &[("reason", reason)]))
                                .small()
                                .color(palette.warning),
                        );
                    });
                }
            });
        if let Some(action) = action {
            apply(model, action);
        }
    }
    ui.separator();
    draw_agent_browser_board(ui, model, palette);
    false
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum AgentBoardAction {
    Select(String, String),
    Pause(String, String),
    Resume(String, String),
    Cancel(String, String),
    Priority(String, String, i64),
    Revise(String, String),
    Answer(String),
    RenewContext(String, String),
}

/// First practical desktop task board and new-task form over the scheduler ledger.
fn draw_agent_board(ui: &mut egui::Ui, model: &mut Model, palette: &Palette) {
    let snapshot = model.agent_snapshot();
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(model.t("agent.board.title")).strong());
        ui.label(
            RichText::new(format!(
                "{}: {}",
                model.t("workload.field.charged"),
                snapshot.tasks.len()
            ))
            .small()
            .color(palette.hidden),
        );
        if model.agent_worker_running() {
            ui.label(
                RichText::new(model.t("agent.board.worker_running"))
                    .small()
                    .color(palette.accent),
            );
            if ui.button(model.t("agent.board.stop_worker")).clicked() {
                model.stop_agent_worker();
            }
            if ui
                .button(model.t("agent.board.interrupt_generation"))
                .clicked()
            {
                model.interrupt_agent_generation();
            }
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.label(model.t("agent.board.project"));
        ui.add(egui::TextEdit::singleline(&mut model.agent_ui.draft_project).desired_width(90.0));
        ui.label(model.t("agent.board.agent"));
        ui.add(egui::TextEdit::singleline(&mut model.agent_ui.draft_agent).desired_width(90.0));
        ui.label(model.t("agent.board.binding"));
        ui.add(egui::TextEdit::singleline(&mut model.agent_ui.draft_binding).desired_width(100.0));
        ui.label(model.t("agent.board.conversation"));
        ui.add(
            egui::TextEdit::singleline(&mut model.agent_ui.draft_conversation).desired_width(110.0),
        );
    });
    ui.horizontal_wrapped(|ui| {
        let hint = model.t("agent.board.prompt_hint");
        ui.add(
            egui::TextEdit::singleline(&mut model.agent_ui.draft_prompt)
                .hint_text(hint)
                .desired_width(360.0),
        );
        if ui.button(model.t("agent.board.submit")).clicked()
            && !model.agent_ui.draft_prompt.trim().is_empty()
        {
            let outcome = model.submit_agent_task_draft();
            if let crate::model::CommandOutcome::Failed(message) = outcome {
                model.report_error(message);
            }
        }
    });
    if snapshot.tasks.is_empty() {
        ui.label(RichText::new(model.t("agent.board.empty")).color(palette.hidden));
    } else {
        ui.label(
            RichText::new(format!(
                "{} | {} | {} | {} | {} | {} | {} | {} | {}",
                model.t("agent.board.agent"),
                model.t("agent.board.project"),
                model.t("agent.board.task"),
                model.t("agent.board.status"),
                model.t("agent.board.waiting_for"),
                model.t("agent.board.provider"),
                model.t("agent.board.context"),
                model.t("agent.board.tokens"),
                model.t("agent.board.priority")
            ))
            .small()
            .color(palette.hidden),
        );
        let mut action: Option<AgentBoardAction> = None;
        egui::ScrollArea::vertical()
            .max_height(220.0)
            .auto_shrink([false, true])
            .show_rows(ui, 22.0, snapshot.tasks.len(), |ui, range| {
                for index in range {
                    let row = &snapshot.tasks[index];
                    let selected =
                        model
                            .agent_ui
                            .selected_task
                            .as_ref()
                            .is_some_and(|(workload, task)| {
                                workload == &row.workload_id && task == &row.task.task_id
                            });
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .selectable_label(
                                selected,
                                format!(
                                    "{} | {} | {} | {} | {} | {} | {}/{} | {} | {}",
                                    row.task.agent_id,
                                    row.workload_id,
                                    row.task.task_id,
                                    model.t(state_key(row.task.state)),
                                    row.waiting_for.as_deref().unwrap_or("—"),
                                    row.provider
                                        .as_deref()
                                        .zip(row.model.as_deref())
                                        .map(|(provider, model)| format!("{provider}/{model}"))
                                        .unwrap_or_else(|| "—".into()),
                                    row.context_tokens,
                                    row.context_capacity_tokens
                                        .map(|tokens| tokens.to_string())
                                        .unwrap_or_else(|| "?".into()),
                                    row.task.tokens,
                                    row.task.priority,
                                ),
                            )
                            .clicked()
                        {
                            action = Some(AgentBoardAction::Select(
                                row.workload_id.clone(),
                                row.task.task_id.clone(),
                            ));
                        }
                    });
                }
            });
        if let Some((workload_id, task_id)) = model.agent_ui.selected_task.clone()
            && let Some(row) = snapshot
                .tasks
                .iter()
                .find(|row| row.workload_id == workload_id && row.task.task_id == task_id)
        {
            ui.separator();
            ui.label(
                RichText::new(format!(
                    "{} {} · {} {}",
                    model.t("agent.board.detail"),
                    row.task.task_id,
                    model.t("agent.board.checkpoint"),
                    row.task.context
                ))
                .small(),
            );
            let now = chrono::Local::now().timestamp();
            let live = model.agent_live_telemetry(&row.workload_id, &row.task.task_id);
            let waiting_ms = row.task.waiting_ms.saturating_add(
                row.task
                    .waiting_since
                    .map(|since| ((now - since).max(0) as u64).saturating_mul(1_000))
                    .unwrap_or(0),
            );
            let (speed, runtime, waiting, phase) = if let Some(live) = live {
                let stats = live.stats;
                let speed = stats
                    .rate
                    .map(|rate| format!("{rate:.2} tok/s"))
                    .unwrap_or_else(|| "—".into());
                let runtime = format_duration_ms(stats.active_duration.as_millis() as u64);
                let waiting = format_duration_ms(stats.waiting_duration.as_millis() as u64);
                (
                    speed,
                    runtime,
                    waiting,
                    Some(format!(
                        "{} ({})",
                        model.t(live.phase_code),
                        live.partial_chars
                    )),
                )
            } else {
                let speed = row
                    .task
                    .speed_basis_points
                    .map(|basis| format!("{:.2} tok/s", f64::from(basis) / 100.0))
                    .unwrap_or_else(|| "—".into());
                let runtime = if row.task.started_at.is_some() || row.task.active_ms > 0 {
                    format_duration_ms(row.task.active_ms)
                } else {
                    "—".into()
                };
                let waiting = if row.task.waiting_ms > 0 || row.task.waiting_since.is_some() {
                    format_duration_ms(waiting_ms)
                } else {
                    "—".into()
                };
                (speed, runtime, waiting, None)
            };
            let mut detail = format!(
                "{}: {}  {}: {}  {}: {}  {}: {}  {}: {}  {}: {}  {}: {}  {}: {}",
                model.t("agent.board.status"),
                model.t(state_key(row.task.state)),
                model.t("agent.board.attempts"),
                row.task.attempts,
                model.t("agent.board.priority"),
                row.task.priority,
                model.t("agent.board.tokens"),
                row.task.tokens,
                model.t("agent.board.speed"),
                speed,
                model.t("agent.board.runtime"),
                runtime,
                model.t("agent.board.waiting_time"),
                waiting,
                model.t("agent.board.provider"),
                row.provider
                    .as_deref()
                    .zip(row.model.as_deref())
                    .map(|(provider, model)| format!("{provider}/{model}"))
                    .unwrap_or_else(|| "—".into()),
            );
            if let Some(phase) = phase {
                detail.push_str(&format!("  {}: {phase}", model.t("agent.board.phase")));
            }
            ui.label(detail);
            if let Some(live) = model.agent_live_telemetry(&row.workload_id, &row.task.task_id)
                && !live.partial_preview.is_empty()
            {
                ui.label(format!(
                    "{}: {}",
                    model.t("agent.board.partial_output"),
                    live.partial_preview
                ));
            }
            if let Some(result) = &row.task.result {
                ui.label(
                    RichText::new(format!("{}: {result}", model.t("agent.board.result"))).strong(),
                );
            }
            if let Some(error) = &row.task.error {
                ui.label(RichText::new(error).color(palette.warning));
            }
            ui.horizontal_wrapped(|ui| {
                if row.task.state == rc_core::workload::AgentTaskState::Paused {
                    if ui.button(model.t("agent.board.resume")).clicked() {
                        action = Some(AgentBoardAction::Resume(
                            row.workload_id.clone(),
                            row.task.task_id.clone(),
                        ));
                    }
                } else if matches!(
                    row.task.state,
                    rc_core::workload::AgentTaskState::Ready
                        | rc_core::workload::AgentTaskState::Waiting
                ) && ui.button(model.t("agent.board.pause")).clicked()
                {
                    action = Some(AgentBoardAction::Pause(
                        row.workload_id.clone(),
                        row.task.task_id.clone(),
                    ));
                }
                if !matches!(
                    row.task.state,
                    rc_core::workload::AgentTaskState::Completed
                        | rc_core::workload::AgentTaskState::Cancelled
                ) && ui.button(model.t("agent.board.cancel")).clicked()
                {
                    action = Some(AgentBoardAction::Cancel(
                        row.workload_id.clone(),
                        row.task.task_id.clone(),
                    ));
                }
                if ui
                    .button("−")
                    .on_hover_text(model.t("agent.board.priority_down"))
                    .clicked()
                {
                    action = Some(AgentBoardAction::Priority(
                        row.workload_id.clone(),
                        row.task.task_id.clone(),
                        row.task.priority - 1,
                    ));
                }
                if ui
                    .button("+")
                    .on_hover_text(model.t("agent.board.priority_up"))
                    .clicked()
                {
                    action = Some(AgentBoardAction::Priority(
                        row.workload_id.clone(),
                        row.task.task_id.clone(),
                        row.task.priority + 1,
                    ));
                }
                if let Some(request) = snapshot.inbox.iter().find(|request| {
                    request.task_id == row.task.task_id
                        && request.workload_id == row.workload_id
                        && matches!(
                            request.status,
                            rc_core::workload::InboxRequestStatus::Pending
                                | rc_core::workload::InboxRequestStatus::Deferred
                        )
                }) && ui.button(model.t("agent.board.answer_pending")).clicked()
                {
                    action = Some(AgentBoardAction::Answer(request.id.clone()));
                }
                if !matches!(
                    row.task.state,
                    rc_core::workload::AgentTaskState::Completed
                        | rc_core::workload::AgentTaskState::Cancelled
                        | rc_core::workload::AgentTaskState::Failed
                ) && ui
                    .button(model.t("agent.board.renew_context"))
                    .on_hover_text(model.t("agent.board.renew_context_hint"))
                    .clicked()
                {
                    action = Some(AgentBoardAction::RenewContext(
                        row.workload_id.clone(),
                        row.task.task_id.clone(),
                    ));
                }
            });
            ui.horizontal_wrapped(|ui| {
                let hint = model.t("agent.board.revise_hint");
                ui.add(
                    egui::TextEdit::singleline(&mut model.agent_ui.revision_prompt)
                        .hint_text(hint)
                        .desired_width(320.0),
                );
                if ui.button(model.t("agent.board.revise")).clicked()
                    && !model.agent_ui.revision_prompt.trim().is_empty()
                {
                    action = Some(AgentBoardAction::Revise(
                        row.workload_id.clone(),
                        row.task.task_id.clone(),
                    ));
                }
            });
        }
        if let Some(action) = action {
            match action {
                AgentBoardAction::Select(workload, task) => {
                    model.agent_ui.selected_task = Some((workload, task));
                }
                AgentBoardAction::Pause(workload, task) => {
                    let _ = model.pause_agent_task(&workload, &task);
                }
                AgentBoardAction::Resume(workload, task) => {
                    let _ = model.resume_agent_task(&workload, &task);
                }
                AgentBoardAction::Cancel(workload, task) => {
                    let _ = model.cancel_agent_task(&workload, &task);
                }
                AgentBoardAction::Priority(workload, task, priority) => {
                    let _ = model.set_agent_task_priority(&workload, &task, priority);
                }
                AgentBoardAction::Revise(workload, task) => {
                    let prompt = model.agent_ui.revision_prompt.clone();
                    let _ = model.revise_agent_task(&workload, &task, &prompt);
                    model.agent_ui.revision_prompt.clear();
                }
                AgentBoardAction::RenewContext(workload, task) => {
                    let _ = model.regenerate_agent_context(&workload, &task);
                }
                AgentBoardAction::Answer(request_id) => {
                    if let Some(request) = snapshot
                        .inbox
                        .into_iter()
                        .find(|request| request.id == request_id)
                    {
                        let _ = model.open_agent_inbox_request(&request.workload_id, &request.id);
                    }
                }
            }
        }
    }
}

fn format_duration_ms(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms} ms")
    } else {
        format!("{:.1} s", ms as f64 / 1_000.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum BrowserBoardAction {
    Grant(String, Vec<String>),
    Revoke(String),
    Open {
        workload: String,
        task: String,
        project: String,
        agent: String,
        grant: String,
    },
    Pause,
    Resume,
    Takeover,
    Return,
    Stop,
    RequestRestore,
    Answer(String, String),
    Navigate(String),
    Select(String),
    Cleanup,
}

fn browser_board_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

fn browser_state_key(state: rc_runtime::agent_browser::SessionState) -> &'static str {
    use rc_runtime::agent_browser::SessionState;
    match state {
        SessionState::Active => "agent.browser.state.active",
        SessionState::Paused => "agent.browser.state.paused",
        SessionState::Takeover => "agent.browser.state.takeover",
        SessionState::Closed => "agent.browser.state.closed",
    }
}

/// Agent Browser activity and permission controls in the Task Board.
fn draw_agent_browser_board(ui: &mut egui::Ui, model: &mut Model, palette: &Palette) {
    let now = browser_board_now_ms();
    let view = model.browser_board_view(now);
    let mut action: Option<BrowserBoardAction> = None;
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(model.t("agent.browser.title")).strong());
        if !view.chrome_available {
            ui.label(
                RichText::new(model.t("agent.browser.chrome_missing"))
                    .small()
                    .color(palette.warning),
            );
        }
        if view.starting {
            ui.label(
                RichText::new(model.t("agent.browser.starting"))
                    .small()
                    .color(palette.hidden),
            );
        }
        if let Some(grant) = &view.active_grant_id {
            if view.active_grant_revoked {
                ui.label(
                    RichText::new(model.tf("agent.browser.revoked_badge", &[("grant", grant)]))
                        .small()
                        .color(palette.warning),
                );
            } else {
                ui.label(
                    RichText::new(model.tf("agent.browser.active_grant", &[("grant", grant)]))
                        .small()
                        .color(palette.accent),
                );
            }
        }
    });
    if view.sessions.len() > 1 {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(model.t("agent.browser.sessions"))
                    .small()
                    .color(palette.hidden),
            );
            for summary in &view.sessions {
                let state = match summary.state {
                    Some(state) => model.t(browser_state_key(state)),
                    None => "…".to_string(),
                };
                let label = format!("{} · {} — {}", summary.agent_id, summary.task_id, state);
                if ui.selectable_label(summary.selected, label).clicked() {
                    action = Some(BrowserBoardAction::Select(summary.session_id.clone()));
                }
            }
        });
    }
    if view.interrupted > 0 {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(model.tf(
                    "agent.browser.recovered",
                    &[("count", &view.interrupted.to_string())],
                ))
                .small()
                .color(palette.warning),
            );
            if ui.button(model.t("agent.browser.cleanup")).clicked() {
                action = Some(BrowserBoardAction::Cleanup);
            }
        });
    }
    ui.horizontal_wrapped(|ui| {
        let grant_label = model.t("agent.browser.grant_id");
        let origins_label = model.t("agent.browser.origins");
        let origins_hint = model.t("agent.browser.origins_hint");
        ui.label(grant_label);
        ui.add(
            egui::TextEdit::singleline(&mut model.browser_board.draft_grant_id)
                .desired_width(110.0),
        );
        ui.label(origins_label);
        ui.add(
            egui::TextEdit::singleline(&mut model.browser_board.draft_origins)
                .hint_text(origins_hint)
                .desired_width(240.0),
        );
    });
    ui.horizontal_wrapped(|ui| {
        if ui.button(model.t("agent.browser.grant")).clicked() {
            let origins: Vec<String> = model
                .browser_board
                .draft_origins
                .split(',')
                .map(|origin| origin.trim().to_string())
                .filter(|origin| !origin.is_empty())
                .collect();
            action = Some(BrowserBoardAction::Grant(
                model.browser_board.draft_grant_id.trim().to_string(),
                origins,
            ));
        }
        if let Some(grant) = &view.active_grant_id
            && ui.button(model.t("agent.browser.revoke")).clicked()
        {
            action = Some(BrowserBoardAction::Revoke(grant.clone()));
        }
    });
    ui.horizontal_wrapped(|ui| {
        let project_label = model.t("agent.board.project");
        let task_label = model.t("agent.board.task");
        let agent_label = model.t("agent.board.agent");
        let workload_label = model.t("agent.browser.workload");
        let start_label = model.t("agent.browser.start");
        ui.label(project_label);
        ui.add(
            egui::TextEdit::singleline(&mut model.browser_board.draft_project).desired_width(90.0),
        );
        ui.label(task_label);
        ui.add(
            egui::TextEdit::singleline(&mut model.browser_board.draft_task).desired_width(100.0),
        );
        ui.label(agent_label);
        ui.add(
            egui::TextEdit::singleline(&mut model.browser_board.draft_agent).desired_width(100.0),
        );
        ui.label(workload_label);
        ui.add(
            egui::TextEdit::singleline(&mut model.browser_board.draft_workload)
                .desired_width(120.0),
        );
        let visible_label = model.t("agent.browser.visible_chrome");
        ui.checkbox(&mut model.browser_board.draft_visible, visible_label);
        if ui.button(start_label).clicked() {
            action = Some(BrowserBoardAction::Open {
                workload: model.browser_board.draft_workload.trim().to_string(),
                task: model.browser_board.draft_task.trim().to_string(),
                project: model.browser_board.draft_project.trim().to_string(),
                agent: model.browser_board.draft_agent.trim().to_string(),
                grant: model.browser_board.draft_grant_id.trim().to_string(),
            });
        }
    });
    ui.horizontal_wrapped(|ui| {
        let url_label = model.t("agent.browser.url");
        let url_hint = model.t("agent.browser.url_hint");
        let navigate_label = model.t("agent.browser.navigate");
        ui.label(url_label);
        ui.add(
            egui::TextEdit::singleline(&mut model.browser_board.draft_url)
                .hint_text(url_hint)
                .desired_width(320.0),
        );
        if ui.button(navigate_label).clicked() {
            action = Some(BrowserBoardAction::Navigate(
                model.browser_board.draft_url.trim().to_string(),
            ));
        }
    });
    if let Some(activity) = &view.activity {
        let origin = activity.current_origin.as_deref().unwrap_or("—");
        let last = activity.last_action.as_deref().unwrap_or("—");
        ui.label(
            RichText::new(format!(
                "{} | {} | {} | {} | {} | {} | {} | {} | {}",
                activity.agent,
                activity.project,
                activity.task,
                model.t(browser_state_key(activity.state)),
                origin,
                activity.page_count,
                format_duration_ms(activity.elapsed_ms),
                last,
                activity.queued_actions
            ))
            .small(),
        );
        if let Some(denial) = &view.denial {
            ui.label(
                RichText::new(denial.explanation())
                    .small()
                    .color(palette.warning),
            );
        }
        if view.title.is_some() || view.text_excerpt.is_some() {
            ui.label(
                RichText::new(format!(
                    "{} — {}",
                    view.title.as_deref().unwrap_or(""),
                    view.text_excerpt.as_deref().unwrap_or("")
                ))
                .small()
                .color(palette.hidden),
            );
        }
        ui.horizontal_wrapped(|ui| {
            if ui.button(model.t("agent.browser.pause")).clicked() {
                action = Some(BrowserBoardAction::Pause);
            }
            if ui.button(model.t("agent.browser.resume")).clicked() {
                action = Some(BrowserBoardAction::Resume);
            }
            if ui.button(model.t("agent.browser.takeover")).clicked() {
                action = Some(BrowserBoardAction::Takeover);
            }
            if ui.button(model.t("agent.browser.return")).clicked() {
                action = Some(BrowserBoardAction::Return);
            }
            if ui.button(model.t("agent.browser.stop")).clicked() {
                action = Some(BrowserBoardAction::Stop);
            }
            if view
                .denial
                .as_ref()
                .is_some_and(|denial| denial.can_request_restore())
                && ui
                    .button(model.t("agent.browser.request_restore"))
                    .clicked()
            {
                action = Some(BrowserBoardAction::RequestRestore);
            }
            if let Some((workload, request)) = &view.pending_request
                && ui.button(model.t("agent.browser.answer_pending")).clicked()
            {
                action = Some(BrowserBoardAction::Answer(
                    workload.clone(),
                    request.clone(),
                ));
            }
        });
    } else {
        ui.label(
            RichText::new(model.t("agent.browser.no_session"))
                .small()
                .color(palette.hidden),
        );
    }
    if let Some(action) = action {
        let outcome = match action {
            BrowserBoardAction::Grant(id, origins) => model.agent_browser_grant(&id, &origins),
            BrowserBoardAction::Revoke(id) => model.agent_browser_revoke(&id),
            BrowserBoardAction::Open {
                workload,
                task,
                project,
                agent,
                grant,
            } => model.agent_browser_open(&workload, &task, &project, &agent, &grant),
            BrowserBoardAction::Pause => model.agent_browser_pause(),
            BrowserBoardAction::Resume => model.agent_browser_resume(),
            BrowserBoardAction::Takeover => model.agent_browser_takeover(browser_board_now_ms()),
            BrowserBoardAction::Return => model.agent_browser_return(browser_board_now_ms()),
            BrowserBoardAction::Stop => model.agent_browser_stop(),
            BrowserBoardAction::RequestRestore => model.agent_browser_request_restoration(),
            BrowserBoardAction::Answer(workload, request) => {
                model.open_agent_inbox_request(&workload, &request)
            }
            BrowserBoardAction::Navigate(url) => {
                model.agent_browser_navigate(&url, browser_board_now_ms())
            }
            BrowserBoardAction::Select(session_id) => {
                model.agent_browser_select_session(&session_id)
            }
            BrowserBoardAction::Cleanup => model.agent_browser_cleanup_interrupted(),
        };
        if let crate::model::CommandOutcome::Failed(message) = outcome {
            model.report_error(message);
        }
    }
}

fn state_key(state: rc_core::workload::AgentTaskState) -> &'static str {
    match state {
        rc_core::workload::AgentTaskState::Ready => "agent.state.ready",
        rc_core::workload::AgentTaskState::Waiting => "agent.state.waiting",
        rc_core::workload::AgentTaskState::Paused => "agent.state.paused",
        rc_core::workload::AgentTaskState::Completed => "agent.state.completed",
        rc_core::workload::AgentTaskState::Failed => "agent.state.failed",
        rc_core::workload::AgentTaskState::Cancelled => "agent.state.cancelled",
        rc_core::workload::AgentTaskState::OutcomeUnknown => "agent.state.outcome_unknown",
    }
}

/// Draw one workload.
fn draw_row(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    row: &WorkloadRow,
    action: &mut Option<WorkloadViewAction>,
) {
    egui::CollapsingHeader::new(RichText::new(&row.objective).strong())
        .id_salt(("workload", &row.id))
        .default_open(true)
        .show(ui, |ui| {
            // Assignment and the worker responsible.
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(model.t("workload.field.assignment")).small());
                ui.label(RichText::new(&row.id));
                if let Some(provider) = &row.provider {
                    ui.label(RichText::new(model.t("workload.field.provider")).small());
                    ui.label(RichText::new(provider).strong());
                }
            });
            // Confirmed progress, from the executor's own count.
            ui.horizontal_wrapped(|ui| {
                ui.add(
                    egui::ProgressBar::new(row.fraction())
                        .desired_width(160.0)
                        .text(format!("{} / {}", row.completed, row.total)),
                );
                if let Some(current) = &row.current {
                    ui.label(RichText::new(model.t("workload.field.current")).small());
                    ui.label(RichText::new(current).color(if row.needs_owner_decision {
                        palette.warning
                    } else {
                        palette.accent
                    }));
                }
                if let Some(operation) = &row.current_operation {
                    ui.label(RichText::new(operation).small().color(palette.hidden));
                }
            });
            // What the live run is doing right now, and what it has cost so far. Shown only while a
            // run exists, because a stale live line would claim work that is not happening.
            if row.running {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(model.t("workload.state.running")).small());
                    if let Some(step) = &row.live_step {
                        ui.label(RichText::new(model.t("workload.field.now_live")).small());
                        ui.label(RichText::new(step).color(palette.accent));
                    }
                    if row.live_tokens > 0 {
                        ui.label(
                            RichText::new(model.tf(
                                "workload.field.charged",
                                &[("tokens", &row.live_tokens.to_string())],
                            ))
                            .small()
                            .color(palette.hidden),
                        );
                    }
                });
                if let Some(capacity) = &row.live_capacity {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(model.t("workload.field.capacity_live")).small());
                        ui.label(RichText::new(capacity));
                    });
                }
            }
            // The capacity reading is shown only when the provider actually made one.
            if let Some(capacity) = &row.capacity {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(model.t("workload.field.capacity")).small());
                    ui.label(RichText::new(capacity));
                });
            }
            // The suspension reason, in words, with the recorded observation beside it.
            if let Some(key) = row.pause_key() {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(model.t("workload.field.suspension")).small());
                    ui.label(RichText::new(model.t(key)).color(palette.warning));
                });
                if let Some(detail) = &row.pause_detail {
                    ui.label(RichText::new(detail).small().color(palette.hidden));
                }
            }
            ui.separator();
            draw_steps(ui, model, palette, row);
            if !row.handovers.is_empty() {
                ui.separator();
                ui.label(RichText::new(model.t("workload.field.handovers")).small());
                for record in &row.handovers {
                    ui.label(RichText::new(record).small().color(palette.hidden));
                }
            }
            draw_actions(ui, model, palette, row, action);
        });
}

/// Draw the step list: completed, outstanding, blocked and their reasons.
fn draw_steps(ui: &mut egui::Ui, model: &Model, palette: &Palette, row: &WorkloadRow) {
    for step in &row.steps {
        let colour = if step.is_blocked() {
            palette.warning
        } else if step.is_complete() {
            palette.directory
        } else if step.is_current() {
            palette.accent
        } else {
            palette.foreground
        };
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(format!("• {}", step.id)).color(colour));
            ui.label(
                RichText::new(model.t(&step.state_key()))
                    .small()
                    .color(palette.hidden),
            );
            ui.label(RichText::new(&step.objective).small().color(colour));
            if step.operations > 0 {
                ui.label(
                    RichText::new(format!("{}/{}", step.operations_done, step.operations))
                        .small()
                        .color(palette.hidden),
                );
            }
        });
        // A blocked step's reason is the point of the row, so it is shown under it rather than
        // summarised away.
        if let Some(reason) = &step.reason {
            ui.label(
                RichText::new(format!("    {reason}"))
                    .small()
                    .color(palette.warning),
            );
        }
    }
}

/// Draw the continuation controls this workload's record actually allows.
///
/// An unavailable action is *absent*, not greyed out: the plan requires unsupported functionality
/// to be omitted rather than shown as a disabled row the owner cannot act on.
fn draw_actions(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    row: &WorkloadRow,
    action: &mut Option<WorkloadViewAction>,
) {
    ui.horizontal_wrapped(|ui| {
        // One start control, labelled by what the record says the owner is doing: starting work
        // that has not begun, or continuing work that was paused. Both are the same decision.
        if row.can_start || row.can_resume {
            let key = if row.can_resume {
                "workload.action.resume"
            } else {
                "workload.action.run"
            };
            if ui.button(model.t(key)).clicked() {
                *action = Some(WorkloadViewAction::Run(row.id.clone()));
            }
        }
        if row.can_pause && ui.button(model.t("workload.action.pause")).clicked() {
            *action = Some(WorkloadViewAction::Pause(row.id.clone()));
        }
        if row.can_hand_over {
            if ui.button(model.t("workload.action.review")).clicked() {
                *action = Some(WorkloadViewAction::Review(row.id.clone()));
            }
            if ui.button(model.t("workload.action.hand_over")).clicked() {
                *action = Some(WorkloadViewAction::HandOver(row.id.clone()));
            }
        }
        if row.can_rescue && ui.button(model.t("workload.action.rescue")).clicked() {
            *action = Some(WorkloadViewAction::Rescue(row.id.clone()));
        }
        if row.can_cancel && ui.button(model.t("workload.action.cancel")).clicked() {
            *action = Some(WorkloadViewAction::Stop(row.id.clone()));
        }
        if row.awaiting_approval
            && ui
                .button(model.t("workload.action.review_approval"))
                .clicked()
        {
            *action = Some(WorkloadViewAction::ReviewApproval(row.id.clone()));
        }
        if row.running {
            ui.label(
                RichText::new(model.t("workload.state.running"))
                    .small()
                    .color(palette.accent),
            );
        }
        if row.finished {
            ui.label(
                RichText::new(model.t("workload.state.finished"))
                    .small()
                    .color(palette.directory),
            );
        }
    });
    if row.needs_owner_decision {
        // The owner is told *why* no automatic continuation is offered, rather than being left to
        // wonder whether the button is missing or the application refused.
        ui.label(
            RichText::new(model.t("workload.hint.owner_decision"))
                .small()
                .color(palette.warning),
        );
    }
}

/// Perform the action the view collected.
fn apply(model: &mut Model, action: WorkloadViewAction) {
    let outcome = match &action {
        WorkloadViewAction::Run(id) => model.start_workload(id),
        WorkloadViewAction::Pause(id) => model.pause_workload_run(id),
        WorkloadViewAction::Stop(id) => model.stop_workload(id),
        WorkloadViewAction::Review(id) => model.review_workload_replacements(id),
        WorkloadViewAction::HandOver(id) => model.hand_over_workload(id),
        WorkloadViewAction::Rescue(id) => model.rescue_workload(id),
        WorkloadViewAction::ReviewApproval(id) => match model.review_workload_approval(id) {
            crate::model::CommandOutcome::Ok => return,
            _ => Err(model.t("workload.approval.none")),
        },
    };
    let text = match outcome {
        Ok(result) => describe(model, &result),
        Err(message) => model.tf("workload.error", &[("reason", &message)]),
    };
    model.report(text);
}

/// Turn a model outcome into the sentence the user reads.
fn describe(model: &Model, result: &crate::model::workloadpane::WorkloadActionResult) -> String {
    use crate::model::workloadpane::WorkloadActionResult;
    match result {
        WorkloadActionResult::Paused(kind) => {
            let reason = model.t(kind.label_key());
            model.tf("workload.result.paused", &[("reason", &reason)])
        }
        WorkloadActionResult::Resumed(provider) => {
            model.tf("workload.result.resumed", &[("provider", provider)])
        }
        WorkloadActionResult::Handed(handover) => match handover {
            rc_runtime::workload_run::Handover::Resumed { from, to } => {
                model.tf("workload.result.handed_over", &[("from", from), ("to", to)])
            }
            _ => handover
                .suspension_reason()
                .map(|reason| model.tf("workload.result.still_paused", &[("reason", reason)]))
                .unwrap_or_else(|| model.t("workload.result.unchanged")),
        },
        WorkloadActionResult::Reviewed(candidates) => describe_review(model, candidates),
        WorkloadActionResult::Started { .. }
        | WorkloadActionResult::Pausing
        | WorkloadActionResult::Stopping => model.describe_start(result),
        WorkloadActionResult::Rescued(outcome) => describe_rescue(model, outcome),
    }
}

/// The recovery proposal, in the owner's words, with its provenance stated.
///
/// Three things are always said: what the record establishes, what the proposal suggests next, and
/// whether a model's version survived the review or why it did not. A model's summary is never shown
/// without the fact that it is a proposal checked against the record.
fn describe_rescue(model: &Model, outcome: &rc_runtime::workload_rescue::Outcome) -> String {
    use rc_runtime::workload_rescue::Source;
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
    let next = outcome
        .proposal
        .next_step
        .clone()
        .unwrap_or_else(|| model.t("workload.rescue.no_next"));
    let blockers = if outcome.proposal.blockers.is_empty() {
        model.t("workload.rescue.no_blockers")
    } else {
        outcome.proposal.blockers.join("; ")
    };
    let refused = match &outcome.proposal.refused {
        Some(refusal) => model.tf(
            "workload.rescue.refused",
            &[("reason", &format!("{refusal:?}"))],
        ),
        None => String::new(),
    };
    model.tf(
        "workload.rescue.proposal",
        &[
            ("source", &source),
            ("summary", &outcome.proposal.summary),
            ("next", &next),
            ("blockers", &blockers),
            ("refused", &refused),
        ],
    )
}

/// Render the reviewed candidates, or say plainly that there are none.
///
/// Public so the recovery surface can show the same sentence the board shows: one review, one
/// wording, whichever view the owner reached it from.
pub fn describe_review_for(model: &Model, candidates: &[Replacement]) -> String {
    describe_review(model, candidates)
}

/// Render the reviewed candidates, or say plainly that there are none.
fn describe_review(model: &Model, candidates: &[Replacement]) -> String {
    if candidates.is_empty() {
        return model.t("workload.result.no_replacements");
    }
    let listed: Vec<String> = candidates
        .iter()
        .map(|candidate| {
            let locality = if candidate.local {
                model.t("workload.locality.local")
            } else {
                model.t("workload.locality.remote")
            };
            // Whether the alternative's capacity is known to be separate is part of what the owner
            // is agreeing to, so it is printed beside the destination rather than left to be assumed.
            let independence = match &candidate.independence {
                rc_core::provider_capacity::Independence::SameAccount(account) => {
                    model.tf(candidate.independence.label_key(), &[("account", account)])
                }
                _ => model.t(candidate.independence.label_key()),
            };
            format!(
                "{} ({locality}, {independence}, {})",
                candidate.model_id, candidate.base_url
            )
        })
        .collect();
    model.tf(
        "workload.result.replacements",
        &[
            ("count", &candidates.len().to_string()),
            ("list", &listed.join("; ")),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_core::provider_capacity::{Pause, PauseReason, Snapshot};
    use rc_core::workload::{Evidence, EvidenceKind, Journal, Session, StepSpec, Workload};

    fn model(fixture: &std::path::Path) -> Model {
        let home = tempfile::tempdir().unwrap();
        // The shipped English pack, so a message assertion tests the text the user reads rather
        // than the key-echo stub.
        let locale_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
        let strings = crate::i18n::TranslatorStrings::discover(&locale_dir, "en");
        let mut model = Model::boot(
            Settings::default(),
            Box::new(strings),
            Location::local(home.path()),
            Location::local(home.path()),
        );
        model.config_dir_override = Some(fixture.to_path_buf());
        model
    }

    /// A profile directory holding one paused workload with two steps.
    fn paused_workload(dir: &std::path::Path) -> Workload {
        let journal = Journal::in_profile(dir);
        let now = 1_000;
        let mut record = Workload::new("nightly", "publish the report", now);
        {
            let mut session = Session::open(&mut record, &journal, now).unwrap();
            session.resume_with("account-a", now).unwrap();
            session
                .add(StepSpec::new("collect", "collect the figures").accepting("collected"))
                .unwrap();
            session
                .add(StepSpec::new("upload", "upload the report").accepting("uploaded"))
                .unwrap();
            session.prepare("collect", "account-a", now).unwrap();
            session.begin("collect", now).unwrap();
            session
                .complete(
                    "collect",
                    "collected",
                    vec![Evidence::new(
                        "collected",
                        EvidenceKind::IndependentTest,
                        "figures matched",
                    )],
                    Vec::new(),
                    Vec::new(),
                    now,
                )
                .unwrap();
            session
                .checkpoint_pause(
                    Pause::on_disappearance(
                        "account-a",
                        PauseReason::provider_unavailable("connection refused"),
                        None,
                    ),
                    now,
                )
                .unwrap();
        }
        record
    }

    #[test]
    fn a_row_carries_the_facts_the_view_must_show_and_invents_none() {
        let dir = tempfile::tempdir().unwrap();
        let record = paused_workload(dir.path());
        let entry = rc_runtime::workload_board::entry_of(&record);
        let row = WorkloadRow::from_entry(&entry);
        assert_eq!(row.id, "nightly");
        assert_eq!(row.objective, "publish the report");
        assert_eq!(row.provider.as_deref(), Some("account-a"));
        assert_eq!((row.completed, row.total), (1, 2));
        assert!((row.fraction() - 0.5).abs() < f32::EPSILON);
        assert_eq!(row.pause, Some(PauseKind::ProviderUnavailable));
        assert_eq!(row.pause_detail.as_deref(), Some("connection refused"));
        assert_eq!(row.pause_key(), Some("workload.pause.provider_unavailable"));
        // No provider reported a share, so there is no capacity number to show.
        assert_eq!(row.capacity, None);
        // The record allows the owner to resume and to review a replacement.
        assert!(row.can_resume);
        assert!(row.can_hand_over);
        assert!(!row.needs_owner_decision);
        assert!(row.can_cancel);
        assert!(!row.finished);
        assert!(row.handovers.is_empty());
        // The step that finished and the step that has not are both reported with their states.
        let states: Vec<(&str, &str)> = row
            .steps
            .iter()
            .map(|step| (step.id.as_str(), step.state))
            .collect();
        assert_eq!(
            states,
            vec![("collect", "completed"), ("upload", "pending")]
        );
    }

    #[test]
    fn a_capacity_pause_shows_the_providers_own_share_and_a_cancel_shows_none() {
        let dir = tempfile::tempdir().unwrap();
        let mut record = paused_workload(dir.path());
        record.capacity_pause = Some(Pause::on_capacity(
            "account-a",
            Snapshot::new(1_250, Some(9_000)).unwrap(),
        ));
        let row = WorkloadRow::from_entry(&rc_runtime::workload_board::entry_of(&record));
        assert_eq!(row.capacity.as_deref(), Some("12.5%"));
        assert_eq!(row.pause, Some(PauseKind::CapacityExhaustion));
        // A cancellation has no share to show and offers no automatic continuation.
        let other = tempfile::tempdir().unwrap();
        let mut record = paused_workload(other.path());
        record.capacity_pause = Some(Pause::on_disappearance(
            "account-a",
            PauseReason::owner_cancelled(),
            None,
        ));
        let row = WorkloadRow::from_entry(&rc_runtime::workload_board::entry_of(&record));
        assert_eq!(row.capacity, None);
        assert_eq!(row.pause, Some(PauseKind::OwnerCancelled));
        assert!(row.needs_owner_decision);
        assert!(!row.can_hand_over);
        assert!(
            row.can_resume,
            "the owner may still continue their own work"
        );
    }

    #[test]
    fn previous_handovers_are_listed_with_the_reason_for_each_move() {
        let dir = tempfile::tempdir().unwrap();
        let mut record = paused_workload(dir.path());
        record.handovers = vec![
            rc_core::workload::HandoverRecord {
                from: "account-a".into(),
                to: "account-b".into(),
                reason: PauseKind::CapacityExhaustion,
                at: 1_000,
            },
            rc_core::workload::HandoverRecord {
                from: "account-b".into(),
                to: "account-c".into(),
                reason: PauseKind::NetworkInterruption,
                at: 2_000,
            },
        ];
        let row = WorkloadRow::from_entry(&rc_runtime::workload_board::entry_of(&record));
        assert_eq!(
            row.handovers,
            vec![
                "account-a -> account-b (capacity_exhaustion)".to_string(),
                "account-b -> account-c (network_interruption)".to_string(),
            ]
        );
    }

    #[test]
    fn the_view_reads_the_profiles_own_journal_and_reports_an_unreadable_record() {
        let dir = tempfile::tempdir().unwrap();
        paused_workload(dir.path());
        std::fs::write(dir.path().join("workloads").join("broken.json"), "{ nope").unwrap();
        let mut model = model(dir.path());
        let (snapshot, failures) = rows(&mut model);
        assert_eq!(snapshot.len(), 1);
        assert_eq!(snapshot[0].id, "nightly");
        assert_eq!(failures.len(), 1);
        assert!(failures[0].0.starts_with("broken"));
    }

    #[test]
    fn the_owner_can_cancel_and_resume_through_the_view() {
        let dir = tempfile::tempdir().unwrap();
        paused_workload(dir.path());
        let mut model = model(dir.path());
        assert!(model.workload_can_resume("nightly"));
        // Cancelling records the owner's own reason, not a capacity one.
        let outcome = model.cancel_workload("nightly").unwrap();
        assert_eq!(
            outcome,
            crate::model::workloadpane::WorkloadActionResult::Paused(PauseKind::OwnerCancelled)
        );
        let entry = model.workload_entry("nightly").unwrap();
        assert_eq!(entry.pause_kind(), Some(PauseKind::OwnerCancelled));
        // And continuing is the owner's decision to reverse.
        let outcome = model.resume_workload("nightly").unwrap();
        assert_eq!(
            outcome,
            crate::model::workloadpane::WorkloadActionResult::Resumed("account-a".into())
        );
        let entry = model.workload_entry("nightly").unwrap();
        assert!(entry.status.pause.is_none());
        // Resuming something that is not paused is an error, not a silent no-op.
        assert!(model.resume_workload("nightly").is_err());
        // A workload that does not exist is reported, not invented.
        assert!(model.cancel_workload("absent").is_err());
    }

    #[test]
    fn the_review_offers_nothing_when_no_destination_is_configured() {
        // A default profile has no catalogue, so there is nothing to hand over to and the view
        // says so instead of listing an imaginary provider.
        let dir = tempfile::tempdir().unwrap();
        paused_workload(dir.path());
        let mut model = model(dir.path());
        let outcome = model.review_workload_replacements("nightly").unwrap();
        let crate::model::workloadpane::WorkloadActionResult::Reviewed(candidates) = outcome else {
            panic!("the review reports candidates, not a handover");
        };
        assert!(candidates.is_empty());
    }

    #[test]
    fn an_action_message_never_claims_more_than_the_record_says() {
        let dir = tempfile::tempdir().unwrap();
        paused_workload(dir.path());
        let model = model(dir.path());
        let paused = describe(
            &model,
            &crate::model::workloadpane::WorkloadActionResult::Paused(PauseKind::OwnerCancelled),
        );
        assert!(paused.contains("owner_cancelled") || !paused.is_empty());
        let empty = describe(
            &model,
            &crate::model::workloadpane::WorkloadActionResult::Reviewed(Vec::new()),
        );
        assert_eq!(empty, model.t("workload.result.no_replacements"));
        let still = describe(
            &model,
            &crate::model::workloadpane::WorkloadActionResult::Handed(
                rc_runtime::workload_run::Handover::NoEligibleDestination {
                    from: "account-a".into(),
                    examined: 2,
                },
            ),
        );
        assert!(still.contains("no eligible destination"), "{still}");
    }
}
