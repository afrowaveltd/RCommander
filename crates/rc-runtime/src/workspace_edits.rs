//! Convert model-proposed replacements into a candidate for human review.
//!
//! A model asked to improve a working copy answers with an edit block: a JSON list of
//! `before`/`after` pairs, each anchored in the confirmed text. This module turns those answers
//! into one candidate text and nothing else — it writes no file, runs nothing and holds no
//! authorization of its own.
//!
//! The rules it enforces are the ones that make a proposal reviewable:
//!
//! - an anchor must occur exactly once inside the range that was sent to the model, so "replace
//!   the first one" can never mean the wrong one;
//! - a proposal may only touch bytes inside its own confirmed range, so a copy is never edited
//!   where nobody looked;
//! - edits must be disjoint, because two overlapping replacements are a disagreement rather than
//!   an instruction;
//! - a range written with CRLF keeps CRLF, because converting a line ending is not an improvement
//!   anybody asked for;
//! - a report without an edit block proposes nothing, and an unreadable block is a refusal with a
//!   reason rather than a silent skip.
//!
//! Two things it deliberately does not decide: whether the reports are trustworthy (the caller
//! revalidates the confirmed ranges and the source versions) and how the candidate is encoded (the
//! caller supplies UTF-8 text; a copy in another encoding is refused before it gets here).

use crate::workspace_synthesis::RangeSpan;
use serde::Deserialize;
use std::fmt;
use std::ops::Range;

const START: &str = "\u{60}\u{60}\u{60}workspace-edits";
const END: &str = "\u{60}\u{60}\u{60}";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Replacement {
    before: String,
    after: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditReportError {
    UnclosedBlock,
    MultipleBlocks,
    InvalidJson { line: usize, column: usize },
}

impl fmt::Display for EditReportError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnclosedBlock => out.write_str("The edit proposal is incomplete."),
            Self::MultipleBlocks => {
                out.write_str("The model returned multiple edit blocks for one range.")
            }
            Self::InvalidJson { line, column } => {
                write!(
                    out,
                    "Invalid replacement JSON at line {line}, column {column}."
                )
            }
        }
    }
}

fn block(report: &str) -> Result<Option<&str>, EditReportError> {
    let Some((_, rest)) = report.split_once(START) else {
        return Ok(None);
    };
    let Some((json, remainder)) = rest.split_once(END) else {
        return Err(EditReportError::UnclosedBlock);
    };
    if remainder.contains(START) {
        return Err(EditReportError::MultipleBlocks);
    }
    Ok(Some(json))
}

fn replacements(report: &str) -> Result<Option<Vec<Replacement>>, EditReportError> {
    block(report)?
        .map(|json| {
            serde_json::from_str(json).map_err(|error| EditReportError::InvalidJson {
                line: error.line(),
                column: error.column(),
            })
        })
        .transpose()
}

/// An anchor as a person can match it against the text, bounded so a long anchor stays readable.
fn quoted(anchor: &str) -> String {
    const LIMIT: usize = 60;
    let flattened: String = anchor
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .take(LIMIT)
        .collect();
    let ellipsis = if anchor.chars().count() > LIMIT {
        "…"
    } else {
        ""
    };
    format!("“{flattened}{ellipsis}”")
}

/// Check the edit protocol before the analysis commits a report. A range that
/// proposes no edits can still contain a finding. Review verifies the anchors
/// against the actual candidate source version.
pub fn validate_report(report: &str) -> Result<(), EditReportError> {
    replacements(report).map(|_| ())
}

/// Assemble proposed bytes without making any writes. Each anchor must match once in its
/// confirmed range. Disjoint edits are assembled against the same version of the copy.
pub fn candidate<'a>(
    original: &str,
    reports: impl IntoIterator<Item = (RangeSpan, &'a str)>,
) -> Result<Option<String>, String> {
    let mut changes = Vec::<(Range<usize>, String)>::new();
    for (span, report) in reports {
        let Some(replacements) = replacements(report).map_err(|error| error.to_string())? else {
            continue;
        };
        let start = usize::try_from(span.start).map_err(|error| error.to_string())?;
        let end = usize::try_from(span.end).map_err(|error| error.to_string())?;
        let text = original
            .get(start..end)
            .ok_or("The edit proposal falls outside the confirmed text range.")?;
        let crlf = text.contains("\r\n") && !text.replace("\r\n", "").contains('\n');
        for mut edit in replacements {
            if crlf {
                edit.before = crlf_text(&edit.before);
                edit.after = crlf_text(&edit.after);
            }
            if edit.before.is_empty() || edit.after == edit.before {
                return Err("An edit needs a nonempty anchor and a distinct replacement.".into());
            }
            let offset = text.find(&edit.before).ok_or_else(|| {
                // Diagnosable, because the person reading it has to act: a refusal that says only
                // "not found" cannot be told apart from a truncated range, a wrong file or a model
                // that answered about text it was never sent.
                format!(
                    "The proposed anchor {} was not found inside the confirmed range {}..{}.",
                    quoted(&edit.before),
                    span.start,
                    span.end
                )
            })?;
            let next_char = offset + edit.before.chars().next().unwrap().len_utf8();
            if text[next_char..].contains(&edit.before) {
                return Err(format!(
                    "The proposed anchor {} occurs more than once in the confirmed range {}..{}; \
                     name a longer, unique anchor.",
                    quoted(&edit.before),
                    span.start,
                    span.end
                ));
            }
            let absolute = start + offset;
            changes.push((absolute..absolute + edit.before.len(), edit.after));
        }
    }
    if changes.is_empty() {
        return Ok(None);
    }
    changes.sort_by_key(|(range, _)| range.start);
    if changes
        .windows(2)
        .any(|pair| pair[0].0.end > pair[1].0.start)
    {
        return Err("Some of the proposed edits overlap.".into());
    }
    let mut result = original.to_owned();
    for (range, new) in changes.into_iter().rev() {
        result.replace_range(range, &new);
    }
    Ok(Some(result))
}

fn crlf_text(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(before: &str, after: &str) -> String {
        let json = serde_json::json!([{"before": before, "after": after}]);
        format!("Suggested change\n{START}\n{json}\n{END}")
    }

    #[test]
    fn separate_ranges_only_replace_their_approved_text_and_preserve_line_endings() {
        let text = "first č\r\nsecond 🙂\r\nend";
        let boundary = "first č\r\n".len() as u64;
        let first = report("first č\n", "FIRST č\n");
        let second = report("second 🙂\n", "SECOND 🙂\n");
        let spans = [
            (
                RangeSpan {
                    start: 0,
                    end: boundary,
                },
                first.as_str(),
            ),
            (
                RangeSpan {
                    start: boundary,
                    end: text.len() as u64,
                },
                second.as_str(),
            ),
        ];
        assert_eq!(
            candidate(text, spans).unwrap().as_deref(),
            Some("FIRST č\r\nSECOND 🙂\r\nend")
        );
        assert!(candidate(text, [(spans[0].0, second.as_str())]).is_err());
    }

    #[test]
    fn ambiguous_and_overlapping_edits_are_refused() {
        let text = "abcdef aaa";
        let span = RangeSpan {
            start: 0,
            end: text.len() as u64,
        };
        assert!(candidate(text, [(span, report("aa", "b").as_str())]).is_err());
        assert!(
            candidate(
                text,
                [
                    (span, report("abc", "new").as_str()),
                    (span, report("cde", "other").as_str()),
                ]
            )
            .is_err()
        );
    }

    #[test]
    fn a_refused_anchor_names_the_range_and_the_text_that_was_not_found() {
        // The person who reads the refusal has to act on it: "not found" alone cannot be told apart
        // from a truncated range, the wrong file, or a model answering about text it never saw.
        let text = "alpha beta\ngamma delta\n";
        let second = RangeSpan {
            start: 11,
            end: text.len() as u64,
        };
        let error = candidate(
            text,
            [(second, report("alpha beta", "ALPHA BETA").as_str())],
        )
        .expect_err("an anchor from the other range must be refused");
        assert!(error.contains("“alpha beta”"), "{error}");
        assert!(
            error.contains(&format!("{}..{}", second.start, second.end)),
            "the refused range is named: {error}"
        );
        assert!(
            error.contains("confirmed range"),
            "the sentence still says what the anchor was checked against: {error}"
        );

        // A long anchor is bounded and control characters cannot break the sentence.
        let long = "x".repeat(200);
        let error = candidate(text, [(second, report(&long, "y").as_str())])
            .expect_err("a missing long anchor is refused");
        assert!(error.contains('…'), "a long anchor is shortened: {error}");
        assert!(error.chars().count() < 200, "{error}");

        // A repeated anchor says so and names the range too.
        let text = "aa aa";
        let span = RangeSpan {
            start: 0,
            end: text.len() as u64,
        };
        let error = candidate(text, [(span, report("aa", "bb").as_str())]).unwrap_err();
        assert!(error.contains("more than once"), "{error}");
        assert!(error.contains("0..5"), "{error}");
    }

    #[test]
    fn a_report_without_an_edit_block_proposes_nothing() {
        let text = "unchanged\n";
        let span = RangeSpan {
            start: 0,
            end: text.len() as u64,
        };
        assert_eq!(
            candidate(text, [(span, "This range needs no edits.")])
                .unwrap()
                .as_deref(),
            None
        );
        assert_eq!(candidate(text, []).unwrap().as_deref(), None);
    }

    #[test]
    fn unusable_edit_blocks_are_refused_with_their_reason() {
        let text = "alpha beta gamma";
        let span = RangeSpan {
            start: 0,
            end: text.len() as u64,
        };
        // A block that never closes cannot be read as an answer.
        let unterminated = format!("proposal\n{START}\n[\n");
        assert!(
            candidate(text, [(span, unterminated.as_str())])
                .unwrap_err()
                .contains("incomplete")
        );
        // Two blocks for one range is a disagreement, not a second opinion.
        let repeated = format!("{}\n{}", report("alpha", "ALPHA"), report("beta", "BETA"));
        assert!(
            candidate(text, [(span, repeated.as_str())])
                .unwrap_err()
                .contains("multiple")
        );
        // An anchor that is not in the confirmed range is not an edit of this file.
        assert!(
            candidate(text, [(span, report("delta", "DELTA").as_str())])
                .unwrap_err()
                .contains("not found")
        );
        // A replacement that changes nothing is a mistake worth reporting.
        assert!(candidate(text, [(span, report("alpha", "alpha").as_str())]).is_err());
        // An empty anchor would match everywhere.
        assert!(candidate(text, [(span, report("", "x").as_str())]).is_err());
        // Text outside the confirmed range is not edited.
        let inside = RangeSpan { start: 6, end: 10 };
        assert!(candidate(text, [(inside, report("alpha", "ALPHA").as_str())]).is_err());
    }

    #[test]
    fn the_protocol_names_which_part_of_the_block_was_unusable() {
        // The window must be able to tell these refusals apart, so the type carries
        // the reason rather than only a message the caller has to re-read.
        let unclosed = format!("proposal\n{START}\n[\n");
        assert_eq!(
            validate_report(&unclosed),
            Err(EditReportError::UnclosedBlock)
        );
        let repeated = format!("{}\n{}", report("alpha", "ALPHA"), report("beta", "BETA"));
        assert_eq!(
            validate_report(&repeated),
            Err(EditReportError::MultipleBlocks)
        );
        // A malformed replacement reports a real position in its own JSON, so a
        // regression to a placeholder would not read as a located answer.
        let malformed = format!("proposal\n{START}\n[{{}}, ...]\n{END}");
        match validate_report(&malformed) {
            Err(EditReportError::InvalidJson { line, column }) => {
                assert!(line >= 1, "line {line} is not a position in the block");
                assert!(
                    column >= 1,
                    "column {column} is not a position in the block"
                );
            }
            other => panic!("expected invalid replacement JSON, got {other:?}"),
        }
        // A complete block, and a report that proposes nothing, are both usable.
        assert_eq!(validate_report(&report("alpha", "ALPHA")), Ok(()));
        assert_eq!(validate_report("This range needs no edits."), Ok(()));
    }
}
