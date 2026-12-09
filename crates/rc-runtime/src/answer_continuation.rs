//! Answer-preserving continuation of a generation that stopped at its allowance.
//!
//! A provider that reaches its output allowance does not produce a failure: it produces *most of
//! an answer* and a finish reason that says so. Until this module existed RCommander threw that
//! text away. A progressive-analysis stage and a final synthesis had only two tools — discard the
//! partial text and pay to regenerate the stage from its beginning with a wider allowance, or fail
//! the turn — and the owner's own long synthesis run ended exactly that way: a detailed answer,
//! visibly cut off, reported as "the provider reason length".
//!
//! The mechanism here is deliberately small and has no I/O:
//!
//! * [`classify`] reads the provider's finish reason into the one distinction that matters —
//!   finished, stopped at an allowance, or stopped for a reason more room would not change;
//! * [`Boundary`] reads where an answer stopped from the answer's own Markdown, so the next
//!   request can say what to continue;
//! * [`append`] joins a continuation onto the text already accepted, and its only destructive act
//!   is dropping a *repeat it can establish* at the boundary;
//! * [`Continuation`] is the bounded guard: attempts, progress and repetition, so a model that
//!   answers nothing new cannot be paid for indefinitely.
//!
//! Two rules keep the join honest. Nothing already accepted is ever rewritten, only text that
//! arrives for this continuation is trimmed. And the join never reflows the answer: the model was
//! asked to continue at character level, so its own whitespace is kept, and a space is inserted
//! only where the provider plainly dropped the boundary space and a word did not reach the owner.
//!
//! What this module does *not* decide is whether a continuation may be requested at all: provider
//! admission, quota, disclosure consent and source versions keep their existing owners, and this
//! one asks its caller for the outcome of every check it cannot perform itself.

use rc_llm::Message;

/// Why one generation ended, read from the provider's own finish reason.
///
/// This is the same distinction progressive analysis and synthesis already made; it lives here so
/// that ordinary chat, a range report and a final synthesis cannot disagree about what `length`
/// means.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Completion {
    /// The provider finished normally and the answer is whole.
    Complete,
    /// The provider stopped at a generation allowance; the text so far is most of an answer.
    AtAllowance { reason: String },
    /// The provider stopped for a reason a wider allowance would not change.
    Stopped { reason: String },
}

impl Completion {
    /// True when the answer is known to be cut short.
    pub fn is_incomplete(&self) -> bool {
        matches!(self, Completion::AtAllowance { .. })
    }
}

/// The provider finish reasons that mean "the allowance ran out".
///
/// `length` is the OpenAI-style spelling; Ollama reports `length` as well. The `max_` forms are
/// what some OpenAI-compatible servers send for the same fact. One list, so no path can accept a
/// reason another path rejects.
pub const ALLOWANCE_REASONS: [&str; 3] = ["length", "max_tokens", "max_output_tokens"];

/// True when `reason` names an exhausted generation allowance.
pub fn is_allowance_reason(reason: &str) -> bool {
    ALLOWANCE_REASONS.contains(&reason)
}

/// Classify one generation from the provider's own finish reason and reported usage.
///
/// The usage fallback is not a guess about the answer: it applies only when the provider stated no
/// reason at all *and* reported generating at least the whole allowance it was given, which is the
/// one explanation the numbers support. A provider that reports neither stays [`Completion::Complete`],
/// because inventing a truncation the provider never announced would be as false as ignoring one
/// it did.
pub fn classify(
    done_reason: Option<&str>,
    answer_tokens: Option<u64>,
    allowance: u64,
) -> Completion {
    match done_reason {
        Some("stop") => Completion::Complete,
        Some(reason) if is_allowance_reason(reason) => Completion::AtAllowance {
            reason: reason.to_string(),
        },
        Some(reason) => Completion::Stopped {
            reason: reason.to_string(),
        },
        None if allowance > 0 && answer_tokens.is_some_and(|tokens| tokens >= allowance) => {
            Completion::AtAllowance {
                reason: "allowance".to_string(),
            }
        }
        None => Completion::Complete,
    }
}

/// What the last character of an answer is, which decides how the next segment joins it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Trailing {
    /// Nothing was produced yet.
    #[default]
    Empty,
    /// Whitespace, so a continuation needs none of its own.
    Whitespace,
    /// A word character, so a continuation may be the rest of that word or the next one.
    Word,
    /// Punctuation or a symbol.
    Punctuation,
}

/// Where an answer stopped, as far as its own Markdown says.
///
/// This is descriptive, never corrective: the answer is not repaired here. It exists so the
/// continuation request can tell the model what it was in the middle of, which is the difference
/// between "continue" and a fresh paragraph that repeats the table header.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Boundary {
    /// The fenced code block still open at the end of the answer, when there is one.
    pub open_fence: Option<OpenFence>,
    /// True when the last non-empty line is part of a Markdown table.
    pub in_table: bool,
    /// What the answer's last character is.
    pub trailing: Trailing,
}

impl Boundary {
    /// Read the boundary of `text`.
    pub fn of(text: &str) -> Self {
        let mut open: Option<OpenFence> = None;
        let mut last_line = "";
        for line in text.lines() {
            let trimmed = line.trim_start();
            if let Some(fence) = OpenFence::opening(trimmed) {
                match &open {
                    Some(current) if current.closes(trimmed, fence.marker, fence.length) => {
                        open = None;
                    }
                    None => open = Some(fence),
                    // A different marker inside an open block is code, not a new block.
                    Some(_) => {}
                }
                last_line = line;
                continue;
            }
            if !trimmed.is_empty() {
                last_line = line;
            }
        }
        let trailing = match text.chars().last() {
            None => Trailing::Empty,
            Some(character) if character.is_whitespace() => Trailing::Whitespace,
            Some(character) if is_word_char(character) => Trailing::Word,
            Some(_) => Trailing::Punctuation,
        };
        // A table row is recognised only outside a code block: the pipes inside a shell pipeline
        // are not a table, and telling the model otherwise would make it repeat a header.
        let in_table = open.is_none() && is_table_row(last_line);
        Self {
            open_fence: open,
            in_table,
            trailing,
        }
    }
}

/// A fenced code block that is still open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenFence {
    /// The fence character: `` ` `` or `~`.
    pub marker: char,
    /// How many of them opened the block.
    pub length: usize,
    /// The info string after the opening fence, when there was one.
    pub info: String,
}

impl OpenFence {
    /// Read a fence opening or closing from one already-trimmed line.
    fn opening(trimmed: &str) -> Option<Self> {
        let marker = trimmed.chars().next().filter(|c| *c == '`' || *c == '~')?;
        let length = trimmed.chars().take_while(|c| *c == marker).count();
        if length < 3 {
            return None;
        }
        let info = trimmed[length * marker.len_utf8()..].trim().to_string();
        Some(Self {
            marker,
            length,
            info,
        })
    }

    /// True when `trimmed` closes this block: the same marker, at least as long, and no info.
    fn closes(&self, trimmed: &str, marker: char, length: usize) -> bool {
        marker == self.marker
            && length >= self.length
            && trimmed[length * marker.len_utf8()..].trim().is_empty()
    }

    /// The fence an answer has to be told about, in words the model can act on.
    fn language(&self) -> &str {
        self.info
            .split_whitespace()
            .next()
            .filter(|_| !self.info.is_empty())
            .unwrap_or("")
    }
}

/// True when `line` looks like a Markdown table row.
fn is_table_row(line: &str) -> bool {
    let trimmed = line.trim();
    if !trimmed.starts_with('|') {
        return false;
    }
    trimmed.len() > 1 && trimmed[1..].contains('|')
}

/// Bytes of the answer's tail scanned for a boundary repeat.
///
/// An echo longer than this is not a plausible restart, and a scan bounded here keeps the join
/// cost constant no matter how long the answer became.
const REPEAT_SCAN_CHARS: usize = 512;

/// Shortest overlap that is treated as an established repeat when it begins a line.
///
/// A model that restarts its output from a line boundary is repeating itself by construction: it
/// is the shape a continuation takes when the provider re-emits the last complete line. Eight
/// characters is longer than a Czech or Arabic article and shorter than a clause.
pub const MIN_LINE_REPEAT_CHARS: usize = 8;

/// Shortest overlap that is treated as an established repeat in the middle of a line.
///
/// Inline, an eight-character match is ambiguous — "the document" can end one sentence and begin
/// the next — so the threshold is four times higher. Below it the answer keeps a visible repeat
/// rather than risk deleting content that was meant to be there.
pub const MIN_INLINE_REPEAT_CHARS: usize = 32;

/// Bytes a continuation must add before it counts as progress.
pub const MIN_PROGRESS_CHARS: usize = 8;

/// What appending one continuation did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Joined {
    /// Bytes accepted from the continuation.
    pub appended: usize,
    /// Bytes dropped because they repeated the boundary already accepted.
    pub repeated: usize,
}

impl Joined {
    /// True when the continuation carried new text rather than a restart.
    pub fn progressed(&self) -> bool {
        self.appended >= MIN_PROGRESS_CHARS
    }
}

/// The last `chars` characters of `text`, as a slice that starts on a character boundary.
pub fn tail(text: &str, chars: usize) -> &str {
    if chars == 0 {
        return "";
    }
    let count = text.chars().count();
    if count <= chars {
        return text;
    }
    let start = text
        .char_indices()
        .nth(count - chars)
        .map_or(0, |(index, _)| index);
    &text[start..]
}

/// Append a continuation to an answer, dropping only a repeat that can be established.
///
/// Rules, in order:
///
/// 1. a suffix of `answer` that also begins `continuation` is a repeat when it starts a line and
///    is at least [`MIN_LINE_REPEAT_CHARS`] long, or when it starts after whitespace and is at
///    least [`MIN_INLINE_REPEAT_CHARS`] long. The longest such suffix is used, so the join point
///    is the model's own restart point rather than a coincidence inside it;
/// 2. otherwise nothing is dropped;
/// 3. nothing is *inserted* either. A model asked to continue at character level emits the
///    boundary space itself as part of its next token, so adding one would weld a space into the
///    middle of a split word — and a continuation that begins inside a word ("…a continu" +
///    "ation of…") is exactly what a character-level continuation produces. Inventing a space
///    there is a corruption this module must not perform; [`Boundary::trailing`] reports the case
///    instead, so a surface can say the join point was inside a word.
///
/// Nothing already in `answer` is rewritten, reflowed or trimmed.
pub fn append(answer: &mut String, continuation: &str) -> Joined {
    if continuation.is_empty() {
        return Joined::default();
    }
    let kept = match repeat_chars(answer, continuation) {
        Some(repeat) => {
            let offset = continuation
                .char_indices()
                .nth(repeat)
                .map_or(continuation.len(), |(index, _)| index);
            &continuation[offset..]
        }
        None => continuation,
    };
    let joined = Joined {
        appended: kept.len(),
        repeated: continuation.len() - kept.len(),
    };
    answer.push_str(kept);
    joined
}

/// True when `character` is a word character for the purposes of joining.
fn is_word_char(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

/// Count the characters of `continuation` that repeat the end of `answer`.
///
/// Returns the length in characters of the longest established repeat, or `None`.
fn repeat_chars(answer: &str, continuation: &str) -> Option<usize> {
    if answer.is_empty() {
        return None;
    }
    let window = tail(answer, REPEAT_SCAN_CHARS);
    let window_chars = window.chars().count();
    let available = continuation.chars().count().min(window_chars);
    if available < MIN_LINE_REPEAT_CHARS {
        return None;
    }
    for count in (MIN_LINE_REPEAT_CHARS..=available).rev() {
        let suffix = tail(window, count);
        let prefix = tail(&continuation[..char_offset(continuation, count)], count);
        if prefix.len() < suffix.len() {
            continue;
        }
        if suffix != prefix {
            continue;
        }
        // Where the repeat starts, measured in the answer rather than in the window.
        let start = answer.len() - suffix.len();
        let begins_line = start == 0 || answer.as_bytes()[start - 1] == b'\n';
        let begins_word = starts_after_whitespace(answer, start);
        let strong = begins_line && count >= MIN_LINE_REPEAT_CHARS;
        let inline = begins_word && count >= MIN_INLINE_REPEAT_CHARS;
        if strong || inline {
            return Some(count);
        }
    }
    None
}

/// Byte offset of the `count`-th character of `text`.
fn char_offset(text: &str, count: usize) -> usize {
    text.char_indices()
        .nth(count)
        .map_or(text.len(), |(index, _)| index)
}

/// True when `offset` is zero or the byte before it is whitespace.
fn starts_after_whitespace(text: &str, offset: usize) -> bool {
    if offset == 0 {
        return true;
    }
    text[..offset]
        .chars()
        .next_back()
        .is_some_and(char::is_whitespace)
}

/// Why a continuation must not be requested again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    /// The bounded attempt count was used.
    AttemptsUsed,
    /// The continuation added less than [`MIN_PROGRESS_CHARS`] twice running.
    NoProgress,
    /// The continuation repeated the previous one verbatim.
    Repeated,
}

impl StopReason {
    /// Localisation key for a surface that reports one.
    pub fn key(self) -> &'static str {
        match self {
            StopReason::AttemptsUsed => "workspace.continuation.stop.attempts",
            StopReason::NoProgress => "workspace.continuation.stop.no_progress",
            StopReason::Repeated => "workspace.continuation.stop.repeated",
        }
    }
}

/// The bounded guard on how many times one answer may be continued.
///
/// It counts and judges; it never requests anything. A caller that also has to check quota,
/// consent or source versions does so between [`Continuation::observe`] returning `Ok` and its
/// next request, which is why this type has no reference to a provider.
#[derive(Clone, Debug)]
pub struct Continuation {
    attempts: u32,
    max_attempts: u32,
    stalled: u32,
    last: Option<u64>,
}

impl Continuation {
    /// A guard allowing at most `max_attempts` continuations after the first segment.
    pub fn new(max_attempts: u32) -> Self {
        Self {
            attempts: 0,
            max_attempts,
            stalled: 0,
            last: None,
        }
    }

    /// How many continuations have been accepted.
    pub fn attempts(&self) -> u32 {
        self.attempts
    }

    /// True when one more continuation is still permitted by the attempt count.
    pub fn may_continue(&self) -> bool {
        self.attempts < self.max_attempts
    }

    /// True when `segment` repeats the previous continuation verbatim.
    ///
    /// Asked *before* the segment is appended, because a repeat must not reach the answer at all:
    /// detecting it afterwards would leave the owner reading the same sentence twice. Two identical
    /// segments are a repetition even when the join would trim part of them, because what the model
    /// did was start again rather than continue.
    pub fn repeats(&self, segment: &str) -> bool {
        self.last == Some(digest_of(segment.trim()))
    }

    /// Record one accepted continuation and decide whether another may be requested.
    ///
    /// `segment` is the continuation exactly as the provider sent it, before the join trimmed it.
    /// Callers check [`Self::repeats`] first; this records it for the next comparison.
    pub fn observe(&mut self, joined: Joined, segment: &str) -> Result<(), StopReason> {
        self.attempts += 1;
        self.last = Some(digest_of(segment.trim()));
        if !joined.progressed() {
            self.stalled += 1;
            if self.stalled >= 2 {
                return Err(StopReason::NoProgress);
            }
        } else {
            self.stalled = 0;
        }
        if !self.may_continue() {
            return Err(StopReason::AttemptsUsed);
        }
        Ok(())
    }
}

/// A stable 64-bit digest of one continuation, for detecting a verbatim repeat.
///
/// An FNV-1a hash is enough here: the question is whether two segments the same model produced in
/// the same turn are identical, not whether an attacker can forge one.
fn digest_of(text: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// What a continuation request says, given where the answer stopped.
///
/// The wording is part of the request, in English like every other analysis instruction, and each
/// case exists because the failure it prevents was observed: a repeated table header, a code block
/// closed early to look finished, and a paragraph restarted instead of finished.
pub fn continuation_instruction(boundary: &Boundary) -> String {
    let mut instruction = String::from(
        "The text above is your answer so far, cut off by the generation limit. Continue it from \
         exactly the character where it stops. Begin with the next character the answer needs and \
         do not repeat anything that is already above. Do not summarise, do not start again, do not \
         add a preamble and do not describe what you are doing.",
    );
    if let Some(fence) = &boundary.open_fence {
        let language = fence.language();
        instruction.push_str(&format!(
            " You stopped inside an open code block ({}). Continue that block's code at the exact \
             point it stopped, repeat no line that is already above, and do not close the block \
             until the code is complete.",
            if language.is_empty() {
                "no language label".to_string()
            } else {
                format!("language {language}")
            }
        ));
    } else if boundary.in_table {
        instruction.push_str(
            " You stopped in the middle of a Markdown table. Continue with the next row only: do \
             not repeat the header, the separator row or any row that is already above.",
        );
    } else if boundary.trailing == Trailing::Word {
        // The answer stopped on a word character, so the join point may be inside a word. Saying
        // so is what lets the model emit the boundary space itself instead of RCommander guessing
        // one into the middle of a split word.
        instruction.push_str(
            " You stopped on a word character, possibly in the middle of a word. Begin with the \
             exact next character the answer needs, including a space if one belongs there.",
        );
    }
    instruction
}

/// The messages of a continuation request.
///
/// The stage's own system instruction and payload are kept — the model has no memory of them —
/// followed by the answer so far as an assistant turn and the instruction to continue it. The
/// answer is carried as its own tail, which is what keeps a long answer from forcing the whole
/// prompt to be re-sent inside a small window.
pub fn continuation_messages(
    system: String,
    payload: String,
    answer_tail: &str,
    boundary: &Boundary,
) -> Vec<Message> {
    vec![
        Message::system(system),
        Message::user(payload),
        Message::assistant(answer_tail.to_string()),
        Message::user(continuation_instruction(boundary)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn joined(answer: &mut String, continuation: &str) -> Joined {
        append(answer, continuation)
    }

    /// Join and assert that nothing was trimmed or inserted at the boundary.
    fn join_is_verbatim(answer: &mut String, continuation: &str) {
        let before = answer.clone();
        let join = joined(answer, continuation);
        assert_eq!(join.repeated, 0, "{continuation:?}");
        assert_eq!(answer.as_str(), format!("{before}{continuation}"));
    }

    #[test]
    fn a_normal_finish_is_complete_and_a_named_length_is_not() {
        assert_eq!(classify(Some("stop"), Some(10), 100), Completion::Complete);
        for reason in ALLOWANCE_REASONS {
            assert_eq!(
                classify(Some(reason), Some(100), 100),
                Completion::AtAllowance {
                    reason: reason.to_string()
                },
                "{reason}"
            );
        }
        assert_eq!(
            classify(Some("content_filter"), None, 100),
            Completion::Stopped {
                reason: "content_filter".to_string()
            }
        );
        // A provider that states nothing and reports no usage is not called truncated.
        assert_eq!(classify(None, None, 100), Completion::Complete);
    }

    /// The usage fallback is not a guess: it needs a full allowance *and* no stated reason.
    #[test]
    fn an_unstated_reason_is_read_from_usage_only_when_the_allowance_was_used() {
        assert_eq!(
            classify(None, Some(128), 128),
            Completion::AtAllowance {
                reason: "allowance".to_string()
            }
        );
        assert_eq!(classify(None, Some(12), 128), Completion::Complete);
        assert_eq!(classify(None, Some(12), 0), Completion::Complete);
    }

    #[test]
    fn plain_text_continuation_joins_verbatim() {
        let mut answer = String::from("The function reads the file and");
        let join = joined(&mut answer, " returns its length.");
        assert_eq!(
            answer,
            "The function reads the file and returns its length."
        );
        assert_eq!(join.repeated, 0);
        assert!(join.progressed());
        assert!(!answer.contains("  "), "{answer}");
    }

    /// A continuation that already carries its own leading space keeps exactly that space.
    #[test]
    fn a_provided_boundary_space_is_not_doubled() {
        let mut answer = String::from("The function reads the file and");
        joined(&mut answer, " returns its length.");
        assert!(!answer.contains("  "), "{answer}");
    }

    /// Stopping in the middle of a word is the case a space would corrupt, so none is invented.
    #[test]
    fn a_split_word_joins_without_an_invented_space() {
        let mut answer = String::from("The value is called a continu");
        join_is_verbatim(&mut answer, "ation of the previous one.");
        assert_eq!(
            answer,
            "The value is called a continuation of the previous one."
        );
    }

    /// A provider that dropped the boundary space is reported, not silently repaired into a
    /// split word: the answer keeps exactly what arrived.
    #[test]
    fn a_dropped_boundary_space_is_left_to_the_provider() {
        let mut answer = String::from("The function reads the file and");
        let join = joined(&mut answer, "returns its length.");
        assert_eq!(answer, "The function reads the file andreturns its length.");
        assert_eq!(join.repeated, 0);
        // The boundary is still described, so a surface can name where the join happened.
        assert_eq!(Boundary::of("ends in a word").trailing, Trailing::Word);
    }

    #[test]
    fn a_line_aligned_repeat_is_dropped() {
        let mut answer = String::from("First line.\nsecond line that is long\n");
        let join = joined(&mut answer, "second line that is long\nthird line.");
        assert_eq!(answer, "First line.\nsecond line that is long\nthird line.");
        assert_eq!(join.repeated, "second line that is long\n".len());
        assert!(join.progressed());
    }

    #[test]
    fn a_short_inline_match_is_kept_because_it_may_be_legitimate() {
        // "the document" ends one clause and begins the next; deleting it would lose the text.
        let mut answer = String::from("You can call the document");
        let join = joined(&mut answer, " the document is a Markdown file.");
        assert_eq!(
            answer,
            "You can call the document the document is a Markdown file."
        );
        assert_eq!(join.repeated, 0);
    }

    #[test]
    fn a_long_inline_repeat_is_dropped_at_a_word_boundary() {
        // 19 characters: below the inline threshold, so the repeat is kept.
        let mut answer =
            String::from("The reader validates the target before every read of a range in the set");
        let repeated = "of a range in the set";
        let join = joined(&mut answer, &format!("{repeated}, then it commits."));
        assert_eq!(join.repeated, 0);

        // 41 characters: long enough that a coincidence is implausible.
        let mut answer = String::from(
            "The reader validates the target and the policy before every read of a range and then",
        );
        let repeated = "before every read of a range and then";
        assert!(repeated.chars().count() >= MIN_INLINE_REPEAT_CHARS);
        let join = joined(&mut answer, &format!("{repeated} commits the finding."));
        assert_eq!(join.repeated, repeated.len());
        assert_eq!(
            answer,
            "The reader validates the target and the policy before every read of a range and then commits the finding."
        );
    }

    /// The table case the owner's run actually hit: a continuation must not re-emit the header.
    #[test]
    fn a_continuation_mid_table_continues_the_row_without_a_new_header() {
        let mut answer = String::from(
            "| Risk | Evidence |\n| --- | --- |\n| Silent truncation | The provider reported",
        );
        let boundary = Boundary::of(&answer);
        assert!(boundary.in_table);
        joined(
            &mut answer,
            " the finish reason length. |\n| Lost findings | None observed. |",
        );
        assert_eq!(
            answer,
            "| Risk | Evidence |\n| --- | --- |\n| Silent truncation | The provider reported the finish reason length. |\n| Lost findings | None observed. |"
        );
        for line in answer.lines().skip(2) {
            assert!(line.starts_with('|'), "{line}");
        }
        // The header appears exactly once.
        assert_eq!(answer.matches("| Risk |").count(), 1);
    }

    /// A code block that is still open is reported as such, so the next request can say so.
    #[test]
    fn an_unterminated_code_block_is_recognised_at_the_boundary() {
        let boundary = Boundary::of("Text.\n\n```rust\nfn read() -> u64 {\n    42");
        let fence = boundary.open_fence.as_ref().expect("an open fence");
        assert_eq!(fence.marker, '`');
        assert_eq!(fence.length, 3);
        assert_eq!(fence.language(), "rust");
        assert_eq!(boundary.trailing, Trailing::Word);
        let instruction = continuation_instruction(&boundary);
        assert!(instruction.contains("open code block"), "{instruction}");
        assert!(instruction.contains("rust"), "{instruction}");
    }

    #[test]
    fn a_closed_code_block_is_not_reported_as_open() {
        let boundary = Boundary::of("```rust\nfn small() {}\n```\nAfter the block.");
        assert_eq!(boundary.open_fence, None);
        assert_eq!(boundary.trailing, Trailing::Punctuation);
    }

    /// A longer fence closes a shorter one, and a different marker does not.
    #[test]
    fn fences_close_only_on_their_own_marker() {
        let longer = Boundary::of("````md\n```rust\nfn inner() {}\n```\nstill inside");
        assert!(longer.open_fence.is_some(), "four backticks are still open");
        let tildes = Boundary::of("```md\n~~~\nnot a close\n```\nafter");
        assert_eq!(tildes.open_fence, None);
    }

    /// Pipes inside a shell block are not a Markdown table.
    #[test]
    fn pipes_inside_a_code_block_are_not_a_table() {
        let boundary = Boundary::of("```sh\ncat file | head");
        assert!(!boundary.in_table);
        assert!(boundary.open_fence.is_some());
    }

    #[test]
    fn a_continuation_inside_a_code_block_does_not_invent_a_space() {
        let mut answer = String::from("```rust\nlet total = a +");
        joined(&mut answer, "b;\n```");
        assert_eq!(answer, "```rust\nlet total = a +b;\n```");
    }

    /// A multi-byte character split by the boundary must not be re-encoded or dropped.
    #[test]
    fn unicode_survives_the_join() {
        let mut answer =
            String::from("Soubor obsahuje české znaky: příliš žluťoučký kůň úpěl ďábelské");
        joined(&mut answer, " ódy.");
        assert_eq!(
            answer,
            "Soubor obsahuje české znaky: příliš žluťoučký kůň úpěl ďábelské ódy."
        );
        assert!(answer.is_char_boundary(answer.len()));

        let mut arabic = String::from("يقرأ البرنامج الملف ويحسب");
        joined(&mut arabic, " عدد الأسطر في النص العربي.");
        assert_eq!(
            arabic,
            "يقرأ البرنامج الملف ويحسب عدد الأسطر في النص العربي."
        );
    }

    /// A repeat is detected before it reaches the answer, not after.
    #[test]
    fn a_verbatim_repeat_continuation_is_detected_before_it_is_appended() {
        let mut guard = Continuation::new(3);
        let repeat = " the same sentence, again";
        assert!(
            !guard.repeats(repeat),
            "the first continuation is not a repeat of anything"
        );
        let mut answer = String::from("An answer that stopped");
        let join = joined(&mut answer, repeat);
        assert_eq!(guard.observe(join, repeat), Ok(()));
        // The same continuation again is a repetition, and the caller stops before joining it.
        assert!(guard.repeats(repeat));
        assert!(
            guard.repeats(&format!("{repeat}  ")),
            "whitespace is not a difference"
        );
        assert!(!guard.repeats(" a different continuation"));
    }

    #[test]
    fn two_stalled_continuations_end_the_answer() {
        let mut guard = Continuation::new(5);
        let mut answer = String::from("A sentence that was cut");
        // A continuation with almost nothing new.
        let join = joined(&mut answer, " off");
        assert_eq!(guard.observe(join, " off"), Ok(()));
        let join = joined(&mut answer, " here");
        assert_eq!(guard.observe(join, " here"), Err(StopReason::NoProgress));
        assert!(!join.progressed());
    }

    /// The attempt count bounds how many continuations are requested, and the guard says so on the
    /// observation that used the last one: the text is still accepted, the next request is not.
    #[test]
    fn the_attempt_count_is_a_bound_and_not_a_target() {
        let mut guard = Continuation::new(2);
        let mut segments = Vec::new();
        for index in 0..2 {
            assert!(guard.may_continue(), "{index}");
            segments.push(format!(" continued sentence number {index} here."));
        }
        let mut answer = String::new();
        let first = joined(&mut answer, &segments[0]);
        assert_eq!(guard.observe(first, &segments[0]), Ok(()));
        assert!(
            guard.may_continue(),
            "one continuation of two is still allowed"
        );
        let second = joined(&mut answer, &segments[1]);
        assert_eq!(
            guard.observe(second, &segments[1]),
            Err(StopReason::AttemptsUsed),
            "the second continuation is the last one this guard permits"
        );
        assert!(!guard.may_continue());
        assert_eq!(guard.attempts(), 2);
        // Both continuations are in the answer: the bound stops the next request, never the text.
        assert!(answer.contains("sentence number 0"), "{answer}");
        assert!(answer.contains("sentence number 1"), "{answer}");
    }

    #[test]
    fn a_guard_with_no_attempts_permits_none() {
        let guard = Continuation::new(0);
        assert!(!guard.may_continue());
    }

    /// The tail carried into the next request is bounded and never cuts a character.
    #[test]
    fn the_carried_tail_is_bounded_and_stays_on_a_character_boundary() {
        let text = "příliš žluťoučký kůň úpěl ďábelské ódy";
        for chars in [0usize, 1, 5, 40, 400] {
            let sliced = tail(text, chars);
            assert!(sliced.is_char_boundary(0));
            assert!(text.ends_with(sliced), "{sliced:?}");
            assert!(sliced.chars().count() <= chars, "{sliced:?}");
        }
        assert_eq!(tail(text, 0), "");
    }

    #[test]
    fn the_continuation_request_carries_the_answer_so_far_and_the_instruction() {
        let mut answer = String::from("| A | B |\n| --- | --- |\n| one |");
        let boundary = Boundary::of(&answer);
        joined(&mut answer, " two |");
        let messages = continuation_messages(
            "system instruction".to_string(),
            "objective and evidence".to_string(),
            &answer,
            &boundary,
        );
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[0].role, rc_llm::Role::System);
        assert_eq!(messages[1].role, rc_llm::Role::User);
        assert_eq!(messages[2].role, rc_llm::Role::Assistant);
        assert!(
            messages[2].content.contains("| one | two |"),
            "{}",
            messages[2].content
        );
        assert_eq!(messages[3].role, rc_llm::Role::User);
        assert!(
            messages[3].content.contains("Markdown table"),
            "{}",
            messages[3].content
        );
    }

    /// Every stop reason has its own key, so a surface can say which one happened.
    #[test]
    fn every_stop_reason_is_reportable() {
        let keys = [
            StopReason::AttemptsUsed.key(),
            StopReason::NoProgress.key(),
            StopReason::Repeated.key(),
        ];
        for key in keys {
            assert!(key.starts_with("workspace.continuation.stop."), "{key}");
        }
        assert_eq!(
            keys.len(),
            keys.iter().collect::<std::collections::BTreeSet<_>>().len()
        );
    }
}
