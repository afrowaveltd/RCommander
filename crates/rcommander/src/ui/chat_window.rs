//! The agent chat window (Phase 16.1).
//!
//! A roomy conversation pane: the transcript scrolls, the answer streams in as the model writes it,
//! and *Stop* keeps what already arrived. Buttons are labelled through the i18n packs and coloured
//! from the active theme palette, so the window survives a theme switch like every other panel.
//!
//! Model answers are Markdown — that is what a language model writes — so they are rendered
//! through [`crate::ui::markdown_view`] instead of showing their asterisks. Parsing a line costs a
//! few microseconds, but a transcript is redrawn every frame while an answer streams, so finished
//! lines keep their parsed form until their text changes.

use std::collections::HashMap;

use crate::model::chat::Speaker;
use crate::model::{CommandOutcome, Model};
use crate::theme::Palette;
use crate::ui::markdown_view::{CodeCopyLabels, render_blocks_with_copy};
use egui::{Context, RichText};

mod analysis;
mod clipboard;
#[cfg(test)]
mod clipboard_tests;
mod generation;
#[cfg(test)]
mod model_tests;
mod snapshots;
#[cfg(test)]
mod transcript_tests;
use clipboard::ClipboardSnapshot;

/// State the view keeps between frames (scroll position, focus, parsed answers).
#[derive(Default)]
pub struct ChatUi {
    /// Scroll to the newest line on the next frame.
    pub follow: bool,
    /// Parsed Markdown keyed by a line's stable identity, with the text length it was parsed from.
    parsed: HashMap<u64, (usize, Vec<rc_help::Block>)>,
    transcript_scroll: Option<TranscriptScroll>,
    /// Where the window sits: collapsed, maximized, pinned.
    pub chrome: crate::ui::workspace_window::Chrome,
    clipboard_feedback: Option<&'static str>,
    response_copied: bool,
    analysis_details_open: bool,
    /// The named-snapshot window and its one pending action.
    snapshots_open: bool,
    snapshot_name: String,
    snapshot_confirm_restore: Option<(String, String)>,
    snapshot_confirm_delete: Option<(String, String)>,
    snapshot_notice: Option<String>,
    /// Whether the provider's reasoning is shown. Hidden by default and never implied.
    reasoning_open: bool,
    generation: generation::GenerationUi,
    dispatch_error: Option<String>,
    empty_provider: Option<Option<String>>,
    #[cfg(test)]
    clipboard_reader: Option<Box<dyn FnMut() -> ClipboardSnapshot>>,
}

struct TranscriptScroll {
    viewport: egui::ViewportId,
    panel: Option<crate::Side>,
    offset: f32,
    at_bottom: bool,
}

impl ChatUi {
    /// The parsed blocks of a line, reusing the previous parse while the text is unchanged.
    ///
    /// The length is enough of a fingerprint here: a streaming answer only ever grows, and any
    /// other change comes with a new line identity. The live analysis answer is not cached: it is
    /// parsed in the same frame that draws it, because it is the growing tail of the message.
    fn blocks(&mut self, seq: u64, text: &str) -> &[rc_help::Block] {
        let stale = match self.parsed.get(&seq) {
            Some((len, _)) => *len != text.len(),
            None => true,
        };
        if stale {
            self.parsed
                .insert(seq, (text.len(), rc_help::parse_markdown(text)));
        }
        &self.parsed.get(&seq).expect("just inserted").1
    }

    /// Forget the cache; the transcript was cleared.
    pub fn invalidate(&mut self) {
        self.parsed.clear();
    }

    fn paste_clipboard(&mut self, model: &mut Model) {
        self.response_copied = false;
        #[cfg(test)]
        let snapshot = self
            .clipboard_reader
            .as_mut()
            .map_or_else(clipboard::read_text, |read| read());
        #[cfg(not(test))]
        let snapshot = clipboard::read_text();
        self.clipboard_feedback = match snapshot {
            ClipboardSnapshot::Text(text) if !text.trim().is_empty() => {
                // The boundary carries this import's own identifier. The label templates are read
                // before the session is borrowed, and the identifier is filled in here because the
                // session owns it: a pasted snapshot cannot contain a marker for an import that
                // had not happened when it was copied.
                let begin = model.t("ai.chat.clipboard.begin");
                let end = model.t("ai.chat.clipboard.end");
                match model.chat().append_clipboard(&text, |labels| {
                    (fill(&begin, labels.id), fill(&end, labels.id))
                }) {
                    crate::model::chat::ClipboardPaste::Empty => Some("ai.chat.clipboard.empty"),
                    crate::model::chat::ClipboardPaste::Imported { truncated: true } => {
                        Some("ai.chat.clipboard.truncated")
                    }
                    crate::model::chat::ClipboardPaste::Imported { truncated: false } => None,
                }
            }
            ClipboardSnapshot::Empty | ClipboardSnapshot::Text(_) => {
                Some("ai.chat.clipboard.empty")
            }
            ClipboardSnapshot::Unavailable => Some("ai.chat.clipboard.unavailable"),
        };
    }
}

/// Fill the identifier into a clipboard boundary template.
fn fill(template: &str, id: u64) -> String {
    template.replace("{id}", &id.to_string())
}

/// What a chat surface offers the caller after a frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChatActions {
    /// The window's close button was pressed.
    pub close: bool,
}

/// Render the chat window; returns true when the user closed it.
///
/// The window has its own title row with minimize, maximize, pin and close, because a decorated
/// egui window offers only a close button and cannot be folded out of the way.
pub fn show(
    ctx: &Context,
    model: &mut Model,
    ui_state: &mut ChatUi,
    palette: &Palette,
    workspace: egui::Rect,
) -> bool {
    let title = model.t("ai.chat.title");
    let mut chrome = ui_state.chrome;
    let mut restored = false;
    let chrome_labels = crate::ui::workspace_window::ChromeLabels::new(model);
    let action = crate::ui::workspace_window::show(
        ctx,
        crate::ui::workspace_window::WindowSpec {
            id: "chat_window",
            title: &title,
            workspace,
        },
        &mut chrome,
        palette,
        &chrome_labels,
        |ui| {
            if crate::ui::panel_bar::restore_button(ui, model) {
                let _ = model.restore_panel_surface(crate::model::PanelSurface::Chat);
                restored = true;
            } else {
                let _ = body(ui, model, ui_state, palette, None);
            }
        },
    );
    ui_state.chrome = chrome;
    matches!(action, crate::ui::workspace_window::ChromeAction::Close) || restored
}

/// Run the same chat body in a native eframe viewport.
pub(crate) fn show_detached(
    ctx: &Context,
    model: &mut Model,
    ui_state: &mut ChatUi,
    palette: &Palette,
    origin: crate::model::chatpane::ChatPlacement,
) {
    let mut restored = false;
    let returned = ctx.show_viewport_immediate(
        egui::ViewportId::from_hash_of("rcommander-native-chat"),
        egui::ViewportBuilder::default()
            .with_title(model.t("ai.chat.detached_title"))
            .with_inner_size([850.0, 620.0])
            .with_min_inner_size([340.0, 300.0]),
        |ui, class| {
            if class != egui::ViewportClass::Immediate
                || ui.input(|input| input.viewport().close_requested())
            {
                return true;
            }
            egui::CentralPanel::default()
                .show(ui, |ui| {
                    let bar = crate::ui::panel_bar::surface_header(
                        ui,
                        model,
                        palette,
                        None,
                        crate::model::PanelSurface::Chat,
                    );
                    if crate::ui::panel_bar::apply(
                        model,
                        None,
                        crate::model::PanelSurface::Chat,
                        bar,
                    ) {
                        restored = true;
                        return true;
                    }
                    let inner = body(ui, model, ui_state, palette, origin.panel());
                    inner.close
                })
                .inner
        },
    );
    if returned || restored {
        model.return_detached_chat();
        ctx.request_repaint();
    }
}

/// Render the chat inside a panel, next to the file list of the other panel.
///
/// The panel keeps its listing underneath: nothing in the model is reset when the pane is opened,
/// so "show files" brings back the same directory, cursor and selection.
pub fn pane(
    ui: &mut egui::Ui,
    model: &mut Model,
    ui_state: &mut ChatUi,
    palette: &Palette,
    side: crate::model::Side,
) -> ChatActions {
    let mut actions = ChatActions::default();
    egui::Frame::new()
        .fill(palette.background)
        .stroke(egui::Stroke::new(1.0, palette.panel_border))
        .inner_margin(egui::Margin::same(4))
        .show(ui, |ui| {
            let bar = crate::ui::panel_bar::surface_header(
                ui,
                model,
                palette,
                Some(side),
                crate::model::PanelSurface::Chat,
            );
            if crate::ui::panel_bar::apply(model, Some(side), crate::model::PanelSurface::Chat, bar)
            {
                return;
            }
            ui.separator();
            let inner = body(ui, model, ui_state, palette, Some(side));
            actions.close |= inner.close;
        });
    actions
}

/// Apply the independent AI typography to one chat surface without touching the file manager.
/// Call inside a child scope so the global style and both file panels stay unchanged.
pub fn apply_ai_typography(ui: &mut egui::Ui, model: &Model) {
    let fonts = &model.settings.fonts;
    let display = model.settings.display.font_size;
    let installed = &model.installed_font_roles;
    let text = crate::theme::ai_font_id(fonts, display, "text", installed);
    let code = crate::theme::ai_font_id(fonts, display, "code", installed);
    let activity = crate::theme::ai_font_id(fonts, display, "activity", installed);
    let small = egui::FontId::new((text.size - 2.0).max(8.0), text.family.clone());
    let style = ui.style_mut();
    style
        .text_styles
        .insert(egui::TextStyle::Body, text.clone());
    style.text_styles.insert(egui::TextStyle::Button, text);
    style.text_styles.insert(egui::TextStyle::Small, small);
    style.text_styles.insert(egui::TextStyle::Monospace, code);
    style
        .text_styles
        .entry(egui::TextStyle::Name("ai-activity".into()))
        .or_insert(activity);
}

/// The transcript and the input row, shared by the window and the panel.
fn body(
    ui: &mut egui::Ui,
    model: &mut Model,
    ui_state: &mut ChatUi,
    palette: &Palette,
    placement: Option<crate::model::Side>,
) -> ChatActions {
    let compact = placement.is_some() && model.detached_chat_origin.is_none();
    let actions = ChatActions::default();
    let running = model.chat_is_running();
    let stopping = model.chat_workspace_is_stopping();
    if ui_state.clipboard_feedback == Some("ai.chat.clipboard.truncated")
        && !model.chat().has_clipboard_draft()
    {
        ui_state.clipboard_feedback = None;
    }
    let rtl = model.direction().is_rtl();
    if !model.chat_session.read_original {
        ui_state.analysis_details_open = false;
    }
    let label_clear = model.t("ai.chat.clear");
    let label_stop = model.t("ai.wait.cancel");
    let label_send = model.t("ai.chat.send");
    let label_empty = model.t("ai.chat.empty");
    let label_placeholder = model.t("ai.chat.placeholder");
    let label_prompts = model.t("prompt.pick");
    let send_hint = if stopping {
        model.t("workspace.read_stopping")
    } else if running {
        model.t("ai.chat.running")
    } else {
        model.t("ai.chat.hint")
    };
    let you = model.t("ai.chat.speaker.user");
    let assistant = model.t("ai.chat.speaker.model");
    let system = model.t("ai.chat.speaker.system");
    let mut send = false;
    let mut preview_transfer = false;
    let mut transfer_browser = false;
    let mut stop = false;
    let mut clear = false;
    let mut analysis_action = None;
    let mut paste_clipboard = false;
    let copy_reply = model.t("ai.chat.clipboard.copy_reply");
    let copy_code = model.t("ai.chat.clipboard.copy_code");
    let multiline = model.t("ai.chat.clipboard.multiline");
    let controls = model.t("ai.chat.clipboard.controls");
    let code_labels = CodeCopyLabels {
        copy: &copy_code,
        multiline: &multiline,
        controls: &controls,
    };

    row(ui, rtl, |ui| {
        if ui.small_button(&label_clear).clicked() {
            clear = true;
        }
        if !running
            && !model.chat_session.read_original
            && !model.chat_session.input.trim().is_empty()
            && ui.small_button(model.t("transfer.preview.open")).clicked()
        {
            preview_transfer = true;
        }
        if !model.chat_session.read_original
            && ui.small_button(model.t("transfer.browser.open")).clicked()
        {
            transfer_browser = true;
        }
        if model.chat_recovery_available()
            && ui.small_button(model.t("ai.chat.snapshots")).clicked()
        {
            ui_state.snapshots_open = true;
        }
        if running
            && !stopping
            && ui
                .small_button(RichText::new(&label_stop).color(palette.warning))
                .clicked()
        {
            stop = true;
        }
        if model.chat_session.read_original {
            analysis_action = analysis::controls(ui, model, ui_state, palette, running);
        } else {
            let label = model.t("ai.chat.context_free");
            let hint = model.t("ai.chat.context_free_hint");
            ui.add_enabled(
                !running,
                egui::Checkbox::new(&mut model.chat_session.context_free, label),
            )
            .on_hover_text(hint);
            if model.chat_is_private() {
                ui.label(
                    RichText::new(model.t("ai.privacy.indicator"))
                        .strong()
                        .color(palette.warning),
                )
                .on_hover_text(analysis::privacy_hint(model));
                analysis::public_action(ui, model, running);
            }
            // An open workspace is local evidence even before anything has been read, and its
            // owner needs the propose/review/promote steps on this surface from the start.
            if model.has_workspace() && !model.chat_session.context_free {
                analysis_action = analysis::controls(ui, model, ui_state, palette, running);
            }
        }
    });
    {
        let indicator = model.chat_context_indicator();
        let measurement = &indicator.measurement;
        let color = match indicator.state {
            crate::model::context_indicator::ContextIndicatorState::Normal => {
                ui.visuals().text_color()
            }
            crate::model::context_indicator::ContextIndicatorState::Elevated => {
                ui.visuals().warn_fg_color
            }
            crate::model::context_indicator::ContextIndicatorState::NearCompression
            | crate::model::context_indicator::ContextIndicatorState::Compressing => {
                ui.visuals().warn_fg_color
            }
            crate::model::context_indicator::ContextIndicatorState::Insufficient => {
                ui.visuals().error_fg_color
            }
            crate::model::context_indicator::ContextIndicatorState::Unknown => palette.hidden,
        };
        let occupancy = measurement
            .occupancy_percent
            .map(|percent| percent.to_string())
            .unwrap_or_else(|| model.t("context.unknown"));
        let capacity = measurement
            .max_context_tokens
            .map(|tokens| tokens.to_string())
            .unwrap_or_else(|| model.t("context.unknown"));
        let remaining = measurement
            .remaining_tokens
            .map(|tokens| tokens.to_string())
            .unwrap_or_else(|| model.t("context.unknown"));
        let label = format!(
            "{} {}  Context: {} / {} tokens ({} %)  Available: {}",
            indicator.state.glyph(),
            model.t(indicator.state.code()),
            measurement.total_tokens,
            capacity,
            occupancy,
            remaining
        );
        if ui
            .add(egui::Button::new(RichText::new(label).color(color).small()).frame(false))
            .on_hover_text(model.t("context.indicator.open"))
            .clicked()
        {
            model.open_context_details();
        }
    }
    if model.chat_source_consent().is_some() {
        analysis::consent(ui, model, palette, running);
    }
    // Document creation is a primary action, so it is not hidden inside the collapsible
    // details panel where a long source list could scroll it out of reach.
    if model.chat_session.read_original
        || (model.has_workspace() && !model.chat_workspace_is_progressive())
        || model.chat_remote_review().is_some()
    {
        analysis::remote(ui, model, ui_state, palette, running);
    }
    if model.chat_session.read_original
        || (model.chat_workspace_is_progressive() && !model.chat_session.context_free)
    {
        analysis::document(ui, model, palette, running);
    }
    if ui_state.analysis_details_open
        && (!model.chat_workspace_is_progressive() || !model.chat_session.context_free)
    {
        analysis::details(ui, model, palette, running, rtl);
    }
    ui.separator();

    let mut wait_status = None;
    if stopping {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(100));
        wait_status = Some(model.t("workspace.read_stopping"));
    } else if let Some(wait) = model.chat_waiting() {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(100));
        let label = model.t(wait.status_key());
        let elapsed = wait.elapsed_label();
        let mut status = format!("{label} · {elapsed}");
        if !wait.provider_active()
            && !wait.awaiting_approval
            && wait.loaded != Some(true)
            && let Some(seconds) = wait.estimate
        {
            let estimate = format!("{}:{:02}", seconds / 60, seconds % 60);
            status.push_str(" · ");
            status.push_str(&model.tf("ai.wait.estimate", &[("time", &estimate)]));
        }
        wait_status = Some(status);
        if wait.ask {
            egui::Window::new(model.t("ai.wait.title"))
                .id(egui::Id::unique("ai_wait_for_response"))
                .collapsible(false)
                .resizable(false)
                .show(ui.ctx(), |ui| {
                    ui.label(model.t("ai.wait.question"));
                    ui.label(&label);
                    ui.horizontal(|ui| {
                        if ui.button(model.t("ai.wait.continue")).clicked() {
                            model.chat_continue_waiting();
                        }
                        if ui.button(model.t("ai.wait.cancel")).clicked() {
                            stop = true;
                        }
                    });
                });
        }
    }

    // A panel is narrower than the window, so the input gets one line there and two in the window;
    // more lines of typing space would push the transcript out of sight.
    let rows = if compact { 1.0 } else { 2.0 };

    // The input row is a bottom panel *inside* the window: it keeps its own height while the
    // transcript above scrolls, so the prompt and its buttons are always reachable. Reserving a
    // guessed height instead is what put the last row half outside the window.
    egui::Panel::bottom(("chat_input_row", compact))
        .resizable(false)
        .show(ui, |ui| {
            apply_ai_typography(ui, model);
            // The prompt picker, when it is open, sits above the input so the choice is visible
            // while the text lands in the box below it.
            if model.prompt_picker.open {
                prompt_picker(ui, model, palette);
            }
            if let Some((_, failed)) = model.chat().parked_draft() {
                let key = if failed {
                    "ai.chat.restore_failed"
                } else {
                    "ai.chat.restore_newer"
                };
                if ui
                    .button(model.t(key))
                    .on_hover_text(model.t("ai.chat.restore_hint"))
                    .clicked()
                {
                    model.chat_session.swap_parked_draft();
                }
            }
            let width = ui.available_width();
            let height = ui.text_style_height(&egui::TextStyle::Body) * rows + 8.0;
            let input = egui::ScrollArea::vertical()
                .id_salt("chat_draft")
                .max_height(height)
                .show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut model.chat().input)
                            .return_key(egui::KeyboardShortcut::new(
                                egui::Modifiers::SHIFT,
                                egui::Key::Enter,
                            ))
                            .desired_rows(rows as usize)
                            .desired_width(width)
                            .align(if rtl {
                                egui::Align2::RIGHT_TOP
                            } else {
                                egui::Align2::LEFT_TOP
                            })
                            .hint_text(&label_placeholder),
                    )
                })
                .inner;
            if input.changed() && model.chat().reset_empty_draft_privacy() {
                ui_state.clipboard_feedback = None;
            }
            let awaiting_disclosure = model.chat_remote_review().is_some();
            let can_send = !running && !awaiting_disclosure && ui_state.empty_provider.is_none();
            if can_send
                && input.has_focus()
                && ui.input(|input| input.key_pressed(egui::Key::Enter) && !input.modifiers.shift)
            {
                send = true;
            }
            row(ui, rtl, |ui| {
                let button = ui.add_enabled(
                    can_send && !model.chat().input.trim().is_empty(),
                    egui::Button::new(&label_send),
                );
                if button.clicked() {
                    send = true;
                }
                let label = model.t("ai.chat.select_remote");
                if ui
                    .add_enabled(
                        !awaiting_disclosure,
                        egui::Checkbox::new(&mut model.chat().remote_model_selected, label),
                    )
                    .changed()
                {
                    ui_state.empty_provider = None;
                }
                if ui
                    .add_enabled(!running, egui::Button::new(&label_prompts))
                    .clicked()
                {
                    model.prompt_picker.open = !model.prompt_picker.open;
                }
                if ui.button(model.t("ai.generation.title")).clicked() {
                    ui_state.generation.open = true;
                }
                ui.label(RichText::new(send_hint).small().color(palette.hidden));
            });
            if model.chat_session.remote_model_selected && !awaiting_disclosure {
                ui.add(
                    egui::Label::new(
                        RichText::new(model.t("ai.chat.remote_selection_hint")).small(),
                    )
                    .wrap(),
                );
            }
            row(ui, rtl, |ui| {
                paste_clipboard = ui.button(model.t("ai.chat.clipboard.paste")).clicked();
                let incomplete = model.chat_session.response_is_incomplete();
                let can_copy = model.chat_session.response_fragments().next().is_some();
                let key = if incomplete && can_copy {
                    "ai.chat.clipboard.copy_incomplete"
                } else {
                    "ai.chat.clipboard.copy_response"
                };
                if ui
                    .add_enabled(can_copy, egui::Button::new(model.t(key)).wrap())
                    .on_hover_text(model.t("ai.chat.clipboard.copy_hint"))
                    .clicked()
                {
                    let response = model
                        .chat_session
                        .response_fragments()
                        .collect::<Vec<_>>()
                        .join("\n\n");
                    ui.ctx().copy_text(response);
                    ui_state.response_copied = true;
                }
                if model.chat().has_clipboard_draft() {
                    ui.label(RichText::new(model.t("ai.chat.clipboard.private_draft")).small());
                }
                if let Some(key) = ui_state.clipboard_feedback {
                    ui.label(RichText::new(model.t(key)).small().color(palette.warning));
                }
                if ui_state.response_copied {
                    ui.label(RichText::new(model.t("ai.chat.clipboard.response_copied")).small());
                }
            });
            craft_offer_panel(ui, model, running);
            workspace_offer_panel(ui, model, running);
            missing_tool_panel(ui, model, running);
            context_choice_panel(ui, model, running);
            reasoning(ui, model, ui_state, palette, rtl);
            chat_status(ui, model, ui_state, palette, rtl, wait_status.as_deref());
        });

    // The transcript takes whatever the bottom panel left, and scrolls on its own.
    let mut transcript = egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .stick_to_bottom(true);
    let viewport = ui.ctx().viewport_id();
    if let Some(previous) = &ui_state.transcript_scroll
        && (previous.viewport != viewport || previous.panel != placement)
        && !previous.at_bottom
    {
        transcript = transcript.vertical_scroll_offset(previous.offset);
    }
    let scroll = transcript.show(ui, |ui| {
        apply_ai_typography(ui, model);
        // A read-only borrow: rendering needs the transcript, not the session.
        let lines = &model.chat_session.lines;
        if lines.is_empty() {
            ui_state.invalidate();
            ui.label(RichText::new(&label_empty).italics().color(palette.hidden));
        }
        // The answer being written for the current analysis range belongs to its assistant
        // message in the transcript, not to the live-status area below. The buffer is the same
        // text the model keeps until the range commits; rendering it here means the owner reads
        // the answer where it will stay, and a commit replaces it in the same entry.
        let provisional = model.chat_session.analysis_provisional();
        let provisional_label = model.t(if model.chat_analysis_synthesising() {
            "ai.chat.synthesis_provisional"
        } else {
            "ai.chat.analysis_provisional"
        });
        let live_line = live_analysis_line(lines, provisional.is_some());
        for (index, line) in lines.iter().enumerate() {
            let speaker = match line.speaker {
                Speaker::User => &you,
                Speaker::Model => &assistant,
                Speaker::System => &system,
            };
            let live = provisional.filter(|_| Some(index) == live_line);
            transcript_line(
                ui,
                line,
                palette,
                ui_state,
                TranscriptLineView {
                    speaker,
                    copy_reply: &copy_reply,
                    code_labels: &code_labels,
                    live: live.map(|text| (text, provisional_label.as_str())),
                },
            );
        }
        if let Some(error) = &ui_state.dispatch_error {
            ui.add(egui::Label::new(RichText::new(error).color(palette.warning)).wrap());
        }
    });
    let offset = scroll.state.clamped_offset().y;
    ui_state.transcript_scroll = Some(TranscriptScroll {
        viewport,
        panel: placement,
        offset,
        at_bottom: scroll.content_size.y - scroll.inner_rect.height() - offset <= 2.0,
    });

    if clear {
        model.chat_clear();
        ui_state.analysis_details_open = false;
        ui_state.dispatch_error = None;
        ui_state.clipboard_feedback = None;
        ui_state.response_copied = false;
        ui_state.follow = true;
    }
    if stop {
        model.chat_stop();
    }
    let outcome = if paste_clipboard {
        ui_state.paste_clipboard(model);
        ui.ctx().request_repaint();
        CommandOutcome::None
    } else if preview_transfer {
        model.preview_chat_transfer()
    } else if transfer_browser {
        model.open_transfer_browser(crate::model::transfer::TransferSource::Chat)
    } else if send {
        model.chat_send_from(placement)
    } else if let Some(action) = analysis_action {
        action.run(model)
    } else {
        CommandOutcome::None
    };
    ui_state.generation.show(ui.ctx(), model);
    snapshots::window(ui.ctx(), model, ui_state);
    match outcome {
        CommandOutcome::Ok => {
            ui_state.analysis_details_open = false;
            ui_state.dispatch_error = None;
            ui_state.clipboard_feedback = None;
            ui_state.response_copied = false;
            ui_state.follow = true;
            ui.ctx().request_repaint();
        }
        CommandOutcome::Failed(message) => {
            let shown_in_transcript = model.chat_session.lines.last().is_some_and(|line| {
                line.speaker == Speaker::System && line.text.contains(&message)
            });
            ui_state.dispatch_error = (!shown_in_transcript).then_some(message);
            ui.ctx().request_repaint();
        }
        _ => {}
    }
    actions
}

/// Keep a proposed task workspace visible until the owner decides.
///
/// Nothing has been created when this panel appears. The path is the exact one the agent asked for;
/// approving opens the ordinary project review, where a remote provider and the folder are shown
/// together before any access is granted.
fn workspace_offer_panel(ui: &mut egui::Ui, model: &mut Model, chat_running: bool) {
    let Some(offer) = model.chat_workspace_offer().cloned() else {
        return;
    };
    ui.group(|ui| {
        ui.label(egui::RichText::new(model.t("workspace.offer.title")).strong());
        ui.label(model.tf(
            "workspace.offer.body",
            &[("folder", &offer.path.display().to_string())],
        ));
        if offer.exists {
            ui.label(model.tf(
                "workspace.offer.exists",
                &[("folder", &offer.path.display().to_string())],
            ));
        }
        ui.horizontal_wrapped(|ui| {
            let action = if offer.exists {
                "workspace.offer.use"
            } else {
                "workspace.offer.create"
            };
            if ui
                .add_enabled(!chat_running, egui::Button::new(model.t(action)))
                .clicked()
            {
                let _ = model.chat_review_workspace_offer();
            }
            if ui
                .add_enabled(
                    !chat_running,
                    egui::Button::new(model.t("workspace.offer.not_now")),
                )
                .clicked()
            {
                model.chat_decline_workspace_offer();
            }
        });
    });
}

/// Keep a paused analysis visible: what is missing, how to obtain it, and the same request.
///
/// The panel does not offer to install anything by itself. It exists so a missing extractor is a
/// recoverable pause with one retry, not a lost question and a worker that looks disconnected.
fn missing_tool_panel(ui: &mut egui::Ui, model: &mut Model, chat_running: bool) {
    let Some(tool) = model.chat_missing_tool().cloned() else {
        return;
    };
    ui.group(|ui| {
        ui.label(egui::RichText::new(model.t("workspace.missing_tool.title")).strong());
        ui.label(model.tf(
            "workspace.missing_tool.message",
            &[("component", &model.t(tool.component))],
        ));
        if let Some(obtain) = tool.obtain {
            ui.label(model.t(obtain));
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    !chat_running && model.chat_can_continue_analysis(),
                    egui::Button::new(model.t("workspace.missing_tool.retry")),
                )
                .on_hover_text(model.t("workspace.missing_tool.retry_hint"))
                .clicked()
            {
                let _ = model.chat_retry_missing_tool();
            }
            if ui
                .add_enabled(
                    !chat_running,
                    egui::Button::new(model.t("workspace.missing_tool.not_now")),
                )
                .clicked()
            {
                model.chat_decline_missing_tool();
            }
        });
    });
}

/// The sizes offered when a model never reported a window (STAB.1a).
///
/// The prominent list starts at 32K, not 4K: a modern model that reported no ceiling should not be
/// held at the old runner default. Smaller values appear only when the model's own metadata states
/// a ceiling below 32K, so a genuinely small local model is not offered a window it cannot hold.
/// The values are exact token counts; the button is their short label.
const CONTEXT_SIZES: [u64; 6] = [32_768, 65_536, 131_072, 262_144, 524_288, 1_048_576];

fn context_sizes(architecture: Option<u64>) -> Vec<u64> {
    let mut sizes = Vec::new();
    if let Some(ceiling) = architecture
        && ceiling < 32_768
    {
        for small in [4_096u64, 8_192, 16_384] {
            if ceiling >= small {
                sizes.push(small);
            }
        }
    }
    sizes.extend(
        CONTEXT_SIZES
            .iter()
            .copied()
            .filter(|tokens| architecture.is_none_or(|ceiling| *tokens <= ceiling)),
    );
    sizes
}

fn context_size_label(tokens: u64) -> String {
    if tokens >= 1_048_576 {
        format!("{}M", tokens / 1_048_576)
    } else {
        format!("{}K", tokens / 1_024)
    }
}

/// Ask once for the working window an analysis will use, instead of spending the 4 KiB stand-in.
///
/// The panel names what is unknown, shows the application's own recommendation when it made one,
/// and offers exact sizes. Choosing saves the value for this exact binding as an owner working
/// assumption and resumes the paused analysis; *Not now* keeps the task and runs it in the
/// conservative window the panel named. Nothing here installs, repairs, contacts a provider or
/// claims a maximum the provider never stated.
fn context_choice_panel(ui: &mut egui::Ui, model: &mut Model, chat_running: bool) {
    let Some(choice) = model.chat_context_choice().cloned() else {
        return;
    };
    ui.group(|ui| {
        ui.label(egui::RichText::new(model.t("ai.chat.context_choice.title")).strong());
        let body = match (choice.task, choice.fallback) {
            (rc_core::generation::GenerationTask::Chat, _) => {
                model.t("ai.chat.context_choice.body_chat")
            }
            (_, Some(fallback)) => model.tf(
                "ai.chat.context_choice.body",
                &[("fallback", &fallback.to_string())],
            ),
            (_, None) => model.t("ai.chat.context_choice.body_chat"),
        };
        ui.add(egui::Label::new(body).wrap());
        if let Some(recommended) = choice.recommendation {
            ui.label(model.tf(
                "ai.chat.context_choice.recommended",
                &[("tokens", &recommended.to_string())],
            ));
        }
        if let Some(ceiling) = choice.architecture {
            ui.label(model.tf(
                "ai.chat.context_choice.ceiling",
                &[("tokens", &ceiling.to_string())],
            ));
        }
        ui.horizontal_wrapped(|ui| {
            for tokens in context_sizes(choice.architecture) {
                let label = context_size_label(tokens);
                let response = ui
                    .add_enabled(!chat_running, egui::Button::new(label))
                    .on_hover_text(model.tf(
                        "ai.chat.context_choice.exact",
                        &[("tokens", &tokens.to_string())],
                    ));
                if response.clicked() {
                    let _ = model.chat_choose_context(tokens);
                }
            }
            if ui
                .add_enabled(
                    !chat_running,
                    egui::Button::new(model.t("ai.chat.context_choice.not_now")),
                )
                .clicked()
            {
                model.chat_decline_context();
            }
        });
        ui.add(
            egui::Label::new(
                egui::RichText::new(model.t("ai.chat.context_choice.assumption")).small(),
            )
            .wrap(),
        );
    });
}

/// Wrap controls in reading order while retaining each widget's keyboard behavior.
fn craft_offer_panel(ui: &mut egui::Ui, model: &mut Model, chat_running: bool) {
    use rc_core::capabilities::acquisition::{CRAFT_AUTHOR, CRAFT_LAUNCHER_URL};
    let Some(offer) = model.craft_offer().cloned() else {
        return;
    };
    let checking = model.craft_check_running();
    ui.group(|ui| {
        ui.label(model.tf("mcp.craft.missing", &[("app", offer.app.name)]));
        ui.horizontal_wrapped(|ui| {
            ui.hyperlink_to(model.t("mcp.craft.launcher"), CRAFT_LAUNCHER_URL);
            ui.hyperlink_to(
                model.tf(
                    "viewer.ocr.credit",
                    &[("app", offer.app.name), ("author", CRAFT_AUTHOR)],
                ),
                offer.app.project_url,
            );
        });
        if let Some(package) = offer.app.offer() {
            ui.label(model.tf(
                "viewer.ocr.package",
                &[
                    ("version", package.version),
                    ("license", package.license),
                    ("asset", package.asset),
                    (
                        "size",
                        &rc_core::format::format_size_unit(package.download_bytes),
                    ),
                ],
            ));
            ui.hyperlink_to(model.t("mcp.craft.release"), package.release_url);
        }
        ui.label(model.t("mcp.craft.preview_fallback"));
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    !chat_running && !checking,
                    egui::Button::new(model.t("mcp.craft.check")),
                )
                .on_hover_text(model.t("mcp.craft.check_hint"))
                .clicked()
            {
                model.request_craft_check(&offer);
            }
            if checking {
                ui.spinner();
            }
            if ui
                .add_enabled(!checking, egui::Button::new(model.t("mcp.craft.decline")))
                .clicked()
            {
                model.decline_craft_offer(&offer);
            }
        });
    });
}

fn row<R>(ui: &mut egui::Ui, rtl: bool, contents: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let layout = if rtl {
        egui::Layout::right_to_left(egui::Align::Center)
    } else {
        egui::Layout::left_to_right(egui::Align::Center)
    };
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), ui.spacing().interact_size.y),
        layout.with_main_wrap(true),
        contents,
    )
    .inner
}

/// The provider's own reasoning, collapsed by default and collapsible away entirely.
///
/// Nothing here is derived: the section appears only when the provider sent reasoning as its
/// own field, and the text is exactly what it sent.
fn reasoning(
    ui: &mut egui::Ui,
    model: &mut Model,
    ui_state: &mut ChatUi,
    palette: &Palette,
    rtl: bool,
) {
    if !model.chat_session.has_reasoning() {
        return;
    }
    let Some(text) = model.chat_session.reasoning().map(str::to_string) else {
        return;
    };
    row(ui, rtl, |ui| {
        let label = if ui_state.reasoning_open {
            model.t("ai.chat.reasoning.hide")
        } else {
            model.t("ai.chat.reasoning.show")
        };
        if ui
            .small_button(label)
            .on_hover_text(model.t("ai.chat.reasoning.hint"))
            .clicked()
        {
            ui_state.reasoning_open = !ui_state.reasoning_open;
        }
        ui.add(
            egui::Label::new(RichText::new(model.t("ai.chat.reasoning.supplied")).small()).wrap(),
        );
    });
    if !ui_state.reasoning_open {
        return;
    }
    egui::ScrollArea::vertical()
        .max_height(160.0)
        .id_salt("analysing-reasoning")
        .show(ui, |ui| {
            ui.add(egui::Label::new(RichText::new(text).small().color(palette.readonly)).wrap());
        });
}

fn chat_status(
    ui: &mut egui::Ui,
    model: &mut Model,
    ui_state: &mut ChatUi,
    palette: &Palette,
    rtl: bool,
    wait: Option<&str>,
) {
    row(ui, rtl, |ui| {
        model_selector(ui, model, &mut ui_state.empty_provider);
    });
    recovery_line(ui, model, palette);
    row(ui, rtl, |ui| {
        let actual = model.chat_session.answering_binding_label();
        let running = model.chat_is_running();
        let complete_without_identity =
            actual.is_none() && !model.chat_session.response_is_incomplete();
        if (running || complete_without_identity)
            && let Some(requested) = model.chat_session.requested_binding_label()
        {
            let label = model.tf("ai.chat.requested_model", &[("model", &requested)]);
            ui.add(egui::Label::new(RichText::new(label).small()).wrap());
            if !running {
                ui.add(
                    egui::Label::new(RichText::new(model.t("ai.chat.answering_unknown")).small())
                        .wrap(),
                );
            }
        }
        if let Some(actual) = actual {
            let label = model.tf("ai.chat.answering_model", &[("model", &actual)]);
            ui.add(egui::Label::new(RichText::new(label).small().strong()).wrap());
        }
        if let Some(reason) = model.chat_session.fallback_notice() {
            ui.add(egui::Label::new(RichText::new(reason).small()).wrap());
        }
        // Where the model that answers actually runs. Derived from evidence, never from the owner's
        // global permission: the setting says what is allowed in general, this says what happens here.
        if let Some((locality, evidence, provider)) = model.chat_locality() {
            let label = format!("{} — {provider}", model.t(locality.label_key()),);
            let mut hint = model.t(locality.explanation_key());
            if locality.is_on_device() {
                hint.push('\n');
                hint.push_str(&model.t("locality.on_device.private"));
            }
            if let Some(detail) = &evidence.detail {
                hint.push('\n');
                hint.push_str(detail);
            }
            let colour = if locality.is_on_device() {
                palette.directory
            } else if locality.is_established() {
                palette.warning
            } else {
                palette.hidden
            };
            ui.add(egui::Label::new(RichText::new(label).small().color(colour)).wrap())
                .on_hover_text(hint);
        }
        if let Some(usage) = usage_text(model) {
            let hint = model
                .chat_usage()
                .map(|stats| {
                    format!(
                        "{}\n{}",
                        model.t("ai.usage.hint"),
                        model.generation_usage_details(&stats)
                    )
                })
                .unwrap_or_else(|| model.t("ai.usage.hint"));
            ui.add(egui::Label::new(RichText::new(usage).small()).wrap())
                .on_hover_text(hint);
        }
        if let Some(wait) = wait {
            ui.spinner();
            ui.add(egui::Label::new(RichText::new(wait).small().color(palette.accent)).wrap());
        }
    });
}

/// Shared by the embedded and detached composer.
fn model_selector(
    ui: &mut egui::Ui,
    model: &mut Model,
    empty_provider: &mut Option<Option<String>>,
) {
    use crate::model::chat_recovery::ModelSelection;
    let selection = model.model_selection();
    let all = model.selectable_models();
    let chosen = selection
        .named()
        .and_then(|id| all.iter().find(|item| item.model == id));
    let automatic = model.t("ai.model.automatic");
    let caption = model.t("ai.chat.provider");
    let selected_text = chosen.map(|item| item.name.clone()).unwrap_or_else(|| {
        if selection.named().is_some() {
            model.t("ai.chat.binding_unavailable")
        } else {
            automatic.clone()
        }
    });
    let mut next: Option<String> = None;
    let mut automatic_chosen = false;
    egui::ComboBox::new("chat-provider-selection", caption)
        .selected_text(selected_text)
        .width(180.0)
        .show_ui(ui, |ui| {
            if ui
                .selectable_label(selection.named().is_none(), &automatic)
                .clicked()
            {
                automatic_chosen = true;
            }
            for (heading, local, enabled) in [
                ("ai.model.group.local", true, true),
                ("ai.model.group.remote", false, true),
                ("ai.model.group.local_disabled", true, false),
                ("ai.model.group.remote_disabled", false, false),
            ] {
                let items: Vec<_> = all
                    .iter()
                    .filter(|item| item.local == local && item.enabled == enabled)
                    .collect();
                if items.is_empty() {
                    continue;
                }
                ui.add_space(2.0);
                ui.label(RichText::new(model.t(heading)).small().strong());
                for item in items {
                    let selected = chosen.is_some_and(|chosen| chosen.model == item.model);
                    let clickable = item.enabled || item.owner_disabled;
                    let text = if clickable {
                        RichText::new(&item.label)
                    } else {
                        RichText::new(&item.label).weak()
                    };
                    let response =
                        ui.add_enabled(clickable, egui::Button::selectable(selected, text));
                    let response = if item.owner_disabled {
                        response.on_hover_text(model.t("ai.model.click_to_enable"))
                    } else if !item.enabled {
                        response.on_disabled_hover_text(item.reason.clone().unwrap_or_default())
                    } else {
                        response.on_hover_text(&item.label)
                    };
                    if response.clicked() {
                        next = Some(item.model.clone());
                    }
                }
            }
            if ui.button(model.t("ai.model.settings")).clicked() {
                ui.close();
                let _ = model.open_options_on(crate::model::dialogs::OptionsTab::Models);
            }
        });
    if automatic_chosen {
        *empty_provider = None;
        let _ = model.set_model_selection(ModelSelection::Automatic);
    }
    if let Some(id) = next {
        *empty_provider = None;
        if all
            .iter()
            .find(|item| item.model == id)
            .is_some_and(|item| item.owner_disabled)
        {
            let _ = model.activate_and_select_model(&id);
        } else {
            if let Some(item) = all.iter().find(|item| item.model == id) {
                model.chat_session.remote_model_selected = !item.local;
            }
            let _ = model.set_model_selection(ModelSelection::Only(id));
        }
    }
    if let Some(id) = selection.named()
        && let Some(item) = all.iter().find(|item| item.model == id)
        && item.enabled
        && item.connection.is_some()
    {
        let mut fallback = selection.allows_fallback();
        if ui
            .checkbox(&mut fallback, model.t("ai.chat.allow_fallback"))
            .changed()
        {
            let _ = model.set_model_selection(if fallback {
                ModelSelection::Prefer(id.into())
            } else {
                ModelSelection::Only(id.into())
            });
        }
    }
}

/// What provider recovery is doing, in one sentence, while it is doing it.
fn recovery_line(ui: &mut egui::Ui, model: &mut Model, palette: &Palette) {
    if model.has_queued_handover() {
        ui.horizontal(|ui| {
            let key = if model.queued_handover_in_flight() {
                "handover.in_flight_visible"
            } else {
                "handover.queued_kept"
            };
            if ui.button(model.t("handover.cancel_action")).clicked() {
                let _ = model.cancel_queued_handover();
            }
            ui.add(
                egui::Label::new(RichText::new(model.t(key)).small().color(palette.warning)).wrap(),
            );
        });
    }
    let Some(recovery) = model.chat_recovery() else {
        return;
    };
    let engine = recovery.current.label();
    let stage = model.t(recovery.stage.key());
    let text = model.tf("recovery.line", &[("engine", &engine), ("stage", &stage)]);
    let colour = if recovery.stage.is_active() {
        palette.accent
    } else {
        palette.warning
    };
    let mut hint = model.tf(
        "recovery.line.hint",
        &[
            ("preferred", &recovery.preferred.label()),
            ("engine", &engine),
        ],
    );
    if let Some(evidence) = &recovery.evidence {
        hint.push('\n');
        hint.push_str(evidence);
    }
    ui.add(egui::Label::new(RichText::new(text).small().color(colour)).wrap())
        .on_hover_text(hint);
}

pub(super) fn usage_text(model: &Model) -> Option<String> {
    use rc_runtime::generation_telemetry::{GenerationState, format_rate};
    let usage = model.chat_usage()?;
    let input = format!(
        "{}{}",
        if usage.input_estimated { "≈" } else { "" },
        usage.input
    );
    let output = usage.output.map_or_else(
        || "—".into(),
        |count| format!("{}{count}", if usage.output_estimated { "≈" } else { "" }),
    );
    let rate = format_rate(usage.rate, usage.rate_estimated).unwrap_or_else(|| "—".into());
    let mut text = model.tf(
        "ai.usage.status",
        &[("input", &input), ("output", &output), ("rate", &rate)],
    );
    if matches!(
        usage.state,
        GenerationState::Paused | GenerationState::Waiting
    ) && usage.rate.is_some()
    {
        text.push_str(" · ");
        text.push_str(&model.t(usage.state.code()));
    }
    if let Some(code) = usage.transport_phase_code
        && matches!(
            usage.state,
            GenerationState::Waiting | GenerationState::Generating | GenerationState::Paused
        )
    {
        text.push_str(" · ");
        text.push_str(&model.t(code));
    }
    Some(text)
}

/// The prompt catalogue: category tabs, a search field, the list and a preview.
///
/// The preview shows the text that will be inserted with the variables already filled in, which is
/// the only honest way to offer a prompt with `{{selection}}` in it: the user sees the question
/// before it is asked.
fn prompt_picker(ui: &mut egui::Ui, model: &mut Model, palette: &Palette) {
    use rc_core::prompt::Category;
    egui::Frame::new()
        .fill(palette.header_background)
        .inner_margin(egui::Margin::same(6))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                let all_label = model.t("prompt.all");
                let none = model.prompt_picker.category.is_none();
                if ui.selectable_label(none, all_label).clicked() {
                    model.prompt_picker.category = None;
                    model.prompt_picker.selected = 0;
                }
                for category in Category::ALL {
                    let label = model.t(category.label_key());
                    let chosen = model.prompt_picker.category == Some(category);
                    if ui.selectable_label(chosen, label).clicked() {
                        model.prompt_picker.category = Some(category);
                        model.prompt_picker.selected = 0;
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(model.t("dialog.config.cancel")).clicked() {
                        model.prompt_picker.open = false;
                    }
                });
            });
            let search_hint = model.t("prompt.search");
            ui.horizontal(|ui| {
                let search = ui.add(
                    egui::TextEdit::singleline(&mut model.prompt_picker.search)
                        .desired_width(220.0)
                        .hint_text(&search_hint),
                );
                if search.changed() {
                    model.prompt_picker.selected = 0;
                }
                let visible = model.visible_prompts();
                ui.label(
                    RichText::new(
                        model.tf("prompt.count", &[("count", &visible.len().to_string())]),
                    )
                    .small()
                    .color(palette.hidden),
                );
            });
            let entries = model.visible_prompts();
            let mut chosen: Option<String> = None;
            egui::ScrollArea::vertical()
                .max_height(140.0)
                .auto_shrink([false, true])
                .id_salt("prompt_list")
                .show(ui, |ui| {
                    for (index, entry) in entries.iter().enumerate() {
                        let selected = index == model.prompt_picker.selected;
                        let label = if entry.prompt.about.trim().is_empty() {
                            entry.prompt.title.clone()
                        } else {
                            format!("{} — {}", entry.prompt.title, entry.prompt.about)
                        };
                        let id = entry.prompt.id.clone();
                        let mut unpin = false;
                        let mut pin = false;
                        ui.horizontal(|ui| {
                            let pinned = model.prompt_is_pinned(&id);
                            let prefix = if pinned {
                                format!("* {}", label)
                            } else {
                                label
                            };
                            let response = ui.selectable_label(selected, prefix);
                            if response.clicked() {
                                model.prompt_picker.selected = index;
                                chosen = Some(id.clone());
                            }
                            // A built-in prompt says where it comes from, so nobody looks for a
                            // way to edit it in place.
                            if entry.builtin {
                                response.on_hover_text(model.t("prompt.builtin.hint"));
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    let label = if pinned {
                                        model.t("prompt.unpin")
                                    } else {
                                        model.t("prompt.pin")
                                    };
                                    if ui.small_button(label).clicked() {
                                        if pinned {
                                            unpin = true;
                                        } else {
                                            pin = true;
                                        }
                                    }
                                },
                            );
                        });
                        if unpin || pin {
                            model.toggle_prompt_pin(&id);
                        }
                    }
                });
            if let Some(id) = chosen {
                model.insert_prompt(&id);
            } else if let Some(entry) = entries.get(model.prompt_picker.selected) {
                // Preview the selected prompt so the variables are visible before the click.
                let id = entry.prompt.id.clone();
                if model.prompt_picker.preview.is_empty() {
                    model.preview_prompt(&id);
                }
                let preview = model.prompt_picker.preview.clone();
                let missing = model.prompt_picker.missing.clone();
                if !preview.is_empty() {
                    ui.separator();
                    ui.label(
                        RichText::new(model.t("prompt.preview"))
                            .small()
                            .color(palette.hidden),
                    );
                    ui.add(egui::Label::new(RichText::new(&preview).small().italics()).wrap());
                    if !missing.is_empty() {
                        let names = missing.join(", ");
                        ui.label(
                            RichText::new(model.tf("prompt.missing", &[("names", &names)]))
                                .small()
                                .color(palette.warning),
                        );
                    }
                }
                if ui.button(model.t("prompt.use")).clicked() {
                    model.insert_prompt(&id);
                }
            }
        });
}

/// The transcript line that owns the answer still being written for an analysis range.
///
/// It is the last streaming assistant line: earlier lines are finished, and a system note or a
/// question never carries the answer. The live text is rendered in that line's body, so accepting
/// the range settles the same entry rather than moving the words to a new message.
fn live_analysis_line(
    lines: &[crate::model::chat::ChatLine],
    has_provisional: bool,
) -> Option<usize> {
    if !has_provisional {
        return None;
    }
    lines
        .iter()
        .rposition(|line| line.streaming && line.speaker == Speaker::Model)
}

/// The per-line labels and the live tail a transcript entry is drawn with.
struct TranscriptLineView<'a> {
    speaker: &'a str,
    copy_reply: &'a str,
    code_labels: &'a CodeCopyLabels<'a>,
    live: Option<(&'a str, &'a str)>,
}

/// One transcript entry: speaker name, then the text with an "in progress" marker.
///
/// `view.live` carries the answer text still being produced for this line and the label that marks
/// it as not yet verified. It is rendered after the stored text, in the same entry, so a committed
/// range settles the message the owner is already reading instead of moving it.
fn transcript_line(
    ui: &mut egui::Ui,
    line: &crate::model::chat::ChatLine,
    palette: &Palette,
    ui_state: &mut ChatUi,
    view: TranscriptLineView<'_>,
) {
    ui.horizontal_wrapped(|ui| {
        let colour = match line.speaker {
            Speaker::User => palette.accent,
            Speaker::Model => palette.directory,
            Speaker::System => palette.hidden,
        };
        ui.label(RichText::new(view.speaker).strong().color(colour));
        if line.streaming {
            ui.label(RichText::new("…").color(palette.hidden));
        } else if line.speaker == Speaker::Model
            && !line.text.is_empty()
            && ui.small_button(view.copy_reply).clicked()
        {
            ui.ctx().copy_text(line.text.clone());
        }
    });
    ui.horizontal(|ui| {
        // Indent the body so a long answer is visibly the answer, not another speaker.
        ui.add_space(12.0);
        ui.vertical(|ui| match line.speaker {
            // An answer is Markdown: headings, lists, tables and code fences are what a model
            // writes, and showing the markup characters instead would be harder to read.
            Speaker::Model => {
                let mut link_target = None;
                // Accepted ranges already in the message stay visible while the next one is
                // being written; the live tail is appended below them.
                if !line.text.is_empty() {
                    let blocks = ui_state.blocks(line.seq, &line.text);
                    render_blocks_with_copy(
                        ui,
                        blocks,
                        palette,
                        &mut link_target,
                        (!line.streaming).then_some(view.code_labels),
                    );
                }
                if let Some((text, label)) = view.live {
                    if !line.text.is_empty() {
                        ui.add_space(4.0);
                    }
                    ui.label(RichText::new(label).small().color(palette.accent));
                    let blocks = rc_help::parse_markdown(text);
                    render_blocks_with_copy(ui, &blocks, palette, &mut link_target, None);
                }
            }
            // A question and a system note are plain text, indented so they line up.
            _ => {
                let mut text = RichText::new(&line.text);
                if line.speaker == Speaker::System {
                    text = text.italics().color(palette.hidden);
                }
                ui.add(egui::Label::new(text).wrap());
            }
        });
    });
    ui.add_space(6.0);
}
