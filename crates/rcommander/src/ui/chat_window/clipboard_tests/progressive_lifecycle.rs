use super::*;
use rc_core::{
    model_catalog::{Capability, ModelCatalog, ModelProfile, RoutingPreference, TokenQuota},
    providers::{ProviderConnection, ResolvedModel},
};
use rc_runtime::workspace_synthesis::SynthesisStages;
use std::sync::atomic::{AtomicBool, Ordering};

const FACTS: [&str; 3] = ["NORTH-ALDER", "MIDDLE-CEDAR", "SOUTH-ELM"];
const OBJECTIVE: &str = "Connect the records from the beginning, middle, and end.";
const FINAL_ANSWER: &str = "Consolidated records: NORTH-ALDER MIDDLE-CEDAR SOUTH-ELM";

struct LifecycleBackend {
    requests: Mutex<Vec<(String, ChatRequest)>>,
    fail_next_stage: AtomicBool,
}

fn is_reading(request: &ChatRequest) -> bool {
    request.messages[0]
        .content
        .contains("A range boundary is artificial")
}

impl rc_runtime::Backend for LifecycleBackend {
    fn has_local_weights(&self, resolved: &ResolvedModel) -> bool {
        resolved.connection_id == "reader"
    }

    fn chat(&self, resolved: &ResolvedModel, request: &ChatRequest) -> Result<ChatReply, LlmError> {
        self.requests
            .lock()
            .unwrap()
            .push((resolved.connection_id.clone(), request.clone()));
        if !is_reading(request) && self.fail_next_stage.swap(false, Ordering::SeqCst) {
            return Err(LlmError::new("synthetic synthesis provider failure"));
        }
        let payload = &request.messages.last().unwrap().content;
        let facts = FACTS
            .into_iter()
            .filter(|fact| payload.contains(fact))
            .collect::<Vec<_>>()
            .join(" ");
        let content = if is_reading(request) {
            format!("Range evidence: {facts}\n{}", "observation ".repeat(30))
        } else if request.messages[0]
            .content
            .contains(SynthesisStages::ANSWER.final_stage)
        {
            format!("Consolidated records: {facts}")
        } else {
            format!("Reduction: {facts}")
        };
        Ok(ChatReply {
            content,
            model: request.model.clone(),
            done_reason: Some("stop".into()),
            prompt_tokens: Some(50),
            answer_tokens: Some(30),
            tool_calls: Vec::new(),
            reasoning: None,
        })
    }
}

fn lifecycle_fixture(
    embedded: bool,
) -> (
    Harness<'static, (Model, ChatUi)>,
    Arc<LifecycleBackend>,
    u64,
) {
    let (mut harness, _) = fixture("en", embedded, vec![]);
    let backend = Arc::new(LifecycleBackend {
        requests: Mutex::default(),
        fail_next_stage: AtomicBool::default(),
    });
    let model = &mut harness.state_mut().0;
    original(model);
    let path = model.analysis_original_path().unwrap().to_path_buf();
    let rows = "record\n".repeat(2_000);
    let source = format!("{}\n{rows}{}\n{rows}{}\n", FACTS[0], FACTS[1], FACTS[2]);
    std::fs::write(path, &source).unwrap();
    model.settings.agent.model_catalog = ModelCatalog {
        connections: vec![
            ProviderConnection::new("other", "https://unrelated.invalid"),
            ProviderConnection::new("reader", "http://127.0.0.1:11434"),
        ],
        models: ["other", "reader"]
            .map(|connection| ModelProfile {
                id: connection.into(),
                model_id: "fixture:1b".into(),
                connection_id: connection.into(),
                enabled: true,
                context_tokens: Some(4096),
                max_output_tokens: Some(1024),
                capabilities: [Capability::Text].into_iter().collect(),
                quota_ids: vec!["analysis".into()],
                ..ModelProfile::default()
            })
            .into(),
        quotas: vec![TokenQuota {
            id: "analysis".into(),
            tokens: 100_000,
            period: rc_core::model_catalog::QuotaPeriod::Hour,
            window: rc_core::model_catalog::QuotaWindow::Rolling,
        }],
        routes: vec![RoutingPreference {
            task: "chat".into(),
            model_ids: vec!["reader".into(), "other".into()],
            ..RoutingPreference::default()
        }],
    };
    model.ai_backend = Some(backend.clone());
    model.chat().input = OBJECTIVE.into();
    (harness, backend, source.len() as u64)
}

fn start_reading(harness: &mut Harness<'_, (Model, ChatUi)>, embedded: bool) {
    let model = &mut harness.state_mut().0;
    assert_eq!(
        model.chat_send_from(embedded.then_some(crate::Side::Right)),
        crate::model::CommandOutcome::Ok,
        "{:?}",
        model.last_error
    );
    assert!(model.chat_is_running(), "{}", model.status);
    settle(harness);
}

fn finish_reading(harness: &mut Harness<'_, (Model, ChatUi)>) {
    for _ in 0..8 {
        if !harness.state().0.chat_can_continue_analysis() {
            break;
        }
        click(harness, "workspace.read_continue");
        settle(harness);
    }
    assert!(!harness.state().0.chat_can_continue_analysis());
}

#[test]
fn settled_original_analysis_consolidates_through_routed_chat_and_copies_one_answer() {
    for embedded in [false, true] {
        let (mut harness, backend, total) = lifecycle_fixture(embedded);
        start_reading(&mut harness, embedded);
        let model = &harness.state().0;
        let (_, covered, _) = model
            .chat_original_progress()
            .unwrap_or_else(|| panic!("reading did not start: {:?}", model.last_error));
        assert!(covered > 0 && covered < total);
        let prefix = model.chat_analysis_evidence(0).to_vec();
        assert_eq!(prefix.len(), rc_runtime::original_analysis::RANGES_PER_PASS);
        {
            let recorded = backend.requests.lock().unwrap();
            assert_eq!(recorded.len(), prefix.len());
            assert!(recorded.iter().all(|(_, request)| is_reading(request)));
            assert!(
                recorded[0]
                    .1
                    .messages
                    .iter()
                    .any(|message| message.content.contains(OBJECTIVE))
            );
        }

        finish_reading(&mut harness);

        let model = &harness.state().0;
        assert_eq!(model.chat_original_progress().unwrap().1, total);
        let evidence = model.chat_analysis_evidence(0);
        assert!(evidence.starts_with(&prefix));
        let end = evidence.iter().fold(0, |offset, finding| {
            assert_eq!(offset, finding.span.start);
            assert!(finding.span.end > offset && !finding.report.is_empty());
            assert_eq!(finding.model, "fixture:1b");
            finding.span.end
        });
        assert_eq!(end, total);
        assert!(model.chat_session.lines.iter().any(|line| {
            line.speaker == Speaker::Model && !line.streaming && line.text == FINAL_ANSWER
        }));
        assert_eq!(
            model.chat_session.response_fragments().collect::<Vec<_>>(),
            [FINAL_ANSWER]
        );
        assert!(model.chat_session.analysis_provisional().is_none());

        let recorded = backend.requests.lock().unwrap();
        let reading = recorded
            .iter()
            .take_while(|(_, request)| is_reading(request))
            .count();
        assert_eq!(reading, evidence.len());
        let synthesis = &recorded[reading..];
        assert!(
            !synthesis.is_empty(),
            "settled reading must trigger synthesis"
        );
        assert!(
            synthesis.iter().all(|(_, request)| request
                .messages
                .last()
                .unwrap()
                .content
                .contains(OBJECTIVE))
        );
        assert!(
            synthesis
                .iter()
                .filter(|(_, request)| request.messages[0]
                    .content
                    .contains(SynthesisStages::ANSWER.file))
                .count()
                > 1
        );
        let final_request = &synthesis.last().unwrap().1;
        assert!(
            final_request.messages[0]
                .content
                .contains(SynthesisStages::ANSWER.final_stage)
        );
        assert!(FACTS.iter().all(|fact| {
            final_request
                .messages
                .last()
                .unwrap()
                .content
                .contains(fact)
        }));
        assert!(
            recorded
                .iter()
                .all(|(connection, request)| connection == "reader" && request.tools.is_empty())
        );

        let ledger = rc_core::quota::QuotaLedger::load_in(
            model.config_dir(),
            &model.settings.agent.model_catalog,
        )
        .unwrap();
        let charges = ledger.charges("analysis");
        assert_eq!(charges.len(), recorded.len());
        assert!(charges.iter().all(|charge| charge.tokens == 80));
        let ids = charges
            .iter()
            .map(|charge| charge.reservation.as_ref().unwrap())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(ids.len(), recorded.len());
        assert!(ledger.outstanding().is_empty());
        drop(recorded);

        click(&mut harness, "ai.chat.clipboard.copy_response");
        assert_eq!(copies(&harness), [FINAL_ANSWER]);
    }
}

#[test]
fn failed_automatic_synthesis_leaves_confirmed_findings_copyable_on_both_surfaces() {
    for embedded in [false, true] {
        let (mut harness, backend, total) = lifecycle_fixture(embedded);
        harness
            .state_mut()
            .0
            .chat()
            .push(Speaker::Model, "older unrelated answer");
        backend.fail_next_stage.store(true, Ordering::SeqCst);
        start_reading(&mut harness, embedded);
        finish_reading(&mut harness);
        let model = &harness.state().0;
        assert_eq!(model.chat_original_progress().unwrap().1, total);
        assert!(model.chat_session.response_is_incomplete());
        assert!(model.chat_session.analysis_provisional().is_none());
        assert!(
            model
                .last_error
                .as_ref()
                .unwrap()
                .contains("synthetic synthesis provider failure")
        );
        let findings = model.chat_analysis_evidence(0);
        let expected = findings
            .iter()
            .map(|finding| finding.report.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        assert!(!expected.is_empty());
        assert_eq!(
            backend
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, req)| !is_reading(req))
                .count(),
            1
        );
        click(&mut harness, "ai.chat.clipboard.copy_incomplete");
        assert_eq!(copies(&harness), [expected]);
    }
}

fn copied_response(harness: &mut Harness<'_, (Model, ChatUi)>, incomplete: bool) -> String {
    let key = if incomplete {
        "ai.chat.clipboard.copy_incomplete"
    } else {
        "ai.chat.clipboard.copy_response"
    };
    click(harness, key);
    let output = copies(harness);
    assert_eq!(output.len(), 1);
    output[0].to_owned()
}

#[test]
fn partial_answer_uses_the_confirmed_prefix_and_reading_can_resume() {
    for embedded in [false, true] {
        let (mut harness, backend, total) = lifecycle_fixture(embedded);
        start_reading(&mut harness, embedded);
        let model = &harness.state().0;
        let covered = model.chat_original_progress().unwrap().1;
        let prefix = model.chat_analysis_evidence(0).to_vec();
        let before = backend.requests.lock().unwrap().len();

        click(&mut harness, "workspace.synthesis.summarize");
        settle(&mut harness);
        let model = &harness.state().0;
        assert_eq!(model.chat_original_progress().unwrap().1, covered);
        assert!(covered < total);
        assert_eq!(model.chat_analysis_evidence(0), prefix);
        {
            let recorded = backend.requests.lock().unwrap();
            assert!(recorded.len() > before);
            assert!(
                recorded[before..]
                    .iter()
                    .all(|(_, request)| !is_reading(request))
            );
        }
        let partial = copied_response(&mut harness, true);
        assert!(partial.contains(&format!("{covered} of {total}")));
        assert!(partial.contains("Consolidated records: NORTH-ALDER"));
        assert!(!partial.contains("SOUTH-ELM"));

        finish_reading(&mut harness);
        let model = &harness.state().0;
        assert_eq!(model.chat_original_progress().unwrap().1, total);
        assert!(model.chat_analysis_evidence(0).starts_with(&prefix));
        assert!(
            model
                .chat_session
                .lines
                .iter()
                .any(|line| line.text == partial)
        );
        assert_eq!(copied_response(&mut harness, false), FINAL_ANSWER);
    }
}

#[test]
fn ending_a_paused_analysis_keeps_coverage_and_disables_further_work() {
    let (mut harness, backend, total) = lifecycle_fixture(true);
    start_reading(&mut harness, true);
    let covered = harness.state().0.chat_original_progress().unwrap().1;
    assert!(covered > 0 && covered < total);
    let before = backend.requests.lock().unwrap().len();
    let control = harness.state().0.t("workspace.synthesis.end");
    harness.get_by_label(&control).focus();
    harness.step();
    harness.key_press(egui::Key::Space);
    harness.step();
    settle(&mut harness);

    let model = &harness.state().0;
    assert!(!model.chat_can_continue_analysis());
    assert_eq!(model.chat_original_progress().unwrap().1, covered);
    assert_eq!(backend.requests.lock().unwrap().len(), before);
    assert!(copied_response(&mut harness, true).contains("NORTH-ALDER"));
}

#[test]
fn retry_uses_evidence_without_reading_and_rejects_changed_sources() {
    for changed in [false, true] {
        let (mut harness, backend, total) = lifecycle_fixture(true);
        backend.fail_next_stage.store(true, Ordering::SeqCst);
        start_reading(&mut harness, true);
        finish_reading(&mut harness);
        let model = &harness.state().0;
        assert_eq!(model.chat_original_progress().unwrap().1, total);
        assert!(model.chat_session.response_is_incomplete());
        let before = backend.requests.lock().unwrap().len();
        if changed {
            let path = model.analysis_original_path().unwrap();
            std::fs::write(path, "a changed source").unwrap();
        }

        click(&mut harness, "workspace.synthesis.retry");
        settle(&mut harness);
        let model = &harness.state().0;
        let recorded = backend.requests.lock().unwrap();
        if changed {
            assert_eq!(recorded.len(), before);
            assert_eq!(model.chat_original_progress().unwrap().1, 0);
            assert!(model.chat_analysis_evidence(0).is_empty());
            assert!(model.chat_session.response_fragments().next().is_none());
        } else {
            assert!(recorded.len() > before);
            assert!(
                recorded[before..]
                    .iter()
                    .all(|(_, request)| !is_reading(request))
            );
            assert_eq!(model.chat_original_progress().unwrap().1, total);
        }
        drop(recorded);
        if !changed {
            assert_eq!(copied_response(&mut harness, false), FINAL_ANSWER);
        }
    }
}
