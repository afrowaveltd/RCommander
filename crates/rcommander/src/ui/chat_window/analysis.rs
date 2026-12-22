//! Compact status and optional source controls for explicit original-file analysis.

use super::{ChatUi, row};
use crate::model::chat::{
    AnalysisUnit, ChatAnalysisSource, SourceConsent, analysis_error_key, generation::AnalysisStop,
};
use crate::{model::Model, theme::Palette};
use egui::RichText;

#[derive(Clone, Copy)]
pub(super) enum Action {
    Continue,
    Summarize,
    End,
    Retry,
}

impl Action {
    pub(super) fn run(self, model: &mut Model) -> crate::model::CommandOutcome {
        match self {
            Self::Continue => model.chat_continue_original(),
            Self::Summarize => model.chat_summarize_analysis(),
            Self::End => model.chat_end_analysis(),
            Self::Retry => model.chat_retry_analysis_synthesis(),
        }
    }
}

pub(super) fn controls(
    ui: &mut egui::Ui,
    model: &mut Model,
    state: &mut ChatUi,
    palette: &Palette,
    running: bool,
) -> Option<Action> {
    if let Some(target) = model.chat_remote_destination() {
        ui.label(
            RichText::new(model.tf("ai.remote.active", &[("target", &target)]))
                .strong()
                .color(palette.warning),
        );
    } else {
        // A reviewed remote send is offered under these controls. When it cannot be, the
        // privacy indicator names the setting or endpoint in the way instead of leaving the
        // owner to guess why the choice is missing. The reason rides on the existing hover
        // text so the primary document action keeps its place on the surface.
        let mut hint = privacy_hint(model);
        if !model.chat_workspace_is_progressive()
            && let Some(reason) = model.chat_remote_unavailable()
        {
            hint.push('\n');
            hint.push_str(&reason);
        }
        ui.label(
            RichText::new(model.t("ai.chat.analysis_local"))
                .strong()
                .color(palette.warning),
        )
        .on_hover_text(hint);
    }
    let details_key = if state.analysis_details_open {
        "ai.chat.details.hide"
    } else {
        "ai.chat.details.show"
    };
    if ui.small_button(model.t(details_key)).clicked() {
        state.analysis_details_open = !state.analysis_details_open;
    }
    if !running {
        // The three steps of working on the copies, in the order they are taken. They are on the
        // chat surface because that is where the owner already is when the analysis finishes; the
        // row menu keeps the same commands for the panel workflow. This is drawn before the
        // progress enquiry, because a workspace with no analysis yet still needs the workflow.
        workspace_editing_actions(ui, model, palette);
    }
    let measured = model.chat_original_progress()?;
    let (processed, total) = (measured.processed, measured.total);
    let complete = model
        .chat_analysis_coverage()
        .is_some_and(|coverage| coverage.complete);
    let active = model.chat_workspace_active_range();
    let progress = if model.chat_workspace_is_progressive() && measured.unit == AnalysisUnit::Bytes
    {
        let processing = active.map_or(0, |range| range.span.end - range.span.start);
        model.tf(
            "workspace.checkpoint.progress",
            &[
                ("confirmed", &processed.to_string()),
                ("processing", &processing.to_string()),
                (
                    "remaining",
                    &total
                        .saturating_sub(processed)
                        .saturating_sub(processing)
                        .to_string(),
                ),
            ],
        )
    } else if total == 0 && !complete {
        // A document's page count is unknown until it has been opened. Reporting "0/0 pages" or a
        // percentage of nothing would be a number this application invented. A finished analysis of
        // an empty source is the other case: it has a real total of zero and says so.
        model.t("ai.chat.analysis_starting")
    } else {
        model.tf(
            measured.unit.coverage_key(),
            &[
                ("processed", &processed.to_string()),
                ("total", &total.to_string()),
            ],
        )
    };
    // What is happening, in the owner's terms: a percentage rather than offsets, and one of four
    // stages rather than whatever the last event happened to be called (Phase 43.3). The noun is the
    // one the numbers are counted in, so a page range is never described as bytes.
    let percent = measured.percent();
    let description = match (complete, percent.is_some()) {
        (true, _) => model.tf(
            measured.unit.detail_key(true),
            &[("total", &total.to_string())],
        ),
        (false, true) => {
            let key = match measured.unit {
                AnalysisUnit::Bytes => "workspace.read_percent",
                AnalysisUnit::Pages => "workspace.read_percent_pages",
                AnalysisUnit::Sections => "workspace.read_percent_sections",
                AnalysisUnit::SheetRanges => "workspace.read_percent_sheet_ranges",
                AnalysisUnit::Slides => "workspace.read_percent_slides",
                AnalysisUnit::Sources => "workspace.read_percent_sources",
            };
            model.tf(
                key,
                &[
                    ("percent", &percent.unwrap_or_default().to_string()),
                    ("processed", &processed.to_string()),
                    ("total", &total.to_string()),
                ],
            )
        }
        (false, false) => model.t("ai.chat.analysis_starting"),
    };
    let detail = match active {
        Some(range) if range.unit == rc_runtime::analysis_sources::SourceUnit::Bytes => {
            format!("{}\n{description}", range.name)
        }
        Some(range) => {
            let text = model.range_unit_label(
                range.unit,
                range.span.start as u32 + 1,
                range.span.end as u32,
            );
            format!("{} · {text}\n{description}", range.name)
        }
        None => description,
    };
    ui.label(RichText::new(progress).small())
        .on_hover_text(detail);
    if model.chat_analysis_synthesising() {
        ui.label(RichText::new(model.t("workspace.synthesis.preparing")).small());
    }
    if !running && let Some(notice) = model.workspace_pending_range_notice() {
        ui.label(RichText::new(notice).small().color(palette.warning));
    }
    if let Some(pending) = model.chat_workspace_pause_pending() {
        let key = if pending {
            "workspace.checkpoint.pausing"
        } else {
            "workspace.checkpoint.pause"
        };
        if ui
            .add_enabled(!pending, egui::Button::new(model.t(key)).small())
            .clicked()
        {
            model.chat_pause_workspace();
        }
    }
    if running {
        return None;
    }
    let mut chosen = None;
    for (available, key, action) in [
        (
            model.chat_can_continue_analysis(),
            "workspace.read_continue",
            Action::Continue,
        ),
        (
            model.chat_can_summarize_analysis(),
            "workspace.synthesis.summarize",
            Action::Summarize,
        ),
        (
            model.chat_can_retry_analysis_synthesis(),
            "workspace.synthesis.retry",
            Action::Retry,
        ),
        (
            model.chat_can_end_analysis(),
            "workspace.synthesis.end",
            Action::End,
        ),
    ] {
        if available && ui.small_button(model.t(key)).clicked() {
            chosen = Some(action);
        }
    }
    chosen
}

/// Propose, review, promote: the copy workflow in one strip.
///
/// Each button runs the command the panel row menu already uses, so there is one implementation of
/// each step rather than a second path from the chat surface.
fn workspace_editing_actions(ui: &mut egui::Ui, model: &mut Model, palette: &Palette) {
    if !model.has_workspace() {
        return;
    }
    let available = model.workspace_edits_available();
    ui.horizontal(|ui| {
        if ui
            .add(egui::Button::new(model.t("workspace.edits.propose")).small())
            .on_hover_text(model.t("workspace.edits.propose_hint"))
            .clicked()
        {
            model.execute("cm_EditWorkspace");
        }
        if ui
            .add_enabled(
                available,
                egui::Button::new(model.t("workspace.edits.review")).small(),
            )
            .on_hover_text(model.t("workspace.edits.review_hint"))
            .clicked()
        {
            model.execute("cm_ReviewWorkspaceEdits");
        }
        if ui
            .add(egui::Button::new(model.t("workspace.promote")).small())
            .on_hover_text(model.t("workspace.promote_hint"))
            .clicked()
        {
            model.execute("cm_ReviewWorkspace");
        }
    });
    // What is ready right now, so the next step is visible without opening a dialog.
    let status = if available {
        Some("workspace.edits.ready")
    } else if model.has_workspace() {
        Some("workspace.edits.pending_hint")
    } else {
        None
    };
    if let Some(key) = status {
        ui.label(RichText::new(model.t(key)).small().color(palette.hidden));
    }
}

pub(super) fn remote(
    ui: &mut egui::Ui,
    model: &mut Model,
    state: &mut super::ChatUi,
    palette: &Palette,
    running: bool,
) {
    if let Some(message) = model.chat_remote_review() {
        egui::Window::new(model.t("ai.remote.choose"))
            .id(egui::Id::unique("remote_file_disclosure"))
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .collapsible(false)
            .resizable(false)
            .default_width(420.0)
            .show(ui.ctx(), |ui| {
                egui::ScrollArea::vertical()
                    .max_height(240.0)
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(RichText::new(message).color(palette.warning)).wrap(),
                        );
                    });
                if let Some((digest, summary)) = &state.transfer {
                    ui.label(summary);
                    if state.uncertain_transfer {
                        if ui.button(model.t("transfer.abandon")).clicked() {
                            state.dispatch_error = model.abandon_transfer(false, digest).err();
                            state.transfer = None;
                        } else if ui.button(model.t("dialog.no")).clicked() {
                            state.transfer = None;
                        }
                        return;
                    }
                    if ui.button(model.t("transfer.confirm")).clicked() {
                        state.dispatch_error = match model.chat_transfer_send(digest) {
                            crate::model::CommandOutcome::Failed(error) => Some(error),
                            _ => None,
                        };
                        state.transfer = None;
                    } else if ui.button(model.t("dialog.no")).clicked() {
                        state.transfer = None;
                    }
                    return;
                }
                if !running && ui.button(model.t("transfer.review")).clicked() {
                    state.uncertain_transfer = false;
                    match model.transfer_recovery(false) {
                        Ok(Some(review)) => {
                            state.uncertain_transfer = true;
                            state.transfer = Some(review);
                            return;
                        }
                        Err(error) => {
                            state.dispatch_error = Some(error);
                            return;
                        }
                        Ok(None) => {}
                    }
                    match model.chat_transfer_preview() {
                        Ok(preview) => state.transfer = Some(preview),
                        Err(error) => state.dispatch_error = Some(error),
                    }
                }
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(!running, egui::Button::new(model.t("dialog.yes")))
                        .clicked()
                    {
                        state.dispatch_error = match model.chat_confirm_remote_review() {
                            crate::model::CommandOutcome::Failed(message) => Some(message),
                            _ => None,
                        };
                    }
                    if ui.button(model.t("dialog.no")).clicked()
                        && model.chat_decline_remote_review()
                    {
                        state.dispatch_error = Some(model.t("ai.chat.remote_declined"));
                    }
                });
            });
        return;
    }
    state.transfer = None;
    if model.chat_remote_destination().is_some()
        && ui.small_button(model.t("ai.remote.revoke")).clicked()
    {
        model.chat_revoke_remote();
    }
}

pub(super) fn details(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    running: bool,
    rtl: bool,
) {
    egui::ScrollArea::vertical()
        .id_salt("analysis_details")
        .max_height((ui.available_height() * 0.3).min(135.0))
        .auto_shrink([false, true])
        .show(ui, |ui| {
            sources(ui, model, palette, running, rtl);
            if model.chat_session.read_original {
                ui.add(egui::Label::new(model.t("workspace.read_limit")).wrap());
                encoding(ui, model, running, rtl);
            }
            if let Some(measured) = model.chat_original_progress() {
                let complete = model
                    .chat_analysis_coverage()
                    .is_some_and(|coverage| coverage.complete);
                ui.label(model.tf(
                    measured.unit.detail_key(complete),
                    &[
                        ("processed", &measured.processed.to_string()),
                        ("total", &measured.total.to_string()),
                    ],
                ));
            }
            budget(ui, model);
            row(ui, rtl, |ui| {
                if model.chat_session.read_original
                    && ui
                        .add_enabled(
                            !running,
                            egui::Button::new(model.t("workspace.read_back_to_chat")),
                        )
                        .clicked()
                {
                    model.chat_return_from_original();
                }
                if model.chat_is_private() {
                    public_action(ui, model, running);
                }
            });
            ui.add(
                egui::Label::new(
                    RichText::new(privacy_hint(model))
                        .small()
                        .color(palette.hidden),
                )
                .wrap(),
            );
        });
}

/// The limits the current analysis turn is actually working within.
///
/// This is the answer to "why did it stop": the window, the range it may carry, what it may
/// generate, which provider or owner limit set that, and what the last request measured. Every
/// number is a count, so nothing about the source's contents reaches this surface.
pub(super) fn budget(ui: &mut egui::Ui, model: &Model) {
    let Some(context) = model.chat_analysis_context() else {
        return;
    };
    let budget = context.budget;
    let unreported = model.t("workspace.budget.unreported");
    let unset = model.t("workspace.budget.unset");
    let number = |value: Option<u64>, fallback: &str| {
        value.map_or_else(|| fallback.to_string(), |n| n.to_string())
    };
    ui.add(
        egui::Label::new(
            RichText::new(model.t("workspace.budget.heading"))
                .strong()
                .small(),
        )
        .wrap(),
    );
    super::generation::context_heading(ui, model, &context.model, budget.context, context.source);
    // What the application recommended for this turn, beside the window that was resolved. The two
    // are different facts — the advice and the decision — and a reader who sees only the second cannot
    // tell a machine that is tight from a model that is small.
    if let Some(recommendation) = &context.recommendation {
        let reasons: Vec<String> = recommendation
            .reasons
            .iter()
            .map(|reason| model.t(reason.code()))
            .collect();
        ui.add(
            egui::Label::new(
                RichText::new(model.tf(
                    "workspace.budget.recommendation",
                    &[
                        ("tokens", &recommendation.tokens.get().to_string()),
                        ("reasons", &reasons.join(" · ")),
                    ],
                ))
                .small()
                .color(crate::theme::Palette::for_model(model).hidden),
            )
            .wrap(),
        );
    }
    if let Some(bytes) = budget.prompt_byte_limit() {
        ui.label(model.tf(
            "workspace.budget.transport",
            &[
                ("prompt", &bytes.to_string()),
                (
                    "request",
                    &rc_network::egress::INFERENCE_REQUEST_BYTES.to_string(),
                ),
            ],
        ));
    }
    ui.add(
        egui::Label::new(
            RichText::new(model.tf(
                "workspace.budget.range",
                &[
                    ("bytes", &budget.range_bytes.to_string()),
                    ("overlap", &budget.overlap_bytes.to_string()),
                    ("continuity", &budget.continuity_bytes.to_string()),
                ],
            ))
            .small(),
        )
        .wrap(),
    );
    ui.add(
        egui::Label::new(
            RichText::new(model.tf(
                "workspace.budget.output",
                &[
                    ("range", &budget.range_output.to_string()),
                    ("intermediate", &budget.intermediate_output.to_string()),
                    ("final", &budget.final_output.to_string()),
                ],
            ))
            .small(),
        )
        .wrap(),
    );
    ui.add(
        egui::Label::new(
            RichText::new(model.tf(
                "workspace.budget.limits",
                &[
                    ("provider", &number(budget.provider_output_cap, &unreported)),
                    ("owner", &number(budget.user_output_cap, &unset)),
                    ("ceiling", &budget.output_cap.to_string()),
                ],
            ))
            .small(),
        )
        .wrap(),
    );
    if let Some(failure) = model.chat_analysis_stage_failure() {
        let number = |value: Option<u64>| value.map_or_else(|| "?".to_string(), |n| n.to_string());
        ui.add(
            egui::Label::new(
                RichText::new(model.tf(
                    "workspace.budget.stage_failure",
                    &[
                        ("stage", &model.t(failure.stage.key())),
                        ("reason", failure.reason.as_deref().unwrap_or("?")),
                        ("generated", &number(failure.generated)),
                        ("effective", &failure.effective.to_string()),
                        ("reasoning", &number(failure.reasoning)),
                    ],
                ))
                .small(),
            )
            .wrap(),
        );
    }
    if let Some(record) = model.chat_continuation_record()
        && record.continuations > 0
    {
        ui.add(
            egui::Label::new(
                RichText::new(model.tf(
                    "workspace.continuation.summary",
                    &[("count", &record.continuations.to_string())],
                ))
                .small(),
            )
            .wrap(),
        );
    }
    if let Some(range) = context.range {
        ui.label(model.tf(
            "workspace.budget.request",
            &[
                ("input", &range.input_bytes.to_string()),
                ("overhead", &range.overhead_bytes().to_string()),
                ("range", &range.range_bytes.to_string()),
                ("overlap", &range.overlap_bytes.to_string()),
                ("continuity", &range.continuity_bytes.to_string()),
            ],
        ));
        ui.label(model.tf(
            "workspace.budget.request_allowance",
            &[
                ("output", &range.output_tokens.to_string()),
                ("remaining", &range.context_remaining.to_string()),
            ],
        ));
    }
    if let Some(stage) = context.stage {
        // The consolidation half of the turn: which stage asked, what the evidence weighed beside
        // the instructions, and what room was left for its answer.
        ui.label(model.tf(
            "workspace.budget.stage_request",
            &[
                ("stage", &model.t(stage.stage.key())),
                ("input", &stage.input_bytes.to_string()),
                ("framing", &stage.framing_bytes.to_string()),
                ("payload", &stage.payload_bytes.to_string()),
                ("output", &stage.output_tokens.to_string()),
                ("remaining", &stage.context_remaining.to_string()),
            ],
        ));
    }
    if let Some(refusal) = context.refusal {
        // The attempt that was refused, in the same terms as one that was admitted: the bytes the
        // instructions already take, the bytes the range wanted, and the little that was left.
        ui.add(
            egui::Label::new(
                RichText::new(model.tf(
                    "workspace.budget.range_refused",
                    &[
                        ("instructions", &refusal.instruction_bytes.to_string()),
                        ("planned", &refusal.planned_bytes.to_string()),
                        ("available", &refusal.available_bytes.to_string()),
                        ("minimum", &refusal.minimum_bytes.to_string()),
                        ("output", &refusal.output_tokens.to_string()),
                        ("window", &refusal.window_room.to_string()),
                        ("transport", &number(refusal.transport_room, &unset)),
                    ],
                ))
                .small(),
            )
            .wrap(),
        );
    }
    if let Some(stop) = context.stop {
        ui.label(model.t(match stop {
            AnalysisStop::Range(error) => analysis_error_key(error),
            AnalysisStop::OutputLimit => "workspace.budget.output_stop",
        }));
    }
}

/// The approved sources, one row each: name, encoding, original-byte progress and
/// status. A source that cannot contribute is named with its reason instead of being
/// silently averaged away.
fn sources(ui: &mut egui::Ui, model: &mut Model, palette: &Palette, running: bool, rtl: bool) {
    let listed = model.chat_analysis_sources();
    if listed.is_empty() {
        ui.add(egui::Label::new(model.t("workspace.read_select")).wrap());
        return;
    }
    let heading = if listed.len() == 1 {
        model.t("ai.chat.sources_heading_one")
    } else {
        model.tf(
            "ai.chat.sources_heading",
            &[("count", &listed.len().to_string())],
        )
    };
    ui.add(egui::Label::new(RichText::new(heading).strong()).wrap());
    let mut remove = None;
    for source in &listed {
        ui.horizontal_wrapped(|ui| {
            ui.add(egui::Label::new(RichText::new(&source.name).strong()).wrap())
                .on_hover_text(source.path.display().to_string());
            let status = source_status(model, source);
            ui.add(egui::Label::new(
                RichText::new(status).small().color(palette.hidden),
            ));
            if let Some(encoding) = &source.encoding {
                ui.add(egui::Label::new(
                    RichText::new(model.tf("ai.chat.source_encoding", &[("encoding", encoding)]))
                        .small()
                        .color(palette.hidden),
                ));
            }
            let hint = match source.unit {
                Some(rc_runtime::analysis_sources::SourceUnit::Pages) => {
                    "ai.chat.source_pages_hint"
                }
                Some(rc_runtime::analysis_sources::SourceUnit::Sections) => {
                    "ai.chat.source_sections_hint"
                }
                Some(rc_runtime::analysis_sources::SourceUnit::SheetRanges) => {
                    "ai.chat.source_sheet_ranges_hint"
                }
                Some(rc_runtime::analysis_sources::SourceUnit::Slides) => {
                    "ai.chat.source_slides_hint"
                }
                Some(rc_runtime::analysis_sources::SourceUnit::Bytes) => {
                    "ai.chat.source_bytes_hint"
                }
                None => "ai.chat.source_unit_unknown_hint",
            };
            ui.add(egui::Label::new(RichText::new(source_progress(model, source)).small()).wrap())
                .on_hover_text(model.t(hint));
            if model.chat_session.read_original
                && listed.len() > 1
                && !running
                && ui
                    .add_enabled(
                        !running,
                        egui::Button::new(model.t("ai.chat.source_remove")).small(),
                    )
                    .on_hover_text(model.t("ai.chat.source_remove_hint"))
                    .clicked()
            {
                remove = Some(source.path.clone());
            }
        });
    }
    if let Some(path) = remove {
        model.chat_remove_analysis_source(&path);
    }
    row(ui, rtl, |ui| {
        if model.chat_session.read_original
            && !running
            && ui
                .add_enabled(
                    !running,
                    egui::Button::new(model.t("ai.chat.sources_clear")).small(),
                )
                .clicked()
        {
            model.chat_return_from_original();
        }
    });
    // The whole set's own sentence, so a partial analysis is never presented as complete.
    if let Some(coverage) = model.chat_analysis_coverage() {
        let key = if coverage.complete {
            "ai.chat.sources_complete"
        } else {
            "ai.chat.sources_partial"
        };
        let text = model.tf(
            key,
            &[
                ("complete", &coverage.complete_sources.to_string()),
                ("sources", &coverage.sources.to_string()),
                ("covered", &coverage.covered_bytes.to_string()),
                ("total", &coverage.total_bytes.to_string()),
            ],
        );
        ui.add(
            egui::Label::new(RichText::new(text).small().color(if coverage.complete {
                palette.hidden
            } else {
                palette.warning
            }))
            .wrap(),
        );
    }
}

fn source_status(model: &Model, source: &ChatAnalysisSource) -> String {
    use rc_runtime::analysis_sources::SourceState;
    match source.state {
        SourceState::Complete => model.t("ai.chat.source_complete"),
        SourceState::Reading => model.t("ai.chat.source_reading"),
        SourceState::Partial => model.t("ai.chat.source_partial"),
        SourceState::Pending => model.t("ai.chat.source_pending"),
        SourceState::Unavailable(problem) => {
            use rc_runtime::analysis_sources::SourceProblem;
            let key = match problem {
                SourceProblem::Denied => "ai.chat.source_denied",
                SourceProblem::Changed => "ai.chat.source_changed",
                SourceProblem::Missing => "ai.chat.source_missing",
                SourceProblem::Unsupported => "ai.chat.source_unsupported",
                SourceProblem::LimitReached => "ai.chat.source_limit_reached",
            };
            model.t(key)
        }
    }
}

fn source_progress(model: &Model, source: &ChatAnalysisSource) -> String {
    let covered = source.covered.to_string();
    let total = source.total.to_string();
    let counts = [("covered", covered.as_str()), ("total", total.as_str())];
    // A document's own count is unknown until it has been opened. "0 of 0 pages" would be a number
    // this application invented, so the row says nothing about progress until there is a total to
    // compare against — and says nothing at all for a document whose unit it does not know.
    if source.unit.is_some_and(|unit| {
        !matches!(unit, rc_runtime::analysis_sources::SourceUnit::Bytes) && source.total == 0
    }) {
        return String::new();
    }
    match source.unit {
        Some(rc_runtime::analysis_sources::SourceUnit::Pages) => {
            model.tf("ai.chat.source_pages", &counts)
        }
        Some(rc_runtime::analysis_sources::SourceUnit::Sections) => {
            model.tf("ai.chat.source_sections", &counts)
        }
        Some(rc_runtime::analysis_sources::SourceUnit::SheetRanges) => {
            model.tf("ai.chat.source_sheet_ranges", &counts)
        }
        Some(rc_runtime::analysis_sources::SourceUnit::Slides) => {
            model.tf("ai.chat.source_slides", &counts)
        }
        Some(rc_runtime::analysis_sources::SourceUnit::Bytes) => {
            model.tf("ai.chat.source_bytes", &counts)
        }
        None => String::new(),
    }
}

/// The Add / Replace / Keep / Cancel question for a changed selection.
///
/// The pending question is never sent while this is open: the draft is untouched and
/// only an explicit choice dispatches it.
pub(super) fn consent(ui: &mut egui::Ui, model: &mut Model, palette: &Palette, running: bool) {
    if running {
        return;
    }
    let Some(pending) = model.chat_source_consent() else {
        return;
    };
    let message = model.chat_source_consent_message(pending);
    ui.add(egui::Label::new(RichText::new(message).color(palette.warning)).wrap())
        .on_hover_text(model.t("ai.chat.sources_consent_hint"));
    let mut choice = None;
    ui.horizontal_wrapped(|ui| {
        if ui.button(model.t("ai.chat.sources_add")).clicked() {
            choice = Some(SourceConsent::Add);
        }
        if ui.button(model.t("ai.chat.sources_replace")).clicked() {
            choice = Some(SourceConsent::Replace);
        }
        if ui.button(model.t("ai.chat.sources_keep")).clicked() {
            choice = Some(SourceConsent::Keep);
        }
        if ui.button(model.t("ai.chat.sources_cancel")).clicked() {
            choice = Some(SourceConsent::Cancel);
        }
    });
    if let Some(choice) = choice {
        model.chat_source_consent_choice(choice);
    }
}

/// Compose, review and create one new document from the approved sources (#58).
///
/// The destination is the folder the owner is looking at, the name starts as a suggestion
/// and stays editable, and nothing is written until the review shows the exact target.
pub(super) fn document(ui: &mut egui::Ui, model: &mut Model, palette: &Palette, running: bool) {
    use crate::model::chat::document::DocumentStage;
    use rc_core::artifacts::CollisionChoice;

    let open = model.chat_document().is_some();
    if !open {
        // Both document actions share one row, so adding the directory action cannot push
        // the primary control out of reach on a short surface.
        ui.horizontal_wrapped(|ui| {
            if !running
                && model.chat_original_progress().is_some()
                && ui
                    .add_enabled(
                        !running,
                        egui::Button::new(model.t("ai.document.title")).small(),
                    )
                    .clicked()
            {
                let name = model.chat_document_suggested_name();
                if let Some(directory) = model.chat_document_default_directory() {
                    let objective = model.chat_session.input.trim().to_string();
                    let outcome = model.chat_document_begin(&directory, &name, &objective);
                    if outcome == crate::model::CommandOutcome::Ok {
                        model.chat().replace_draft(String::new());
                    }
                }
            }
            if !running
                && let Some(directory) = model.chat_document_default_directory()
                && ui
                    .small_button(model.t("ai.document.directory"))
                    .on_hover_text(model.t("ai.document.directory_hint"))
                    .clicked()
            {
                let objective = match model.chat_session.input.trim() {
                    "" => model.t("ai.document.directory_question"),
                    typed => typed.to_string(),
                };
                let request = crate::model::chat::directory::DirectoryRequest::new(
                    directory,
                    String::new(),
                    objective,
                );
                if model.chat_document_begin_directory(request) == crate::model::CommandOutcome::Ok
                {
                    model.chat().replace_draft(String::new());
                }
            }
        });
        return;
    }
    let Some(document) = model.chat_document().cloned() else {
        return;
    };
    ui.separator();
    ui.add(egui::Label::new(RichText::new(model.t("ai.document.title")).strong()).wrap());
    match &document.stage {
        DocumentStage::Composing => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(model.t("ai.document.composing"));
            });
            if ui.small_button(model.t("ai.document.cancel")).clicked() {
                model.chat_document_cancel();
            }
        }
        DocumentStage::Failed => {
            if let Some(problem) = &document.problem {
                ui.add(egui::Label::new(RichText::new(problem).color(palette.warning)).wrap());
            }
            if ui.small_button(model.t("ai.document.cancel")).clicked() {
                model.chat_document_cancel();
            }
        }
        DocumentStage::Created(path) => {
            ui.add(
                egui::Label::new(model.tf(
                    "ai.document.created",
                    &[("path", &path.display().to_string())],
                ))
                .wrap(),
            );
            // The preserved version is reachable from where the owner is looking, and the
            // restore goes through the same reviewed replacement workflow.
            if model.chat_document_can_restore()
                && ui
                    .small_button(model.t("ai.document.restore"))
                    .on_hover_text(model.t("ai.document.restore_hint"))
                    .clicked()
            {
                model.chat_document_restore();
            }
            if ui.small_button(model.t("ai.document.cancel")).clicked() {
                model.chat_document_cancel();
            }
        }
        DocumentStage::Review | DocumentStage::Collision => {
            ui.add(
                egui::Label::new(RichText::new(model.t("ai.document.review")).small())
                    .wrap()
                    .halign(egui::Align::LEFT)
                    .selectable(false),
            );
            if let Some(survey) = &document.survey {
                ui.add(egui::Label::new(RichText::new(survey).small()).wrap());
            }
            if document.partial {
                ui.add(
                    egui::Label::new(
                        RichText::new(model.t("ai.document.partial_warning"))
                            .small()
                            .color(palette.warning),
                    )
                    .wrap(),
                );
            }
            // The exact target, before anything is written.
            ui.add(
                egui::Label::new(model.tf(
                    "ai.document.target",
                    &[("path", &document.destination().display().to_string())],
                ))
                .wrap(),
            );
            // And the exact copy that will preserve what is already there.
            if let Some(backup) = model.chat_document_backup_path() {
                ui.add(
                    egui::Label::new(
                        RichText::new(model.tf(
                            "ai.document.backup_target",
                            &[("path", &backup.display().to_string())],
                        ))
                        .small(),
                    )
                    .wrap(),
                );
            }
            let mut name = document.name.clone();
            ui.horizontal(|ui| {
                // The visible label names the field for a screen reader too, so the
                // destination is never an unnamed text box.
                let label = ui.label(model.t("ai.document.name"));
                let response = ui
                    .add(egui::TextEdit::singleline(&mut name).desired_width(220.0))
                    .labelled_by(label.id);
                if response.lost_focus() && name != document.name {
                    model.chat_document_set_name(&name);
                }
            });
            if let Some(problem) = &document.problem {
                ui.add(egui::Label::new(RichText::new(problem).color(palette.warning)).wrap());
            }
            let occupied = rc_core::artifacts::is_occupied(&document.destination());
            if occupied && matches!(document.stage, DocumentStage::Collision) {
                ui.add(
                    egui::Label::new(
                        RichText::new(model.t("artifact.collision.title")).color(palette.warning),
                    )
                    .wrap(),
                );
            }
            let mut choice = None;
            ui.horizontal_wrapped(|ui| {
                if occupied {
                    // Four answers to a collision, exactly as configured.
                    if ui.button(model.t("artifact.collision.overwrite")).clicked() {
                        choice = Some(CollisionChoice::Overwrite);
                    }
                    if ui
                        .button(model.t("artifact.collision.auto_rename"))
                        .clicked()
                    {
                        choice = Some(CollisionChoice::AutoRename);
                    }
                    if ui.button(model.t("artifact.collision.skip")).clicked() {
                        choice = Some(CollisionChoice::Skip);
                    }
                } else if ui.button(model.t("ai.document.create")).clicked() {
                    choice = Some(CollisionChoice::Skip);
                }
                if ui.small_button(model.t("ai.document.cancel")).clicked() {
                    model.chat_document_cancel();
                }
            });
            if let Some(choice) = choice {
                model.chat_document_create(choice);
            }
        }
    }
}

pub(super) fn privacy_hint(model: &Model) -> String {
    let details = model.t("ai.privacy.indicator_hint");
    let evidence: Vec<_> = model
        .chat_privacy()
        .evidence()
        .map(|evidence| model.t(evidence.key()))
        .collect();
    if evidence.is_empty() {
        model.t("workspace.read_mode")
    } else {
        format!("{} · {details}", evidence.join(", "))
    }
}

pub(super) fn public_action(ui: &mut egui::Ui, model: &mut Model, running: bool) {
    if !running
        && ui
            .small_button(model.t("ai.privacy.start_public"))
            .on_hover_text(model.t("ai.privacy.start_public_hint"))
            .clicked()
    {
        model.chat_request_public_context();
    }
}

fn encoding(ui: &mut egui::Ui, model: &mut Model, running: bool, rtl: bool) {
    let auto = model.t("workspace.read_encoding_auto");
    let previous_encoding = model.chat_original_encoding().to_string();
    let mut encoding = previous_encoding.clone();
    ui.add_enabled_ui(!running, |ui| {
        row(ui, rtl, |ui| {
            ui.label(model.t("workspace.read_encoding"));
            egui::ComboBox::from_id_salt("original_encoding")
                .selected_text(if encoding.is_empty() {
                    auto.as_str()
                } else {
                    encoding.as_str()
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut encoding, String::new(), &auto);
                    for label in [
                        "utf-8",
                        "windows-1250",
                        "cp852",
                        // DOS/OEM pages are shared with the viewer and editor, so a
                        // file decoded here is decoded the same way there.
                        "cp437",
                        "cp850",
                        "cp866",
                        "windows-1252",
                        "iso-8859-2",
                        "utf-16le",
                        "utf-16be",
                        "utf-32le",
                        "utf-32be",
                        "windows-1251",
                        "windows-1253",
                        "windows-1254",
                        "windows-1255",
                        "windows-1256",
                        "windows-1257",
                        "windows-1258",
                        "ibm866",
                        "koi8-r",
                        "shift_jis",
                        "euc-jp",
                        "euc-kr",
                        "gbk",
                        "gb18030",
                        "big5",
                    ] {
                        ui.selectable_value(&mut encoding, label.to_string(), label);
                    }
                })
                .response
                .on_hover_text(model.t("workspace.read_encoding_hint"));
        });
    });
    if encoding != previous_encoding {
        model.chat_set_original_encoding(&encoding);
    }
    if let Some(detected) = model.chat_detected_original_encoding() {
        ui.label(model.tf(
            "workspace.read_encoding_detected",
            &[("encoding", detected)],
        ));
    }
}
