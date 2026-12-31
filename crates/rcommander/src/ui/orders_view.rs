//! ORD.1 shared Order workspace presentation inside the native Workplace.
//!
//! The view is a technical, read-mostly representation of the live order (assignment, revision,
//! participants, shared drawer, tasks, decisions, verification evidence and event timeline).
//! The owner is the trusted local administrator here; external participants use MCP sessions.
//! All durable effects go through `model.orders_*` -> `rc_runtime::orders`.

use crate::model::Model;
use crate::theme::Palette;

enum OrderUiAction {
    ToggleCreate,
    Create,
    Refresh,
    Activate,
    Pause,
    Resume,
    Complete,
    Cancel,
    Invite,
    Remove(String),
    SaveArtifact,
    ReadArtifact(String),
    AddComment,
    AddDecision,
    SubmitTask,
    ExportPreview,
    Handoff,
    Takeover,
    Checkpoint,
    AcceptChange(String),
    RejectChange(String),
    ReadDocument(String),
    CreateDocument(String),
    RemoveDocument(String),
    SaveDocument,
    SyncDocuments,
    SyncDocument(String),
    ResolveAccept {
        doc_key: String,
        conflict_id: String,
    },
    ResolveKeep {
        doc_key: String,
        conflict_id: String,
    },
    ResetDocumentBlock {
        doc_key: String,
        block_id: String,
    },
    UpgradeDocumentTemplate(String),
    HandoverBrief,
    AddIssue,
    IssueStatus {
        issue_id: String,
        revision: u64,
        status: rc_runtime::orders::OrderIssueStatus,
    },
    RequestChange,
    AssessChange(String),
    WithdrawChange(String),
    LoadImpact(String),
    DeliverEvents,
    MarkDelivered,
    AdaptationTests(String),
    AdaptationImplement(String),
    AdaptationCompatibility(String),
    AdaptationVerify(String),
    AdaptationFailure(String),
    AddDependency,
    ReviewEvidenceCompatibility,
}

pub(crate) fn draw_strip(
    ui: &mut egui::Ui,
    model: &Model,
    palette: &Palette,
    actions: &mut Vec<crate::ui::workplace_view::WorkplaceAction>,
) {
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new(model.t("workplace.order.section")).strong());
        if ui.button(model.t("workplace.order.new")).clicked() {
            actions.push(crate::ui::workplace_view::WorkplaceAction::ToggleOrderCreate);
        }
        if ui.button(model.t("workplace.order.refresh")).clicked() {
            actions.push(crate::ui::workplace_view::WorkplaceAction::RefreshOrders);
        }
        if model.orders_ui.orders.is_empty() {
            ui.label(
                egui::RichText::new(model.t("workplace.order.empty"))
                    .color(palette.hidden)
                    .small(),
            );
        }
        for order in &model.orders_ui.orders {
            let selected = matches!(
                &model.workplace.selection,
                crate::model::workplace::WorkplaceSelection::Order(id) if id == &order.id
            );
            let label = format!(
                "● {} · {} · r{}",
                clip(&order.title, 32),
                model.t(&format!("workplace.order.state.{}", order.state.code())),
                order.current_assignment_revision
            );
            let mut button = egui::Button::new(label);
            if selected {
                button = button.fill(palette.selected_background);
            }
            if ui.add(button).on_hover_text(&order.id).clicked() {
                actions.push(crate::ui::workplace_view::WorkplaceAction::SelectOrder(
                    order.id.clone(),
                ));
            }
        }
    });
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

pub fn draw_detail(ui: &mut egui::Ui, model: &mut Model, palette: &Palette) {
    let mut actions: Vec<OrderUiAction> = Vec::new();
    if model.orders_ui.error.is_some() || model.orders_ui.status.is_some() {
        if let Some((code, message)) = model.orders_ui.error.clone() {
            ui.label(egui::RichText::new(format!("{code}: {message}")).color(palette.warning));
        }
        if let Some(status) = model.orders_ui.status.clone() {
            ui.label(egui::RichText::new(status).color(palette.accent));
        }
        ui.separator();
    }
    if model.orders_ui.create_open {
        draw_create_form(ui, model, palette, &mut actions);
    }
    let Some(detail) = model.orders_ui.selected_detail.clone() else {
        ui.label(egui::RichText::new(model.t("workplace.order.select")).color(palette.hidden));
        apply(model, actions);
        return;
    };
    let order = &detail.order;
    ui.heading(model.t("workplace.order.detail.title"));
    ui.label(egui::RichText::new(format!("{}  ·  {}", order.title, order.id)).strong());
    ui.label(model.tf(
        "workplace.order.summary",
        &[
            (
                "state",
                &model.t(&format!("workplace.order.state.{}", order.state.code())),
            ),
            ("revision", &order.current_assignment_revision.to_string()),
            ("requester", &order.requester_id),
            ("worker", order.assigned_worker_id.as_deref().unwrap_or("—")),
        ],
    ));
    if let Some(worker) = &order.assigned_worker_id {
        ui.label(model.tf("workplace.order.assigned", &[("worker", worker)]));
    }
    if let Some(outcome) = order.outcome {
        ui.label(model.tf(
            "workplace.order.outcome_label",
            &[(
                "outcome",
                &model.t(&format!("workplace.order.outcome.{}", outcome.code())),
            )],
        ));
    }
    if let Some(failure) = &order.technical_failure {
        ui.label(
            egui::RichText::new(
                model.tf("workplace.order.technical_failure", &[("summary", failure)]),
            )
            .color(palette.warning),
        );
    }
    if let Some(reason) = &order.cancellation_reason {
        ui.label(
            egui::RichText::new(model.tf("workplace.order.cancel_reason", &[("reason", reason)]))
                .color(palette.warning),
        );
    }
    ui.horizontal_wrapped(|ui| {
        if ui.button(model.t("workplace.order.refresh")).clicked() {
            actions.push(OrderUiAction::Refresh);
        }
        if ui.button(model.t("workplace.order.export")).clicked() {
            actions.push(OrderUiAction::ExportPreview);
        }
        if order.state == rc_runtime::orders::OrderState::Created
            && ui.button(model.t("workplace.order.activate")).clicked()
        {
            actions.push(OrderUiAction::Activate);
        }
        if matches!(
            order.state,
            rc_runtime::orders::OrderState::Created | rc_runtime::orders::OrderState::Active
        ) && ui.button(model.t("workplace.order.pause")).clicked()
        {
            actions.push(OrderUiAction::Pause);
        }
        if order.state == rc_runtime::orders::OrderState::Paused
            && ui.button(model.t("workplace.order.resume")).clicked()
        {
            actions.push(OrderUiAction::Resume);
        }
        if matches!(
            order.state,
            rc_runtime::orders::OrderState::Active | rc_runtime::orders::OrderState::Paused
        ) && ui.button(model.t("workplace.order.complete")).clicked()
        {
            actions.push(OrderUiAction::Complete);
        }
        if !matches!(
            order.state,
            rc_runtime::orders::OrderState::Completed | rc_runtime::orders::OrderState::Cancelled
        ) && ui.button(model.t("workplace.order.cancel")).clicked()
        {
            actions.push(OrderUiAction::Cancel);
        }
    });
    ui.horizontal(|ui| {
        ui.label(model.t("workplace.order.outcome"));
        ui.text_edit_singleline(&mut model.orders_ui.outcome);
        ui.label(model.t("workplace.order.cancel_reason"));
        ui.text_edit_singleline(&mut model.orders_ui.cancel_reason);
    });
    ui.horizontal(|ui| {
        ui.label(model.t("workplace.order.note"));
        ui.text_edit_singleline(&mut model.orders_ui.note);
        if ui.button(model.t("workplace.order.checkpoint")).clicked() {
            actions.push(OrderUiAction::Checkpoint);
        }
        if ui.button(model.t("workplace.order.handoff")).clicked() {
            actions.push(OrderUiAction::Handoff);
        }
        if ui.button(model.t("workplace.order.takeover")).clicked() {
            actions.push(OrderUiAction::Takeover);
        }
    });
    ui.separator();
    ui.label(egui::RichText::new(model.t("workplace.order.assignment")).strong());
    ui.label(model.tf(
        "workplace.order.assignment_meta",
        &[
            ("revision", &detail.assignment.revision.to_string()),
            ("author", &detail.assignment.created_by),
        ],
    ));
    ui.label(model.tf(
        "workplace.order.original",
        &[("assignment", &order.original_assignment)],
    ));
    ui.label(model.tf(
        "workplace.order.current",
        &[("assignment", &detail.assignment.assignment)],
    ));
    for revision in &detail.revisions {
        ui.label(
            egui::RichText::new(format!(
                "r{} · {} · {} · {}",
                revision.revision, revision.title, revision.created_by, revision.created_at
            ))
            .small()
            .color(palette.hidden),
        );
    }
    ui.separator();
    ui.label(egui::RichText::new(model.t("workplace.order.changes")).strong());
    let changes = detail.change_requests.clone();
    if changes.is_empty() {
        ui.label(
            egui::RichText::new(model.t("workplace.order.changes_none"))
                .small()
                .color(palette.hidden),
        );
    }
    for change in &changes {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.label(
                egui::RichText::new(format!(
                    "{} · {} · {}",
                    change.title,
                    change.status.code(),
                    change.stage.code()
                ))
                .strong(),
            );
            ui.label(format!(
                "{}: {}",
                model.t("workplace.order.reason"),
                change.reason
            ));
            if let Some(impact) = &change.impact {
                ui.label(
                    egui::RichText::new(model.tf(
                        "workplace.order.impact_summary",
                        &[("summary", &impact.summary)],
                    ))
                    .small()
                    .color(palette.hidden),
                );
            }
            if let Some(adaptation) = &change.adaptation {
                ui.label(
                    egui::RichText::new(model.tf(
                        "workplace.order.adaptation_status",
                        &[
                            ("status", adaptation.status.code()),
                            ("count", &adaptation.items.len().to_string()),
                        ],
                    ))
                    .strong()
                    .color(palette.accent),
                );
                if let Some(justification) = &adaptation.justification {
                    ui.label(justification.clone());
                }
                for blocked in &change.blocked_tasks {
                    ui.label(
                        egui::RichText::new(model.tf(
                            "workplace.order.blocked_task_line",
                            &[
                                ("task", &blocked.task_id),
                                ("previous", &blocked.previous_state),
                                (
                                    "status",
                                    if blocked.resumed_at.is_some() {
                                        "resumed"
                                    } else {
                                        "paused"
                                    },
                                ),
                            ],
                        ))
                        .small()
                        .color(palette.hidden),
                    );
                }
                for failure in &adaptation.failures {
                    ui.label(
                        egui::RichText::new(model.tf(
                            "workplace.order.adaptation_failure_line",
                            &[
                                ("summary", &failure.summary),
                                ("repair", &failure.next_repair),
                            ],
                        ))
                        .small()
                        .color(palette.warning),
                    );
                }
                if let Some(verification) = &adaptation.verification {
                    ui.label(
                        egui::RichText::new(model.tf(
                            "workplace.order.adaptation_verified",
                            &[
                                ("kind", &verification.kind),
                                ("revision", &verification.assignment_revision.to_string()),
                            ],
                        ))
                        .small(),
                    );
                }
                ui.horizontal(|ui| {
                    match adaptation.status {
                        rc_runtime::orders::AdaptationStatus::Required
                        | rc_runtime::orders::AdaptationStatus::Failed => {
                            if ui.button(model.t("workplace.order.adapt_tests")).clicked() {
                                actions.push(OrderUiAction::AdaptationTests(change.id.clone()));
                            }
                        }
                        rc_runtime::orders::AdaptationStatus::TestsUpdated => {
                            if ui
                                .button(model.t("workplace.order.adapt_implement"))
                                .clicked()
                            {
                                actions.push(OrderUiAction::AdaptationImplement(change.id.clone()));
                            }
                        }
                        rc_runtime::orders::AdaptationStatus::Adapted => {
                            if ui.button(model.t("workplace.order.adapt_compat")).clicked() {
                                actions.push(OrderUiAction::AdaptationCompatibility(
                                    change.id.clone(),
                                ));
                            }
                        }
                        rc_runtime::orders::AdaptationStatus::CompatibilityValidated => {
                            if ui.button(model.t("workplace.order.adapt_verify")).clicked() {
                                actions.push(OrderUiAction::AdaptationVerify(change.id.clone()));
                            }
                        }
                        rc_runtime::orders::AdaptationStatus::Completed
                        | rc_runtime::orders::AdaptationStatus::Empty => {}
                    }
                    if !matches!(
                        adaptation.status,
                        rc_runtime::orders::AdaptationStatus::Completed
                            | rc_runtime::orders::AdaptationStatus::Empty
                    ) && ui.button(model.t("workplace.order.adapt_fail")).clicked()
                    {
                        actions.push(OrderUiAction::AdaptationFailure(change.id.clone()));
                    }
                });
                ui.collapsing(model.t("workplace.order.adapt_fields"), |ui| {
                    ui.label(model.t("workplace.order.adapt_summary"));
                    ui.text_edit_singleline(&mut model.orders_ui.adaptation_summary);
                    ui.label(model.t("workplace.order.adapt_test_refs"));
                    ui.text_edit_singleline(&mut model.orders_ui.adaptation_test_refs);
                    ui.label(model.t("workplace.order.adapt_artifact_paths"));
                    ui.text_edit_singleline(&mut model.orders_ui.adaptation_artifact_paths);
                    ui.label(model.t("workplace.order.adapt_verification_refs"));
                    ui.text_edit_singleline(&mut model.orders_ui.adaptation_verification_refs);
                    ui.label(model.t("workplace.order.adapt_tests_passed"));
                    ui.text_edit_singleline(&mut model.orders_ui.adaptation_tests_passed);
                    ui.label(model.t("workplace.order.adapt_kind"));
                    ui.text_edit_singleline(&mut model.orders_ui.adaptation_kind);
                    ui.label(model.t("workplace.order.adapt_next_repair"));
                    ui.text_edit_singleline(&mut model.orders_ui.adaptation_next_repair);
                });
            }
            ui.horizontal_wrapped(|ui| {
                if change.status == rc_runtime::orders::ChangeRequestStatus::Requested {
                    if ui.button(model.t("workplace.order.accept")).clicked() {
                        actions.push(OrderUiAction::AcceptChange(change.id.clone()));
                    }
                    if ui.button(model.t("workplace.order.reject")).clicked() {
                        actions.push(OrderUiAction::RejectChange(change.id.clone()));
                    }
                    if ui
                        .button(model.t("workplace.order.assess_change"))
                        .clicked()
                    {
                        actions.push(OrderUiAction::AssessChange(change.id.clone()));
                    }
                    if ui
                        .button(model.t("workplace.order.withdraw_change"))
                        .clicked()
                    {
                        actions.push(OrderUiAction::WithdrawChange(change.id.clone()));
                    }
                }
                if change.impact.is_some()
                    && ui
                        .button(model.t("workplace.order.inspect_impact"))
                        .clicked()
                {
                    actions.push(OrderUiAction::LoadImpact(change.id.clone()));
                }
            });
        });
    }
    ui.collapsing(model.t("workplace.order.pending_change"), |ui| {
        ui.label(model.t("workplace.order.change_title"));
        ui.text_edit_singleline(&mut model.orders_ui.change_title);
        ui.label(model.t("workplace.order.change_description"));
        ui.text_edit_singleline(&mut model.orders_ui.change_description);
        ui.label(model.t("workplace.order.change_assignment"));
        ui.text_edit_multiline(&mut model.orders_ui.change_assignment);
        ui.label(model.t("workplace.order.change_reason"));
        ui.text_edit_singleline(&mut model.orders_ui.change_reason);
        ui.label(model.t("workplace.order.change_criteria"));
        ui.text_edit_multiline(&mut model.orders_ui.change_criteria);
        if ui
            .button(model.t("workplace.order.propose_change"))
            .clicked()
        {
            actions.push(OrderUiAction::RequestChange);
        }
    });
    if let Some(report) = model.orders_ui.impact_report.clone() {
        egui::CollapsingHeader::new(model.tf(
            "workplace.order.impact_report",
            &[("change", &report.change_request_id)],
        ))
        .default_open(true)
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .max_height(260.0)
                .show(ui, |ui| {
                    ui.monospace(report.content);
                });
        });
    }
    ui.separator();
    ui.label(egui::RichText::new(model.t("workplace.order.participants")).strong());
    for participant in &detail.participants {
        ui.horizontal_wrapped(|ui| {
            ui.label(format!(
                "{} · {} · {}",
                participant.principal_id,
                participant.role.code(),
                participant.state.code()
            ));
            if participant.state == rc_runtime::orders::ParticipantState::Active
                && participant.principal_id != order.requester_id
                && ui.button(model.t("workplace.order.remove")).clicked()
            {
                actions.push(OrderUiAction::Remove(participant.principal_id.clone()));
            }
        });
    }
    ui.horizontal(|ui| {
        ui.label(model.t("workplace.order.principal"));
        ui.text_edit_singleline(&mut model.orders_ui.invite_principal);
        ui.label(model.t("workplace.order.role"));
        ui.text_edit_singleline(&mut model.orders_ui.invite_role);
        if ui.button(model.t("workplace.order.invite")).clicked() {
            actions.push(OrderUiAction::Invite);
        }
    });
    ui.separator();
    ui.label(egui::RichText::new(model.t("workplace.order.drawer")).strong());
    if detail.artifacts.is_empty() {
        ui.label(
            egui::RichText::new(model.t("workplace.order.artifacts.empty")).color(palette.hidden),
        );
    }
    for artifact in &detail.artifacts {
        ui.horizontal_wrapped(|ui| {
            ui.label(format!(
                "{} · r{} · {} bytes · {}",
                artifact.path,
                artifact.current_revision,
                artifact.size_bytes,
                artifact.current_sha256.chars().take(12).collect::<String>()
            ));
            if ui
                .button(model.t("workplace.order.artifact.read"))
                .clicked()
            {
                actions.push(OrderUiAction::ReadArtifact(artifact.id.clone()));
            }
            if ui
                .button(model.t("workplace.order.artifact.edit"))
                .clicked()
            {
                actions.push(OrderUiAction::ReadArtifact(artifact.id.clone()));
            }
        });
    }
    ui.horizontal(|ui| {
        ui.label(model.t("workplace.order.artifact.path"));
        ui.text_edit_singleline(&mut model.orders_ui.artifact_path);
        ui.label(model.t("workplace.order.artifact.revision"));
        ui.text_edit_singleline(&mut model.orders_ui.artifact_expected_revision);
    });
    ui.label(model.t("workplace.order.artifact.summary"));
    ui.text_edit_singleline(&mut model.orders_ui.artifact_summary);
    ui.label(model.t("workplace.order.artifact.content"));
    ui.add(
        egui::TextEdit::multiline(&mut model.orders_ui.artifact_content)
            .desired_rows(5)
            .code_editor(),
    );
    ui.horizontal(|ui| {
        if ui
            .button(model.t("workplace.order.artifact.save"))
            .clicked()
        {
            actions.push(OrderUiAction::SaveArtifact);
        }
        if let Some(view) = &model.orders_ui.artifact_view {
            ui.label(
                egui::RichText::new(format!(
                    "{} r{} · {}",
                    view.path,
                    view.revision,
                    if view.is_current {
                        model.t("workplace.order.artifact.current")
                    } else {
                        model.t("workplace.order.artifact.historical")
                    }
                ))
                .small()
                .color(palette.hidden),
            );
        }
    });
    ui.separator();
    ui.label(egui::RichText::new(model.t("workplace.order.documents")).strong());
    ui.horizontal_wrapped(|ui| {
        if ui.button(model.t("workplace.order.doc.sync_all")).clicked() {
            actions.push(OrderUiAction::SyncDocuments);
        }
        if ui.button(model.t("workplace.order.doc.handover")).clicked() {
            actions.push(OrderUiAction::HandoverBrief);
        }
    });
    let documents = model.orders_ui.documents.clone();
    for doc in &documents {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    egui::RichText::new(format!(
                        "{} · {}",
                        model.t(&format!("workplace.order.doc.title.{}", doc.doc_key)),
                        doc.path
                    ))
                    .strong(),
                );
                ui.label(
                    egui::RichText::new(model.t(&format!(
                        "workplace.order.doc.availability.{}",
                        doc.availability.code()
                    )))
                    .small()
                    .color(palette.hidden),
                );
                ui.label(
                    egui::RichText::new(format!(
                        "{} · v{}",
                        model.t("workplace.order.doc.template_meta"),
                        doc.template_version
                            .map(|v| v.to_string())
                            .unwrap_or_else(|| "—".into())
                    ))
                    .small()
                    .color(palette.hidden),
                );
                if !doc.stale_blocks.is_empty() {
                    ui.label(
                        egui::RichText::new(model.t("workplace.order.doc.marked_stale"))
                            .color(palette.warning),
                    );
                }
                if !doc.overridden_blocks.is_empty() {
                    ui.label(
                        egui::RichText::new(model.t("workplace.order.doc.overridden"))
                            .color(palette.warning),
                    );
                }
                if doc.open_conflicts > 0 {
                    ui.label(
                        egui::RichText::new(model.t("workplace.order.doc.conflict"))
                            .color(palette.warning),
                    );
                }
                if doc.template_update_available {
                    ui.label(
                        egui::RichText::new(model.t("workplace.order.doc.template_update"))
                            .color(palette.warning),
                    );
                }
            });
            ui.label(
                egui::RichText::new(&doc.purpose)
                    .small()
                    .color(palette.hidden),
            );
            ui.horizontal_wrapped(|ui| {
                if doc.availability == rc_runtime::orders::DocumentAvailability::Available
                    && ui.button(model.t("workplace.order.doc.read")).clicked()
                {
                    actions.push(OrderUiAction::ReadDocument(doc.doc_key.clone()));
                }
                if matches!(
                    doc.availability,
                    rc_runtime::orders::DocumentAvailability::NotCreated
                        | rc_runtime::orders::DocumentAvailability::RemovedIntentionally
                ) && doc.editable
                    && ui.button(model.t("workplace.order.doc.create")).clicked()
                {
                    actions.push(OrderUiAction::CreateDocument(doc.doc_key.clone()));
                }
                if doc.availability == rc_runtime::orders::DocumentAvailability::Available
                    && doc.editable
                    && !doc.essential_for_variant
                    && ui.button(model.t("workplace.order.doc.remove")).clicked()
                {
                    actions.push(OrderUiAction::RemoveDocument(doc.doc_key.clone()));
                }
                if doc.availability == rc_runtime::orders::DocumentAvailability::Available
                    && doc.editable
                    && ui.button(model.t("workplace.order.doc.sync")).clicked()
                {
                    actions.push(OrderUiAction::SyncDocument(doc.doc_key.clone()));
                }
            });
        });
    }
    if let Some(view) = model.orders_ui.selected_document.clone() {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.label(
                egui::RichText::new(format!(
                    "{} · {}",
                    model.t("workplace.order.doc.editor"),
                    view.summary.path
                ))
                .strong()
                .color(palette.accent),
            );
            ui.label(
                egui::RichText::new(
                    model.tf(
                        "workplace.order.doc.revision_meta",
                        &[
                            (
                                "revision",
                                &view
                                    .summary
                                    .artifact_revision
                                    .map(|v| v.to_string())
                                    .unwrap_or_else(|| "—".into()),
                            ),
                            ("expected", &model.orders_ui.document_expected_revision),
                        ],
                    ),
                )
                .small()
                .color(palette.hidden),
            );
            if let Some(error) = &view.markers_error {
                ui.label(
                    egui::RichText::new(
                        model.tf("workplace.order.doc.markers_error", &[("error", error)]),
                    )
                    .color(palette.warning),
                );
            }
            for block in &view.blocks {
                ui.label(format!(
                    "{} `{}`{}{}{}",
                    model.t("workplace.order.doc.block"),
                    block.id,
                    if block.stale {
                        format!(" · {}", model.t("workplace.order.doc.stale"))
                    } else {
                        String::new()
                    },
                    if block.overridden {
                        format!(" · {}", model.t("workplace.order.doc.overridden_block"))
                    } else {
                        String::new()
                    },
                    if block.conflicted {
                        format!(" · {}", model.t("workplace.order.doc.conflict"))
                    } else {
                        String::new()
                    },
                ));
            }
            if view.summary.template_update_available
                && view.summary.editable
                && ui.button(model.t("workplace.order.doc.upgrade")).clicked()
            {
                actions.push(OrderUiAction::UpgradeDocumentTemplate(
                    view.summary.doc_key.clone(),
                ));
            }
            for conflict in view.conflicts.iter().filter(|conflict| !conflict.resolved) {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(model.tf(
                            "workplace.order.doc.conflict_block",
                            &[("block", &conflict.block_id)],
                        ))
                        .color(palette.warning),
                    );
                    ui.label(
                        egui::RichText::new(clip(&conflict.manual_content, 400))
                            .small()
                            .monospace(),
                    );
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .button(model.t("workplace.order.doc.resolve_accept"))
                            .clicked()
                        {
                            actions.push(OrderUiAction::ResolveAccept {
                                doc_key: view.summary.doc_key.clone(),
                                conflict_id: conflict.id.clone(),
                            });
                        }
                        if ui
                            .button(model.t("workplace.order.doc.resolve_keep"))
                            .clicked()
                        {
                            actions.push(OrderUiAction::ResolveKeep {
                                doc_key: view.summary.doc_key.clone(),
                                conflict_id: conflict.id.clone(),
                            });
                        }
                    });
                });
            }
            if view.summary.editable {
                let response = ui.add(
                    egui::TextEdit::multiline(&mut model.orders_ui.document_editor)
                        .desired_rows(8)
                        .code_editor(),
                );
                if response.changed() {
                    model.orders_ui.document_dirty = true;
                }
                ui.horizontal_wrapped(|ui| {
                    if ui.button(model.t("workplace.order.doc.save")).clicked() {
                        actions.push(OrderUiAction::SaveDocument);
                    }
                    if !view.summary.overridden_blocks.is_empty()
                        && ui
                            .button(model.t("workplace.order.doc.reset_block"))
                            .clicked()
                        && let Some(block_id) = view.summary.overridden_blocks.first()
                    {
                        actions.push(OrderUiAction::ResetDocumentBlock {
                            doc_key: view.summary.doc_key.clone(),
                            block_id: block_id.clone(),
                        });
                    }
                });
            } else {
                egui::ScrollArea::vertical()
                    .max_height(180.0)
                    .show(ui, |ui| {
                        ui.monospace(clip(&view.content, 8000));
                    });
            }
        });
    }
    if let Some(brief) = model.orders_ui.handover_brief.clone() {
        egui::CollapsingHeader::new(model.t("workplace.order.doc.handover_brief"))
            .default_open(true)
            .show(ui, |ui| {
                ui.label(
                    egui::RichText::new(model.tf(
                        "workplace.order.doc.handover_meta",
                        &[
                            ("revision", &brief.assignment_revision.to_string()),
                            ("bytes", &brief.content.len().to_string()),
                        ],
                    ))
                    .small()
                    .color(palette.hidden),
                );
                egui::ScrollArea::vertical()
                    .max_height(200.0)
                    .show(ui, |ui| {
                        ui.monospace(brief.content);
                    });
            });
    }
    ui.separator();
    ui.label(egui::RichText::new(model.t("workplace.order.issues")).strong());
    if let Some(list) = model.orders_ui.issues.clone() {
        ui.label(
            egui::RichText::new(model.tf(
                "workplace.order.issue.open_counts",
                &[
                    ("questions", &list.open_questions.to_string()),
                    ("blockers", &list.open_blockers.to_string()),
                ],
            ))
            .small()
            .color(palette.hidden),
        );
        ui.horizontal(|ui| {
            ui.label(model.t("workplace.order.issue.note"));
            ui.text_edit_singleline(&mut model.orders_ui.issue_note);
        });
        for issue in &list.issues {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.label(
                    egui::RichText::new(format!(
                        "{} `{}` · {} · {} · {}",
                        model.t(&format!("workplace.order.issue.kind.{}", issue.kind.code())),
                        issue.id,
                        model.t(&format!(
                            "workplace.order.issue.status.{}",
                            issue.status.code()
                        )),
                        issue.title,
                        issue.owner_id.as_deref().unwrap_or("—"),
                    ))
                    .strong(),
                );
                ui.label(&issue.body);
                if let Some(note) = &issue.resolution_note {
                    ui.label(
                        egui::RichText::new(format!(
                            "{}: {}",
                            model.t("workplace.order.issue.resolution"),
                            note
                        ))
                        .small(),
                    );
                }
                if let Some(note) = &issue.closure_note {
                    ui.label(
                        egui::RichText::new(format!(
                            "{}: {}",
                            model.t("workplace.order.issue.closure"),
                            note
                        ))
                        .small(),
                    );
                }
                ui.horizontal_wrapped(|ui| {
                    if issue.status == rc_runtime::orders::OrderIssueStatus::Open {
                        match issue.kind {
                            rc_runtime::orders::OrderIssueKind::Question => {
                                if ui.button(model.t("workplace.order.issue.answer")).clicked() {
                                    actions.push(OrderUiAction::IssueStatus {
                                        issue_id: issue.id.clone(),
                                        revision: issue.record_revision,
                                        status: rc_runtime::orders::OrderIssueStatus::Answered,
                                    });
                                }
                            }
                            rc_runtime::orders::OrderIssueKind::Blocker => {
                                if ui
                                    .button(model.t("workplace.order.issue.resolve"))
                                    .clicked()
                                {
                                    actions.push(OrderUiAction::IssueStatus {
                                        issue_id: issue.id.clone(),
                                        revision: issue.record_revision,
                                        status: rc_runtime::orders::OrderIssueStatus::Resolved,
                                    });
                                }
                            }
                        }
                        if ui.button(model.t("workplace.order.issue.close")).clicked() {
                            actions.push(OrderUiAction::IssueStatus {
                                issue_id: issue.id.clone(),
                                revision: issue.record_revision,
                                status: rc_runtime::orders::OrderIssueStatus::Closed,
                            });
                        }
                    } else if ui.button(model.t("workplace.order.issue.reopen")).clicked() {
                        actions.push(OrderUiAction::IssueStatus {
                            issue_id: issue.id.clone(),
                            revision: issue.record_revision,
                            status: rc_runtime::orders::OrderIssueStatus::Open,
                        });
                    }
                });
            });
        }
        if view_editable(model) {
            ui.horizontal(|ui| {
                ui.label(model.t("workplace.order.issue.kind"));
                ui.text_edit_singleline(&mut model.orders_ui.issue_kind);
                ui.label(model.t("workplace.order.issue.owner_input"));
                ui.text_edit_singleline(&mut model.orders_ui.issue_owner);
            });
            ui.horizontal(|ui| {
                ui.label(model.t("workplace.order.issue.title"));
                ui.text_edit_singleline(&mut model.orders_ui.issue_title);
            });
            ui.horizontal(|ui| {
                ui.label(model.t("workplace.order.issue.body"));
                ui.text_edit_singleline(&mut model.orders_ui.issue_body);
            });
            ui.horizontal(|ui| {
                ui.label(model.t("workplace.order.issue.what_attempted"));
                ui.text_edit_singleline(&mut model.orders_ui.issue_what_attempted);
            });
            ui.horizontal(|ui| {
                ui.label(model.t("workplace.order.issue.prevents_progress"));
                ui.text_edit_singleline(&mut model.orders_ui.issue_prevents_progress);
            });
            ui.horizontal(|ui| {
                ui.label(model.t("workplace.order.issue.evidence"));
                ui.text_edit_singleline(&mut model.orders_ui.issue_evidence);
            });
            ui.horizontal(|ui| {
                ui.label(model.t("workplace.order.issue.assistance"));
                ui.text_edit_singleline(&mut model.orders_ui.issue_assistance_needed);
            });
            if ui.button(model.t("workplace.order.issue.add")).clicked() {
                actions.push(OrderUiAction::AddIssue);
            }
        }
    }
    ui.separator();
    ui.label(egui::RichText::new(model.t("workplace.order.comments")).strong());
    for comment in &detail.comments {
        ui.label(format!(
            "{} · {} · {}{}",
            comment.comment.author_id,
            comment.comment.body,
            comment.location_status.code(),
            if comment.stale { " (stale)" } else { "" }
        ));
    }
    ui.horizontal(|ui| {
        ui.label(model.t("workplace.order.comment.artifact"));
        ui.text_edit_singleline(&mut model.orders_ui.comment_artifact);
        ui.label(model.t("workplace.order.comment.line"));
        ui.text_edit_singleline(&mut model.orders_ui.comment_line);
    });
    ui.horizontal(|ui| {
        ui.label(model.t("workplace.order.comment.body"));
        ui.text_edit_singleline(&mut model.orders_ui.comment_body);
        if ui.button(model.t("workplace.order.comment.add")).clicked() {
            actions.push(OrderUiAction::AddComment);
        }
    });
    ui.separator();
    ui.label(egui::RichText::new(model.t("workplace.order.decisions")).strong());
    for decision in &detail.decisions {
        ui.label(format!(
            "{} · {} — {}",
            decision.author_id, decision.title, decision.body
        ));
    }
    ui.horizontal(|ui| {
        ui.label(model.t("workplace.order.decision.title"));
        ui.text_edit_singleline(&mut model.orders_ui.decision_title);
        ui.label(model.t("workplace.order.decision.body"));
        ui.text_edit_singleline(&mut model.orders_ui.decision_body);
        if ui.button(model.t("workplace.order.decision.add")).clicked() {
            actions.push(OrderUiAction::AddDecision);
        }
    });
    ui.separator();
    ui.label(egui::RichText::new(model.t("workplace.order.dependencies")).strong());
    for dep in &detail.task_dependencies {
        ui.label(
            egui::RichText::new(model.tf(
                "workplace.order.dependency_line",
                &[("task", &dep.task_id), ("depends", &dep.depends_on_task_id)],
            ))
            .small(),
        );
    }
    ui.horizontal(|ui| {
        ui.label(model.t("workplace.order.dependency_task"));
        ui.text_edit_singleline(&mut model.orders_ui.dependency_task_id);
        ui.label(model.t("workplace.order.dependency_depends_on"));
        ui.text_edit_singleline(&mut model.orders_ui.dependency_depends_on);
        if ui
            .button(model.t("workplace.order.add_dependency"))
            .clicked()
        {
            actions.push(OrderUiAction::AddDependency);
        }
    });
    ui.separator();
    ui.label(egui::RichText::new(model.t("workplace.order.evidence_compat")).strong());
    ui.horizontal(|ui| {
        ui.label(model.t("workplace.order.evidence_compat_id"));
        ui.text_edit_singleline(&mut model.orders_ui.evidence_compat_id);
        ui.label(model.t("workplace.order.evidence_compat_target"));
        ui.text_edit_singleline(&mut model.orders_ui.evidence_compat_target);
        let compat_label = model.t("workplace.order.evidence_compat_compatible");
        ui.checkbox(
            &mut model.orders_ui.evidence_compat_compatible,
            compat_label,
        );
    });
    ui.horizontal(|ui| {
        ui.label(model.t("workplace.order.evidence_compat_rationale"));
        ui.text_edit_singleline(&mut model.orders_ui.evidence_compat_rationale);
        if ui
            .button(model.t("workplace.order.review_compat"))
            .clicked()
        {
            actions.push(OrderUiAction::ReviewEvidenceCompatibility);
        }
    });
    ui.separator();
    ui.label(egui::RichText::new(model.t("workplace.order.tasks")).strong());
    for task in &detail.tasks {
        if let Some(record) = &task.task {
            ui.label(format!(
                "{} · {} · r{} · assignment r{}",
                record.title,
                record.state.code(),
                record.current_revision,
                task.link.assignment_revision
            ));
        }
    }
    ui.horizontal(|ui| {
        ui.label(model.t("workplace.order.task.title"));
        ui.text_edit_singleline(&mut model.orders_ui.task_title);
        ui.label(model.t("workplace.order.task.objective"));
        ui.text_edit_singleline(&mut model.orders_ui.task_objective);
        if ui.button(model.t("workplace.order.task.submit")).clicked() {
            actions.push(OrderUiAction::SubmitTask);
        }
    });
    ui.separator();
    ui.label(egui::RichText::new(model.t("workplace.order.delivery")).strong());
    if let Some(delivery) = model.orders_ui.delivery_status.clone() {
        ui.label(
            egui::RichText::new(model.tf(
                "workplace.order.delivery_meta",
                &[
                    ("delivered", &delivery.my_delivered_seq.to_string()),
                    ("ack", &delivery.my_acknowledged_seq.to_string()),
                    ("latest", &delivery.latest_event_seq.to_string()),
                ],
            ))
            .small()
            .color(palette.hidden),
        );
        for row in &delivery.participants {
            ui.label(
                egui::RichText::new(model.tf(
                    "workplace.order.delivery_participant",
                    &[
                        ("principal", &row.principal_id),
                        ("delivered", &row.delivered_seq.to_string()),
                        ("ack", &row.acknowledged_seq.to_string()),
                        ("pending", &row.pending_seq.to_string()),
                    ],
                ))
                .small(),
            );
        }
    }
    ui.horizontal(|ui| {
        if ui
            .button(model.t("workplace.order.deliver_events"))
            .clicked()
        {
            actions.push(OrderUiAction::DeliverEvents);
        }
        if ui
            .button(model.t("workplace.order.mark_delivered"))
            .clicked()
        {
            actions.push(OrderUiAction::MarkDelivered);
        }
    });
    ui.separator();
    ui.label(egui::RichText::new(model.t("workplace.order.events")).strong());
    for event in &model.orders_ui.events {
        ui.label(format!(
            "#{} · {} · {}: {}",
            event.seq, event.kind, event.actor_id, event.summary
        ));
    }
    if let Some(preview) = model.orders_ui.export_preview.clone() {
        egui::CollapsingHeader::new(model.t("workplace.order.export_preview"))
            .default_open(false)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .max_height(200.0)
                    .show(ui, |ui| {
                        ui.monospace(preview);
                    });
            });
    }
    apply(model, actions);
}

fn draw_create_form(
    ui: &mut egui::Ui,
    model: &mut Model,
    palette: &Palette,
    actions: &mut Vec<OrderUiAction>,
) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.label(
            egui::RichText::new(model.t("workplace.order.create.title"))
                .strong()
                .color(palette.accent),
        );
        ui.label(model.t("workplace.order.create.requester"));
        ui.text_edit_singleline(&mut model.orders_ui.create_requester);
        ui.label(model.t("workplace.order.create.order_title"));
        ui.text_edit_singleline(&mut model.orders_ui.create_title);
        ui.label(model.t("workplace.order.create.description"));
        ui.text_edit_singleline(&mut model.orders_ui.create_description);
        ui.label(model.t("workplace.order.create.assignment"));
        ui.add(egui::TextEdit::multiline(&mut model.orders_ui.create_assignment).desired_rows(3));
        ui.horizontal(|ui| {
            if ui
                .button(model.t("workplace.order.create.submit"))
                .clicked()
            {
                actions.push(OrderUiAction::Create);
            }
            if ui
                .button(model.t("workplace.order.create.cancel"))
                .clicked()
            {
                actions.push(OrderUiAction::ToggleCreate);
            }
        });
    });
    ui.separator();
}

fn view_editable(model: &Model) -> bool {
    model
        .orders_ui
        .selected_detail
        .as_ref()
        .is_some_and(|detail| {
            detail.owner_admin || detail.order.state != rc_runtime::orders::OrderState::Cancelled
        })
}

fn apply(model: &mut Model, actions: Vec<OrderUiAction>) {
    for action in actions {
        match action {
            OrderUiAction::ToggleCreate => model.orders_toggle_create(),
            OrderUiAction::Create => model.create_order_from_form(),
            OrderUiAction::Refresh => model.orders_refresh(),
            OrderUiAction::Activate => model.order_activate(),
            OrderUiAction::Pause => model.order_pause(),
            OrderUiAction::Resume => model.order_resume(),
            OrderUiAction::Complete => model.order_complete(),
            OrderUiAction::Cancel => model.order_cancel(),
            OrderUiAction::Invite => model.order_invite_participant(),
            OrderUiAction::Remove(id) => model.order_remove_participant(&id),
            OrderUiAction::SaveArtifact => model.order_save_artifact(),
            OrderUiAction::ReadArtifact(reference) => model.order_read_artifact(&reference, None),
            OrderUiAction::AddComment => model.order_add_comment(),
            OrderUiAction::AddDecision => model.order_add_decision(),
            OrderUiAction::SubmitTask => model.order_submit_task(),
            OrderUiAction::ExportPreview => model.order_refresh_export(),
            OrderUiAction::Handoff => model.order_handoff(),
            OrderUiAction::Takeover => model.order_takeover(),
            OrderUiAction::Checkpoint => model.order_checkpoint(),
            OrderUiAction::AcceptChange(id) => model.order_accept_change(&id),
            OrderUiAction::RejectChange(id) => model.order_reject_change(&id),
            OrderUiAction::RequestChange => model.order_request_change(),
            OrderUiAction::AssessChange(id) => model.order_assess_change(&id),
            OrderUiAction::WithdrawChange(id) => model.order_withdraw_change(&id),
            OrderUiAction::LoadImpact(id) => model.order_load_impact(&id),
            OrderUiAction::DeliverEvents => model.order_deliver_events(),
            OrderUiAction::MarkDelivered => model.order_mark_events_delivered(),
            OrderUiAction::AdaptationTests(id) => model.order_adaptation_tests(&id),
            OrderUiAction::AdaptationImplement(id) => model.order_adaptation_implement(&id),
            OrderUiAction::AdaptationCompatibility(id) => model.order_adaptation_compatibility(&id),
            OrderUiAction::AdaptationVerify(id) => model.order_adaptation_verify(&id),
            OrderUiAction::AdaptationFailure(id) => model.order_adaptation_failure(&id),
            OrderUiAction::AddDependency => model.order_add_dependency(),
            OrderUiAction::ReviewEvidenceCompatibility => {
                model.order_review_evidence_compatibility()
            }
            OrderUiAction::ReadDocument(key) => model.order_open_document(&key),
            OrderUiAction::CreateDocument(key) => model.order_create_document(&key),
            OrderUiAction::RemoveDocument(key) => model.order_remove_document(&key),
            OrderUiAction::SaveDocument => model.order_save_document(),
            OrderUiAction::SyncDocuments => model.order_sync_documents(),
            OrderUiAction::SyncDocument(key) => model.order_sync_document(&key),
            OrderUiAction::ResolveAccept {
                doc_key,
                conflict_id,
            } => model.order_resolve_document_conflict(
                &doc_key,
                &conflict_id,
                rc_runtime::orders::DocumentConflictResolution::AcceptGenerated,
            ),
            OrderUiAction::ResolveKeep {
                doc_key,
                conflict_id,
            } => model.order_resolve_document_conflict(
                &doc_key,
                &conflict_id,
                rc_runtime::orders::DocumentConflictResolution::KeepManual,
            ),
            OrderUiAction::ResetDocumentBlock { doc_key, block_id } => {
                model.order_reset_document_block(&doc_key, &block_id)
            }
            OrderUiAction::UpgradeDocumentTemplate(key) => {
                model.order_upgrade_document_template(&key)
            }
            OrderUiAction::HandoverBrief => model.order_handover_brief(),
            OrderUiAction::AddIssue => model.order_add_issue(),
            OrderUiAction::IssueStatus {
                issue_id,
                revision,
                status,
            } => model.order_set_issue_status(&issue_id, revision, status),
        }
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
    fn order_view_labels_exist_and_empty_state_renders() {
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
        model.orders_toggle_create();
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let palette = Palette::dark();
            draw_detail(ui, &mut model, &palette);
        });
        output.textures_delta.clear();
        assert!(model.orders_ui.create_open);
        let translator = rc_i18n::Translator::new(rc_i18n::english(), Vec::new());
        for key in [
            "workplace.order.section",
            "workplace.order.new",
            "workplace.order.create.title",
            "workplace.order.drawer",
            "workplace.order.events",
        ] {
            assert_ne!(translator.t(key), key, "missing {key}");
        }
    }
}
