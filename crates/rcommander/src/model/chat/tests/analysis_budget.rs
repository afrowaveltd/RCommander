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
use crate::model::chat::{AnalysisStop, Speaker};
use rc_llm::{GenerationMetrics, StreamEvent};
use rc_runtime::original_analysis::{AnalysisCheckpoint, AnalysisError};
use rc_runtime::workspace_synthesis::SynthesisStages;

/// The owner's own transcript size, in bytes.
const TRANSCRIPT_BYTES: usize = 12_342;

/// The source the owner analysed, reconstructed at the same size and language.
fn transcript() -> String {
    transcript_of(TRANSCRIPT_BYTES)
}

/// The same source at another size, for a window where the findings genuinely cannot share one
/// request.
fn transcript_of(bytes: usize) -> String {
    let line =
        "Uživatel: jak funguje pole a ukazatel v jazyce C?\nAsistent: pole je souvislý blok.\n";
    let mut text = String::new();
    while text.len() + line.len() <= bytes {
        text.push_str(line);
    }
    text.push_str(&" ".repeat(bytes - text.len()));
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
    /// How many times that stage reports `length` before it answers. `u32::MAX` never answers,
    /// which is the exhausted-allowance case; a small number is the bounded-retry case.
    limit_attempts: u32,
    /// How many of those limited attempts have been served.
    limited_so_far: Arc<Mutex<u32>>,
}

impl StageLimitedBackend {
    fn new(calls: CallLog, limit_stage: &'static str) -> Self {
        Self {
            calls,
            limit_stage,
            limit_attempts: u32::MAX,
            limited_so_far: Arc::new(Mutex::new(0)),
        }
    }

    /// The same fixture, but the limited stage answers after `attempts` refusals.
    fn answering_after(calls: CallLog, limit_stage: &'static str, attempts: u32) -> Self {
        Self {
            limit_attempts: attempts,
            ..Self::new(calls, limit_stage)
        }
    }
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
        let limited = joined.contains(self.limit_stage) && {
            let mut served = self.limited_so_far.lock().unwrap();
            let limited = *served < self.limit_attempts;
            if limited {
                *served += 1;
            }
            limited
        };
        // A detailed report, long enough that four of them cannot share one final request in an 8K
        // window: the staged reduction is then a real path rather than an assumption.
        let report = format!(
            "Range findings: the array is a contiguous block and the pointer walks it. {}",
            "The transcript explains indexing, pointer arithmetic and bounds. ".repeat(20)
        );
        let (content, reason) = if limited {
            ("A partial consolidation that stops mid-answer.", "length")
        } else {
            (report.as_str(), "stop")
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

/// A backend that answers every request completely and records the exact bytes it was given.
///
/// `input_bytes` is the sum of the message contents a provider would receive, which is what the
/// request measurement must equal: a diagnostic that reports an estimate of the request rather than
/// the request is a diagnostic the owner cannot act on.
#[derive(Debug)]
struct RecordingBackend {
    /// The exact input bytes of every request, in order.
    inputs: Arc<Mutex<Vec<usize>>>,
    /// The exact evidence bytes of every request: the messages after the first (instructions).
    evidence: Arc<Mutex<Vec<usize>>>,
}

impl rc_runtime::Backend for RecordingBackend {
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
        self.inputs.lock().unwrap().push(
            request
                .messages
                .iter()
                .map(|message| message.content.len())
                .sum(),
        );
        self.evidence.lock().unwrap().push(
            request
                .messages
                .iter()
                .skip(1)
                .map(|message| message.content.len())
                .sum(),
        );
        // A short, complete report: this fixture is about the measurement, and a report that fits
        // the final request is what makes one consolidation request the whole synthesis.
        let content = "The array is a contiguous block and the pointer walks it.";
        on_event(StreamEvent::Text(content));
        Ok(ChatReply {
            content: content.into(),
            model: request.model.clone(),
            done_reason: Some("stop".into()),
            prompt_tokens: Some(120),
            answer_tokens: Some(20),
            tool_calls: Vec::new(),
            reasoning: None,
        })
    }
}

/// A small-window model: 8K, so the same transcript needs several ranges and a real consolidation.
fn small_window_model() -> (Model, CallLog, tempfile::TempDir) {
    let (model, _calls, dir) = routed_model_with(true, 400_000, Some(8_192), None);
    let calls = Arc::new(Mutex::new(Vec::new()));
    (model, calls, dir)
}

/// Read the transcript and let the consolidation run to whatever end the fixture gives it.
fn analyse_transcript(
    model: Model,
    calls: CallLog,
    dir: &tempfile::TempDir,
    limit_stage: &'static str,
    objective: &str,
) -> Model {
    analyse_source(model, calls, dir, limit_stage, objective, &transcript())
}

/// The same, with the source spelled out.
fn analyse_source(
    mut model: Model,
    calls: CallLog,
    dir: &tempfile::TempDir,
    limit_stage: &'static str,
    objective: &str,
    source: &str,
) -> Model {
    model.ai_backend = Some(Arc::new(StageLimitedBackend::new(calls, limit_stage)));
    marked_panel(&mut model, dir.path(), &[("transcript.txt", source)]);
    assert_eq!(model.analyze_original(), CommandOutcome::Ok);
    model.chat().input = objective.into();
    assert_eq!(model.chat_send_from(Some(Side::Right)), CommandOutcome::Ok);
    settle(&mut model);
    // A source needing more than one pass is read pass by pass; the consolidation runs at the end
    // of the pass that completes it.
    for _ in 0..16 {
        if !model.chat_can_continue_analysis() {
            break;
        }
        assert_eq!(model.chat_continue_original(), CommandOutcome::Ok);
        settle(&mut model);
    }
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
    // PA.3's allowances: a consolidation stage keeps a quarter of the window's eighth, and the
    // answer the owner reads gets a quarter of the window — up to 16K on a wider one.
    assert_eq!(budget.intermediate_output, 4_096);
    assert_eq!(budget.final_output, 8_192);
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
fn a_consolidation_request_reports_the_bytes_it_carried() {
    // The reading half of this turn has reported its measurements since PA.1; the consolidation
    // half reported only the allowance it asked for. An owner told "the consolidation stopped"
    // could not tell whether the failure came from the evidence it was handed or from the room
    // left for its answer, and those need different decisions: continue the answer, or use a
    // model that can hold the findings at all.
    let (mut model, _calls, dir) = small_window_model();
    let inputs = Arc::new(Mutex::new(Vec::new()));
    let evidence = Arc::new(Mutex::new(Vec::new()));
    model.ai_backend = Some(Arc::new(RecordingBackend {
        inputs: inputs.clone(),
        evidence: evidence.clone(),
    }));
    marked_panel(
        &mut model,
        dir.path(),
        &[("transcript.txt", &transcript_of(30_000))],
    );
    assert_eq!(model.analyze_original(), CommandOutcome::Ok);
    model.chat().input = "Explain the transcript".into();
    assert_eq!(model.chat_send_from(Some(Side::Right)), CommandOutcome::Ok);
    settle(&mut model);
    for _ in 0..16 {
        if !model.chat_can_continue_analysis() {
            break;
        }
        assert_eq!(model.chat_continue_original(), CommandOutcome::Ok);
        settle(&mut model);
    }

    let context = model
        .chat_analysis_context()
        .expect("the turn reported its diagnostics");
    let stage = context
        .stage
        .expect("the consolidation request was measured");
    let budget = context.budget;
    assert_eq!(
        stage.stage,
        rc_runtime::workspace_synthesis::SynthesisStage::Final,
        "an 8K window reduces this source and then answers from the reduction"
    );

    // The measured input is the request the provider actually received, byte for byte.
    let sent = inputs.lock().unwrap();
    assert!(
        sent.len() >= 2,
        "one range plus one consolidation at least: {}",
        sent.len()
    );
    assert_eq!(
        stage.input_bytes,
        *sent.last().unwrap(),
        "the reported input is the last request's exact bytes"
    );
    let evidence_bytes = *evidence.lock().unwrap().last().unwrap();
    // The evidence never exceeds the messages it is part of, and it is not the whole of them: the
    // instructions and the objective are framing, and they are counted separately.
    assert!(stage.payload_bytes > 0, "the stage carried findings");
    assert!(
        stage.payload_bytes <= evidence_bytes,
        "the payload is part of the request: {} > {evidence_bytes}",
        stage.payload_bytes
    );
    assert!(
        stage.framing_bytes > 0,
        "the stage carried its instructions and objective"
    );
    assert_eq!(
        stage.framing_bytes + stage.payload_bytes,
        stage.input_bytes,
        "the breakdown accounts for every byte exactly once"
    );

    // The allowance and the room it left are the request's own, stated beside it.
    assert_eq!(stage.output_tokens, budget.final_output);
    assert!(
        stage.context_remaining < budget.context,
        "a request reserves room inside the window it fits in: {} of {}",
        stage.context_remaining,
        budget.context
    );
    assert!(
        stage.input_bytes as u64 + stage.output_tokens + stage.context_remaining <= budget.context,
        "the request, its allowance and the room left fit the window {}: {} + {} + {}",
        budget.context,
        stage.input_bytes,
        stage.output_tokens,
        stage.context_remaining
    );
    assert_eq!(stage.attempt, 0, "the first attempt at that stage");
    drop(sent);
}

#[test]
fn a_refused_range_reports_the_bytes_that_refused_it() {
    // A window too small for the attempt itself. Before this measurement the owner was given the
    // budget and the sentence "the context is too small" — accurate, and impossible to act on,
    // because it never said whether the instructions had already spent the window or whether there
    // was nothing left for source text.
    let (mut model, calls, dir) = capable_model();
    let binding = model.chat_generation_bindings().remove(0);
    model.chat_save_generation_preferences(
        binding,
        None,
        rc_core::generation::GenerationPreferences {
            working_context: std::num::NonZeroU64::new(1_024),
            ..Default::default()
        },
    );
    let model = analyse_transcript(
        model,
        calls.clone(),
        &dir,
        "this stage is never requested",
        "Explain the transcript",
    );

    let context = model
        .chat_analysis_context()
        .expect("the turn reported its diagnostics");
    assert_eq!(context.budget.context, 1_024);
    let refusal = context
        .refusal
        .expect("the refused attempt reported its measurements");
    assert_eq!(
        context.stop,
        Some(AnalysisStop::Range(AnalysisError::ContextTooSmall)),
        "the typed reason is unchanged"
    );
    assert!(
        refusal.instruction_bytes > 0,
        "the instructions were measured before the refusal"
    );
    assert!(
        refusal.planned_bytes > refusal.available_bytes,
        "the attempt wanted more than the window left: {} vs {}",
        refusal.planned_bytes,
        refusal.available_bytes
    );
    assert!(
        refusal.available_bytes < refusal.minimum_bytes,
        "the refusal is the minimum range: {} < {}",
        refusal.available_bytes,
        refusal.minimum_bytes
    );
    assert!(
        refusal.shortfall_bytes() > 0,
        "the shortfall is what a different model or setting has to provide"
    );
    // The refusal is honest about sending nothing: no request reached the provider.
    assert!(
        calls.lock().unwrap().is_empty(),
        "a refused range is not a metered call"
    );
}

#[test]
fn a_single_range_turn_reports_no_consolidation_request() {
    // The measurement is not invented when no consolidation happened: a capable model reads this
    // source in one range and that range's report is already the answer.
    let (model, calls, dir) = capable_model();
    let model = analyse_transcript(
        model,
        calls,
        &dir,
        "this stage is never requested",
        "Explain the transcript",
    );
    let context = model
        .chat_analysis_context()
        .expect("the range turn reported");
    assert!(context.range.is_some(), "the range request was measured");
    assert!(
        context.stage.is_none(),
        "no consolidation request was made, so none is reported: {:?}",
        context.stage
    );
}

#[test]
fn a_range_output_stop_reports_the_working_window() {
    let (mut model, calls, dir) = capable_model();
    let binding = model.chat_generation_bindings().remove(0);
    model.chat_save_generation_preferences(
        binding,
        None,
        rc_core::generation::GenerationPreferences {
            working_context: std::num::NonZeroU64::new(8_192),
            max_generated: std::num::NonZeroU64::new(512),
            ..Default::default()
        },
    );
    let model = analyse_source(
        model,
        calls,
        &dir,
        "The next message is source data.",
        "Explain the transcript",
        &transcript_of(30_000),
    );
    let diagnostic = model.chat_analysis_context().unwrap();
    assert_eq!(diagnostic.budget.context, 8_192);
    assert_eq!(diagnostic.range.unwrap().output_tokens, 512);
    let error = model.last_error.as_deref().unwrap();
    assert!(error.contains("in a 8192-token window"), "{error}");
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
    let source = transcript_of(30_000);
    let model = analyse_source(
        model,
        calls.clone(),
        &dir,
        SynthesisStages::ANSWER.final_stage,
        "Explain the transcript",
        &source,
    );

    // The reading itself succeeded over the whole source in several ranges.
    let sources = model.chat_analysis_sources();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].total, source.len() as u64);
    assert_eq!(sources[0].covered, source.len() as u64);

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

    // The analysis details name the failed stage too, not only the transcript message.
    let staged = model
        .chat_analysis_stage_failure()
        .expect("the details surface has the failed stage");
    assert_eq!(
        staged.stage,
        rc_runtime::workspace_synthesis::SynthesisStage::Final
    );
    assert_eq!(staged.reason.as_deref(), Some("length"));

    // The answer that did arrive is kept, and says plainly that it is short. Before PA.3a this
    // text was discarded and the owner was shown a failure instead of the answer they had paid for.
    let answer = model
        .chat_session
        .lines
        .iter()
        .rev()
        .find(|line| line.speaker == Speaker::Model)
        .map(|line| line.text.clone())
        .expect("the partial answer is in the transcript");
    assert!(
        answer.contains("A partial consolidation that stops mid-answer."),
        "the text the provider produced is preserved: {answer}"
    );
    assert!(
        answer.contains("may still be missing its end"),
        "the answer states that it is incomplete: {answer}"
    );
    assert!(
        answer.contains("the model repeated itself"),
        "the reason continuation stopped is stated: {answer}"
    );
    // The answer is one model line, not a fragment plus a note: what the owner copies is the
    // answer, and its status is part of the same line. This conversation is local evidence, so the
    // conversation export withholds it by design; the copied text is the line itself.
    let answers: Vec<&str> = model
        .chat_session
        .lines
        .iter()
        .filter(|line| line.speaker == Speaker::Model)
        .map(|line| line.text.as_str())
        .collect();
    assert_eq!(
        answers.last().copied(),
        Some(answer.as_str()),
        "the answer is its own line, distinct from the visible range report"
    );
    assert!(
        model.chat_session.response_is_incomplete(),
        "the response is recorded as incomplete"
    );

    // The confirmed per-range findings survive the failed consolidation, so a retry does not have
    // to read the source again.
    assert!(model.chat_can_retry_analysis_synthesis());
    let findings = model.chat_analysis_findings(0);
    assert!(
        findings
            .iter()
            .any(|text| text.contains("pointer walks it")),
        "the accepted findings remain available: {findings:?}"
    );
    // And the Continue action starts from this answer rather than from nothing.
    let kept = model
        .chat_session
        .progressive
        .as_ref()
        .and_then(|pass| pass.synthesis_partial.clone())
        .expect("the incomplete answer is kept for the continuation");
    assert!(kept.contains("A partial consolidation"), "{kept}");
}

#[test]
fn an_intermediate_stage_limit_is_named_as_that_stage() {
    let (model, calls, dir) = small_window_model();
    // Large enough that the accepted reports cannot share one final request: the per-file stage is
    // then a real stage, which is the stage this test is about.
    let source = transcript_of(60_000);
    let model = analyse_source(
        model,
        calls.clone(),
        &dir,
        SynthesisStages::ANSWER.file,
        "Explain the transcript",
        &source,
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
    model.ai_backend = Some(Arc::new(StageLimitedBackend::new(
        calls.clone(),
        "this stage is never requested",
    )));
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
        next_allowance: 8_192,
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
    model.ai_backend = Some(Arc::new(StageLimitedBackend::new(
        calls.clone(),
        "this stage is never requested",
    )));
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

#[test]
fn a_length_failure_recovers_inside_one_turn_by_continuing_the_answer() {
    // The owner's failure, with a provider that answers on its next attempt: the turn completes, and
    // the recovery is a continuation of the answer already written rather than a second attempt at
    // the same question with more room. Nothing the provider already produced is paid for twice.
    let (model, calls, dir) = small_window_model();
    let calls_for_backend = calls.clone();
    let mut model = model;
    let source = transcript_of(150_000);
    model.ai_backend = Some(Arc::new(StageLimitedBackend::answering_after(
        calls_for_backend,
        SynthesisStages::ANSWER.final_stage,
        1,
    )));
    marked_panel(&mut model, dir.path(), &[("transcript.txt", &source)]);
    assert_eq!(model.analyze_original(), CommandOutcome::Ok);
    model.chat().input = "Explain the transcript".into();
    assert_eq!(model.chat_send_from(Some(Side::Right)), CommandOutcome::Ok);
    settle(&mut model);
    for _ in 0..8 {
        if !model.chat_can_continue_analysis() {
            break;
        }
        assert_eq!(model.chat_continue_original(), CommandOutcome::Ok);
        settle(&mut model);
    }

    // The source was read once, completely, and never restarted because a stage ran out of room.
    let sources = model.chat_analysis_sources();
    assert_eq!(sources[0].covered, source.len() as u64);
    assert!(
        !model.chat_can_retry_analysis_synthesis(),
        "the recovery succeeded"
    );

    // The final stage was asked twice: the first stopped at its allowance with text worth keeping,
    // and the second continued that text at the same allowance.
    let requests = calls.lock().unwrap();
    let finals: Vec<u64> = requests
        .iter()
        .filter(|(_, _, prompt)| prompt.contains(SynthesisStages::ANSWER.final_stage))
        .filter_map(|(allowance, _, _)| *allowance)
        .collect();
    assert_eq!(finals.len(), 2, "one bounded continuation: {finals:?}");
    assert_eq!(
        finals[1], finals[0],
        "a continuation continues the answer; it does not ask for a wider one: {finals:?}"
    );
    // The continuation request carries the answer so far, which is what makes it a continuation.
    let continued = requests
        .iter()
        .filter(|(_, _, prompt)| prompt.contains(SynthesisStages::ANSWER.final_stage))
        .any(|(_, _, prompt)| prompt.contains("A partial consolidation that stops mid-answer."));
    assert!(
        continued,
        "the second request carries the text the first one produced"
    );
    // The reading was not repeated: every range request carries a different offset.
    let readings = requests
        .iter()
        .filter(|(_, _, prompt)| prompt.contains("Uživatel:"))
        .count();
    assert!(readings <= source.len().div_ceil(1_000) + 2, "{readings}");
    let charged = 400_000u64.saturating_sub(booked(&model));
    assert!(
        charged >= requests.len() as u64 * 300,
        "{} requests but only {charged} tokens were charged",
        requests.len()
    );
    drop(requests);

    // And the answer is a completed synthesis, not a truncated one.
    assert!(
        model
            .chat_analysis_coverage()
            .is_some_and(|coverage| coverage.complete)
    );
    assert!(!model.chat_session.response_is_incomplete());
}

#[test]
fn a_manual_retry_reuses_the_accepted_findings_and_the_largest_allowance_available() {
    // The Retry synthesis action must not repeat a smaller budget than the failure recorded, and it
    // must not re-read the source to get there.
    let (model, calls, dir) = capable_model();
    let mut model = model;
    let source = transcript_of(150_000);
    // The final stage never gets enough room, so the turn ends in an output-limited synthesis.
    model.ai_backend = Some(Arc::new(StageLimitedBackend::new(
        calls.clone(),
        SynthesisStages::ANSWER.final_stage,
    )));
    marked_panel(&mut model, dir.path(), &[("transcript.txt", &source)]);
    assert_eq!(model.analyze_original(), CommandOutcome::Ok);
    model.chat().input = "Explain the transcript".into();
    assert_eq!(model.chat_send_from(Some(Side::Right)), CommandOutcome::Ok);
    settle(&mut model);
    for _ in 0..16 {
        if !model.chat_can_continue_analysis() {
            break;
        }
        assert_eq!(model.chat_continue_original(), CommandOutcome::Ok);
        settle(&mut model);
    }
    assert!(
        model.chat_can_retry_analysis_synthesis(),
        "the failed consolidation keeps its evidence and offers the retry"
    );
    let floor = model
        .chat_session
        .progressive
        .as_ref()
        .and_then(|pass| pass.synthesis_floor)
        .expect("a failed synthesis records the room the next attempt needs");
    let readings_before = calls.lock().unwrap().len();

    // The owner retries, and this time the provider has room for the answer.
    model.ai_backend = Some(Arc::new(StageLimitedBackend::new(
        calls.clone(),
        "this stage is never limited",
    )));
    assert_eq!(model.chat_retry_analysis_synthesis(), CommandOutcome::Ok);
    settle(&mut model);

    let requests = calls.lock().unwrap();
    let after: Vec<&(Option<u64>, &'static str, String)> =
        requests.iter().skip(readings_before).collect();
    assert!(!after.is_empty(), "the manual retry asked the model");
    // Every retry request is a consolidation request: the source is not read again.
    assert!(
        after
            .iter()
            .all(|(_, _, prompt)| !prompt.contains("Uživatel: jak funguje")),
        "the retry re-read the source"
    );
    let last = after
        .iter()
        .find(|(_, _, prompt)| prompt.contains(SynthesisStages::ANSWER.final_stage))
        .and_then(|(allowance, _, _)| *allowance)
        .expect("the retry asked the final stage");
    assert!(
        last >= floor,
        "the manual retry asked for at least the recorded room: {last} < {floor}"
    );
    drop(requests);
    assert!(
        !model.chat_can_retry_analysis_synthesis(),
        "the retry completed"
    );
    assert!(!model.chat_session.response_is_incomplete());
}
