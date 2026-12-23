//! A selected PDF is analysed as pages, not as the bytes of its container.
//!
//! The defect these tests pin down is not a missing feature: a PDF selected for *Analyze with AI*
//! reached the byte reader, which refuses NUL bytes and, when it did not refuse, handed the model
//! compressed object syntax and called it a document. The page schedule existed in `rc-runtime` and
//! the page tool existed for the agent path; what was missing was the connection between the
//! application's own progressive reader and that schedule.
//!
//! So the assertions are about what the provider was actually sent — page text, page numbers, no
//! container bytes — and about what the owner is shown: page coverage in the controls and the source
//! list, and a page range in the transcript. (The consolidation request and the generated document's
//! provenance are pinned where they are written, in `rc-runtime`, because those sentences are the
//! application's own.) A test that only checked "the analysis finished" would pass with a PDF
//! decoded as mojibake.

use super::*;
use crate::model::chat::AnalysisUnit;
use crate::model::{CommandOutcome, Panel, Side};
use rc_runtime::analysis_sources::{SourceProblem, SourceState};

/// Poppler is an optional program; a machine without it cannot read a PDF at all, and that is a
/// different fact from this test failing.
fn poppler() -> bool {
    ["pdftotext", "pdfinfo"].iter().all(|program| {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .any(|dir| dir.join(program).is_file())
    })
}

/// A multi-page document whose pages say different things.
fn report() -> Vec<u8> {
    crate::model::toolchat::synthetic_pdf_pages(&[
        "PAGE ONE: the quarterly figures are preliminary.",
        "PAGE TWO: the audit opinion is unqualified.",
        "PAGE THREE: the appendix lists every adjustment.",
    ])
}

fn long_report(heading: &str) -> Vec<u8> {
    let pages: Vec<String> = (1..=20)
        .map(|number| format!("{heading} {number}: {}", "detail ".repeat(450)))
        .collect();
    let borrowed: Vec<&str> = pages.iter().map(String::as_str).collect();
    crate::model::toolchat::synthetic_pdf_pages(&borrowed)
}

fn rewrite_preserving_size_and_mtime(path: &std::path::Path, replacement: Vec<u8>) {
    let before = std::fs::metadata(path).unwrap();
    assert_eq!(before.len(), replacement.len() as u64);
    std::fs::write(path, replacement).unwrap();
    let modified = before.modified().unwrap();
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    assert_eq!(
        std::fs::metadata(path).unwrap().modified().unwrap(),
        modified
    );
}

#[test]
fn a_small_workspace_pdf_is_read_as_pages_even_with_a_text_extension() {
    if !poppler() {
        return;
    }
    let (mut model, calls, dir) = page_model();
    if !model.workspace_recovery_supported() {
        return;
    }
    let pdf = report();
    assert!(pdf.len() < rc_core::original_text::MAX_TEXT_BYTES);
    std::fs::write(dir.path().join("report.txt"), &pdf).unwrap();
    mark(&mut model, dir.path(), "report.txt");
    assert_eq!(model.process_with_agent(), CommandOutcome::Ok);
    model.chat().input = "Summarize the report".into();
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    settle(&mut model);

    let requests = calls.lock().unwrap();
    assert_eq!(
        requests.len(),
        1,
        "the small complete workspace PDF fits one whole request"
    );
    let body = &requests[0];
    assert!(body.contains("PAGE ONE: the quarterly figures"), "{body}");
    assert!(body.contains("PAGE TWO: the audit opinion"), "{body}");
    assert!(body.contains("PAGE THREE: the appendix"), "{body}");
    assert!(body.contains("--- page 1 ---"), "{body}");
    assert!(body.contains("--- page 3 ---"), "{body}");
    assert!(requests.iter().all(|request| !request.contains("%PDF-")));
    assert!(!model.chat_can_continue_analysis());
}

#[test]
fn mixed_workspace_analysis_counts_pdf_pages_and_text_bytes_separately() {
    if !poppler() {
        return;
    }
    let (mut model, calls, dir) = page_model();
    if !model.workspace_recovery_supported() {
        return;
    }
    let pdf = long_report("DOCUMENT PAGE");
    assert!(pdf.len() > rc_core::original_text::MAX_TEXT_BYTES);
    let notes = "Text from the workspace notes.\n".repeat(900);
    std::fs::write(dir.path().join("a-report.pdf"), &pdf).unwrap();
    std::fs::write(dir.path().join("b-notes.txt"), &notes).unwrap();
    mark(&mut model, dir.path(), "a-report.pdf");
    model.left.selection.toggle("b-notes.txt");
    assert_eq!(model.process_with_agent(), CommandOutcome::Ok);
    model.chat().input = "Summarize the workspace".into();
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    model.chat_pause_workspace();
    settle(&mut model);
    let coverage = model.chat_analysis_coverage().unwrap();
    assert_eq!(coverage.covered_bytes, 0);
    assert!((1..20).contains(&coverage.covered_units));
    assert!(model.chat_can_continue_analysis());

    assert_eq!(model.chat_continue_original(), CommandOutcome::Ok);
    settle(&mut model);
    let requests = calls.lock().unwrap();
    assert!(
        requests
            .iter()
            .any(|request| request.contains("Text from the workspace notes."))
    );
    assert!(
        requests
            .iter()
            .any(|request| request.contains("DOCUMENT PAGE 20"))
    );
    assert!(requests.iter().all(|request| !request.contains("%PDF-")));
    let sources = model.chat_analysis_sources();
    assert_eq!(sources[0].state, SourceState::Complete);
    assert_eq!(sources[0].covered, 20);
    assert_eq!(sources[1].state, SourceState::Complete);
    assert_eq!(sources[1].covered, notes.len() as u64);
    let coverage = model.chat_analysis_coverage().unwrap();
    assert!(coverage.complete, "{coverage:?}");
    assert_eq!(
        (coverage.covered_bytes, coverage.total_bytes),
        (notes.len() as u64, notes.len() as u64)
    );
    let entry = model.workspace_recoveries().unwrap().remove(0);
    assert_eq!(
        (entry.unit, entry.confirmed, entry.total),
        (AnalysisUnit::Sources, 2, 2)
    );
}

#[test]
fn workspace_pdf_findings_from_an_older_byte_journal_cannot_be_resumed() {
    let (mut model, _, dir) = page_model();
    if !model.workspace_recovery_supported() {
        return;
    }
    let pdf = long_report("REPORT");
    std::fs::write(dir.path().join("report.pdf"), &pdf).unwrap();
    mark(&mut model, dir.path(), "report.pdf");
    assert_eq!(model.process_with_agent(), CommandOutcome::Ok);
    model.chat().input = "Review the workspace".into();
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    settle(&mut model);
    let id = model.workspace_recoveries().unwrap().pop().unwrap().id;
    drop(model);

    // A previous byte reader could have recorded the entire ASCII PDF as one finding.
    let path = dir
        .path()
        .join("workspace-analysis")
        .join(format!("{id}.json"));
    let mut record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    record["version"] = serde_json::json!(1);
    record["state"] = serde_json::json!("paused");
    record["sources"][0]
        .as_object_mut()
        .unwrap()
        .remove("measure");
    record["sources"][0]["findings"] = serde_json::json!([{
        "start": 0, "end": pdf.len(), "text": "OBSOLETE BYTE REPORT", "model": "fixture"
    }]);
    let old_record = serde_json::to_vec(&record).unwrap();
    std::fs::write(&path, &old_record).unwrap();

    let (mut reopened, calls, _profile) = page_model();
    reopened.config_dir_override = Some(dir.path().to_path_buf());
    reopened.settings.agent.profile = "user".into();
    reopened.refresh_policy();
    assert_eq!(reopened.workspace_recoveries().unwrap()[0].error, None);
    let outcome = reopened.recover_workspace_analysis(&id, false);
    assert!(matches!(outcome, CommandOutcome::Failed(ref reason)
        if reason.contains("report.pdf") && reason.contains("Restart the analysis")));
    assert!(!reopened.has_workspace());
    assert!(calls.lock().unwrap().is_empty());
    assert_eq!(std::fs::read(&path).unwrap(), old_record);
}

/// A model that answers every range request and records exactly what it was sent.
fn page_model() -> (Model, Arc<Mutex<Vec<String>>>, tempfile::TempDir) {
    let (mut model, calls, dir) = routed_model_with(true, 400_000, Some(8_192), Some(512));
    model.ai_backend = Some(Arc::new(RoutedBackend {
        content: "PAGE FINDING: a fact read from this page.".into(),
        calls: calls.clone(),
        second_call: None,
    }));
    (model, calls, dir)
}

/// Mark one path in the left panel as the analysis source.
fn mark(model: &mut Model, dir: &std::path::Path, name: &str) {
    model.left = Panel::new(Location::local(dir), &model.settings);
    model.left.selection.toggle(name);
    model.focus = Side::Left;
    model.settings.agent.profile = "user".into();
    model.refresh_policy();
}

/// Run the analysis to its end, continuing one pass at a time.
fn analyse(model: &mut Model, objective: &str) {
    assert_eq!(model.analyze_original(), CommandOutcome::Ok);
    model.chat().input = objective.into();
    assert_eq!(
        model.chat_send_from(Some(Side::Right)),
        CommandOutcome::Ok,
        "{:?}",
        model.last_error
    );
    settle(model);
    for _ in 0..8 {
        if !model.chat_can_continue_analysis() {
            break;
        }
        assert_eq!(model.chat_continue_original(), CommandOutcome::Ok);
        settle(model);
    }
}

#[test]
fn a_selected_pdf_is_read_one_page_range_at_a_time_and_never_as_bytes() {
    if !poppler() {
        eprintln!("skipped: poppler-utils is not installed on this machine");
        return;
    }
    let (mut model, calls, dir) = page_model();
    std::fs::write(dir.path().join("report.pdf"), report()).unwrap();
    mark(&mut model, dir.path(), "report.pdf");
    analyse(&mut model, "Summarize the report");

    let requests = calls.lock().unwrap();
    assert!(!requests.is_empty(), "the analysis made no request at all");
    // Every request carries page text with page labels, and not one carries the container.
    for request in requests.iter() {
        assert!(
            !request.contains("%PDF-") && !request.contains("endstream"),
            "a PDF's container must never be handed to the model: {request}"
        );
        assert!(
            !request.contains('\u{0}'),
            "the byte reader's NUL refusal is not how a document should be read"
        );
    }
    // A short complete PDF fits the measured window and is delivered whole in one request.
    assert_eq!(
        requests.len(),
        1,
        "the complete small document fits one request"
    );
    let first = &requests[0];
    assert!(first.contains("--- page 1 ---"), "{first}");
    assert!(first.contains("--- page 2 ---"), "{first}");
    assert!(first.contains("--- page 3 ---"), "{first}");
    assert!(first.contains("PAGE ONE"), "{first}");
    assert!(
        first.contains("Document pages: 3"),
        "the reader states the document's own page count: {first}"
    );
    assert!(
        first.contains("Complete document follows; all 3 pages are included"),
        "the model is told this is the complete document: {first}"
    );

    // Every page was read, in order, and the reading reached the last one.
    let all = requests.join("\n");
    for marker in ["PAGE ONE", "PAGE TWO", "PAGE THREE"] {
        assert!(all.contains(marker), "{marker} was never read");
    }

    // What the owner is shown counts pages, not bytes of a container.
    let progress = progress_of(&model).expect("the turn reports its own progress");
    assert_eq!(progress.3, AnalysisUnit::Pages);
    assert_eq!(progress.2, 3, "three pages, as the document declares");
    assert_eq!(progress.1, 3, "every page has a committed report");
    let coverage = model.chat_analysis_coverage().unwrap();
    assert!(coverage.complete);
    assert_eq!(coverage.total_units, 3);
    assert_eq!(coverage.covered_units, 3);
    assert_eq!(
        coverage.document_unit,
        Some(rc_runtime::analysis_sources::SourceUnit::Pages),
        "a PDF is counted in pages, and the set says so"
    );
    // The source list in the panel shows the same progress, in the same unit.
    let listed = model.chat_analysis_sources();
    assert_eq!(
        listed[0].unit,
        Some(rc_runtime::analysis_sources::SourceUnit::Pages)
    );
    assert_eq!((listed[0].covered, listed[0].total), (3, 3));

    // The transcript names the page range each report came from.
    let lines: Vec<&str> = model
        .chat_session
        .lines
        .iter()
        .map(|line| line.text.as_str())
        .collect();
    let transcript = lines.join("\n");
    assert!(
        transcript.contains("page 1") || transcript.contains("pages 1"),
        "a page range must be named in pages: {transcript}"
    );
    assert!(
        !transcript.contains("bytes 0"),
        "no byte offset of a container may appear in a page analysis: {transcript}"
    );
}

#[test]
fn a_long_document_is_read_across_several_requests_without_repeating_a_page() {
    if !poppler() {
        eprintln!("skipped: poppler-utils is not installed on this machine");
        return;
    }
    // Twenty pages of ~3.2 KiB against an 8 KiB range: two pages fit one request, so the document
    // needs ten requests — more than one pass of eight ranges. That is the case a continuation has to
    // reopen the document for, and the case where a page could be read twice if the checkpoint and
    // the extraction drifted apart.
    let page_count = 20u32;
    let (mut model, calls, dir) = page_model();
    std::fs::write(dir.path().join("long.pdf"), long_report("PAGE")).unwrap();
    mark(&mut model, dir.path(), "long.pdf");
    assert_eq!(model.analyze_original(), CommandOutcome::Ok);
    model.chat().input = "Summarize the report".into();
    assert_eq!(model.chat_send_from(Some(Side::Right)), CommandOutcome::Ok);
    settle(&mut model);
    assert!(
        model.chat_can_continue_analysis(),
        "ten page requests cannot finish in one pass of eight"
    );
    let mut passes = 1;
    while model.chat_can_continue_analysis() && passes < 8 {
        assert_eq!(model.chat_continue_original(), CommandOutcome::Ok);
        settle(&mut model);
        passes += 1;
    }
    assert!(
        passes >= 2,
        "the document needed more than the first pass: {passes}"
    );
    assert!(!model.chat_can_continue_analysis(), "the reading finished");

    let requests = calls.lock().unwrap();
    assert!(
        requests.len() >= 10,
        "twenty pages of this size need at least ten requests: {}",
        requests.len()
    );
    // Each page is read exactly once, and the continuation starts where the previous pass ended.
    let mut seen: Vec<u32> = Vec::new();
    for request in requests.iter() {
        for number in 1..=page_count {
            if request.contains(&format!("--- page {number} ---")) {
                assert!(
                    !seen.contains(&number),
                    "page {number} was sent to the model twice"
                );
                seen.push(number);
            }
        }
    }
    assert_eq!(
        seen.len(),
        page_count as usize,
        "every page exactly once: {seen:?}"
    );
    let mut ordered = seen.clone();
    ordered.sort_unstable();
    assert_eq!(ordered, (1..=page_count).collect::<Vec<_>>());
    // And the schedule itself advanced one page range at a time.
    let progress = progress_of(&model).expect("progress");
    assert_eq!(progress.3, AnalysisUnit::Pages);
    assert_eq!(
        (progress.1, progress.2),
        (u64::from(page_count), u64::from(page_count))
    );
}

#[test]
fn a_pdf_changed_between_ranges_is_dropped_while_other_sources_finish() {
    if !poppler() {
        eprintln!("skipped: poppler-utils is not installed on this machine");
        return;
    }
    let (mut model, calls, dir) = page_model();
    let (entered, pending) = std::sync::mpsc::channel();
    let (release, resume) = std::sync::mpsc::channel();
    model.ai_backend = Some(Arc::new(RoutedBackend {
        content: "A finding about this range.".into(),
        calls: calls.clone(),
        second_call: Some((entered, Mutex::new(resume))),
    }));
    let pdf = dir.path().join("a-report.pdf");
    std::fs::write(&pdf, long_report("ORIGINAL REPORT")).unwrap();
    std::fs::write(dir.path().join("b-notes.txt"), "Independent notes.").unwrap();
    mark(&mut model, dir.path(), "a-report.pdf");
    model.left.selection.toggle("b-notes.txt");
    assert_eq!(model.analyze_original(), CommandOutcome::Ok);
    model.chat().input = "Summarize both sources".into();
    assert_eq!(model.chat_send_from(Some(Side::Right)), CommandOutcome::Ok);

    // Rewrite the PDF once its first range has been accepted, while inference for
    // the other source holds the worker between PDF reads.
    pending
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("the other source was dispatched");
    model.poll_chat();
    {
        let requests = calls.lock().unwrap();
        assert!(requests[0].contains("ORIGINAL REPORT"));
        assert!(requests[1].contains("Independent notes."));
    }
    assert!(model.chat_analysis_sources()[0].covered > 0);
    rewrite_preserving_size_and_mtime(&pdf, long_report("MODIFIED REPORT"));
    release.send(()).unwrap();
    settle(&mut model);

    let sources = model.chat_analysis_sources();
    assert_eq!(
        sources[0].state,
        SourceState::Unavailable(SourceProblem::Changed)
    );
    assert_eq!(sources[0].covered, 0);
    assert_eq!(sources[1].state, SourceState::Complete);
    let progress = model.chat_session.progressive.as_ref().unwrap();
    assert!(progress.sources[0].findings.is_empty());
    assert_eq!(progress.sources[1].findings.len(), 1);
    assert!(
        calls.lock().unwrap()[2..].iter().all(|request| {
            !request.contains("--- page ") && !request.contains("MODIFIED REPORT")
        }),
        "the provider must receive no PDF range after the rewrite"
    );
}

#[test]
fn pdf_synthesis_refuses_a_rewrite_with_a_metadata_valid_handle() {
    if !poppler() {
        eprintln!("skipped: poppler-utils is not installed on this machine");
        return;
    }
    let (mut model, calls, dir) = page_model();
    let pdf = dir.path().join("long.pdf");
    std::fs::write(&pdf, long_report("ORIGINAL REPORT")).unwrap();
    mark(&mut model, dir.path(), "long.pdf");
    assert_eq!(model.analyze_original(), CommandOutcome::Ok);
    model.chat().input = "Summarize the report".into();
    assert_eq!(model.chat_send_from(Some(Side::Right)), CommandOutcome::Ok);
    settle(&mut model);
    assert!(model.chat_can_summarize_analysis());
    let sent = calls.lock().unwrap().len();
    assert!(sent > 0);

    rewrite_preserving_size_and_mtime(&pdf, long_report("MODIFIED REPORT"));
    // On Unix the pinned handle normally catches ctime changes first. Re-pin
    // just the fixture handle to exercise the content comparison independently.
    let target = rc_core::original_text::TextTarget::capture(
        &pdf,
        &model.policy,
        chrono::Utc::now().timestamp(),
    )
    .unwrap();
    model.chat_session.progressive.as_mut().unwrap().sources[0].target = Arc::new(target);
    assert_eq!(model.chat_summarize_analysis(), CommandOutcome::Ok);
    settle(&mut model);

    assert_eq!(
        calls.lock().unwrap().len(),
        sent,
        "stale findings reached synthesis"
    );
    let sources = model.chat_analysis_sources();
    assert_eq!(
        sources[0].state,
        SourceState::Unavailable(SourceProblem::Changed)
    );
    assert_eq!(sources[0].covered, 0);
    assert!(
        model.chat_session.progressive.as_ref().unwrap().sources[0]
            .findings
            .is_empty()
    );
}

#[test]
fn a_pdf_continuation_checks_the_revision_even_when_its_page_count_matches() {
    if !poppler() {
        eprintln!("skipped: poppler-utils is not installed on this machine");
        return;
    }
    let (mut model, calls, dir) = page_model();
    let pdf = dir.path().join("long.pdf");
    let before = long_report("ORIGINAL REPORT");
    let after = long_report("MODIFIED REPORT");
    assert_eq!(before.len(), after.len());
    std::fs::write(&pdf, before).unwrap();
    mark(&mut model, dir.path(), "long.pdf");
    assert_eq!(model.analyze_original(), CommandOutcome::Ok);
    model.chat().input = "Summarize the report".into();
    assert_eq!(model.chat_send_from(Some(Side::Right)), CommandOutcome::Ok);
    settle(&mut model);
    assert!(model.chat_can_continue_analysis());
    let sent = calls.lock().unwrap().len();
    assert!(sent > 0);
    assert!(model.chat_analysis_sources()[0].covered > 0);

    std::fs::write(&pdf, after).unwrap();
    // Supply a metadata-valid handle to exercise the content check on Unix as
    // well, where the normal handle already detects the file's changed ctime.
    let target = rc_core::original_text::TextTarget::capture(
        &pdf,
        &model.policy,
        chrono::Utc::now().timestamp(),
    )
    .unwrap();
    model.chat_session.progressive.as_mut().unwrap().sources[0].target = Arc::new(target);
    assert_eq!(model.chat_continue_original(), CommandOutcome::Ok);
    settle(&mut model);

    assert_eq!(calls.lock().unwrap().len(), sent);
    assert!(!model.chat_can_continue_analysis());
    assert!(model.chat_analysis_coverage().is_none());
    assert!(model.chat_session.progressive.is_none());
    let reason = model.t("workspace.read_changed");
    assert!(
        model
            .chat_session
            .lines
            .iter()
            .any(|line| line.text.contains(&reason))
    );
}

#[test]
fn a_document_that_cannot_be_read_says_which_capability_is_missing() {
    if !poppler() {
        eprintln!("skipped: poppler-utils is not installed on this machine");
        return;
    }
    // A file that announces itself as a PDF and is not one. The extractor's own vocabulary has the
    // sentence for this, and the point is that the analysis reports it instead of decoding the bytes.
    let (mut model, calls, dir) = page_model();
    std::fs::write(dir.path().join("broken.pdf"), b"%PDF-1.4\nnot a document\n").unwrap();
    mark(&mut model, dir.path(), "broken.pdf");
    analyse(&mut model, "Summarize the report");

    assert!(
        calls.lock().unwrap().is_empty(),
        "an unreadable document must not be sent as bytes instead"
    );
    let transcript: String = model
        .chat_session
        .lines
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        transcript.contains("damaged") || transcript.contains("could not be read"),
        "the reason the extractor gave must reach the owner: {transcript}"
    );
    // The document never became a source of inference, so the analysis reports the reason and stops
    // rather than answering from a document nothing read.
    assert!(
        !model.chat_is_running(),
        "a document that cannot be read must not leave the turn waiting"
    );
    assert!(
        model
            .chat_analysis_coverage()
            .is_none_or(|coverage| !coverage.complete),
        "nothing was read, so nothing is covered"
    );
    // The turn stops because there is nothing to read, not because a worker vanished. The old
    // silence looked exactly like a broken worker in the transcript.
    assert!(
        !transcript.contains("worker disconnected"),
        "a source that cannot be read is not a disconnected worker: {transcript}"
    );
}

#[test]
fn a_missing_tool_pauses_the_analysis_and_keeps_it_retryable() {
    if !poppler() {
        eprintln!("skipped: poppler-utils is not installed on this machine");
        return;
    }
    let (mut model, calls, dir) = page_model();
    std::fs::write(dir.path().join("broken.pdf"), b"%PDF-1.4\nnot a document\n").unwrap();
    mark(&mut model, dir.path(), "broken.pdf");
    analyse(&mut model, "Summarize the report");

    let missing = crate::model::chat::progressive::Unreadable {
        key: "viewer.gap.poppler",
        component: Some("viewer.gap.poppler"),
        obtain: Some("viewer.gap.poppler.obtain.unix"),
    };
    {
        let pass = model
            .chat_session
            .progressive
            .as_mut()
            .expect("the analysis is kept after its source failed");
        let crate::model::chat::progressive::SourceReader::Document(pages) =
            &mut pass.sources[0].reader
        else {
            panic!("the fixture is a document analysis");
        };
        // A damaged file is final: reinstalling anything cannot make it readable.
        assert!(!crate::model::chat::progressive::clear_retryable_unreadable(pages));
        pages.unreadable = Some(missing);
    }
    assert!(
        model.chat_can_continue_analysis(),
        "a missing component is something the owner can supply"
    );
    // The state a missing extractor leaves is retryable and is cleared by the retry, while a
    // damaged file above is not.
    {
        let pass = model.chat_session.progressive.as_mut().unwrap();
        let crate::model::chat::progressive::SourceReader::Document(pages) =
            &mut pass.sources[0].reader
        else {
            panic!("the fixture is a document analysis");
        };
        assert!(crate::model::chat::progressive::clear_retryable_unreadable(
            pages
        ));
        assert!(pages.unreadable.is_none());
    }

    model.record_analysis_unavailable(missing);
    assert!(
        model.chat_missing_tool().is_some(),
        "the offer names the component that stopped the turn"
    );
    let transcript: String = model
        .chat_session
        .lines
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        transcript.contains("Reading is paused"),
        "the pause is stated, not implied: {transcript}"
    );
    assert!(
        !transcript.contains("worker disconnected"),
        "the turn is paused, not disconnected: {transcript}"
    );
    let questions = model
        .chat_session
        .lines
        .iter()
        .filter(|line| line.speaker == crate::model::chat::Speaker::User)
        .count();
    assert_eq!(questions, 1, "the retry keeps the question that was asked");
    assert!(
        calls.lock().unwrap().is_empty(),
        "a source that cannot be read is never sent as bytes"
    );

    model.chat_decline_missing_tool();
    assert!(
        model.chat_missing_tool().is_none(),
        "Not now stops the offer"
    );
    assert!(
        model.chat_can_continue_analysis(),
        "Not now keeps the paused analysis and its evidence"
    );
}

/// The destination a document may be created in: only this user can write there.
///
/// The guarded placement refuses a folder another account can write to, and a plain
/// `create_dir` is group-writable under this machine's umask — so a test that ignored the rule
/// would fail for a reason that has nothing to do with the evidence it is checking.
fn guarded_output_directory(path: &std::path::Path) {
    let builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = builder;
        builder.mode(0o700);
        builder
    };
    builder.create(path).expect("a destination folder");
}

/// The same document, one word of page one changed — the same length, so only content moved.
fn amended_report() -> Vec<u8> {
    let amended = crate::model::toolchat::synthetic_pdf_pages(&[
        "PAGE ONE: the quarterly figures are provisional.",
        "PAGE TWO: the audit opinion is unqualified.",
        "PAGE THREE: the appendix lists every adjustment.",
    ]);
    assert_eq!(
        amended.len(),
        report().len(),
        "the fixture must differ only in content: a length change would be caught by metadata"
    );
    amended
}

/// *Create document* revalidates the evidence it is about to present.
///
/// Each page range is proved at its own request boundary, and the synthesis checks again. Nothing
/// checked the time between the end of the analysis and the moment the owner asks for a document:
/// the composition path asked a workspace-only revalidation, which answered "verified" for an
/// ordinary selected original without comparing a single byte. A document composed then cites page
/// numbers of a revision the owner has already replaced.
#[test]
fn creating_a_document_refuses_a_pdf_that_changed_after_its_analysis() {
    if !poppler() {
        eprintln!("skipped: poppler-utils is not installed on this machine");
        return;
    }
    let (mut model, calls, dir) = page_model();
    std::fs::write(dir.path().join("report.pdf"), report()).unwrap();
    mark(&mut model, dir.path(), "report.pdf");
    analyse(&mut model, "Summarize the report");
    let analysed = calls.lock().unwrap().len();
    assert!(analysed > 0, "the analysis must have read something");

    // A document of the same length and modification time replaces the analysed one.
    rewrite_preserving_size_and_mtime(&dir.path().join("report.pdf"), amended_report());

    let out = dir.path().join("out");
    guarded_output_directory(&out);
    let outcome = model.chat_document_begin(&out, "report.md", "Write one report");
    let CommandOutcome::Failed(message) = outcome else {
        panic!("a document was composed from findings nobody can check: {outcome:?}");
    };
    assert!(
        message.contains("report.pdf"),
        "the refusal must name the source that moved: {message}"
    );
    assert_eq!(
        calls.lock().unwrap().len(),
        analysed,
        "a refused composition must not reach the provider"
    );
    assert!(
        !out.join("report.md").exists(),
        "no document may be written from unverifiable evidence"
    );
}

/// The same rule for a text source: a file rewritten after its analysis is not composed from.
#[test]
fn creating_a_document_refuses_a_text_source_that_changed_after_its_analysis() {
    let (mut model, calls, dir) = page_model();
    std::fs::write(
        dir.path().join("notes.txt"),
        "NOTES: the first revision of the notes.\n".repeat(4),
    )
    .unwrap();
    mark(&mut model, dir.path(), "notes.txt");
    analyse(&mut model, "Summarize the notes");
    let analysed = calls.lock().unwrap().len();
    assert!(analysed > 0, "the analysis must have read something");

    std::fs::write(
        dir.path().join("notes.txt"),
        "NOTES: a different revision, written after the analysis.\n".repeat(4),
    )
    .unwrap();

    let out = dir.path().join("out");
    guarded_output_directory(&out);
    let outcome = model.chat_document_begin(&out, "report.md", "Write one report");
    let CommandOutcome::Failed(message) = outcome else {
        panic!("a document was composed from findings nobody can check: {outcome:?}");
    };
    assert!(
        message.contains("notes.txt"),
        "the refusal must name the source that moved: {message}"
    );
    assert_eq!(
        calls.lock().unwrap().len(),
        analysed,
        "a refused composition must not reach the provider"
    );
}

/// The document budget follows the window the analysis actually measured.
///
/// A reviewed remote analysis has no generation diagnostics, so the old composition path fell
/// back to 4,096 tokens even after the owner chose a larger window and the reports were read in
/// it. The measured budget is the fact the composition needs.
#[test]
fn a_composed_document_uses_the_window_the_analysis_actually_measured() {
    use crate::model::chat::generation::AnalysisContextDiagnostics;
    use rc_core::generation::WorkingContextSource;
    use rc_runtime::analysis_budget::{AnalysisBudget, AnalysisBudgetRequest};

    let (mut model, _calls, _dir) = page_model();
    assert!(model.chat_analysis_context().is_none());
    model.chat_session.analysis_context = Some(AnalysisContextDiagnostics {
        model: "tiny".into(),
        source: WorkingContextSource::Owner,
        budget: AnalysisBudget::new(AnalysisBudgetRequest {
            context: Some(65_536),
            ..AnalysisBudgetRequest::default()
        }),
        recommendation: None,
        range: None,
        refusal: None,
        stage: None,
        stop: None,
    });
    assert_eq!(
        model.document_context_budget(),
        65_536,
        "a reviewed remote analysis has no generation diagnostics, but its measured window is \
         the one the reports were read in"
    );
    model.chat_session.analysis_context = None;
    assert_eq!(
        model.document_context_budget(),
        rc_runtime::original_analysis::FALLBACK_CONTEXT,
        "with no analysis at all the conservative stand-in remains the last resort"
    );
}

/// A range is named in the unit of the document it came from.
///
/// The sentence a finding is attributed with is the one the owner can find the place by: a PDF says
/// pages, a word-processing document says sections, and neither borrows the other's noun. The unit
/// travels with the checkpoint, so this is decided by the document and not by the surface.
#[test]
fn a_range_is_named_in_its_own_documents_unit() {
    use rc_runtime::analysis_sources::SourceUnit;
    let (model, _calls, _dir) = page_model();
    assert_eq!(model.range_unit_label(SourceUnit::Pages, 3, 5), "pages 3–5");
    assert_eq!(model.range_unit_label(SourceUnit::Pages, 7, 7), "page 7");
    assert_eq!(
        model.range_unit_label(SourceUnit::Sections, 2, 4),
        "sections 2–4"
    );
    assert_eq!(
        model.range_unit_label(SourceUnit::Sections, 1, 1),
        "section 1"
    );
}

/// A source that no longer exists is a source that no longer holds what was read from it.
///
/// Deleting, moving or replacing a file is one situation for the owner — the findings describe
/// something they can no longer see — so it is the same refusal, naming the source and the remedy.
#[test]
fn creating_a_document_refuses_a_source_that_disappeared() {
    let (mut model, calls, dir) = page_model();
    std::fs::write(
        dir.path().join("notes.txt"),
        "NOTES: read once.\n".repeat(8),
    )
    .unwrap();
    mark(&mut model, dir.path(), "notes.txt");
    analyse(&mut model, "Summarize the notes");
    let analysed = calls.lock().unwrap().len();
    std::fs::remove_file(dir.path().join("notes.txt")).unwrap();

    let out = dir.path().join("out");
    guarded_output_directory(&out);
    let CommandOutcome::Failed(message) =
        model.chat_document_begin(&out, "report.md", "Write one report")
    else {
        panic!("a document was composed from a source that is gone");
    };
    assert!(
        message.contains("notes.txt") && message.contains("analysed"),
        "the refusal must name the source and the remedy: {message}"
    );
    assert_eq!(calls.lock().unwrap().len(), analysed);
}

/// The refusal is about the evidence, not about documents: an unchanged document still composes.
#[test]
fn creating_a_document_from_an_unchanged_pdf_still_composes() {
    if !poppler() {
        eprintln!("skipped: poppler-utils is not installed on this machine");
        return;
    }
    let (mut model, _calls, dir) = page_model();
    std::fs::write(dir.path().join("report.pdf"), report()).unwrap();
    mark(&mut model, dir.path(), "report.pdf");
    analyse(&mut model, "Summarize the report");
    // The analysis ran through the recording backend above; composing a document asks the
    // provider that states local weights, which private evidence requires.
    model.set_ai_provider(Some(Arc::new(super::StreamingProvider {
        pieces: vec!["A composed report body.".into()],
        fail: None,
        seen: Default::default(),
        local_weights: true,
        tool_support: true,
    })));

    let out = dir.path().join("out");
    guarded_output_directory(&out);
    assert_eq!(
        model.chat_document_begin(&out, "report.md", "Write one report"),
        CommandOutcome::Ok,
        "{:?}",
        model.last_error
    );
}

/// A Word document is analysed in sections — the unit its own format has — and never in pages.
///
/// A `.docx` carries no page: pagination happens when a word processor lays it out, so a page count
/// for one is a number this application would have invented. What it does carry is headings, and the
/// schedule counts those. This test is the end-to-end proof of that: what the provider was sent, what
/// the owner is shown, and what the transcript attributes a finding to.
#[test]
fn a_selected_word_document_is_read_in_sections() {
    let sections = [
        (
            "Introduction",
            "The quarterly figures in this note are preliminary.",
        ),
        (
            "Audit opinion",
            "The audit opinion recorded here is unqualified.",
        ),
        (
            "Appendix",
            "The appendix lists every adjustment made during the period.",
        ),
    ];
    let (mut model, calls, dir) = page_model();
    std::fs::write(
        dir.path().join("report.docx"),
        crate::model::toolchat::synthetic_docx_sections(&sections),
    )
    .unwrap();
    mark(&mut model, dir.path(), "report.docx");
    analyse(&mut model, "Summarize the report");

    let requests = calls.lock().unwrap();
    assert!(!requests.is_empty(), "the analysis made no request at all");
    let all = requests.join("\n");
    // The request is labelled the way the document is: sections, with the heading a reader would
    // find it under, and no page vocabulary anywhere.
    assert!(all.contains("Document sections: 3"), "{all}");
    assert!(all.contains("--- section 1: Introduction ---"), "{all}");
    assert!(all.contains("--- section 2: Audit opinion ---"), "{all}");
    assert!(all.contains("Cite section numbers"), "{all}");
    assert!(
        !all.contains("page"),
        "a Word document has no pages to cite: {all}"
    );
    assert!(all.contains("preliminary") && all.contains("unqualified"));
    // The container itself is never handed over.
    assert!(!all.contains("word/document.xml"), "{all}");
    assert!(!all.contains("<w:p"), "{all}");

    // The owner's progress is counted in sections too.
    let progress = progress_of(&model).expect("the turn reports its own progress");
    assert_eq!(progress.3, AnalysisUnit::Sections);
    assert_eq!((progress.1, progress.2), (3, 3));
    let coverage = model.chat_analysis_coverage().unwrap();
    assert!(coverage.complete);
    assert_eq!(
        coverage.document_unit,
        Some(rc_runtime::analysis_sources::SourceUnit::Sections),
        "the set reports the unit its document is counted in"
    );
    let listed = model.chat_analysis_sources();
    assert_eq!(
        listed[0].unit,
        Some(rc_runtime::analysis_sources::SourceUnit::Sections)
    );
    assert_eq!((listed[0].covered, listed[0].total), (3, 3));

    // And the transcript attributes the finding to a section of this document.
    let transcript: String = model
        .chat_session
        .lines
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        transcript.contains("section"),
        "the range must be named in sections: {transcript}"
    );
    assert!(
        !transcript.contains("page 1") && !transcript.contains("pages 1"),
        "no page may be named for a document that has none: {transcript}"
    );
}

/// One Word section of exactly 92,472 bytes, as the owner's document reported.
///
/// It is a single paragraph: no blank line and no heading inside it, so the reader cannot split it
/// into more units than the document declares. The first sentence is multilingual, because a
/// fragment boundary must land on a UTF-8 character boundary wherever the window happens to end.
fn oversized_section() -> String {
    const MARKER: &str = "THE-END-OF-THE-SECTION";
    let target = 92_472 - MARKER.len();
    let mut text = String::from("Úvodní odstavec: čtvrtletní čísla jsou předběžná. 🙂 ");
    while text.len() < target {
        text.push_str("The quarterly figures are preliminary. ");
    }
    text.truncate(target);
    text.push_str(MARKER);
    assert_eq!(text.len(), 92_472);
    text
}

/// A recording model with a window small enough that a long section cannot fit one request.
fn small_window_model(context: u64) -> (Model, Arc<Mutex<Vec<String>>>, tempfile::TempDir) {
    let (mut model, calls, dir) = routed_model_with(true, 400_000, Some(context), Some(512));
    model.ai_backend = Some(Arc::new(RoutedBackend {
        content: "SECTION FINDING: a fact read from this fragment.".into(),
        calls: calls.clone(),
        second_call: None,
    }));
    (model, calls, dir)
}

/// The owner's failing shape: one 92,472-byte section against a 4K window.
///
/// A section is the unit the document declares; the window is a property of one request. The
/// section must be read through in bounded fragments, each labelled as *part* of section 1, and the
/// source must be reported complete only when its last byte was actually carried. The defect this
/// pins down refused the section as "more than one read may return", which made a document that the
/// format can read look unreadable at the window size the owner's model had.
#[test]
fn a_section_far_larger_than_the_window_is_read_in_fragments() {
    let (mut model, calls, dir) = small_window_model(4_096);
    std::fs::write(
        dir.path().join("large.docx"),
        crate::model::toolchat::synthetic_docx_sections(&[(
            "Quarterly report",
            &oversized_section(),
        )]),
    )
    .unwrap();
    mark(&mut model, dir.path(), "large.docx");
    assert_eq!(model.analyze_original(), CommandOutcome::Ok);
    model.chat().input = "Summarize the section".into();
    assert_eq!(
        model.chat_send_from(Some(Side::Right)),
        CommandOutcome::Ok,
        "{:?}",
        model.last_error
    );
    settle(&mut model);
    let mut passes = 0;
    while model.chat_can_continue_analysis() && passes < 40 {
        assert_eq!(
            model.chat_continue_original(),
            CommandOutcome::Ok,
            "{:?}",
            model.last_error
        );
        settle(&mut model);
        passes += 1;
    }
    assert!(
        !model.chat_can_continue_analysis(),
        "the section was never read to its end"
    );

    let requests = calls.lock().unwrap();
    assert!(
        requests.len() >= 10,
        "a 92 KB section cannot fit ten 4K-window requests: {}",
        requests.len()
    );
    for request in requests.iter() {
        assert!(
            request.len() < 16_384,
            "one request carried {} bytes, more than its window allows",
            request.len()
        );
        assert!(
            !request.contains("word/document.xml") && !request.contains("<w:p"),
            "the container must never be handed to the model"
        );
        assert!(
            !request.contains("more than one read may return"),
            "the section must be continued, not refused: {request}"
        );
    }
    let all = requests.join("\n");
    assert!(
        all.contains("Úvodní odstavec"),
        "the opening was never read"
    );
    assert!(
        all.contains("THE-END-OF-THE-SECTION"),
        "the end was never read"
    );
    assert!(
        requests
            .iter()
            .all(|request| !(request.contains("Úvodní odstavec")
                && request.contains("THE-END-OF-THE-SECTION"))),
        "no single request may carry the whole section"
    );
    assert!(
        all.matches("(bytes ").count() >= 10,
        "each fragment must state the byte span it carries: {all}"
    );
    assert!(
        all.contains("This request covers part of section 1"),
        "a fragment must not be reported as a whole section: {all}"
    );

    // Complete only because every byte of the one section was carried.
    let coverage = model.chat_analysis_coverage().unwrap();
    assert!(coverage.complete, "{coverage:?}");
    assert_eq!((coverage.covered_units, coverage.total_units), (1, 1));
    assert_eq!(
        coverage.document_unit,
        Some(rc_runtime::analysis_sources::SourceUnit::Sections)
    );
    let listed = model.chat_analysis_sources();
    assert_eq!((listed[0].covered, listed[0].total), (1, 1));

    // The transcript attributes the findings to parts of section 1, and never invents a page.
    let transcript: String = model
        .chat_session
        .lines
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        transcript.contains("part: bytes"),
        "a fragment's finding is attributed to the span that was read: {transcript}"
    );
    assert!(
        !transcript.contains("page 1") && !transcript.contains("pages 1"),
        "a Word document has no pages: {transcript}"
    );
}

#[test]
fn a_reviewed_remote_analysis_reads_an_oversized_docx_section_in_fragments() {
    let wire = super::ReviewedWire::start_for_model(std::time::Duration::ZERO, "tiny:cloud");
    let (mut model, workspace) = super::reviewed_model(&wire);
    model.settings.agent.model = "tiny:cloud".into();
    std::fs::write(
        workspace.path().join("large.docx"),
        crate::model::toolchat::synthetic_docx_sections(&[(
            "Quarterly report",
            &oversized_section(),
        )]),
    )
    .unwrap();
    mark(&mut model, workspace.path(), "large.docx");
    assert_eq!(model.analyze_original(), CommandOutcome::Ok);
    model.chat().input = "Summarize the section".into();
    model.chat().remote_model_selected = true;
    assert_eq!(
        model.chat_send(),
        CommandOutcome::Ok,
        "{:?}",
        model.last_error
    );
    assert!(
        model.chat_remote_review().is_some(),
        "a reviewed send names what it discloses"
    );
    assert_eq!(model.chat_confirm_remote_review(), CommandOutcome::Ok);
    settle(&mut model);
    assert!(
        model.chat_context_choice().is_some(),
        "the reviewed fixture reports no window"
    );
    assert_eq!(model.chat_choose_context(16_384), CommandOutcome::Ok);
    settle(&mut model);
    let mut passes = 0;
    while model.chat_can_continue_analysis() && passes < 40 {
        assert_eq!(
            model.chat_continue_original(),
            CommandOutcome::Ok,
            "{:?}",
            model.last_error
        );
        settle(&mut model);
        passes += 1;
    }
    assert!(
        !model.chat_can_continue_analysis(),
        "the section was never read to its end"
    );

    let requests = wire.requests.lock().unwrap();
    assert!(
        requests.len() >= 3,
        "a 92 KB section cannot fit three 16K-window requests: {}",
        requests.len()
    );
    for (_, body) in requests.iter() {
        assert!(
            body.len() < 32_768,
            "one reviewed request carried {} bytes, more than its window allows",
            body.len()
        );
        assert!(
            !body.contains("more than one read may return"),
            "the reviewed path must continue, not refuse: {body}"
        );
        assert!(
            !body.contains("word/document.xml") && !body.contains("<w:p"),
            "the container must never leave this machine"
        );
    }
    let all = requests
        .iter()
        .map(|(_, body)| body.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        all.contains("Úvodní odstavec"),
        "the opening was never read"
    );
    assert!(
        all.contains("THE-END-OF-THE-SECTION"),
        "the end was never read"
    );
    assert!(
        requests
            .iter()
            .all(|(_, body)| !(body.contains("Úvodní odstavec")
                && body.contains("THE-END-OF-THE-SECTION"))),
        "no single reviewed request may carry the whole section"
    );
    assert!(
        model.chat_analysis_coverage().unwrap().complete,
        "every byte was carried under the reviewed grant"
    );
}

/// A document's window advice is sized from its extracted text, not from its container.
///
/// The volume is unknown until the document has been opened, so the worker opens it before the
/// generation plan resolves. The recording fixture still reports the recommendation it received,
/// which lets this test compare it with the text the reader actually delivers.
#[test]
fn a_document_analysis_recommends_its_window_from_the_extracted_text() {
    use std::sync::atomic::AtomicBool;

    let body = format!("{}THE-END-OF-THE-SECTION", "detail ".repeat(400));
    let bytes = crate::model::toolchat::synthetic_docx_sections(&[("Quarterly report", &body)]);
    let mut expected = None;
    for routed in [false, true] {
        let (dir, mut model, provider) = super::windowed_fixture(routed);
        let path = dir.path().join("report.docx");
        std::fs::write(&path, &bytes).unwrap();
        let cancel = AtomicBool::new(false);
        let document = rc_viewer::Document::open(&path, rc_viewer::DocumentFormat::Docx, &cancel)
            .expect("the fixture is a readable document");
        let text = document
            .unit_at(1, &cancel)
            .expect("its one section")
            .text
            .len() as u64;
        assert_ne!(
            text,
            bytes.len() as u64,
            "the test must distinguish extracted text from the container's size"
        );
        assert_eq!(*expected.get_or_insert(text), text);
        mark(&mut model, dir.path(), "report.docx");
        analyse(&mut model, "Summarize the section");

        let diagnostic = model
            .chat_analysis_context()
            .expect("the turn reported its diagnostics");
        let recommendation = diagnostic
            .recommendation
            .as_ref()
            .expect("an analysis recommends a window");
        assert_eq!(
            recommendation.source_bytes,
            Some(text),
            "the recommendation is sized from the extracted text (routed={routed})"
        );
        // The window the plan asked the engine for is the recommended one, so the volume did not
        // merely appear in a diagnostic after the fact.
        let calls = provider.calls.lock().unwrap();
        assert!(!calls.is_empty(), "routed={routed}");
        for call in calls.iter() {
            assert_eq!(
                call.requested_runtime_context,
                Some(recommendation.tokens),
                "the extracted volume must reach the allocation (routed={routed})"
            );
        }
    }
}

/// A PDF's pages are extracted on demand, so its text volume is honestly unknown before reading.
#[test]
fn a_pdf_recommendation_does_not_invent_an_extracted_volume() {
    if !poppler() {
        eprintln!("skipped: poppler-utils is not installed on this machine");
        return;
    }
    let (mut model, _calls, dir) = small_window_model(32_768);
    std::fs::write(dir.path().join("report.pdf"), report()).unwrap();
    mark(&mut model, dir.path(), "report.pdf");
    analyse(&mut model, "Summarize the report");
    let diagnostic = model
        .chat_analysis_context()
        .expect("the turn reported its diagnostics");
    let recommendation = diagnostic
        .recommendation
        .as_ref()
        .expect("an analysis recommends a window");
    assert_eq!(
        recommendation.source_bytes, None,
        "a PDF states no volume until its pages are read"
    );
}

/// A PDF page is a logical unit too: one wider than the window is continued, not refused.
///
/// This is the same schedule through the other extractor: pages come from Poppler, the page text is
/// re-read for each fragment, and the revision is checked before any of it reaches inference. A page
/// that is partly read is named as part of that page, never as a whole one.
#[test]
fn an_oversized_pdf_page_is_continued_without_reading_the_container() {
    if !poppler() {
        eprintln!("skipped: poppler-utils is not installed on this machine");
        return;
    }
    let pages: Vec<String> = (1..=4)
        .map(|number| format!("PAGE {number}: {}", "detail ".repeat(2500)))
        .collect();
    let borrowed: Vec<&str> = pages.iter().map(String::as_str).collect();
    let (mut model, calls, dir) = small_window_model(4_096);
    std::fs::write(
        dir.path().join("report.pdf"),
        crate::model::toolchat::synthetic_pdf_pages(&borrowed),
    )
    .unwrap();
    mark(&mut model, dir.path(), "report.pdf");
    analyse(&mut model, "Summarize the report");

    let requests = calls.lock().unwrap();
    assert!(!requests.is_empty(), "the analysis made no request at all");
    let all = requests.join("\n");
    assert!(all.contains("PAGE 1:"), "the first page was never read");
    assert!(all.contains("PAGE 2:"), "the second page was never read");
    assert!(
        all.contains("This request covers part of page 1"),
        "an oversized page must be continued, not refused: {all}"
    );
    assert!(
        all.matches("(bytes ").count() >= 4,
        "every page fragment must state its span: {all}"
    );
    assert!(
        requests.iter().all(|request| !request.contains("%PDF-")),
        "the container must never be handed to the model"
    );
    let coverage = model.chat_analysis_coverage().unwrap();
    assert!(coverage.complete, "{coverage:?}");
    assert_eq!((coverage.covered_units, coverage.total_units), (4, 4));
    assert_eq!(
        coverage.document_unit,
        Some(rc_runtime::analysis_sources::SourceUnit::Pages)
    );
    let transcript: String = model
        .chat_session
        .lines
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        transcript.contains("part: bytes") && transcript.contains("page"),
        "a fragment's finding is attributed to part of a page: {transcript}"
    );
}

/// The same continuation serves the other containers: a workbook, a deck and an ODF text.
///
/// The scheduler slices extracted unit text, so the format decides only what a unit is called. These
/// three keep the assertion honest: a wide sheet range, slide or ODF section is labelled as part of
/// its own unit, and the container's XML never reaches the model.
#[test]
fn oversized_workbook_deck_and_odf_units_are_read_in_fragments() {
    use std::io::{Cursor, Write};

    fn odt_paragraph(text: &str) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file("content.xml", zip::write::SimpleFileOptions::default())
            .unwrap();
        write!(
            zip,
            r#"<o:document-content xmlns:o="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
               xmlns:t="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><o:body><o:text><t:p>{text}</t:p></o:text></o:body></o:document-content>"#
        )
        .unwrap();
        zip.finish().unwrap().into_inner()
    }

    let body = format!("{}THE-END-OF-THE-UNIT", "detail ".repeat(2500));
    let cases: Vec<(
        &str,
        Vec<u8>,
        rc_viewer::DocumentFormat,
        rc_runtime::analysis_sources::SourceUnit,
        &str,
    )> = vec![
        (
            "figures.xlsx",
            crate::model::toolchat::synthetic_xlsx_sheets(&[("Data", &body)]),
            rc_viewer::DocumentFormat::Xlsx,
            rc_runtime::analysis_sources::SourceUnit::SheetRanges,
            "xl/worksheets",
        ),
        (
            "deck.pptx",
            crate::model::toolchat::synthetic_pptx_slides(&[(None, &body)]),
            rc_viewer::DocumentFormat::Pptx,
            rc_runtime::analysis_sources::SourceUnit::Slides,
            "ppt/slides",
        ),
        (
            "report.odt",
            odt_paragraph(&body),
            rc_viewer::DocumentFormat::Odt,
            rc_runtime::analysis_sources::SourceUnit::Sections,
            "content.xml",
        ),
    ];
    for (name, bytes, format, unit, container) in cases {
        let (mut model, calls, dir) = small_window_model(4_096);
        std::fs::write(dir.path().join(name), bytes).unwrap();
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let document = rc_viewer::Document::open(&dir.path().join(name), format, &cancel)
            .unwrap_or_else(|error| panic!("{name}: {error:?}"));
        let expected: u64 = (1..=document.units())
            .map(|number| {
                document
                    .unit_at(number, &cancel)
                    .unwrap_or_else(|error| panic!("{name}: {error:?}"))
                    .text
                    .len() as u64
            })
            .sum();
        mark(&mut model, dir.path(), name);
        analyse(&mut model, "Summarize the unit");
        let requests = calls.lock().unwrap();
        let all = requests.join("\n");
        assert!(all.contains("This request covers part of"), "{name}: {all}");
        assert!(
            all.matches("(bytes ").count() >= 2,
            "{name}: every fragment must state its span: {all}"
        );
        assert!(all.contains("THE-END-OF-THE-UNIT"), "{name}: {all}");
        assert!(
            requests.iter().all(|request| !request.contains(container)),
            "{name}: the container must never be handed to the model"
        );
        let coverage = model.chat_analysis_coverage().unwrap();
        assert!(coverage.complete, "{name}: {coverage:?}");
        assert_eq!(
            (coverage.covered_units, coverage.total_units),
            (1, 1),
            "{name}"
        );
        assert_eq!(coverage.document_unit, Some(unit), "{name}");
        // The window advice is sized from the extracted text of this container, not its bytes.
        let diagnostic = model
            .chat_analysis_context()
            .unwrap_or_else(|| panic!("{name}: no diagnostics"));
        let recommendation = diagnostic
            .recommendation
            .as_ref()
            .unwrap_or_else(|| panic!("{name}: no recommendation"));
        assert_eq!(
            recommendation.source_bytes,
            Some(expected),
            "{name}: the extracted volume must reach the recommendation"
        );
    }
}

/// The journal's cursor is the fragment: an interrupted long section resumes inside it.
///
/// A workspace analysis commits each accepted range to its journal. A fragment covers no whole
/// unit, so the journal stores the exact byte cursor beside the completed-unit count; without it a
/// resume would either skip the rest of the section or read it again. This is the end-to-end proof:
/// pause inside the section, reopen the application, and the next request continues at the saved
/// byte, with every fragment's stated span joining the previous one without a gap.
#[test]
fn a_workspace_section_resumes_at_its_saved_byte_cursor_after_reopening() {
    let (mut model, calls, dir) = small_window_model(4_096);
    if !model.workspace_recovery_supported() {
        return;
    }
    std::fs::write(
        dir.path().join("large.docx"),
        crate::model::toolchat::synthetic_docx_sections(&[(
            "Quarterly report",
            &oversized_section(),
        )]),
    )
    .unwrap();
    mark(&mut model, dir.path(), "large.docx");
    assert_eq!(model.process_with_agent(), CommandOutcome::Ok);
    model.chat().input = "Review the whole section".into();
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    model.chat_pause_workspace();
    settle(&mut model);

    // One fragment is committed, no whole unit: the section is being read, not covered.
    assert_eq!(calls.lock().unwrap().len(), 1);
    let coverage = model.chat_analysis_coverage().unwrap();
    assert_eq!(coverage.covered_units, 0);
    assert!(!coverage.complete);
    let entry = model.workspace_recoveries().unwrap().remove(0);
    assert_eq!(
        (entry.unit, entry.confirmed, entry.total),
        (AnalysisUnit::Sections, 0, 1)
    );
    assert!(entry.pending_notice.is_none());
    let path = dir
        .path()
        .join("workspace-analysis")
        .join(format!("{}.json", entry.id));
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["version"], 3, "a record with a cursor is version 3");
    assert_eq!(saved["sources"][0]["findings"][0]["start"], 0);
    assert_eq!(saved["sources"][0]["findings"][0]["end"], 0);
    let cursor = &saved["sources"][0]["cursor"];
    let cursor_end = cursor["end"].as_u64().unwrap();
    let cursor_total = cursor["total"].as_u64().unwrap();
    assert_eq!(cursor["start"], 0);
    assert!(cursor_end > 0 && cursor_end < cursor_total, "{cursor}");
    drop(model);

    let (mut reopened, requests, _profile) = small_window_model(4_096);
    reopened.config_dir_override = Some(dir.path().to_path_buf());
    reopened.settings.agent.profile = "user".into();
    reopened.refresh_policy();
    let inspect = reopened.inspect_workspace_checkpoint(&entry.id).unwrap();
    assert!(inspect.contains("of 1 section"), "{inspect}");
    assert_eq!(
        reopened.recover_workspace_analysis(&entry.id, false),
        CommandOutcome::Ok
    );
    settle(&mut reopened);
    let mut passes = 0;
    while reopened.chat_can_continue_analysis() && passes < 40 {
        assert_eq!(
            reopened.chat_continue_original(),
            CommandOutcome::Ok,
            "{:?}",
            reopened.last_error
        );
        settle(&mut reopened);
        passes += 1;
    }
    assert!(
        !reopened.chat_can_continue_analysis(),
        "the section never finished"
    );
    let coverage = reopened.chat_analysis_coverage().unwrap();
    assert!(coverage.complete, "{coverage:?}");
    assert_eq!((coverage.covered_units, coverage.total_units), (1, 1));
    assert_eq!(reopened.workspace_recoveries().unwrap()[0].confirmed, 1);
    // A completed record keeps the version that explains its partial findings.
    let finished: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(finished["version"], 3);
    assert!(finished["sources"][0]["cursor"].is_null());

    // The resumed request starts exactly at the saved byte, not at the start of the section.
    let resumed = requests.lock().unwrap();
    assert!(
        resumed
            .first()
            .is_some_and(|request| request.contains(&format!(
                "continues section 1 after byte {cursor_end} of {cursor_total}"
            ))),
        "{:?}",
        resumed.first()
    );
    assert!(
        resumed
            .iter()
            .all(|request| !request.contains("content.xml"))
    );

    // Every fragment states its span, and the stated spans join without a gap or a repeat.
    let all = calls
        .lock()
        .unwrap()
        .iter()
        .chain(resumed.iter())
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    let mut spans: Vec<(u64, u64)> = Vec::new();
    let mut rest = all.as_str();
    while let Some(open) = rest.find("(bytes ") {
        rest = &rest[open + "(bytes ".len()..];
        let Some(close) = rest.find(" of ") else {
            break;
        };
        let Some((start, end)) = rest[..close].split_once('–') else {
            break;
        };
        spans.push((start.parse().unwrap(), end.parse().unwrap()));
        rest = &rest[close..];
    }
    assert!(
        spans.len() >= 10,
        "not every fragment stated its span: {spans:?}"
    );
    let mut expected = 0;
    for (start, end) in &spans {
        assert_eq!(
            *start, expected,
            "a fragment skipped or repeated bytes: {spans:?}"
        );
        assert!(end > start);
        expected = *end;
    }
    assert_eq!(
        expected, cursor_total,
        "the fragments must reach the end of the section"
    );
}

/// A workbook is analysed in sheet ranges — the unit its own format has — and never in pages.
///
/// A spreadsheet has no page and no section: where a value lives is a sheet and a rectangle of
/// cells. That is what the schedule counts, what the owner's progress shows and what a finding is
/// attributed to; the values keep their columns so a row still lines up with its header.
#[test]
fn a_selected_workbook_is_read_in_sheet_ranges() {
    let sheets = [
        ("Regions", "Region\tTotal\nNorth\t1200\nSouth\t950"),
        ("Notes", "The figures are provisional."),
    ];
    let (mut model, calls, dir) = page_model();
    std::fs::write(
        dir.path().join("figures.xlsx"),
        crate::model::toolchat::synthetic_xlsx_sheets(&sheets),
    )
    .unwrap();
    mark(&mut model, dir.path(), "figures.xlsx");
    analyse(&mut model, "Summarize the workbook");

    let requests = calls.lock().unwrap();
    assert!(!requests.is_empty(), "the analysis made no request at all");
    let all = requests.join("\n");
    // The request is labelled the way a spreadsheet is: sheet ranges, named the way the sheet names
    // them, with the columns still aligned.
    assert!(all.contains("Document sheet ranges: 2"), "{all}");
    assert!(
        all.contains("--- sheet range 1: Regions!A1:B3 ---"),
        "{all}"
    );
    assert!(all.contains("North\t1200"), "columns stay aligned: {all}");
    assert!(all.contains("Cite sheet range numbers"), "{all}");
    assert!(
        !all.contains("page"),
        "a workbook has no pages to cite: {all}"
    );
    // The container is never handed over.
    assert!(!all.contains("xl/worksheets"), "{all}");
    assert!(!all.contains("<row"), "{all}");

    // The owner's progress is counted in sheet ranges.
    let progress = progress_of(&model).expect("the turn reports its own progress");
    assert_eq!(progress.3, AnalysisUnit::SheetRanges);
    assert_eq!((progress.1, progress.2), (2, 2));
    let coverage = model.chat_analysis_coverage().unwrap();
    assert!(coverage.complete);
    assert_eq!(
        coverage.document_unit,
        Some(rc_runtime::analysis_sources::SourceUnit::SheetRanges),
        "the set reports the unit its workbook is counted in"
    );
    let listed = model.chat_analysis_sources();
    assert_eq!(
        listed[0].unit,
        Some(rc_runtime::analysis_sources::SourceUnit::SheetRanges)
    );

    // And the transcript attributes the finding to a range of this workbook.
    let transcript: String = model
        .chat_session
        .lines
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        transcript.contains("sheet range"),
        "the range must be named in sheet ranges: {transcript}"
    );
}

/// A presentation is analysed in slides — the unit its own format has — and in its own order.
///
/// A slide deck has no page and no section: it has slides, presented in an order the presentation
/// part declares. That order is what the schedule follows and what a finding is attributed to.
#[test]
fn a_selected_presentation_is_read_in_slides() {
    let slides: &[(Option<&str>, &str)] = &[
        (
            Some("Introduction"),
            "The quarterly figures in this deck are preliminary.",
        ),
        (Some("Findings"), "Revenue grew.\nCosts fell."),
    ];
    let (mut model, calls, dir) = page_model();
    std::fs::write(
        dir.path().join("deck.pptx"),
        crate::model::toolchat::synthetic_pptx_slides(slides),
    )
    .unwrap();
    mark(&mut model, dir.path(), "deck.pptx");
    analyse(&mut model, "Summarize the deck");

    let requests = calls.lock().unwrap();
    assert!(!requests.is_empty(), "the analysis made no request at all");
    let all = requests.join("\n");
    assert!(all.contains("Document slides: 2"), "{all}");
    assert!(all.contains("--- slide 1 ---"), "{all}");
    assert!(
        all.contains("The quarterly figures in this deck are preliminary."),
        "the first slide is the first presented, not the last member: {all}"
    );
    assert!(all.contains("Cite slide numbers"), "{all}");
    assert!(
        !all.contains("page"),
        "a presentation has no pages to cite: {all}"
    );
    assert!(!all.contains("ppt/slides"), "{all}");

    let progress = progress_of(&model).expect("the turn reports its own progress");
    assert_eq!(progress.3, AnalysisUnit::Slides);
    assert_eq!((progress.1, progress.2), (2, 2));
    let coverage = model.chat_analysis_coverage().unwrap();
    assert!(coverage.complete);
    assert_eq!(
        coverage.document_unit,
        Some(rc_runtime::analysis_sources::SourceUnit::Slides)
    );
    let listed = model.chat_analysis_sources();
    assert_eq!(
        listed[0].unit,
        Some(rc_runtime::analysis_sources::SourceUnit::Slides)
    );

    let transcript: String = model
        .chat_session
        .lines
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        transcript.contains("slide"),
        "the range must be named in slides: {transcript}"
    );
}

#[test]
fn selected_opendocuments_use_their_own_units_in_progressive_analysis() {
    use std::io::Write;

    let cases = [
        (
            "report.odt",
            "text",
            r#"<t:h>Findings</t:h><t:p>Document marker</t:p>"#,
            "sections",
            AnalysisUnit::Sections,
            rc_runtime::analysis_sources::SourceUnit::Sections,
        ),
        (
            "figures.ods",
            "spreadsheet",
            r#"<s:table s:name="Results"><s:table-row><s:table-cell><t:p>Document marker</t:p></s:table-cell></s:table-row></s:table>"#,
            "sheet ranges",
            AnalysisUnit::SheetRanges,
            rc_runtime::analysis_sources::SourceUnit::SheetRanges,
        ),
        (
            "deck.odp",
            "presentation",
            r#"<d:page><d:frame><d:text-box><t:p>Document marker</t:p></d:text-box></d:frame></d:page>"#,
            "slides",
            AnalysisUnit::Slides,
            rc_runtime::analysis_sources::SourceUnit::Slides,
        ),
    ];
    for (name, family, body, noun, unit, source_unit) in cases {
        let (mut model, calls, dir) = page_model();
        let package = std::fs::File::create(dir.path().join(name)).unwrap();
        let mut zip = zip::ZipWriter::new(package);
        zip.start_file("content.xml", zip::write::SimpleFileOptions::default())
            .unwrap();
        write!(
            zip,
            r#"<o:document-content xmlns:o="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
                 xmlns:t="urn:oasis:names:tc:opendocument:xmlns:text:1.0"
                 xmlns:s="urn:oasis:names:tc:opendocument:xmlns:table:1.0"
                 xmlns:d="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0">
                 <o:body><o:{family}>{body}</o:{family}></o:body></o:document-content>"#
        )
        .unwrap();
        zip.finish().unwrap();
        mark(&mut model, dir.path(), name);
        analyse(&mut model, "Summarize the document");

        let requests = calls.lock().unwrap().join("\n");
        assert!(
            requests.contains(&format!("Document {noun}: 1")),
            "{name}: {requests}"
        );
        assert!(requests.contains("Document marker"), "{name}: {requests}");
        assert!(!requests.contains("content.xml"), "{name}: {requests}");
        let progress = progress_of(&model).expect(name);
        assert_eq!((progress.1, progress.2, progress.3), (1, 1, unit));
        let coverage = model.chat_analysis_coverage().unwrap();
        assert_eq!(coverage.document_unit, Some(source_unit));
        assert!(coverage.complete, "{name}");
    }
}

fn workspace_odt(marker: &str) -> Vec<u8> {
    use std::io::{Cursor, Write};

    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("content.xml", zip::write::SimpleFileOptions::default())
        .unwrap();
    write!(
        zip,
        r#"<o:document-content xmlns:o="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
           xmlns:t="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><o:body><o:text>"#
    )
    .unwrap();
    for number in 1..=24 {
        write!(
            zip,
            "<t:h>Heading {number}</t:h><t:p>{marker} {number}: {}</t:p>",
            "body ".repeat(500)
        )
        .unwrap();
    }
    write!(zip, "</o:text></o:body></o:document-content>").unwrap();
    zip.finish().unwrap().into_inner()
}

#[test]
fn workspace_document_resumes_at_the_next_confirmed_unit_after_reopening() {
    let (mut model, calls, dir) = page_model();
    if !model.workspace_recovery_supported() {
        return;
    }
    let bytes = workspace_odt("ORIGINAL DATA");
    std::fs::write(dir.path().join("report.odt"), &bytes).unwrap();
    mark(&mut model, dir.path(), "report.odt");
    assert_eq!(model.process_with_agent(), CommandOutcome::Ok);
    model.chat().input = "Review all sections in this workspace".into();
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    model.chat_pause_workspace();
    settle(&mut model);

    assert_eq!(calls.lock().unwrap().len(), 1);
    let coverage = model.chat_analysis_coverage().unwrap();
    assert_eq!(coverage.covered_bytes, 0);
    assert_eq!(
        coverage.document_unit,
        Some(rc_runtime::analysis_sources::SourceUnit::Sections)
    );
    let entry = model.workspace_recoveries().unwrap().remove(0);
    assert_eq!((entry.unit, entry.total), (AnalysisUnit::Sections, 24));
    assert!((1..24).contains(&entry.confirmed));
    assert!(entry.pending_notice.is_none());
    let saved: serde_json::Value = serde_json::from_slice(
        &std::fs::read(
            dir.path()
                .join("workspace-analysis")
                .join(format!("{}.json", entry.id)),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(saved["version"], 2);
    assert_eq!(saved["sources"][0]["size"], bytes.len());
    assert_eq!(saved["sources"][0]["measure"]["layout"]["unit"], "sections");
    assert_eq!(saved["sources"][0]["findings"][0]["end"], entry.confirmed);
    drop(model);

    let (mut reopened, requests, _profile) = page_model();
    reopened.config_dir_override = Some(dir.path().to_path_buf());
    reopened.settings.agent.profile = "user".into();
    reopened.refresh_policy();
    let inspect = reopened.inspect_workspace_checkpoint(&entry.id).unwrap();
    assert!(inspect.contains("of 24 sections"), "{inspect}");
    assert!(!inspect.contains("reviewed bytes"), "{inspect}");
    assert!(requests.lock().unwrap().is_empty());
    assert_eq!(
        reopened.recover_workspace_analysis(&entry.id, false),
        CommandOutcome::Ok
    );
    settle(&mut reopened);
    let requests = requests.lock().unwrap();
    let expected = format!("New sections start at section {}", entry.confirmed + 1);
    assert!(
        requests.first().unwrap().contains(&expected),
        "{requests:?}"
    );
    assert!(
        requests
            .iter()
            .any(|request| request.contains("ORIGINAL DATA 24"))
    );
    assert!(
        !requests
            .iter()
            .any(|request| request.contains("content.xml"))
    );
    let coverage = reopened.chat_analysis_coverage().unwrap();
    assert!(coverage.complete, "{coverage:?}");
    assert_eq!(coverage.covered_bytes, 0);
    assert_eq!(reopened.workspace_recoveries().unwrap()[0].confirmed, 24);
    assert!(reopened.egress_broker().grants().is_empty());
}

#[test]
fn a_rewritten_workspace_document_requires_restart_before_inference() {
    let (mut model, _, dir) = page_model();
    if !model.workspace_recovery_supported() {
        return;
    }
    let path = dir.path().join("report.odt");
    std::fs::write(&path, workspace_odt("ORIGINAL DATA")).unwrap();
    mark(&mut model, dir.path(), "report.odt");
    assert_eq!(model.process_with_agent(), CommandOutcome::Ok);
    model.chat().input = "Review the sections".into();
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    model.chat_pause_workspace();
    settle(&mut model);
    let entry = model.workspace_recoveries().unwrap().remove(0);
    assert!((1..24).contains(&entry.confirmed));
    let copy = model.workspace().unwrap().files[0].copy.clone();
    drop(model);
    rewrite_preserving_size_and_mtime(&copy, workspace_odt("REPLACED DATA"));

    let (mut reopened, requests, _profile) = page_model();
    reopened.config_dir_override = Some(dir.path().to_path_buf());
    reopened.settings.agent.profile = "user".into();
    reopened.refresh_policy();
    assert!(matches!(
        reopened.recover_workspace_analysis(&entry.id, false),
        CommandOutcome::Failed(_)
    ));
    assert!(requests.lock().unwrap().is_empty());
    assert!(!reopened.has_workspace());
    assert_eq!(
        reopened.recover_workspace_analysis(&entry.id, true),
        CommandOutcome::Ok
    );
    settle(&mut reopened);
    let requests = requests.lock().unwrap();
    let first = requests.first().unwrap();
    assert!(first.contains("New sections start at section 1"), "{first}");
    assert!(first.contains("REPLACED DATA 1"), "{first}");
    assert!(
        !requests
            .iter()
            .any(|request| request.contains("ORIGINAL DATA"))
    );
}

#[test]
fn an_unreadable_workspace_document_is_excluded_from_text_byte_totals() {
    let (mut model, calls, dir) = page_model();
    if !model.workspace_recovery_supported() {
        return;
    }
    let damaged = b"PK\x03\x04 incomplete OpenDocument package";
    let notes = "Nearby working text";
    std::fs::write(dir.path().join("bad.odt"), damaged).unwrap();
    std::fs::write(dir.path().join("notes.txt"), notes).unwrap();
    mark(&mut model, dir.path(), "bad.odt");
    model.left.selection.toggle("notes.txt");
    assert_eq!(model.process_with_agent(), CommandOutcome::Ok);
    model.chat().input = "Review the workspace".into();
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    settle(&mut model);

    let coverage = model.chat_analysis_coverage().unwrap();
    assert_eq!(coverage.total_bytes, notes.len() as u64);
    assert_eq!(coverage.covered_bytes, notes.len() as u64);
    assert_eq!(coverage.document_sources, 1);
    assert_eq!(coverage.document_unit, None);
    assert!(!coverage.complete);
    assert!(
        calls
            .lock()
            .unwrap()
            .iter()
            .all(|request| !request.contains("incomplete OpenDocument package"))
    );
    let sources = model.chat_analysis_sources();
    assert_eq!(
        sources[0].state,
        SourceState::Unavailable(SourceProblem::Unsupported)
    );
    assert_eq!(sources[1].state, SourceState::Complete);
}

#[test]
fn stopping_an_in_flight_document_range_keeps_only_the_confirmed_sections() {
    let (mut model, calls, dir) = page_model();
    if !model.workspace_recovery_supported() {
        return;
    }
    let (entered, pending) = std::sync::mpsc::channel();
    let (release, resume) = std::sync::mpsc::channel();
    model.ai_backend = Some(Arc::new(RoutedBackend {
        content: "Confirmed section report.".into(),
        calls: calls.clone(),
        second_call: Some((entered, Mutex::new(resume))),
    }));
    std::fs::write(
        dir.path().join("report.odt"),
        workspace_odt("LOCAL CONTENT"),
    )
    .unwrap();
    mark(&mut model, dir.path(), "report.odt");
    assert_eq!(model.process_with_agent(), CommandOutcome::Ok);
    model.chat().input = "Review the document".into();
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    while pending.try_recv().is_err() {
        assert!(
            std::time::Instant::now() < deadline,
            "second document request did not start"
        );
        model.poll_chat();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let confirmed = model.chat_analysis_coverage().unwrap().covered_units;
    let active = model.chat_workspace_active_range().unwrap();
    assert_eq!(
        active.unit,
        rc_runtime::analysis_sources::SourceUnit::Sections
    );
    assert_eq!(active.span.start, confirmed);
    assert!((1..24).contains(&confirmed));
    assert_eq!(model.chat_stop(), CommandOutcome::Ok);
    release.send(()).unwrap();
    settle(&mut model);

    let entry = model.workspace_recoveries().unwrap().remove(0);
    assert_eq!(entry.confirmed, confirmed);
    let notice = entry
        .pending_notice
        .expect("the interrupted request's outcome is uncertain");
    assert!(
        notice.contains("section") && !notice.contains("bytes"),
        "{notice}"
    );
    assert!(!model.workspace_edits_available());
    assert_eq!(model.chat_continue_original(), CommandOutcome::Ok);
    settle(&mut model);
    assert!(
        calls.lock().unwrap()[2]
            .contains(&format!("New sections start at section {}", confirmed + 1))
    );
    assert!(model.chat_analysis_coverage().unwrap().complete);
}

#[test]
#[ignore = "spawns a child process that is SIGKILLed; run explicitly for the real crash test"]
fn live_workspace_process_kill_helper() {
    let Ok(profile) = std::env::var("RCOMMANDER_KILL_PROFILE") else {
        return;
    };
    let Ok(workspace_path) = std::env::var("RCOMMANDER_KILL_WORKSPACE") else {
        return;
    };
    let Ok(marker) = std::env::var("RCOMMANDER_KILL_MARKER") else {
        return;
    };
    let (mut model, calls, _dir) = page_model();
    model.config_dir_override = Some(std::path::PathBuf::from(&profile));
    let workspace = std::path::PathBuf::from(&workspace_path);
    let (entered, pending) = std::sync::mpsc::channel();
    let (_release, resume) = std::sync::mpsc::channel();
    model.ai_backend = Some(Arc::new(RoutedBackend {
        content: "Confirmed section report.".into(),
        calls: calls.clone(),
        second_call: Some((entered, Mutex::new(resume))),
    }));
    std::fs::write(workspace.join("report.odt"), workspace_odt("LOCAL CONTENT")).unwrap();
    mark(&mut model, &workspace, "report.odt");
    assert_eq!(model.process_with_agent(), CommandOutcome::Ok);
    model.chat().input = "Review the document".into();
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    while pending.try_recv().is_err() {
        assert!(
            std::time::Instant::now() < deadline,
            "second document range did not start"
        );
        model.poll_chat();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let confirmed = model.chat_analysis_coverage().unwrap().covered_units;
    std::fs::write(&marker, format!("{confirmed}")).unwrap();
    // Stay inside the range request until the parent sends SIGKILL.
    std::thread::sleep(std::time::Duration::from_secs(120));
}

#[test]
#[ignore = "spawns a child process that is SIGKILLed; run explicitly for the real crash test"]
fn a_real_process_kill_during_workspace_analysis_keeps_data_and_reports_uncertainty() {
    let workspace = tempfile::tempdir().unwrap();
    let profile = tempfile::tempdir().unwrap();
    let marker = profile.path().join("kill-marker");
    let exe = std::env::current_exe().unwrap();
    let mut child = std::process::Command::new(&exe)
        .args([
            "--exact",
            "model::chat::tests::document_pages::live_workspace_process_kill_helper",
            "--ignored",
            "--nocapture",
        ])
        .env("RCOMMANDER_KILL_PROFILE", profile.path())
        .env("RCOMMANDER_KILL_WORKSPACE", workspace.path())
        .env("RCOMMANDER_KILL_MARKER", &marker)
        .spawn()
        .expect("spawn the workspace analysis child");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !marker.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        marker.exists(),
        "the child reached the in-flight range request"
    );
    let confirmed_before: u64 = std::fs::read_to_string(&marker)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(confirmed_before >= 1);
    let original = std::fs::read(workspace.path().join("report.odt")).unwrap();
    let _ = std::process::Command::new("kill")
        .arg("-9")
        .arg(child.id().to_string())
        .status();
    let status = child.wait().unwrap();
    assert!(!status.success(), "the child was killed: {status:?}");
    assert_eq!(
        std::fs::read(workspace.path().join("report.odt")).unwrap(),
        original,
        "the original workspace document bytes are preserved"
    );
    let (mut reopened, _calls, _dir) = page_model();
    reopened.config_dir_override = Some(profile.path().to_path_buf());
    let entries = reopened.workspace_recoveries().unwrap();
    assert_eq!(entries.len(), 1, "one recovery record survives the crash");
    let entry = &entries[0];
    assert_eq!(entry.confirmed, confirmed_before);
    assert_eq!(entry.state_key, "workspace.checkpoint.interrupted");
    let notice = entry
        .pending_notice
        .as_ref()
        .expect("the in-flight range outcome is uncertain after the crash");
    assert!(
        notice.contains("section") || notice.contains("uncertain") || notice.contains("section"),
        "the owner is told which range is uncertain: {notice}"
    );
    assert!(entry.total > entry.confirmed, "the analysis is incomplete");
}
/// CHAT.3b / P1.2: a complete document with more than sixteen units that fits the real
/// window is delivered whole in one request; the old 16-unit page band is not a split reason.
#[test]
fn a_complete_document_over_sixteen_units_is_sent_whole_when_it_fits() {
    if !poppler() {
        eprintln!("skipped: poppler-utils is not installed on this machine");
        return;
    }
    let (mut model, calls, dir) = small_window_model(32_768);
    let pages = long_report("WHOLE PAGE");
    std::fs::write(dir.path().join("whole.pdf"), pages).unwrap();
    mark(&mut model, dir.path(), "whole.pdf");
    analyse(&mut model, "Summarize the whole document");

    let requests = calls.lock().unwrap();
    assert_eq!(
        requests.len(),
        1,
        "the full fitting document is one request"
    );
    let body = &requests[0];
    assert!(body.contains("Complete document follows; all 20 pages are included"));
    assert!(body.contains("--- page 1 ---"));
    assert!(body.contains("--- page 20 ---"));
    assert!(body.contains("WHOLE PAGE 20:"));
    assert!(!body.contains("This request covers part of"));
    let coverage = model.chat_analysis_coverage().unwrap();
    assert!(coverage.complete, "{coverage:?}");
    assert_eq!((coverage.covered_units, coverage.total_units), (20, 20));
    assert_eq!(
        coverage.document_unit,
        Some(rc_runtime::analysis_sources::SourceUnit::Pages)
    );
}
/// P1.2/P3 cross-file scenario: a workbook and an explaining document selected in
/// one workspace are both sent in the same whole prompt when they fit together.
#[test]
fn workspace_whole_prompt_combines_workbook_and_explaining_text_in_one_request() {
    let (mut model, calls, dir) = small_window_model(16_384);
    if !model.workspace_recovery_supported() {
        return;
    }
    let sheet = format!("sheet value 1 250 Kč {}", "row ".repeat(80));
    std::fs::write(
        dir.path().join("figures.xlsx"),
        crate::model::toolchat::synthetic_xlsx_sheets(&[("Data", &sheet)]),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("notes.md"),
        "# Notes\nEXPLAINING NOTES: the figure is a quarterly total.\n",
    )
    .unwrap();
    mark(&mut model, dir.path(), "figures.xlsx");
    model.left.selection.toggle("notes.md");
    assert_eq!(model.process_with_agent(), CommandOutcome::Ok);
    model.chat().input = "Compare the workbook with the notes".into();
    assert_eq!(model.chat_send_from(Some(Side::Right)), CommandOutcome::Ok);
    settle(&mut model);
    let requests = calls.lock().unwrap();
    assert_eq!(requests.len(), 1, "both fitting files share one request");
    let body = &requests[0];
    assert!(body.contains("figures.xlsx"), "{body}");
    assert!(body.contains("notes.md"), "{body}");
    assert!(body.contains("sheet value 1 250 Kč"), "{body}");
    assert!(
        body.contains("EXPLAINING NOTES: the figure is a quarterly total."),
        "{body}"
    );
    assert!(body.contains("--- sheet range 1: Data!A1:A1 ---"), "{body}");
    assert!(
        !body.contains("xl/worksheets"),
        "container XML must not reach the model"
    );
}
/// P1.2/5: a source above the 16 MiB whole-source safety ceiling remains usable via
/// the safe progressive range path without loading a second complete copy into one
/// request.
#[test]
fn source_beyond_whole_source_ceiling_continues_through_progressive_ranges() {
    let (mut model, calls, dir) = small_window_model(4_096);
    let body = "A".repeat(16 * 1024 * 1024 + 4096);
    std::fs::write(dir.path().join("huge.txt"), &body).unwrap();
    mark(&mut model, dir.path(), "huge.txt");
    assert_eq!(model.analyze_original(), CommandOutcome::Ok);
    model.chat().input = "Summarize the huge source".into();
    assert_eq!(model.chat_send_from(Some(Side::Right)), CommandOutcome::Ok);
    settle(&mut model);
    let coverage = model.chat_analysis_coverage().unwrap_or_else(|| {
        panic!(
            "no coverage; last_error={:?} calls={:?}",
            model.last_error,
            calls.lock().unwrap().len()
        )
    });
    assert_eq!(coverage.total_bytes, body.len() as u64);
    assert!(
        coverage.covered_bytes > 0 && coverage.covered_bytes < coverage.total_bytes,
        "the first safe range must be smaller than the whole 16 MiB+ source: {coverage:?}"
    );
    assert!(!coverage.complete);
    assert!(model.chat_can_continue_analysis());
    let requests = calls.lock().unwrap();
    assert!(!requests.is_empty());
    assert!(
        requests[0].len() < body.len(),
        "the request must not contain the whole source"
    );
    assert!(requests[0].contains("AAAA"));
}
