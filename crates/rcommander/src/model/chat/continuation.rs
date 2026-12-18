//! Continuation of an ordinary chat answer that stopped at its output allowance.
//!
//! Ordinary chat is not a synthesis: the answer is one generation, the transcript shows it as it
//! arrives, and there is no evidence to consolidate. What it shares with a consolidation stage is
//! the failure — a provider that reaches its allowance writes most of an answer and stops — so it
//! shares the mechanism too, rather than growing a second one.
//!
//! Two rules are ordinary chat's own. An explicit generation limit the owner configured is a
//! decision, not a constraint to work around, so an answer that reaches it is left exactly as it
//! is. And every continuation is a separate round through the caller's own closure, which means it
//! is admitted, reserved and settled on its own: a continuation can never be billed twice for the
//! text already accepted, and it can never be dispatched without passing the same admission the
//! first round passed.

use crate::model::toolchat::{RoundError, RoundReply};
use rc_llm::Message;
use rc_runtime::answer_continuation::{
    Boundary, Completion, Continuation, append, classify, continuation_instruction, tail,
};

/// Most continuations one ordinary answer may be assembled from.
///
/// Bounded by requests rather than by length: a model that keeps stopping at a sentence is not
/// going to finish, and each attempt is a real metered request the owner pays for.
pub(super) const MAX_CONTINUATIONS: u32 = 2;

/// Bytes of the answer carried back as the point to continue from.
///
/// Smaller than a synthesis stage's, because an ordinary answer is read as a conversation: enough
/// of the last sentence to finish it, and no more of the prompt than a small window can afford.
pub(super) const CONTINUATION_TAIL_BYTES: usize = 2 * 1024;

/// A repeated language fence inside an interrupted line would corrupt the code. A bare
/// closing fence and a different inner fence (such as an example in Markdown) are valid.
fn restarts_block(boundary: &Boundary, segment: &str) -> bool {
    let Some(open) = &boundary.open_fence else {
        return false;
    };
    if open.info.is_empty() {
        return false;
    }
    let first = segment.trim_start().lines().next().unwrap_or_default();
    let marker = first.chars().take_while(|ch| *ch == open.marker).count();
    marker == open.length && first[marker..].trim().eq_ignore_ascii_case(&open.info)
}

/// Continue an answer that stopped at its allowance, or return it unchanged.
///
/// `round` performs one provider round exactly as the first one was performed, so `conversation` is
/// the same conversation the first round was given; the continuation adds the answer so far as an
/// assistant turn and the instruction that asks for the rest. Returns the answer the owner receives,
/// with every segment joined and all of the turn's receipts summed.
pub(super) fn continue_answer<F>(
    round: &mut F,
    conversation: &[Message],
    allowance: Option<u64>,
    mut first: RoundReply,
    owner_limited: bool,
) -> Result<(RoundReply, u32), RoundError>
where
    F: FnMut(&[Message], &[rc_llm::ToolSpec], Option<u64>) -> Result<RoundReply, RoundError>,
{
    // The allowance is only needed to read a provider that states no reason; with none, the
    // usage fallback is disabled and only a stated `length` continues the answer.
    let limit = allowance.unwrap_or(0);
    let at_allowance = matches!(
        classify(
            first.reply.done_reason.as_deref(),
            first.reply.answer_tokens,
            limit
        ),
        Completion::AtAllowance { .. }
    );
    if !at_allowance || owner_limited || first.reply.wants_tools() {
        return Ok((first, 0));
    }
    // Nothing to preserve: the allowance went to reasoning. Growing it is the caller's business,
    // not a continuation's.
    if first.reply.content.trim().is_empty() {
        return Ok((first, 0));
    }
    let mut answer = std::mem::take(&mut first.reply.content);
    let mut receipt = first.receipt.take();
    let mut guard = Continuation::new(MAX_CONTINUATIONS);
    let mut continuations = 0u32;
    let incomplete = loop {
        let boundary = Boundary::of(&answer);
        let mut carried = conversation.to_vec();
        carried.push(Message::assistant(
            tail(&answer, CONTINUATION_TAIL_BYTES).to_string(),
        ));
        carried.push(Message::user(continuation_instruction(&boundary)));
        let next = round(&carried, &[], allowance)?;
        if let Some(one) = &next.receipt {
            match &mut receipt {
                Some(sum) => sum.absorb(one),
                None => receipt = Some(one.clone()),
            }
        }
        // Count a rejected round too. Its text must never win over the accepted prefix.
        continuations += 1;
        if next.reply.wants_tools()
            || next.reply.content.trim().is_empty()
            || guard.repeats(&next.reply.content)
        {
            break true;
        }
        // Remove proven overlap first. Repeating the exact prefix plus a suffix is safe.
        // A second opener left in the new text would become part of the unfinished line.
        let accepted = answer.len();
        let joined = append(&mut answer, &next.reply.content);
        if restarts_block(&boundary, &answer[accepted..]) {
            answer.truncate(accepted);
            break true;
        }
        match classify(
            next.reply.done_reason.as_deref(),
            next.reply.answer_tokens,
            limit,
        ) {
            // A short final suffix can be legitimate, even just the closing delimiter.
            Completion::Complete => {
                break joined.appended == 0 || Boundary::of(&answer).open_fence.is_some();
            }
            Completion::Stopped { .. } => break true,
            Completion::AtAllowance { .. } => {}
        }
        if guard.observe(joined, &next.reply.content).is_err() {
            break true;
        }
    };
    first.receipt = receipt;
    first.reply.content = answer;
    // The finish reason now describes the answer, not the last generation: an answer that ended at
    // an allowance is still short and says so, and one that was carried to its end is complete.
    first.reply.done_reason = Some(if incomplete { "length" } else { "stop" }.to_string());
    Ok((first, continuations))
}

/// True when the ordinary answer of this turn may be continued at all.
///
/// The progress path runs its own bounded continuation through the composer, and a reviewed remote
/// grant runs on the request budget its review approved; neither is an ordinary turn.
pub(super) fn may_continue(progressive: bool, reviewed: bool) -> bool {
    !progressive && !reviewed
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_llm::ChatReply;

    /// A scripted provider: `answer` is called once per round, in order.
    struct Script {
        answers: Vec<(&'static str, &'static str)>,
        asked: Vec<Vec<Message>>,
        allowances: Vec<Option<u64>>,
    }

    impl Script {
        fn new(answers: Vec<(&'static str, &'static str)>) -> Self {
            Self {
                answers,
                asked: Vec::new(),
                allowances: Vec::new(),
            }
        }

        fn round(
            &mut self,
            messages: &[Message],
            _tools: &[rc_llm::ToolSpec],
            allowance: Option<u64>,
        ) -> Result<RoundReply, RoundError> {
            self.asked.push(messages.to_vec());
            self.allowances.push(allowance);
            let (content, reason) = self
                .answers
                .get(self.asked.len() - 1)
                .copied()
                .unwrap_or((" and the rest.", "stop"));
            Ok(RoundReply {
                reply: ChatReply {
                    content: content.to_string(),
                    model: "fixture".into(),
                    done_reason: Some(reason.to_string()),
                    prompt_tokens: Some(10),
                    answer_tokens: Some(64),
                    tool_calls: Vec::new(),
                    reasoning: None,
                },
                receipt: None,
                metrics: Default::default(),
            })
        }
    }

    fn conversation() -> Vec<Message> {
        vec![
            Message::system("You are a careful assistant."),
            Message::user("What does this function do?"),
        ]
    }

    fn first(content: &str, reason: &str) -> RoundReply {
        RoundReply {
            reply: ChatReply {
                content: content.to_string(),
                model: "fixture".into(),
                done_reason: Some(reason.to_string()),
                prompt_tokens: Some(10),
                answer_tokens: Some(128),
                tool_calls: Vec::new(),
                reasoning: None,
            },
            receipt: None,
            metrics: Default::default(),
        }
    }

    #[test]
    fn a_code_continuation_must_finish_the_original_block() {
        let start = "```powershell\n$na";
        let complete = "```powershell\n$name = 1\n```";
        for (next, expected, reason) in [
            ("me = 1\n```", complete, "stop"),
            (complete, complete, "stop"),
            ("```powershell\n$value = 1\n```", start, "length"),
            ("me = 1", "```powershell\n$name = 1", "length"),
            ("", start, "length"),
        ] {
            let mut script = Script::new(vec![(next, "stop")]);
            let (joined, count) = continue_answer(
                &mut |m, t, a| script.round(m, t, a),
                &conversation(),
                Some(128),
                first(start, "length"),
                false,
            )
            .unwrap();
            assert_eq!(count, 1);
            assert_eq!(joined.reply.content, expected);
            assert_eq!(joined.reply.done_reason.as_deref(), Some(reason));
        }
    }

    #[test]
    fn text_continuations_cannot_turn_into_tool_calls_or_mask_a_non_normal_stop() {
        for reason in ["stop", "cancelled"] {
            let (joined, count) = continue_answer(
                &mut |_, tools, _| {
                    assert!(tools.is_empty());
                    let mut next = first(" more", reason);
                    if reason == "stop" {
                        let call = rc_llm::ToolCall::new("write", serde_json::json!({}));
                        next.reply.tool_calls.push(call);
                    }
                    Ok(next)
                },
                &conversation(),
                Some(128),
                first("Prefix", "length"),
                false,
            )
            .unwrap();
            assert_eq!(count, 1);
            assert!(!joined.reply.wants_tools());
            assert_eq!(joined.reply.done_reason.as_deref(), Some("length"));
            if reason == "stop" {
                assert_eq!(joined.reply.content, "Prefix");
            }
        }
    }

    #[test]
    fn a_normal_finish_is_returned_untouched_and_asks_nothing_more() {
        let mut script = Script::new(Vec::new());
        let joined = continue_answer(
            &mut |m, t, a| script.round(m, t, a),
            &conversation(),
            Some(128),
            first("A complete answer.", "stop"),
            false,
        )
        .expect("the answer is returned");
        assert!(script.asked.is_empty(), "no continuation was requested");
        assert_eq!(joined.1, 0, "nothing was continued");
        assert_eq!(joined.0.reply.content, "A complete answer.");
        assert_eq!(joined.0.reply.done_reason.as_deref(), Some("stop"));
    }

    #[test]
    fn a_length_finish_is_continued_and_joined_into_one_answer() {
        let mut script = Script::new(vec![(" and finishes here.", "stop")]);
        let joined = continue_answer(
            &mut |m, t, a| script.round(m, t, a),
            &conversation(),
            Some(128),
            first("An answer that stopped", "length"),
            false,
        )
        .expect("the answer is returned");
        assert_eq!(script.asked.len(), 1, "one continuation");
        assert_eq!(
            joined.0.reply.content,
            "An answer that stopped and finishes here."
        );
        assert_eq!(
            joined.0.reply.done_reason.as_deref(),
            Some("stop"),
            "the answer ended normally, so the turn did not fail"
        );
    }

    /// The continuation carries the conversation and the answer so far, and keeps the same
    /// allowance: it continues this answer rather than asking for a wider one.
    #[test]
    fn the_continuation_request_carries_the_answer_and_the_same_allowance() {
        let mut script = Script::new(vec![(" finished.", "stop")]);
        continue_answer(
            &mut |m, t, a| script.round(m, t, a),
            &conversation(),
            Some(1_024),
            first("The answer so far", "length"),
            false,
        )
        .expect("the answer is returned");
        let carried = &script.asked[0];
        assert_eq!(carried.len(), 4, "system, question, answer, instruction");
        assert_eq!(carried[0].content, "You are a careful assistant.");
        assert_eq!(carried[1].content, "What does this function do?");
        assert_eq!(carried[2].role, rc_llm::Role::Assistant);
        assert_eq!(carried[2].content, "The answer so far");
        assert!(
            carried[3]
                .content
                .contains("Continue it from exactly the character"),
            "{}",
            carried[3].content
        );
        assert_eq!(script.allowances, vec![Some(1_024)]);
    }

    /// An explicit owner limit is a decision: the answer stops there and is not quietly extended.
    #[test]
    fn an_owner_defined_output_limit_is_not_overridden() {
        let mut script = Script::new(Vec::new());
        let joined = continue_answer(
            &mut |m, t, a| script.round(m, t, a),
            &conversation(),
            Some(256),
            first("An answer at the owner's limit", "length"),
            true,
        )
        .expect("the answer is returned");
        assert!(script.asked.is_empty(), "the owner's limit was respected");
        assert_eq!(joined.0.reply.content, "An answer at the owner's limit");
        assert_eq!(joined.0.reply.done_reason.as_deref(), Some("length"));
    }

    /// A finish with no visible text has nothing to preserve, so no continuation is requested.
    #[test]
    fn a_length_finish_without_text_requests_nothing() {
        let mut script = Script::new(Vec::new());
        let joined = continue_answer(
            &mut |m, t, a| script.round(m, t, a),
            &conversation(),
            Some(256),
            first("", "length"),
            false,
        )
        .expect("the answer is returned");
        assert!(script.asked.is_empty());
        assert_eq!(joined.0.reply.done_reason.as_deref(), Some("length"));
    }

    #[test]
    fn a_continuation_that_keeps_stopping_is_bounded() {
        let mut script = Script::new(vec![
            (" more text one", "length"),
            (" more text two", "length"),
            (" more text three", "length"),
            (" more text four", "length"),
        ]);
        let joined = continue_answer(
            &mut |m, t, a| script.round(m, t, a),
            &conversation(),
            Some(256),
            first("An answer", "length"),
            false,
        )
        .expect("the answer is returned");
        assert_eq!(
            script.asked.len(),
            MAX_CONTINUATIONS as usize,
            "the bound is a number of requests"
        );
        assert_eq!(
            joined.0.reply.done_reason.as_deref(),
            Some("length"),
            "the answer is still short and says so"
        );
        let content = &joined.0.reply.content;
        for marker in ["An answer", "more text one", "more text two"] {
            assert!(content.contains(marker), "{content}");
        }
    }

    #[test]
    fn a_repeated_continuation_stops_before_the_bound() {
        let mut script = Script::new(vec![
            (" the same sentence repeated here", "length"),
            (" the same sentence repeated here", "length"),
        ]);
        let joined = continue_answer(
            &mut |m, t, a| script.round(m, t, a),
            &conversation(),
            Some(256),
            first("An answer that stopped", "length"),
            false,
        )
        .expect("the answer is returned");
        assert_eq!(script.asked.len(), 2);
        assert_eq!(joined.0.reply.done_reason.as_deref(), Some("length"));
        assert_eq!(
            joined
                .0
                .reply
                .content
                .matches("the same sentence repeated here")
                .count(),
            1,
            "the repeat is not concatenated: {}",
            joined.0.reply.content
        );
    }

    #[test]
    fn a_continuation_is_not_offered_for_a_progressive_or_reviewed_turn() {
        assert!(may_continue(false, false));
        assert!(!may_continue(true, false), "the composer owns that answer");
        assert!(!may_continue(false, true), "the review owns that budget");
    }
}
