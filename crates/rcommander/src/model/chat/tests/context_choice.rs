//! An unreported context window is a question, not a 4 KiB decision (STAB.1a).
//!
//! The owner reported a working local model and a *context too small* refusal from DeepSeek through
//! Ollama, despite an expected 1M-class window. The investigation lead was the conservative stand-in:
//! when neither the provider nor the catalogue states a window, an analysis fell back to
//! `FALLBACK_CONTEXT` (4,096 tokens) without telling anyone. A capable model was then read in a window
//! far smaller than it has, and the resulting refusal blamed the question rather than the assumption.
//!
//! The contract now: a document analysis that would spend the stand-in asks once for a working window,
//! keeps its prompt and sources while it waits, saves the choice for that exact binding, and never
//! asks again after a confirmed choice. A confirmed choice is the owner's working assumption, not a
//! claim about the provider's maximum.

use super::*;
use rc_core::generation::GenerationBinding;
use std::num::NonZeroU64;

/// A fresh original analysis over one small file, with the fixture backend recording every request.
fn analysis_fixture(
    context_tokens: Option<u64>,
) -> (Model, Arc<Mutex<Vec<String>>>, tempfile::TempDir) {
    let (mut model, calls, dir) = routed_model_with(true, 400_000, context_tokens, Some(256));
    marked_panel(
        &mut model,
        dir.path(),
        &[("notes.txt", "first line\nsecond line\n")],
    );
    assert_eq!(model.analyze_original(), CommandOutcome::Ok);
    model.chat().input = "Summarise the notes".into();
    assert_eq!(model.chat_send_from(Some(Side::Right)), CommandOutcome::Ok);
    settle(&mut model);
    (model, calls, dir)
}

/// The binding the fixture's single model resolves to.
fn fixture_binding(model: &Model) -> GenerationBinding {
    let resolved = rc_core::providers::resolve(&model.effective_catalogue(), "tiny")
        .expect("the fixture model");
    GenerationBinding::routed(&resolved)
}

#[test]
fn an_unreported_window_is_a_question_before_anything_is_sent() {
    let (model, calls, _dir) = analysis_fixture(None);

    let choice = model
        .chat_context_choice()
        .expect("an unreported window is a question")
        .clone();
    assert_eq!(
        choice.fallback,
        Some(rc_runtime::original_analysis::FALLBACK_CONTEXT)
    );
    assert_eq!(choice.binding, fixture_binding(&model));
    assert_eq!(choice.architecture, None, "the fixture reports no ceiling");
    assert!(
        calls.lock().unwrap().is_empty(),
        "the analysis must not spend the stand-in before the owner is asked"
    );
    assert!(
        model.chat_can_continue_analysis(),
        "the question and the selected sources stay recoverable"
    );
    // The paused turn is not a failure and not a disconnected worker.
    assert_eq!(model.last_error, None);
}

#[test]
fn choosing_a_window_saves_it_for_that_model_and_resumes_the_same_analysis() {
    let (mut model, calls, _dir) = analysis_fixture(None);
    let binding = fixture_binding(&model);

    assert_eq!(model.chat_choose_context(131_072), CommandOutcome::Ok);
    settle(&mut model);

    let saved = model
        .settings
        .agent
        .generation_profiles
        .get(
            &binding,
            Some(rc_core::generation::GenerationTask::Original),
        )
        .expect("the choice is saved for this binding and task");
    assert_eq!(saved.working_context, NonZeroU64::new(131_072));
    assert!(
        model.chat_context_choice().is_none(),
        "the question is answered"
    );
    assert!(
        !calls.lock().unwrap().is_empty(),
        "the same analysis resumed without a second Send"
    );
    let budget = model
        .chat_analysis_budget()
        .expect("the resumed analysis reports its budget");
    assert_eq!(
        budget.context, 131_072,
        "the request works in the window the owner chose"
    );
}

#[test]
fn a_window_saved_earlier_means_the_question_is_not_asked_again() {
    let (mut model, calls, dir) = {
        let (mut model, calls, dir) = analysis_fixture(None);
        // Answer the question, then start over as a restart would: the profile survives, the
        // session does not.
        assert_eq!(model.chat_choose_context(65_536), CommandOutcome::Ok);
        settle(&mut model);
        (model, calls, dir)
    };
    calls.lock().unwrap().clear();
    model.chat_session.progressive = None;
    marked_panel(
        &mut model,
        dir.path(),
        &[("notes.txt", "first line\nsecond line\n")],
    );
    assert_eq!(model.analyze_original(), CommandOutcome::Ok);
    model.chat().input = "Summarise the notes again".into();
    assert_eq!(model.chat_send_from(Some(Side::Right)), CommandOutcome::Ok);
    settle(&mut model);

    assert!(
        model.chat_context_choice().is_none(),
        "a confirmed choice is not asked for again"
    );
    assert!(
        !calls.lock().unwrap().is_empty(),
        "the analysis ran in the saved window"
    );
}

#[test]
fn declining_keeps_the_paused_analysis_and_is_not_asked_again() {
    let (mut model, calls, _dir) = analysis_fixture(None);

    model.chat_decline_context();
    assert!(model.chat_context_choice().is_none());
    assert!(
        model.chat_can_continue_analysis(),
        "Not now keeps the task, it does not discard it"
    );
    assert_eq!(model.chat_continue_original(), CommandOutcome::Ok);
    settle(&mut model);

    assert!(
        model.chat_context_choice().is_none(),
        "a declined question is not repeated for the same task"
    );
    assert!(
        !calls.lock().unwrap().is_empty(),
        "the analysis runs within the conservative stand-in the owner was shown"
    );
    let budget = model.chat_analysis_budget().expect("the analysis budget");
    assert_eq!(
        budget.context,
        rc_runtime::original_analysis::FALLBACK_CONTEXT,
        "declining keeps the honest conservative window rather than inventing one"
    );
}
