use super::super::{ChatLine, Speaker};
use super::*;
use crate::model::CommandOutcome;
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
    assert!(coverage.complete, "{coverage:?}");
    assert_eq!(coverage.covered_bytes, body.len() as u64);
    let requests = wire.bodies();
    assert!(requests.len() > 1);
    assert!(requests.last().unwrap().contains("APPROVED WORKSPACE TAIL"));
    assert!(requests.iter().all(|body| body.len() <= 64 * 1024));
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
