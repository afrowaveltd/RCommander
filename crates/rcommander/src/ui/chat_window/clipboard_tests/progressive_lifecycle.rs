use super::*;
use rc_core::{
    model_catalog::{Capability, ModelCatalog, ModelProfile, RoutingPreference, TokenQuota},
    providers::{ProviderConnection, ResolvedModel},
};
use rc_runtime::workspace_synthesis::SynthesisStages;
use std::sync::mpsc::{self, Receiver, Sender};

const FACTS: [&str; 3] = ["NORTH-ALDER", "MIDDLE-CEDAR", "SOUTH-ELM"];
const OBJECTIVE: &str = "Connect the records from the beginning, middle, and end.";
const FINAL_ANSWER: &str = "Consolidated records: NORTH-ALDER MIDDLE-CEDAR SOUTH-ELM";

struct LifecycleBackend {
    requests: Mutex<Vec<(String, ChatRequest)>>,
    stage_failure: Mutex<Option<LlmError>>,
    stage_gate: Mutex<Option<StageGate>>,
}

struct StageGate {
    entered: Sender<()>,
    resume: Receiver<()>,
}

fn is_reading(request: &ChatRequest) -> bool {
    let system = &request.messages[0].content;
    system.contains("A range boundary is artificial")
        || system.contains("complete authorized source in one message")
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
        if !is_reading(request) {
            if let Some(error) = self.stage_failure.lock().unwrap().take() {
                return Err(error);
            }
            let gate = self.stage_gate.lock().unwrap().take();
            if let Some(gate) = gate {
                gate.entered.send(()).unwrap();
                gate.resume.recv().unwrap();
            }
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
        stage_failure: Mutex::default(),
        stage_gate: Mutex::default(),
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
        let covered = model
            .chat_original_progress()
            .unwrap_or_else(|| panic!("reading did not start: {:?}", model.last_error))
            .processed;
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
        assert_eq!(model.chat_original_progress().unwrap().processed, total);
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
        *backend.stage_failure.lock().unwrap() =
            Some(LlmError::new("synthetic synthesis provider failure"));
        start_reading(&mut harness, embedded);
        finish_reading(&mut harness);
        let model = &harness.state().0;
        assert_eq!(model.chat_original_progress().unwrap().processed, total);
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
        let covered = model.chat_original_progress().unwrap().processed;
        let prefix = model.chat_analysis_evidence(0).to_vec();
        let before = backend.requests.lock().unwrap().len();

        harness.state_mut().0.chat().input = "Keep this next question".into();
        click(&mut harness, "workspace.synthesis.summarize");
        settle(&mut harness);
        let model = &harness.state().0;
        assert_eq!(model.chat_original_progress().unwrap().processed, covered);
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
        assert_eq!(model.chat_original_progress().unwrap().processed, total);
        assert!(model.chat_analysis_evidence(0).starts_with(&prefix));
        assert!(
            model
                .chat_session
                .lines
                .iter()
                .any(|line| line.text == partial)
        );
        assert_eq!(model.chat_session.input, "Keep this next question");
        assert_eq!(copied_response(&mut harness, false), FINAL_ANSWER);
    }
}

#[test]
fn ending_a_paused_analysis_keeps_coverage_and_disables_further_work() {
    let (mut harness, backend, total) = lifecycle_fixture(true);
    start_reading(&mut harness, true);
    let covered = harness
        .state()
        .0
        .chat_original_progress()
        .unwrap()
        .processed;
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
    assert_eq!(model.chat_original_progress().unwrap().processed, covered);
    assert_eq!(backend.requests.lock().unwrap().len(), before);
    assert!(copied_response(&mut harness, true).contains("NORTH-ALDER"));
}

#[test]
fn retry_uses_evidence_without_reading_and_rejects_changed_sources() {
    for changed in [false, true] {
        let (mut harness, backend, total) = lifecycle_fixture(true);
        *backend.stage_failure.lock().unwrap() =
            Some(LlmError::new("synthetic synthesis provider failure"));
        start_reading(&mut harness, true);
        finish_reading(&mut harness);
        let model = &harness.state().0;
        assert_eq!(model.chat_original_progress().unwrap().processed, total);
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
            assert_eq!(model.chat_original_progress().unwrap().processed, 0);
            assert!(model.chat_analysis_evidence(0).is_empty());
            assert!(model.chat_session.response_fragments().next().is_none());
        } else {
            assert!(recorded.len() > before);
            assert!(
                recorded[before..]
                    .iter()
                    .all(|(_, request)| !is_reading(request))
            );
            assert_eq!(model.chat_original_progress().unwrap().processed, total);
        }
        drop(recorded);
        if !changed {
            assert_eq!(copied_response(&mut harness, false), FINAL_ANSWER);
        }
    }
}

#[test]
fn a_single_confirmed_report_over_the_only_source_is_already_the_answer() {
    let (mut harness, backend, _) = lifecycle_fixture(true);
    let path = harness.state().0.analysis_original_path().unwrap();
    std::fs::write(path, "NORTH-ALDER\n").unwrap();
    start_reading(&mut harness, true);
    let model = &harness.state().0;
    let [finding] = model.chat_analysis_evidence(0) else {
        panic!("one accepted finding");
    };
    let report = finding.report.clone();
    let recorded = backend.requests.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    assert!(is_reading(&recorded[0].1));
    drop(recorded);
    assert_eq!(copied_response(&mut harness, false), report);
}

#[test]
fn a_synthesis_connection_failure_waits_for_explicit_retry() {
    let (mut harness, backend, _) = lifecycle_fixture(true);
    start_reading(&mut harness, true);
    let before = backend.requests.lock().unwrap().len();
    *backend.stage_failure.lock().unwrap() = Some(LlmError {
        message: "synthetic connection failure".into(),
        notice: None,
        transport: Some(rc_llm::http::HttpErrorKind::Connection),
    });
    click(&mut harness, "workspace.synthesis.summarize");
    settle(&mut harness);

    let model = &harness.state().0;
    assert!(model.chat_recovery().is_none());
    assert!(model.service_job.is_none());
    assert!(model.chat_can_retry_analysis_synthesis());
    assert_eq!(backend.requests.lock().unwrap().len(), before + 1);
    assert!(copied_response(&mut harness, true).contains("NORTH-ALDER"));
}

#[test]
fn cancelled_or_changed_evidence_stops_the_running_synthesis() {
    for cancel in [true, false] {
        let (mut harness, backend, _) = lifecycle_fixture(true);
        start_reading(&mut harness, true);
        let before = backend.requests.lock().unwrap().len();
        let coverage = harness
            .state()
            .0
            .chat_original_progress()
            .unwrap()
            .processed;
        let (entered, wait) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        *backend.stage_gate.lock().unwrap() = Some(StageGate { entered, resume });
        click(&mut harness, "workspace.synthesis.summarize");
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
        harness.step();
        assert!(harness.state().0.chat_analysis_synthesising());

        let model = &mut harness.state_mut().0;
        if cancel {
            assert_eq!(model.chat_stop(), crate::model::CommandOutcome::Ok);
            assert_eq!(model.chat_end_analysis(), crate::model::CommandOutcome::Ok);
        } else {
            std::fs::write(model.analysis_original_path().unwrap(), "source replaced").unwrap();
        }
        release.send(()).unwrap();
        settle(&mut harness);
        let model = &harness.state().0;
        // A stopped UI job drops its receiver immediately. Let the independent
        // dispatch settle the already sent request before checking the call count.
        // The dispatcher is a separate worker; the full parallel suite can starve it
        // for long stretches, so the bound is generous but still finite.
        // Generation itself is bounded above; this only waits for a settlement that has
        // already happened on the worker, so a short bound is honest and fails loudly.
        let deadline = Instant::now() + Duration::from_secs(30);
        let started = Instant::now();
        let mut reported = false;
        loop {
            let ledger = rc_core::quota::QuotaLedger::load_in(
                model.config_dir(),
                &model.settings.agent.model_catalog,
            )
            .unwrap();
            let outstanding = ledger.outstanding();
            if outstanding.is_empty() {
                assert_eq!(ledger.charges("analysis").len(), before + 1);
                break;
            }
            if !reported && started.elapsed() > Duration::from_secs(5) {
                reported = true;
                let memory = model.quota_ledger.as_ref().map(|shared| {
                    let guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                    (
                        guard.outstanding().len(),
                        guard.is_dirty(),
                        guard.charges("analysis").len(),
                    )
                });
                eprintln!(
                    "branch_cleanup={:?}; outstanding after {:?}: {:?}; running={}; calls={}; disk_charges={}; memory={:?}; receipt={:?}",
                    cancel,
                    started.elapsed(),
                    outstanding,
                    model.chat_is_running(),
                    backend.requests.lock().unwrap().len(),
                    ledger.charges("analysis").len(),
                    memory,
                    model
                        .chat_session
                        .last_receipt
                        .as_ref()
                        .map(|r| (r.charged, r.save_error.clone()))
                );
            }
            assert!(
                Instant::now() < deadline,
                "outstanding reservations before timeout: {outstanding:?}; running={}; calls={}",
                model.chat_is_running(),
                backend.requests.lock().unwrap().len()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(backend.requests.lock().unwrap().len(), before + 1);
        assert!(
            model
                .chat_session
                .lines
                .iter()
                .all(|line| !line.text.contains("Consolidated records:"))
        );
        if cancel {
            assert_eq!(model.chat_original_progress().unwrap().processed, coverage);
            assert!(!model.chat_can_continue_analysis());
            assert!(copied_response(&mut harness, true).contains("NORTH-ALDER"));
        } else {
            assert!(model.chat_analysis_evidence(0).is_empty());
            assert_eq!(model.chat_session.response_fragments().count(), 0);
        }
    }
}
