//! The reviewed automatic assignment: what Routing proposes, and what the owner confirms.
//!
//! This is the application half of Phase 39.10. [`rc_core::model_assignment`] decides *what* is proposed
//! and why; this file holds the review state and draws it; the model writes the confirmed result through
//! the same validating route setters the page uses by hand.
//!
//! Three properties of the review are deliberate:
//!
//! * **Nothing is applied until the owner says so.** Generating the proposal only reads the catalogue,
//!   the ledger and the last lifecycle observation. Closing this window changes nothing at all.
//! * **Every row can be changed.** Each responsibility shows the proposed binding, its reference-level
//!   reasons, and the eligible alternatives — so a director of the proposal can be overridden without
//!   leaving the dialog.
//! * **The technical detail is available, not mandatory.** The ordinary line says "this model, because it
//!   holds the work and costs less"; the evidence behind it (context, rate, price class, locality) is one
//!   disclosure away rather than in the main line.

use crate::model::Model;
use crate::theme::Palette;
use egui::RichText;
use rc_core::model_assignment::{Proposal, Responsibility};

/// What the owner is reviewing, and what they have changed so far.
#[derive(Clone, Debug)]
pub struct AssignmentReview {
    pub proposal: Proposal,
    /// Responsibilities the owner has kept ticked, so an unchecked row writes nothing.
    pub accepted: std::collections::BTreeSet<Responsibility>,
    /// Per-row override: which eligible candidate this row would use instead of the proposal's first
    /// choice. A row without an entry uses the proposal's own choice.
    pub overrides: std::collections::BTreeMap<Responsibility, String>,
    /// Whether the evidence behind each row is shown.
    pub show_evidence: bool,
}

impl AssignmentReview {
    /// A review for `proposal`, with every role that has a choice preselected.
    ///
    /// A locked role arrives already accepted and unchangeable: the owner decided it earlier, and a
    /// proposal is not the place to overturn that.
    pub fn new(proposal: Proposal) -> Self {
        let accepted = proposal
            .assignments
            .iter()
            .filter(|assignment| assignment.chosen.is_some())
            .map(|assignment| assignment.requirement.responsibility)
            .collect();
        Self {
            proposal,
            accepted,
            overrides: std::collections::BTreeMap::new(),
            show_evidence: false,
        }
    }

    /// The responsibility set this review would write.
    pub fn confirmed(&self) -> Vec<Responsibility> {
        self.accepted
            .iter()
            .copied()
            .filter(|role| {
                self.proposal.assignments.iter().any(|assignment| {
                    assignment.requirement.responsibility == *role && assignment.chosen.is_some()
                })
            })
            .collect()
    }

    /// Move one row's choice to the top, so the confirmed route uses it first.
    ///
    /// This is how "modify individual assignments" works without a second engine: the row reorders the
    /// proposal's own selection list, and the alternatives stay alternatives.
    pub fn choose(&mut self, role: Responsibility, model_id: &str) {
        let Some(assignment) = self
            .proposal
            .assignments
            .iter_mut()
            .find(|assignment| assignment.requirement.responsibility == role)
        else {
            return;
        };
        if assignment.locked {
            return;
        }
        let Some(index) = assignment
            .alternatives
            .iter()
            .position(|selection| selection.model_id == model_id)
        else {
            return;
        };
        let picked = assignment.alternatives.remove(index);
        if let Some(previous) = assignment.chosen.replace(picked) {
            assignment.alternatives.insert(0, previous);
        }
        self.overrides.insert(role, model_id.to_string());
    }
}

/// Draw the review; returns true when the window should close.
///
/// The review is taken out of the model for the duration of the drawing, so the window can read the
/// catalogue (for the shared-model line) while it edits the review's own state. It is put back before
/// returning, except when the owner confirmed or cancelled, which ends the review.
pub fn show(ctx: &egui::Context, model: &mut Model, palette: &Palette) -> bool {
    let Some(mut review) = model.assignment_review.take() else {
        return true;
    };
    let mut open = true;
    let mut confirmed = false;
    let mut cancelled = false;
    egui::Window::new(model.t("assignment.title"))
        .open(&mut open)
        .resizable(true)
        .default_size([760.0, 520.0])
        .show(ctx, |ui| {
            body(ui, model, palette, &mut review);
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                let count = review.confirmed().len();
                ui.add_enabled_ui(count > 0, |ui| {
                    if ui.button(model.t("assignment.confirm")).clicked() {
                        confirmed = true;
                    }
                });
                if ui.button(model.t("assignment.cancel")).clicked() {
                    cancelled = true;
                }
                ui.label(
                    RichText::new(
                        model.tf("assignment.confirm.hint", &[("count", &count.to_string())]),
                    )
                    .small()
                    .color(palette.hidden),
                );
            });
        });
    if confirmed {
        // The reviewed set is written through the ordinary route setters, then the review ends.
        let accepted = review.confirmed();
        model.accept_assignments(&review.proposal, &accepted);
        return true;
    }
    if cancelled {
        // Cancelling discards the proposal, and with it every change that was under review.
        model.report(model.t("assignment.cancelled"));
        return true;
    }
    model.assignment_review = Some(review);
    !open
}

fn body(ui: &mut egui::Ui, model: &Model, palette: &Palette, review: &mut AssignmentReview) {
    ui.label(
        RichText::new(model.t("assignment.subtitle"))
            .small()
            .color(palette.hidden),
    );
    ui.add_space(4.0);
    let mut show_evidence = review.show_evidence;
    if ui
        .checkbox(&mut show_evidence, model.t("assignment.show_evidence"))
        .changed()
    {
        review.show_evidence = show_evidence;
    }
    ui.separator();
    if review.proposal.assignments.is_empty() && review.proposal.unassigned.is_empty() {
        ui.label(RichText::new(model.t("assignment.empty")).color(palette.hidden));
        return;
    }
    let mut choose: Option<(Responsibility, String)> = None;
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .max_height(360.0)
        .show(ui, |ui| {
            for assignment in &review.proposal.assignments {
                let role = assignment.requirement.responsibility;
                ui.horizontal_wrapped(|ui| {
                    if assignment.locked {
                        // A lock is the owner's earlier decision: it is shown, and it is not editable
                        // here. Unticking it would be a way to overwrite a lock without saying so.
                        ui.add(egui::Checkbox::new(&mut true, ""));
                    } else {
                        let mut accepted = review.accepted.contains(&role);
                        if ui.checkbox(&mut accepted, "").changed() {
                            if accepted {
                                review.accepted.insert(role);
                            } else {
                                review.accepted.remove(&role);
                            }
                        }
                    }
                    ui.label(RichText::new(model.t(role.label_key())).strong());
                    ui.label(RichText::new("→").color(palette.hidden));
                    match &assignment.chosen {
                        Some(chosen) => {
                            if assignment.locked {
                                ui.label(
                                    RichText::new(&chosen.model_id)
                                        .strong()
                                        .color(palette.accent),
                                );
                                ui.label(
                                    RichText::new(model.t("assignment.locked"))
                                        .small()
                                        .color(palette.hidden),
                                );
                            } else {
                                let mut ids = vec![chosen.model_id.clone()];
                                ids.extend(
                                    assignment
                                        .alternatives
                                        .iter()
                                        .map(|alternative| alternative.model_id.clone()),
                                );
                                let mut current = chosen.model_id.clone();
                                egui::ComboBox::from_id_salt((
                                    "assignment-model",
                                    role.code(),
                                    ids.len(),
                                ))
                                .selected_text(current.clone())
                                .width(260.0)
                                .show_ui(ui, |ui| {
                                    for id in &ids {
                                        if ui
                                            .selectable_value(&mut current, id.clone(), id)
                                            .clicked()
                                        {
                                            choose = Some((role, id.clone()));
                                        }
                                    }
                                });
                            }
                            if chosen.needs_review() {
                                ui.label(
                                    RichText::new(model.t("assignment.needs_review"))
                                        .small()
                                        .color(palette.warning),
                                );
                            }
                            if !chosen.locality.is_on_device() {
                                ui.label(
                                    RichText::new(model.t(chosen.locality.label_key()))
                                        .small()
                                        .color(palette.hidden),
                                );
                            }
                        }
                        None => {
                            ui.label(
                                RichText::new(model.t("assignment.locked_missing"))
                                    .color(palette.warning),
                            );
                        }
                    }
                });
                // The ordinary explanation: the two or three facts that decided this row.
                let mut lines: Vec<String> = Vec::new();
                if let Some(chosen) = &assignment.chosen {
                    for reason in
                        chosen
                            .reasons
                            .iter()
                            .take(if review.show_evidence { 12 } else { 3 })
                    {
                        lines.push(reason_text(model, reason));
                    }
                    if let Some(exclusion) = assignment.locked_but_excluded {
                        lines.push(model.t(exclusion.code()));
                    }
                }
                if !lines.is_empty() {
                    ui.label(
                        RichText::new(format!("    {}", lines.join(" · ")))
                            .small()
                            .color(palette.hidden),
                    );
                }
                if review.show_evidence
                    && let Some(chosen) = &assignment.chosen
                {
                    // The detailed evidence stays available: what is unknown is as much a part of the
                    // answer as what was measured.
                    let unknowns: Vec<String> = chosen
                        .uncertainty
                        .iter()
                        .map(|unknown| model.t(unknown.code()))
                        .collect();
                    if !unknowns.is_empty() {
                        ui.label(
                            RichText::new(format!(
                                "    {} {}",
                                model.t("assignment.unknown_heading"),
                                unknowns.join(", ")
                            ))
                            .small()
                            .color(palette.hidden),
                        );
                    }
                    let generation = generation_text(model, &chosen.generation);
                    if !generation.is_empty() {
                        ui.label(
                            RichText::new(format!("    {generation}"))
                                .small()
                                .color(palette.hidden),
                        );
                    }
                }
                ui.add_space(2.0);
            }
            for entry in &review.proposal.unassigned {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(model.t(entry.requirement.responsibility.label_key()))
                            .strong(),
                    );
                    let reasons: Vec<String> = entry
                        .reasons
                        .iter()
                        .map(|exclusion| model.t(exclusion.code()))
                        .collect();
                    ui.label(
                        RichText::new(if reasons.is_empty() {
                            model.t("assignment.no_candidate").to_string()
                        } else {
                            reasons.join(", ")
                        })
                        .small()
                        .color(palette.warning),
                    );
                });
            }
        });
    if let Some((role, model_id)) = choose {
        review.choose(role, &model_id);
    }
    let shared = model.assignment_shared_line(&review.proposal);
    if !shared.is_empty() {
        ui.add_space(4.0);
        ui.label(RichText::new(shared).small().color(palette.hidden));
    }
}

/// One reason, in ordinary words, with its number when it has one.
fn reason_text(model: &Model, reason: &rc_core::model_assignment::Reason) -> String {
    let text = model.t(reason.code);
    match &reason.detail {
        Some(detail) if !detail.is_empty() => format!("{text} ({detail})"),
        _ => text,
    }
}

/// The generation configuration a row would use, in the owner's words.
fn generation_text(
    model: &Model,
    generation: &rc_core::model_assignment::GenerationChoice,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(reasoning) = &generation.reasoning {
        let label = match reasoning {
            rc_core::generation::ReasoningSetting::Off => model.t("assignment.reasoning.off"),
            rc_core::generation::ReasoningSetting::On => model.t("assignment.reasoning.on"),
            rc_core::generation::ReasoningSetting::Effort(effort) => {
                model.tf("assignment.reasoning.effort", &[("effort", effort)])
            }
            rc_core::generation::ReasoningSetting::Budget(tokens) => model.tf(
                "assignment.reasoning.budget",
                &[("tokens", &tokens.to_string())],
            ),
            rc_core::generation::ReasoningSetting::ProviderDefault => {
                model.t("assignment.reasoning.provider_default")
            }
            rc_core::generation::ReasoningSetting::Automatic => {
                model.t("assignment.reasoning.automatic")
            }
        };
        parts.push(label);
    }
    if let Some(context) = generation.context_tokens {
        parts.push(model.tf("assignment.context", &[("tokens", &context.to_string())]));
    }
    if let Some(output) = generation.max_output_tokens {
        parts.push(model.tf("assignment.output", &[("tokens", &output.to_string())]));
    }
    parts.join(" · ")
}
