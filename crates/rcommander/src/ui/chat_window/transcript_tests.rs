//! Where the live analysis answer belongs in the transcript.
//!
//! The answer being written belongs to the assistant message that will hold the accepted report,
//! not to a note, a question, or a finished answer. Pinning the choice keeps a commit settling the
//! same entry instead of moving the words to a new one.

use super::live_analysis_line;
use crate::model::chat::{ChatLine, Speaker};

fn line(speaker: Speaker, text: &str, streaming: bool, seq: u64) -> ChatLine {
    let mut line = ChatLine::new(speaker, text);
    line.seq = seq;
    line.streaming = streaming;
    line
}

#[test]
fn the_live_analysis_answer_belongs_to_the_last_streaming_assistant_line() {
    let lines = [
        line(Speaker::User, "question", false, 1),
        line(Speaker::Model, "older answer", false, 2),
        line(Speaker::Model, "", true, 3),
        line(Speaker::System, "note", false, 4),
    ];
    assert_eq!(live_analysis_line(&lines, true), Some(2));
    assert_eq!(
        live_analysis_line(&lines, false),
        None,
        "no provisional text means no live entry"
    );
}

#[test]
fn a_finished_or_system_line_never_carries_live_text() {
    let lines = [
        line(Speaker::User, "question", false, 1),
        line(Speaker::Model, "finished", false, 2),
        line(Speaker::System, "", true, 3),
    ];
    assert_eq!(
        live_analysis_line(&lines, true),
        None,
        "a streaming system line is not an answer"
    );
}
