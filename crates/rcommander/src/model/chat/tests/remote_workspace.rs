use super::super::{ChatLine, Speaker, generation::AnalysisStop};
use super::*;
use crate::model::{CommandOutcome, Dialog, workspacereview::ReviewKind};
use rc_runtime::original_analysis::AnalysisError;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

const QUESTION: &str = "Review the selected project records";

fn select_project(model: &mut Model, root: &std::path::Path) -> String {
    let body = "APPROVED WORKSPACE RECORD\n".repeat(2_600) + "APPROVED WORKSPACE TAIL";
    marked_panel(model, root, &[("records.txt", &body)]);
    assert_eq!(model.process_with_agent(), CommandOutcome::Ok);
    model.chat().input = QUESTION.into();
    body
}

#[test]
fn a_reviewed_workspace_sends_extracted_document_units_only_after_approval() {
    if !super::super::workspace_checkpoint::supported() {
        return;
    }
    let wire = ReviewedWire::start(Duration::ZERO);
    let (mut model, root) = reviewed_model(&wire);
    model.settings.agent.model = "tiny:cloud".into();
    let document =
        crate::model::toolchat::synthetic_docx_sections(&[("Heading", "DOCUMENT-ONLY LINE")]);
    std::fs::write(root.path().join("report.docx"), document).unwrap();
    marked_panel(
        &mut model,
        root.path(),
        &[("notes.txt", "APPROVED TEXT COPY")],
    );
    model.left.selection.toggle("report.docx");
    assert_eq!(model.process_with_agent(), CommandOutcome::Ok);
    model.chat().input = QUESTION.into();
    model.chat().remote_model_selected = true;
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    assert!(model.chat_remote_review().is_some());
    assert_eq!(wire.count(), 0);
    model.chat_cancel_remote_review();
    assert_eq!(wire.count(), 0);

    model.chat().remote_model_selected = true;
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    assert_eq!(wire.count(), 0);
    assert_eq!(model.chat_confirm_remote_review(), CommandOutcome::Ok);
    settle(&mut model);

    let requests = wire.bodies();
    assert!(
        requests
            .iter()
            .any(|request| request.contains("APPROVED TEXT COPY")),
        "{requests:?}"
    );
    assert!(
        requests.iter().any(|request| {
            request.contains("Document sections: 1") && request.contains("DOCUMENT-ONLY LINE")
        }),
        "{requests:?}"
    );
    assert!(
        requests
            .iter()
            .all(|request| !request.contains("word/document.xml"))
    );
    let sources = model.chat_analysis_sources();
    assert_eq!(sources.len(), 2);
    let document = sources
        .iter()
        .find(|source| source.name == "report.docx")
        .unwrap();
    assert_eq!(
        document.state,
        rc_runtime::analysis_sources::SourceState::Complete
    );
    assert_eq!(
        document.unit,
        Some(rc_runtime::analysis_sources::SourceUnit::Sections)
    );
    assert_eq!(document.covered, 1);
    assert!(model.chat_analysis_coverage().unwrap().complete);
}

#[test]
fn a_single_workspace_disclosure_reaches_the_tail_without_sharing_chat_history() {
    for routed in [false, true] {
        let expected_model = if routed { "tiny:1b" } else { "tiny:cloud" };
        let reported_model = "upstream/DeepSeek-Revision";
        let wire = ReviewedWire::start_for_model(Duration::ZERO, reported_model);
        let (mut model, _, root) = routed_model(false, 100_000);
        if routed {
            let catalogue = &mut model.settings.agent.model_catalog;
            catalogue.connections[0].base_url.clone_from(&wire.url);
            catalogue.models[0].context_tokens = Some(2_200);
        } else {
            model.settings.agent.model_catalog = Default::default();
            model.settings.agent.provider_url.clone_from(&wire.url);
            model.settings.agent.model = expected_model.into();
        }
        let body = select_project(&mut model, root.path());
        model
            .chat()
            .lines
            .push(ChatLine::new(Speaker::User, "PRIVATE WORKSPACE HISTORY"));
        model.chat().system = "PRIVATE WORKSPACE INSTRUCTIONS".into();

        model.chat().remote_model_selected = true;
        assert_eq!(model.chat_send(), CommandOutcome::Ok);
        settle(&mut model);
        let review = model
            .chat_remote_review()
            .expect("the large workspace needs a review");
        assert!(review.contains(&wire.url) && review.contains("records.txt"));
        assert!(review.contains(QUESTION));
        model.chat_cancel_remote_review();
        assert_eq!(model.chat().input, QUESTION);
        assert_eq!(wire.count(), 0);

        model.chat().remote_model_selected = true;
        assert_eq!(model.chat_send(), CommandOutcome::Ok);
        settle(&mut model);
        assert_eq!(model.chat_confirm_remote_review(), CommandOutcome::Ok);
        settle(&mut model);
        assert!(model.chat_remote_review().is_none());
        // Each range carries the progressive-reading instructions now, so the source may need another
        // approved pass to finish; completeness is what this fixture is about.
        for _ in 0..16 {
            if model.chat_analysis_coverage().is_some_and(|c| c.complete) {
                break;
            }
            let outcome = model.chat_continue_original();
            if outcome != CommandOutcome::Ok {
                break;
            }
            settle(&mut model);
            // Continuing a reviewed remote pass asks again, by design: each further range that leaves
            // the machine is its own disclosure decision.
            if model.chat_remote_review().is_some() {
                assert_eq!(model.chat_confirm_remote_review(), CommandOutcome::Ok);
                settle(&mut model);
            }
        }
        let coverage = model.chat_analysis_coverage().unwrap();
        assert!(coverage.complete, "{coverage:?}");
        assert_eq!(coverage.covered_bytes, body.len() as u64);
        assert_eq!(model.chat_session.answering_model(), Some(reported_model));
        let pass = model.chat_session.progressive.as_ref().unwrap();
        let findings = &pass.sources[0].findings;
        assert!(!findings.is_empty());
        assert!(
            findings
                .iter()
                .all(|finding| { finding.model == reported_model && finding.report == "reviewed" })
        );
        let requests = wire.bodies();
        assert!(requests.len() > rc_runtime::original_analysis::RANGES_PER_PASS);
        assert!(requests.last().unwrap().contains("APPROVED WORKSPACE TAIL"));
        for request in requests {
            assert!(request.contains(QUESTION) && request.contains("APPROVED WORKSPACE"));
            assert!(!request.contains("PRIVATE WORKSPACE"));
            let payload: serde_json::Value = serde_json::from_str(&request).unwrap();
            assert_eq!(payload["model"], expected_model);
        }
    }
}

#[test]
fn wide_remote_context_cannot_outgrow_the_reviewed_transport() {
    let wire = ReviewedWire::start(Duration::ZERO);
    let (mut model, _, root) = routed_model(false, 100_000);
    let catalogue = &mut model.settings.agent.model_catalog;
    catalogue.connections[0].base_url.clone_from(&wire.url);
    catalogue.models[0].context_tokens = Some(262_144);
    let body = select_project(&mut model, root.path());
    model.chat().remote_model_selected = true;
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    assert_eq!(model.chat_confirm_remote_review(), CommandOutcome::Ok);
    settle(&mut model);

    let coverage = model.chat_analysis_coverage().unwrap();
    assert!(
        coverage.complete,
        "{coverage:?} last_error={:?} wire={} review={:?}",
        model.last_error,
        wire.count(),
        model.chat_remote_review()
    );
    assert_eq!(coverage.covered_bytes, body.len() as u64);
    let requests = wire.bodies();
    assert!(requests.len() > 1);
    assert!(requests.last().unwrap().contains("APPROVED WORKSPACE TAIL"));
    assert!(requests.iter().all(|body| body.len() <= 64 * 1024));
    assert!(
        requests.iter().map(String::len).max().unwrap_or(0) > 20 * 1024,
        "ranges should use the real approved limit instead of the old 10.5 KiB conservative cap"
    );
}

#[test]
fn reviewing_remote_workspace_edits_keeps_the_edit_protocol_behind_approval() {
    let wire = ReviewedWire::start(Duration::ZERO);
    let (mut model, profile) = reviewed_model(&wire);
    select_project(&mut model, profile.path());
    model.settings.agent.model = "tiny:cloud".into();
    model.chat().remote_model_selected = true;
    assert_eq!(model.chat_send_workspace_edits(None), CommandOutcome::Ok);
    settle(&mut model);
    assert!(model.chat_remote_review().is_some());
    let inference_bodies = || {
        wire.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(request, _)| request.starts_with("POST /api/chat "))
            .map(|(_, body)| body.clone())
            .collect::<Vec<_>>()
    };
    assert!(inference_bodies().is_empty());
    assert_eq!(model.chat_confirm_remote_review(), CommandOutcome::Ok);
    settle(&mut model);
    let requests = inference_bodies();
    assert!(!requests.is_empty());
    assert!(requests.iter().all(|body| body.contains("workspace-edits")));
}

const EDIT_MODEL: &str = "deepseek-fixture:cloud";
const EDIT_ANSWER: &str = "upstream/DeepSeek-Revision";
const EDIT_ANCHOR: &str = "mode=old";
const EDIT_REPLACEMENT: &str = "mode=new";

fn reasoning_edit_wire() -> ReviewedWire {
    ReviewedWire::with_reply(Duration::ZERO, |start, body| {
        assert!(start.starts_with("POST /api/chat "), "{start}");
        let payload: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(payload["model"], EDIT_MODEL);
        assert!(payload.get("tools").is_none());
        let system = payload["messages"][0]["content"].as_str().unwrap();
        let edits = system.contains("workspace-edits");
        let output = payload["options"]["num_predict"].as_u64().unwrap();
        let (content, reasoning, reason, used) = if edits && output <= 4_096 {
            (
                String::new(),
                "considering the requested edit",
                "length",
                output,
            )
        } else if edits && body.contains(EDIT_ANCHOR) {
            let fence = "```";
            let edit = serde_json::json!([{"before": EDIT_ANCHOR, "after": EDIT_REPLACEMENT}]);
            (
                format!("{fence}workspace-edits\n{edit}\n{fence}"),
                "",
                "stop",
                45,
            )
        } else {
            ("Reviewed this source.".into(), "", "stop", 5)
        };
        serde_json::json!({
            "model": EDIT_ANSWER,
            "message": {"content": content, "thinking": reasoning},
            "done": true,
            "done_reason": reason,
            "prompt_eval_count": 100,
            "eval_count": used
        })
        .to_string()
            + "\n"
    })
}

fn remote_edit_model(wire: &ReviewedWire, output_cap: u64) -> (Model, tempfile::TempDir) {
    let (mut model, _, root) = routed_model(false, 100_000);
    let catalogue = &mut model.settings.agent.model_catalog;
    catalogue.connections[0].base_url.clone_from(&wire.url);
    let profile = &mut catalogue.models[0];
    profile.model_id = EDIT_MODEL.into();
    // Legacy manual window must not override a known remote capacity.
    profile.context_tokens = Some(512 * 1_024);
    profile.provider_context_tokens = Some(1_048_576);
    profile.max_output_tokens = Some(output_cap);
    (model, root)
}

#[test]
fn remote_workspace_edit_recovers_from_a_length_stop_and_requires_both_write_reviews() {
    for padding in [0, 1_600] {
        let wire = reasoning_edit_wire();
        let (mut model, root) = remote_edit_model(&wire, 8_192);
        let body = "retained record\r\n".repeat(padding) + EDIT_ANCHOR + "\r\n";
        let original = root.path().join("settings.txt");
        marked_panel(&mut model, root.path(), &[("settings.txt", &body)]);
        assert_eq!(model.execute("cm_ProcessWithAgent"), CommandOutcome::Ok);
        let copy = model.workspace().unwrap().files[0].copy.clone();

        model.chat().input = "Read the setting".into();
        model.chat().remote_model_selected = true;
        assert_eq!(model.chat_send(), CommandOutcome::Ok);
        assert_eq!(model.chat_confirm_remote_review(), CommandOutcome::Ok);
        settle(&mut model);
        assert!(wire.count() > 0);
        assert_eq!(model.chat_session.answering_model(), Some(EDIT_ANSWER));
        let analysis_calls = wire.count();

        model.chat().input = "Change mode to new".into();
        assert_eq!(model.execute("cm_EditWorkspace"), CommandOutcome::Ok);
        assert!(model.chat_remote_review().is_some());
        model.chat_cancel_remote_review();
        assert_eq!(wire.count(), analysis_calls);
        assert_eq!(model.execute("cm_EditWorkspace"), CommandOutcome::Ok);
        assert_eq!(model.chat_confirm_remote_review(), CommandOutcome::Ok);
        settle(&mut model);

        let coverage = model.chat_analysis_coverage().unwrap();
        assert!(coverage.complete, "{coverage:?}: {:?}", model.last_error);
        assert_eq!(coverage.covered_bytes, body.len() as u64);
        let requests = wire.bodies();
        let edits = &requests[analysis_calls..];
        assert!(
            edits.len() >= 2,
            "a complete source edit turn needs at least the output-limited request and its retry: {edits:?}"
        );
        for request in edits {
            assert!(request.contains("workspace-edits"));
            assert!(request.len() <= rc_network::egress::INFERENCE_REQUEST_BYTES);
        }
        let output = |index: usize| {
            serde_json::from_str::<serde_json::Value>(&edits[index]).unwrap()["options"]
                ["num_predict"]
                .as_u64()
                .unwrap()
        };
        assert_eq!(output(0), 4_096);
        assert!(output(1) > output(0) && output(1) <= 8_192);
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), body);
        assert_eq!(std::fs::read_to_string(&original).unwrap(), body);

        assert_eq!(model.execute("cm_ReviewWorkspaceEdits"), CommandOutcome::Ok);
        let Some(Dialog::WorkspaceReview(dialog)) = model.dialogs.pop() else {
            panic!("expected the edit review");
        };
        assert_eq!(dialog.review.kind, ReviewKind::Edits);
        let approved = dialog.review.approved();
        assert_eq!(approved.len(), 1);
        assert_eq!(approved[0].hunks.len(), 1);
        assert!(approved[0].hunks[0].lines.iter().any(|line| matches!(
            line,
            rc_core::diff::DiffLine::Added(value) if value == EDIT_REPLACEMENT
        )));
        assert_eq!(
            model.apply_workspace_review(&dialog.review),
            CommandOutcome::Ok
        );
        let edited = body.replace(EDIT_ANCHOR, EDIT_REPLACEMENT);
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), edited);
        assert_eq!(std::fs::read_to_string(&original).unwrap(), body);

        assert_eq!(model.execute("cm_ReviewWorkspace"), CommandOutcome::Ok);
        let Some(Dialog::WorkspaceReview(dialog)) = model.dialogs.pop() else {
            panic!("expected the promotion review");
        };
        assert_eq!(dialog.review.kind, ReviewKind::Promotion);
        assert_eq!(
            model.apply_workspace_review(&dialog.review),
            CommandOutcome::Ok
        );
        assert_eq!(std::fs::read_to_string(&original).unwrap(), edited);
    }
}

#[test]
fn remote_workspace_edit_at_its_output_cap_reports_generation_exhaustion_without_writing() {
    let wire = reasoning_edit_wire();
    let (mut model, root) = remote_edit_model(&wire, 4_096);
    let body = "mode=old\r\n";
    marked_panel(&mut model, root.path(), &[("settings.txt", body)]);
    assert_eq!(model.execute("cm_ProcessWithAgent"), CommandOutcome::Ok);
    model.chat().input = "Change mode to new".into();
    model.chat().remote_model_selected = true;
    assert_eq!(model.execute("cm_EditWorkspace"), CommandOutcome::Ok);
    assert_eq!(model.chat_confirm_remote_review(), CommandOutcome::Ok);
    settle(&mut model);

    assert_eq!(wire.count(), 1);
    assert_eq!(model.chat_analysis_coverage().unwrap().covered_bytes, 0);
    let budget = model.chat_analysis_budget().unwrap();
    assert_eq!(budget.context, 1_048_576);
    assert_eq!(budget.output_cap, 4_096);
    let diagnostic = model.chat_analysis_context().unwrap();
    assert_eq!(diagnostic.range.unwrap().output_tokens, 4_096);
    assert_eq!(diagnostic.stop, Some(AnalysisStop::OutputLimit));
    let error = model.last_error.as_deref().unwrap();
    assert!(
        error.contains("generation allowance") && error.contains("4096"),
        "{error}"
    );
    assert!(matches!(
        model.execute("cm_ReviewWorkspaceEdits"),
        CommandOutcome::Failed(_)
    ));
    let file = &model.workspace().unwrap().files[0];
    assert_eq!(std::fs::read_to_string(&file.copy).unwrap(), body);
    assert_eq!(std::fs::read_to_string(&file.original).unwrap(), body);
}

#[test]
fn legacy_remote_workspace_edit_honors_the_selected_models_saved_output_limit() {
    let wire = reasoning_edit_wire();
    let (mut model, root) = reviewed_model(&wire);
    model.settings.agent.model = EDIT_MODEL.into();
    let binding =
        rc_core::generation::GenerationBinding::new(None, "ollama", &wire.url, EDIT_MODEL).unwrap();
    model.chat_save_generation_preferences(
        binding,
        None,
        rc_core::generation::GenerationPreferences {
            max_generated: std::num::NonZeroU64::new(512),
            ..Default::default()
        },
    );
    marked_panel(&mut model, root.path(), &[("settings.txt", "mode=old\r\n")]);
    assert_eq!(model.execute("cm_ProcessWithAgent"), CommandOutcome::Ok);
    model.chat().input = "Change mode to new".into();
    model.chat().remote_model_selected = true;
    assert_eq!(model.execute("cm_EditWorkspace"), CommandOutcome::Ok);
    assert_eq!(model.chat_confirm_remote_review(), CommandOutcome::Ok);
    settle(&mut model);

    let budget = model.chat_analysis_budget().unwrap();
    assert_eq!(
        budget.context,
        rc_runtime::analysis_budget::FALLBACK_CONTEXT
    );
    assert_eq!(budget.output_cap, 512);
    assert_eq!(
        model.chat_analysis_context().unwrap().source,
        rc_core::generation::WorkingContextSource::Fallback
    );
    assert_eq!(wire.count(), 1);
    let payload: serde_json::Value = serde_json::from_str(&wire.bodies()[0]).unwrap();
    assert_eq!(payload["options"]["num_predict"], 512);
    assert_eq!(model.chat_analysis_coverage().unwrap().covered_bytes, 0);
}

#[test]
fn remote_workspace_edit_uses_the_bindings_context_preference_without_probing() {
    for (routed, reported) in [(false, None), (true, None), (true, Some(131_072))] {
        let wire = reasoning_edit_wire();
        let (mut model, root, binding) = if routed {
            let (mut model, root) = remote_edit_model(&wire, 8_192);
            let catalogue = &mut model.settings.agent.model_catalog;
            catalogue.models[0].context_tokens = None;
            catalogue.models[0].provider_context_tokens = reported;
            let resolved = rc_core::providers::resolve(catalogue, "tiny").unwrap();
            (
                model,
                root,
                rc_core::generation::GenerationBinding::routed(&resolved),
            )
        } else {
            let (mut model, root) = reviewed_model(&wire);
            model.settings.agent.model = EDIT_MODEL.into();
            let binding =
                rc_core::generation::GenerationBinding::new(None, "ollama", &wire.url, EDIT_MODEL)
                    .unwrap();
            (model, root, binding)
        };
        model.chat_save_generation_preferences(
            binding,
            None,
            rc_core::generation::GenerationPreferences {
                working_context: std::num::NonZeroU64::new(524_288),
                max_generated: std::num::NonZeroU64::new(8_192),
                ..Default::default()
            },
        );
        marked_panel(&mut model, root.path(), &[("settings.txt", "mode=old\r\n")]);
        assert_eq!(model.execute("cm_ProcessWithAgent"), CommandOutcome::Ok);
        model.chat().input = "Change mode to new".into();
        model.chat().remote_model_selected = true;
        assert_eq!(model.execute("cm_EditWorkspace"), CommandOutcome::Ok);
        assert_eq!(wire.count(), 0);
        assert_eq!(model.chat_confirm_remote_review(), CommandOutcome::Ok);
        settle(&mut model);

        assert_eq!(
            model.chat_analysis_budget().unwrap().context,
            reported.unwrap_or(524_288)
        );
        assert!(model.chat_analysis_coverage().unwrap().complete);
        assert_eq!(wire.count(), 2);
        let diagnostic = model.chat_analysis_context().unwrap();
        assert_eq!(diagnostic.model, EDIT_MODEL);
        assert_eq!(
            diagnostic.source,
            if reported.is_some() {
                rc_core::generation::WorkingContextSource::Provider
            } else {
                rc_core::generation::WorkingContextSource::Owner
            }
        );
        let payload: serde_json::Value = serde_json::from_str(&wire.bodies()[1]).unwrap();
        let measured = diagnostic.range.unwrap();
        let messages = payload["messages"].as_array().unwrap();
        assert_eq!(
            measured.input_bytes,
            messages
                .iter()
                .map(|message| message["content"].as_str().unwrap().len())
                .sum::<usize>()
        );
        assert_eq!(measured.range_bytes, "mode=old\r\n".len());
        assert!(
            messages.last().unwrap()["content"]
                .as_str()
                .unwrap()
                .ends_with("mode=old\r\n")
        );
        assert_eq!(
            measured.output_tokens,
            payload["options"]["num_predict"].as_u64().unwrap()
        );
        assert_eq!(diagnostic.stop, None);
        assert_eq!(model.execute("cm_ReviewWorkspaceEdits"), CommandOutcome::Ok);
    }
}

#[test]
fn remote_workspace_edit_names_the_transport_limit_when_the_model_window_fits() {
    let wire = reasoning_edit_wire();
    let (mut model, root) = remote_edit_model(&wire, 8_192);
    marked_panel(&mut model, root.path(), &[("settings.txt", "mode=old\r\n")]);
    assert_eq!(model.execute("cm_ProcessWithAgent"), CommandOutcome::Ok);
    model.chat().input = "Keep the retained data. ".repeat(4_500);
    model.chat().remote_model_selected = true;
    assert_eq!(model.execute("cm_EditWorkspace"), CommandOutcome::Ok);
    assert_eq!(model.chat_confirm_remote_review(), CommandOutcome::Ok);
    settle(&mut model);

    assert_eq!(model.chat_analysis_budget().unwrap().context, 1_048_576);
    assert_eq!(model.chat_analysis_coverage().unwrap().covered_bytes, 0);
    assert_eq!(wire.count(), 0);
    let diagnostic = model.chat_analysis_context().unwrap();
    assert_eq!(diagnostic.model, EDIT_MODEL);
    assert_eq!(
        diagnostic.budget.prompt_byte_limit(),
        Some(rc_network::egress::INFERENCE_REQUEST_BYTES as u64)
    );
    assert!(diagnostic.range.is_none());
    assert_eq!(
        diagnostic.stop,
        Some(AnalysisStop::Range(AnalysisError::InputTransportLimit))
    );
    let error = model.last_error.as_deref().unwrap();
    assert!(error.contains("reviewed transfer"), "{error}");
}

#[test]
fn a_workspace_review_refuses_a_copy_changed_before_yes() {
    let wire = ReviewedWire::start(Duration::ZERO);
    let (mut model, root) = reviewed_model(&wire);
    let body = select_project(&mut model, root.path());
    assert_eq!(model.chat_begin_remote_review(None), CommandOutcome::Ok);
    let path = model.workspace().unwrap().files[0].copy.clone();
    std::fs::write(
        path,
        body.replace("APPROVED WORKSPACE TAIL", "MODIFIED WORKSPACE TAIL"),
    )
    .unwrap();
    assert!(matches!(
        model.chat_confirm_remote_review(),
        CommandOutcome::Failed(_)
    ));
    assert_eq!(wire.count(), 0);
    assert!(model.egress_broker().grants().is_empty());
    assert_eq!(model.chat().input, QUESTION);
}

#[test]
fn an_expired_workspace_disclosure_requires_a_new_yes_and_a_changed_endpoint_has_no_access() {
    let primary = ReviewedWire::start(Duration::ZERO);
    let other = ReviewedWire::start(Duration::ZERO);
    let (mut model, root) = reviewed_model(&primary);
    let now = Arc::new(AtomicI64::new(chrono::Utc::now().timestamp()));
    let clock = now.clone();
    model.egress = Arc::new(crate::model::egress::AppEgress::with_clock_for_test(
        model.audit.clone(),
        Arc::new(move || clock.load(Ordering::Relaxed)),
    ));
    let body = select_project(&mut model, root.path());
    assert_eq!(model.chat_begin_remote_review(None), CommandOutcome::Ok);
    assert_eq!(model.chat_confirm_remote_review(), CommandOutcome::Ok);
    model.chat_pause_workspace();
    settle(&mut model);
    let confirmed = model.chat_analysis_coverage().unwrap().covered_bytes;
    assert!((1..body.len() as u64).contains(&confirmed));
    assert_eq!(primary.count(), 1);
    now.fetch_add(
        rc_network::egress::INFERENCE_GRANT_SECONDS + 1,
        Ordering::Relaxed,
    );

    assert_eq!(model.chat_continue_original(), CommandOutcome::Ok);
    assert!(model.chat_remote_review().unwrap().contains(&primary.url));
    model.settings.agent.provider_url.clone_from(&other.url);
    assert!(matches!(
        model.chat_confirm_remote_review(),
        CommandOutcome::Failed(_)
    ));
    assert_eq!((primary.count(), other.count()), (1, 0));
    assert_eq!(model.chat_continue_original(), CommandOutcome::Ok);
    assert!(model.chat_remote_review().unwrap().contains(&other.url));
    assert_eq!(other.count(), 0);
    assert_eq!(model.chat_confirm_remote_review(), CommandOutcome::Ok);
    settle(&mut model);
    assert!(other.bodies()[0].contains(&format!("New bytes start at {confirmed}")));
    assert!(model.chat_analysis_coverage().unwrap().complete);
}

#[test]
fn reopening_remote_workspace_keeps_coverage_and_needs_new_authorization() {
    let wire = ReviewedWire::start(Duration::ZERO);
    let (mut model, profile) = reviewed_model(&wire);
    let body = select_project(&mut model, profile.path());
    assert_eq!(model.chat_begin_remote_review(None), CommandOutcome::Ok);
    assert_eq!(model.chat_confirm_remote_review(), CommandOutcome::Ok);
    model.chat_pause_workspace();
    settle(&mut model);
    let confirmed = model.chat_analysis_coverage().unwrap().covered_bytes;
    assert!((1..body.len() as u64).contains(&confirmed));
    assert_eq!(wire.count(), 1);
    drop(model);

    let (mut reopened, _other_profile) = reviewed_model(&wire);
    reopened.config_dir_override = Some(profile.path().to_path_buf());
    reopened.settings.agent.profile = "user".into();
    reopened.refresh_policy();
    let saved = reopened.workspace_recoveries().unwrap().pop().unwrap();
    assert_eq!(saved.confirmed, confirmed);
    assert_eq!(
        reopened.recover_workspace_analysis(&saved.id, false),
        CommandOutcome::Ok
    );
    assert!(reopened.chat_remote_review().unwrap().contains(&wire.url));
    assert!(reopened.egress_broker().grants().is_empty());
    assert_eq!(wire.count(), 1);
    assert_eq!(reopened.chat_confirm_remote_review(), CommandOutcome::Ok);
    settle(&mut reopened);
    assert!(wire.bodies()[1].contains(&format!("New bytes start at {confirmed}")));
    assert!(reopened.chat_analysis_coverage().unwrap().complete);
}
/// CHAT.3b / P1.3 key acceptance: one authorized 300k-token document plus ~100k-token
/// history to a 1M-window remote model must cross the reviewed wire as exactly one
/// complete serialized HTTP request, measured by the actual adapter body.
#[test]
fn a_reviewed_remote_whole_source_sends_complete_300k_document_and_history_once() {
    let wire = ReviewedWire::start(Duration::ZERO);
    let (mut model, _calls, root) = routed_model(false, 50_000_000);
    let catalogue = &mut model.settings.agent.model_catalog;
    catalogue.connections[0].base_url.clone_from(&wire.url);
    catalogue.models[0].context_tokens = Some(1_048_576);
    catalogue.models[0].provider_context_tokens = Some(1_048_576);
    catalogue.models[0].max_output_tokens = Some(512);
    let head = "BEGIN-ž🙂 REMOTE DOKUMENT\n";
    let middle = "\nSTŘED REMOTE DOKUMENTU — 1 250 Kč\n";
    let tail = "\nKONEC-س REMOTE DOKUMENTU\n";
    let fill_a = 600_000;
    let fill_b = 1_200_000 - head.len() - middle.len() - tail.len() - fill_a;
    let document = format!(
        "{head}{}{middle}{}{tail}",
        "a".repeat(fill_a),
        "b".repeat(fill_b)
    );
    marked_panel(&mut model, root.path(), &[("remote-whole.txt", &document)]);
    assert_eq!(model.analyze_original(), CommandOutcome::Ok);
    model.chat().lines.push(ChatLine::new(
        Speaker::User,
        "HISTORIE-REMOTE ".to_string() + &"h".repeat(200_000),
    ));
    model.chat().lines.push(ChatLine::new(
        Speaker::Model,
        "ODPOVĚĎ-REMOTE ".to_string() + &"g".repeat(200_000),
    ));
    model.chat().input = QUESTION.into();
    model.chat().remote_model_selected = true;
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    let review = model
        .chat_remote_review()
        .expect("large reviewed disclosure");
    assert!(review.contains("remote-whole.txt"), "{review}");
    assert!(review.contains("1200000"), "{review}");
    assert!(review.contains("Conversation history included"), "{review}");
    assert!(review.contains("1048576"), "{review}");
    assert_eq!(wire.count(), 0);
    assert_eq!(model.chat_confirm_remote_review(), CommandOutcome::Ok);
    settle(&mut model);
    let requests = wire.requests.lock().unwrap().clone();
    let inference: Vec<&(String, String)> = requests
        .iter()
        .filter(|(start, _)| start.starts_with("POST /api/chat "))
        .collect();
    assert_eq!(
        inference.len(),
        1,
        "exactly one reviewed HTTP inference request: {inference:?}"
    );
    let (_, body) = inference[0];
    assert!(body.len() > 1_200_000, "body bytes {}", body.len());
    assert!(body.contains("BEGIN-ž🙂 REMOTE DOKUMENT"));
    assert!(body.contains("STŘED REMOTE DOKUMENTU"));
    assert!(body.contains("KONEC-س REMOTE DOKUMENTU"));
    assert!(body.contains("HISTORIE-REMOTE"));
    assert!(body.contains("ODPOVĚĎ-REMOTE"));
    let payload: serde_json::Value = serde_json::from_str(body).unwrap();
    assert_eq!(payload["model"], "tiny:1b");
    assert_eq!(payload["stream"], true);
    assert!(payload.get("tools").is_none());
    let expected = serde_json::to_string(&document).unwrap();
    let expected = expected.trim_matches('"');
    assert!(
        body.contains(expected),
        "complete document appears verbatim in the HTTP body"
    );
}
#[test]
fn a_changed_history_invalidates_the_reviewed_whole_source_before_any_http_request() {
    let wire = ReviewedWire::start(Duration::ZERO);
    let (mut model, _calls, root) = routed_model(false, 100_000);
    let catalogue = &mut model.settings.agent.model_catalog;
    catalogue.connections[0].base_url.clone_from(&wire.url);
    catalogue.models[0].context_tokens = Some(1_048_576);
    catalogue.models[0].max_output_tokens = Some(512);
    marked_panel(
        &mut model,
        root.path(),
        &[("scope.txt", "AUTHORIZED ORIGINAL SCOPE")],
    );
    assert_eq!(model.analyze_original(), CommandOutcome::Ok);
    model
        .chat()
        .lines
        .push(ChatLine::new(Speaker::User, "APPROVED HISTORY"));
    model.chat().input = QUESTION.into();
    model.chat().remote_model_selected = true;
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    let review = model.chat_remote_review().expect("review");
    assert!(review.contains("Conversation history included"), "{review}");
    model
        .chat()
        .lines
        .push(ChatLine::new(Speaker::User, "NEW HISTORY AFTER REVIEW"));
    assert!(matches!(
        model.chat_confirm_remote_review(),
        CommandOutcome::Failed(_)
    ));
    assert_eq!(wire.count(), 0);
    assert!(model.egress_broker().grants().is_empty());
    assert_eq!(model.chat().input, QUESTION);
    // The draft and source remain recoverable for a fresh preview.
    model.chat().remote_model_selected = true;
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    assert!(model.chat_remote_review().is_some());
}
#[test]
fn a_reviewed_remote_whole_docx_container_sends_complete_extracted_text_once() {
    let wire = ReviewedWire::start(Duration::ZERO);
    let (mut model, _calls, root) = routed_model(false, 50_000_000);
    let catalogue = &mut model.settings.agent.model_catalog;
    catalogue.connections[0].base_url.clone_from(&wire.url);
    catalogue.models[0].context_tokens = Some(1_048_576);
    catalogue.models[0].provider_context_tokens = Some(1_048_576);
    catalogue.models[0].max_output_tokens = Some(512);
    let mut sections: Vec<(String, String)> = (1..=20)
        .map(|number| {
            (
                format!("Heading {number}"),
                format!("SECTION-{number} {}-END-{number}", "detail ".repeat(400)),
            )
        })
        .collect();
    sections[0].1 = format!("DOCX-BEGIN {}\n{}", sections[0].1, "alpha ".repeat(200));
    sections[19].1 = format!("{}\nDOCX-END-20", sections[19].1);
    let borrowed: Vec<(&str, &str)> = sections
        .iter()
        .map(|(heading, body)| (heading.as_str(), body.as_str()))
        .collect();
    let bytes = crate::model::toolchat::synthetic_docx_sections(&borrowed);
    let path = root.path().join("whole-sections.docx");
    std::fs::write(&path, &bytes).unwrap();
    assert!(bytes.len() < 100_000, "container bytes are compressed");
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let opened =
        rc_viewer::Document::open(&path, rc_viewer::DocumentFormat::Docx, &cancel).unwrap();
    let extracted = opened
        .text_bytes()
        .expect("docx reports extracted text volume");
    assert!(
        extracted > bytes.len() as u64,
        "the extracted text ({extracted}) must exceed the compressed container ({})",
        bytes.len()
    );
    marked_panel(&mut model, root.path(), &[]);
    model.left.selection.toggle("whole-sections.docx");
    assert_eq!(model.analyze_original(), CommandOutcome::Ok);
    model.chat().input = QUESTION.into();
    model.chat().remote_model_selected = true;
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    let review = model.chat_remote_review().expect("document review");
    assert!(review.contains("whole-sections.docx"), "{review}");
    assert!(
        review.contains(&format!("{extracted} bytes")),
        "the review reports extracted volume, not container bytes: {review}"
    );
    assert_eq!(wire.count(), 0);
    assert_eq!(model.chat_confirm_remote_review(), CommandOutcome::Ok);
    settle(&mut model);
    let requests = wire.requests.lock().unwrap().clone();
    let inference: Vec<&String> = requests
        .iter()
        .filter(|(start, _)| start.starts_with("POST /api/chat "))
        .map(|(_, body)| body)
        .collect();
    assert_eq!(
        inference.len(),
        1,
        "complete fitting document is one request"
    );
    let body = inference[0];
    for marker in [
        "DOCX-BEGIN",
        "SECTION-1 ",
        "SECTION-10 ",
        "SECTION-20 ",
        "DOCX-END-20",
        "--- section 1: Heading 1 ---",
        "--- section 20: Heading 20 ---",
    ] {
        assert!(body.contains(marker), "missing {marker} in body");
    }
    assert!(!body.contains("This request covers part of"));
    let coverage = model.chat_analysis_coverage().unwrap();
    assert!(coverage.complete, "{coverage:?}");
    assert_eq!((coverage.covered_units, coverage.total_units), (20, 20));
}
/// P1.3/P1.4: an escaping-heavy reviewed range is shrunk locally to the exact wire
/// limit; no oversized candidate is ever sent as a provider probe and coverage still
/// completes in several safe requests.
#[test]
fn remote_ranges_shrink_locally_for_json_expansion_without_provider_probe_requests() {
    let wire = ReviewedWire::start(Duration::ZERO);
    let (mut model, _, root) = routed_model(false, 200_000);
    let catalogue = &mut model.settings.agent.model_catalog;
    catalogue.connections[0].base_url.clone_from(&wire.url);
    catalogue.models[0].context_tokens = Some(65_536);
    let body = format!("{}\nJSON-EXPANSION-TAIL", "\\\\".repeat(70_000));
    marked_panel(&mut model, root.path(), &[("controls.txt", &body)]);
    assert_eq!(model.process_with_agent(), CommandOutcome::Ok);
    model.chat().input = QUESTION.into();
    model.chat().remote_model_selected = true;
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    assert!(model.chat_remote_review().is_some());
    assert_eq!(model.chat_confirm_remote_review(), CommandOutcome::Ok);
    settle(&mut model);
    for _ in 0..64 {
        if model.chat_analysis_coverage().is_some_and(|c| c.complete) {
            break;
        }
        let outcome = model.chat_continue_original();
        if outcome != CommandOutcome::Ok {
            break;
        }
        settle(&mut model);
        if model.chat_remote_review().is_some() {
            assert_eq!(model.chat_confirm_remote_review(), CommandOutcome::Ok);
            settle(&mut model);
        }
    }
    let coverage = model.chat_analysis_coverage().expect("coverage");
    assert!(
        coverage.complete,
        "{coverage:?} last_error={:?} wire={} review={:?}",
        model.last_error,
        wire.count(),
        model.chat_remote_review()
    );
    assert_eq!(coverage.covered_bytes, body.len() as u64);
    let requests = wire.bodies();
    assert!(
        requests.len() > 1,
        "the oversized source needs several ranges"
    );
    assert!(
        requests.iter().all(|body| body.len() <= 64 * 1024),
        "every actual request must obey the approved limit: {:?}",
        requests.iter().map(String::len).collect::<Vec<_>>()
    );
    assert!(
        requests
            .iter()
            .any(|body| body.contains("JSON-EXPANSION-TAIL")),
        "tail was never covered"
    );
    assert!(model.chat_analysis_coverage().unwrap().complete);
}
