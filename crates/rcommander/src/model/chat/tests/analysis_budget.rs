//! What an analysis request was actually allowed to spend, and what stopped it.
//!
//! The owner reported a real failure: a capable model read a 12,342-byte Czech transcript in two
//! ranges, understood the split, and then could not consolidate the findings. The application said
//! *Synthesis stopped with the provider reason length* — a true sentence that named neither the
//! stage that stopped nor the limit that stopped it. These tests pin the diagnosis in place: the
//! budget a request was assembled within is known before it is sent, the failure names the stage,
//! and the numbers in the message are the ones the request used.
//!
//! They are deliberately not tests of inference quality. A recording backend cannot show that a
//! larger allowance produces a better answer; it can show exactly what the application asked for
//! and exactly what it reported afterwards.

use super::*;
use crate::model::chat::Speaker;
use rc_llm::{GenerationMetrics, StreamEvent};
use rc_runtime::original_analysis::AnalysisCheckpoint;
use rc_runtime::workspace_synthesis::SynthesisStages;

/// The owner's own transcript size, in bytes.
const TRANSCRIPT_BYTES: usize = 12_342;

/// The source the owner analysed, reconstructed at the same size and language.
fn transcript() -> String {
    let line =
        "Uživatel: jak funguje pole a ukazatel v jazyce C?\nAsistent: pole je souvislý blok.\n";
    let mut text = String::new();
    while text.len() + line.len() <= TRANSCRIPT_BYTES {
        text.push_str(line);
    }
    text.push_str(&" ".repeat(TRANSCRIPT_BYTES - text.len()));
    text
}

/// One recorded request: its output allowance, the provider reason returned and its prompt.
type RecordedCall = (Option<u64>, &'static str, String);

/// Every recorded request, shared with the test that asserts on them.
type CallLog = Arc<Mutex<Vec<RecordedCall>>>;

/// A backend that answers every range completely and reports the provider's `length` finish on one
/// named consolidation stage, which is the failure the owner observed.
struct StageLimitedBackend {
    /// Every request as `(output allowance, provider reason returned, joined prompt)`.
    calls: CallLog,
    /// A phrase present only in the stage instruction that must fail.
    limit_stage: &'static str,
}

impl std::fmt::Debug for StageLimitedBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StageLimitedBackend")
    }
}

impl rc_runtime::Backend for StageLimitedBackend {
    fn has_local_weights(&self, _resolved: &rc_core::providers::ResolvedModel) -> bool {
        true
    }

    fn chat(
        &self,
        resolved: &rc_core::providers::ResolvedModel,
        request: &ChatRequest,
    ) -> Result<ChatReply, LlmError> {
        let mut sink = |_event: StreamEvent<'_>| {};
        self.chat_stream(
            resolved,
            request,
            &rc_llm::StreamControl::default(),
            &mut sink,
        )
    }

    fn chat_stream(
        &self,
        _resolved: &rc_core::providers::ResolvedModel,
        request: &ChatRequest,
        control: &rc_llm::StreamControl,
        on_event: &mut dyn FnMut(StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        assert!(!control.is_cancelled(), "a cancelled request must not run");
        let joined = request
            .messages
            .iter()
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let limited = joined.contains(self.limit_stage);
        let (content, reason) = if limited {
            ("A partial consolidation that stops mid-answer.", "length")
        } else {
            (
                "Range findings: the array is a contiguous block and the pointer walks it.",
                "stop",
            )
        };
        self.calls
            .lock()
            .unwrap()
            .push((request.max_output_tokens, reason, joined));
        on_event(StreamEvent::Text(content));
        // A provider that counts its reasoning inside the same allowance is the case the owner's
        // failure could not distinguish, so the fixture reports one.
        if limited {
            on_event(StreamEvent::Metrics(GenerationMetrics {
                reasoning_tokens: Some(400),
                ..GenerationMetrics::default()
            }));
        }
        Ok(ChatReply {
            content: content.into(),
            model: request.model.clone(),
            done_reason: Some(reason.into()),
            prompt_tokens: Some(300),
            answer_tokens: if limited {
                request.max_output_tokens
            } else {
                Some(40)
            },
            tool_calls: Vec::new(),
            reasoning: None,
        })
    }
}

/// A capable model: 32K of window, no provider-stated generation ceiling.
fn capable_model() -> (Model, CallLog, tempfile::TempDir) {
    let (model, _calls, dir) = routed_model_with(true, 400_000, Some(32_768), None);
    let calls = Arc::new(Mutex::new(Vec::new()));
    (model, calls, dir)
}

/// A small-window model: 8K, so the same transcript needs several ranges and a real consolidation.
fn small_window_model() -> (Model, CallLog, tempfile::TempDir) {
    let (model, _calls, dir) = routed_model_with(true, 400_000, Some(8_192), None);
    let calls = Arc::new(Mutex::new(Vec::new()));
    (model, calls, dir)
}

/// Read the transcript and let the consolidation run to whatever end the fixture gives it.
fn analyse_transcript(
    mut model: Model,
    calls: CallLog,
    dir: &tempfile::TempDir,
    limit_stage: &'static str,
    objective: &str,
) -> Model {
    model.ai_backend = Some(Arc::new(StageLimitedBackend { calls, limit_stage }));
    marked_panel(&mut model, dir.path(), &[("transcript.txt", &transcript())]);
    assert_eq!(model.analyze_original(), CommandOutcome::Ok);
    model.chat().input = objective.into();
    assert_eq!(model.chat_send_from(Some(Side::Right)), CommandOutcome::Ok);
    settle(&mut model);
    model
}

/// Every system note the transcript holds, which is where a failure is recorded.
fn system_notes(model: &Model) -> Vec<String> {
    model
        .chat_session
        .lines
        .iter()
        .filter(|line| line.speaker == Speaker::System)
        .map(|line| line.text.clone())
        .collect()
}

#[test]
fn the_turn_reports_the_budget_it_actually_assembles_requests_with() {
    let (model, calls, dir) = capable_model();
    let model = analyse_transcript(
        model,
        calls,
        &dir,
        "this stage is never requested",
        "Explain the transcript",
    );
    let budget = model
        .chat_analysis_budget()
        .expect("the turn reported its budget");
    // A 32K model is analysed in its own 32K window, and every reader allowance scaled with it.
    assert_eq!(budget.context, 32_768);
    assert_eq!(budget.range_bytes, 16 * 1024);
    assert_eq!(budget.overlap_bytes, 1_024);
    assert_eq!(budget.continuity_bytes, 4 * 1024);
    assert_eq!(budget.range_output, 2_048);
    assert_eq!(budget.report_bytes, 2_048 * 3 * 4);
    // PA.3 has not raised the synthesis allowances yet, so they stay where the diagnosis found them.
    assert_eq!(budget.intermediate_output, 768);
    assert_eq!(budget.final_output, 4_096);
    // The provider stated no ceiling; the application's own analysis ceiling does.
    assert_eq!(budget.provider_output_cap, None);
    assert_eq!(budget.output_cap, MAX_RETRY_OUTPUT);

    // The whole 12,342-byte source fits one range at this budget: this is the fragmentation the
    // owner objected to, gone for a model that has the room.
    let input = AnalysisCheckpoint::default()
        .prepare(
            rc_runtime::original_analysis::SourceRef::single("transcript.txt"),
            "instructions",
            "objective",
            TRANSCRIPT_BYTES as u64,
            &budget,
            budget.range_output,
        )
        .expect("a 32K window prepares a range");
    assert_eq!(input.maximum_bytes, 16 * 1024);
    assert!(
        input.maximum_bytes >= TRANSCRIPT_BYTES,
        "one range carries the whole transcript: {}",
        input.maximum_bytes
    );
}

#[test]
fn a_capable_window_reads_the_whole_transcript_in_one_request_and_consolidates_nothing() {
    let (model, calls, dir) = capable_model();
    let model = analyse_transcript(
        model,
        calls.clone(),
        &dir,
        SynthesisStages::ANSWER.final_stage,
        "Explain the transcript",
    );
    // One range request, no consolidation stages: a single report about one source is already an
    // answer, and re-summarizing it would only lose detail the owner asked for.
    let requests = calls.lock().unwrap();
    assert_eq!(
        requests.len(),
        1,
        "one range should carry this source: {:?}",
        requests
            .iter()
            .map(|(_, _, prompt)| prompt.chars().take(60).collect::<String>())
            .collect::<Vec<_>>()
    );
    drop(requests);
    let sources = model.chat_analysis_sources();
    assert_eq!(sources[0].total, TRANSCRIPT_BYTES as u64);
    assert_eq!(sources[0].covered, TRANSCRIPT_BYTES as u64);
    assert!(
        model
            .chat_analysis_coverage()
            .is_some_and(|coverage| coverage.complete)
    );
}

#[test]
fn a_length_finish_names_the_stage_and_the_limit_that_stopped_it() {
    let (model, calls, dir) = small_window_model();
    let model = analyse_transcript(
        model,
        calls.clone(),
        &dir,
        SynthesisStages::ANSWER.final_stage,
        "Explain the transcript",
    );

    // The reading itself succeeded over the whole source: two ranges, both committed.
    let sources = model.chat_analysis_sources();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].total, TRANSCRIPT_BYTES as u64);
    assert_eq!(sources[0].covered, TRANSCRIPT_BYTES as u64);

    // The final consolidation was the stage that failed, and it asked for the artificial 4,096.
    let requests = calls.lock().unwrap();
    let visited = requests
        .iter()
        .filter(|(_, _, prompt)| prompt.contains("Uživatel"))
        .count();
    assert!(
        visited >= 2,
        "an 8K window reads this source in several ranges: {visited}"
    );
    let (allowance, reason, _) = requests
        .iter()
        .find(|(_, _, prompt)| prompt.contains(SynthesisStages::ANSWER.final_stage))
        .expect("the final consolidation was requested");
    assert_eq!(
        *allowance,
        Some(2_048),
        "the final allowance of an 8K window at this stage of PA"
    );
    assert_eq!(*reason, "length");
    drop(requests);

    // The owner-facing message names the stage, the reason and the numbers behind both.
    let notes = system_notes(&model);
    let failure = notes
        .iter()
        .find(|note| note.contains("Synthesis stopped in the final answer"))
        .unwrap_or_else(|| panic!("the failure must name its stage: {notes:?}"));
    assert!(failure.contains("length"), "{failure}");
    assert!(
        failure.contains("2048"),
        "the permitted allowance is stated: {failure}"
    );
    assert!(
        failure.contains("400"),
        "the reasoning usage is stated: {failure}"
    );
    assert!(
        failure.contains("8192"),
        "the window the stage had to fit in is stated: {failure}"
    );
    // Never the source itself: a diagnostic is a count, not a quotation.
    assert!(!failure.contains("Uživatel"), "{failure}");
    assert!(!failure.contains("pointer walks it"), "{failure}");

    // The confirmed findings survive, and the owner is offered the retry.
    assert!(model.chat_can_retry_analysis_synthesis());
    let fragments: Vec<&str> = model.chat_session.response_fragments().collect();
    assert!(
        fragments
            .iter()
            .any(|text| text.contains("pointer walks it")),
        "the accepted findings remain available: {fragments:?}"
    );
}

#[test]
fn an_intermediate_stage_limit_is_named_as_that_stage() {
    let (model, calls, dir) = small_window_model();
    let model = analyse_transcript(
        model,
        calls.clone(),
        &dir,
        SynthesisStages::ANSWER.file,
        "Explain the transcript",
    );
    let requests = calls.lock().unwrap();
    let (allowance, _, _) = requests
        .iter()
        .find(|(_, _, prompt)| prompt.contains(SynthesisStages::ANSWER.file))
        .expect("the per-file consolidation was requested");
    assert!(
        allowance.is_some_and(|value| value > 0),
        "an intermediate stage asks for a real allowance: {allowance:?}"
    );
    drop(requests);
    let notes = system_notes(&model);
    assert!(
        notes
            .iter()
            .any(|note| note.contains("Synthesis stopped in the per-file consolidation")),
        "an intermediate failure names its own stage: {notes:?}"
    );
    assert!(model.chat_can_retry_analysis_synthesis());
}

#[test]
fn an_explicit_owner_generation_ceiling_is_respected_by_every_request() {
    // An explicit user output limit is a genuine constraint: it is the one case where the
    // application must not widen a request to use the room a capable model offers.
    let (mut model, calls, dir) = capable_model();
    let binding = rc_core::providers::resolve(&model.settings.agent.model_catalog, "tiny")
        .map(|resolved| rc_core::generation::GenerationBinding::routed(&resolved))
        .expect("the routed binding the turn will resolve");
    model.settings.agent.generation_profiles.set(
        binding,
        Some(rc_core::generation::GenerationTask::Original),
        rc_core::generation::GenerationPreferences {
            max_generated: std::num::NonZeroU64::new(64),
            ..Default::default()
        },
    );
    model.ai_backend = Some(Arc::new(StageLimitedBackend {
        calls: calls.clone(),
        limit_stage: "this stage is never requested",
    }));
    marked_panel(&mut model, dir.path(), &[("transcript.txt", &transcript())]);
    assert_eq!(model.analyze_original(), CommandOutcome::Ok);
    model.chat().input = "Explain the transcript".into();
    assert_eq!(model.chat_send_from(Some(Side::Right)), CommandOutcome::Ok);
    settle(&mut model);

    let requests = calls.lock().unwrap();
    assert!(
        !requests.is_empty(),
        "the analysis still ran inside the owner's limit"
    );
    for (allowance, _, _) in requests.iter() {
        assert!(
            allowance.is_none_or(|value| value <= 64),
            "an owner ceiling of 64 tokens was exceeded by {allowance:?}"
        );
    }
    drop(requests);
    let budget = model
        .chat_analysis_budget()
        .expect("the turn reported its budget");
    assert_eq!(budget.user_output_cap, Some(64));
    assert_eq!(
        budget.output_cap, 64,
        "the ceiling is the effective allowance"
    );
}

#[test]
fn a_message_reports_the_effective_allowance_and_not_the_hoped_for_one() {
    // `requested` is what the stage asked for; `effective` is what the limits left. A message
    // that quotes only the first is the message the owner could not act on.
    let failure = crate::model::chat::SynthesisLimit {
        stage: rc_runtime::workspace_synthesis::SynthesisStage::Final,
        requested: 16_384,
        effective: 4_096,
        generated: Some(4_096),
        reasoning: Some(1_200),
        reason: Some("length".into()),
        context: 16_384,
        provider_output_cap: Some(4_096),
        user_output_cap: None,
    };
    let (model, _calls, _dir) = capable_model();
    let message = model.synthesis_limit_message(&failure);
    assert!(message.contains("4096"), "{message}");
    assert!(message.contains("1200"), "{message}");
    assert!(message.contains("length"), "{message}");
    assert!(
        message.contains("not set"),
        "an unset owner limit is named: {message}"
    );
}

#[test]
fn a_smaller_replacement_model_continues_without_gaps_or_repeated_spans() {
    // The plan's context-downgrade case: a large window reads part of the source, the route then
    // offers a smaller model, and the analysis continues. Coverage must resume at the confirmed
    // offset — no gap, no re-read of accepted work — with every later range sized for the smaller
    // window.
    let (mut model, calls, dir) = capable_model();
    let body =
        "Uživatel: jak funguje pole a ukazatel v jazyce C?\nAsistent: pole je souvislý blok.\n";
    let mut source = String::new();
    while source.len() < 200_000 {
        source.push_str(body);
    }
    model.ai_backend = Some(Arc::new(StageLimitedBackend {
        calls: calls.clone(),
        limit_stage: "this stage is never requested",
    }));
    marked_panel(&mut model, dir.path(), &[("long.txt", &source)]);
    assert_eq!(model.analyze_original(), CommandOutcome::Ok);
    model.chat().input = "Explain the transcript".into();
    assert_eq!(model.chat_send_from(Some(Side::Right)), CommandOutcome::Ok);
    settle(&mut model);

    let large = model.chat_analysis_sources()[0].covered;
    assert!(large > 0, "the large window read something");
    assert!(
        large < source.len() as u64,
        "one pass does not finish this source: {large} of {}",
        source.len()
    );
    let large_budget = model.chat_analysis_budget().expect("budget").range_bytes;

    // Replace the route's model with a much smaller window.
    model.settings.agent.model_catalog.models[0].context_tokens = Some(8_192);
    for _ in 0..16 {
        if !model.chat_can_continue_analysis() {
            break;
        }
        assert_eq!(model.chat_continue_original(), CommandOutcome::Ok);
        settle(&mut model);
    }
    assert!(
        model
            .chat_analysis_coverage()
            .is_some_and(|coverage| coverage.complete),
        "the replacement model finished the source: {} of {}",
        model.chat_analysis_sources()[0].covered,
        source.len()
    );

    // Every accepted span, in order: contiguous, non-overlapping, and covering the whole source.
    let pass = model
        .chat_session
        .progressive
        .as_ref()
        .expect("the analysis session is still live");
    let spans: Vec<(u64, u64)> = pass.sources[0]
        .findings
        .iter()
        .map(|finding| (finding.span.start, finding.span.end))
        .collect();
    assert!(
        spans.len() > 8,
        "a downgrade re-reads in more ranges: {}",
        spans.len()
    );
    assert_eq!(spans[0].0, 0, "coverage starts at the beginning");
    for pair in spans.windows(2) {
        assert_eq!(
            pair[1].0, pair[0].1,
            "a range must resume exactly where the previous one ended: {pair:?}"
        );
    }
    assert_eq!(
        spans.last().unwrap().1,
        source.len() as u64,
        "coverage reaches the end"
    );

    // The later ranges are the smaller model's, not the large one's.
    let small_budget = rc_runtime::analysis_budget::AnalysisBudget::new(
        rc_runtime::analysis_budget::AnalysisBudgetRequest {
            context: Some(8_192),
            ..Default::default()
        },
    );
    assert!(small_budget.range_bytes < large_budget);
    let widest_later = spans.last().unwrap().1 - spans.last().unwrap().0;
    assert!(
        widest_later <= small_budget.range_bytes as u64,
        "a range after the downgrade fits the small window: {widest_later}"
    );
}
