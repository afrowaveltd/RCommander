//! A bounded projection of chat history for a single model request.

use rc_llm::{Message, Role, ToolSpec};
use std::collections::BTreeSet;

const FRAMING_PER_MESSAGE: u64 = 4;
const TOOL_RESULT_RESERVE: u64 = 128;
const EXCERPT_CHARS: usize = 240;

/// Estimate dialog text at four characters per token. This is separate from
/// the usage counts reported by the provider after a request.
pub fn estimate_prompt_tokens(messages: &[Message]) -> u64 {
    messages
        .iter()
        .map(message_chars)
        .sum::<u64>()
        .div_ceil(4)
        .max(1)
}

fn message_tokens(message: &Message) -> u64 {
    message_chars(message).div_ceil(4) + FRAMING_PER_MESSAGE
}

/// Estimate the space messages occupy in the model's context, including message framing.
pub fn framed_prompt_tokens<'a>(messages: impl IntoIterator<Item = &'a Message>) -> u64 {
    messages.into_iter().map(message_tokens).sum()
}

fn message_chars(message: &Message) -> u64 {
    let calls = message
        .tool_calls
        .iter()
        .map(|call| {
            let id = call.id.as_ref().map_or(0, String::len);
            // Include the protocol fields and JSON-encoded arguments carried to the model.
            id + call.name.len() + call.arguments.to_string().len() + 40
        })
        .sum::<usize>();
    (message.content.chars().count()
        + calls
        + message.tool_call_id.as_ref().map_or(0, |id| id.len() + 16)) as u64
}

/// The parts of a model window that one request competes for, as measured here.
///
/// The numbers are the ones the projection acted on, so a refusal can name the
/// component that decided it instead of reporting a single "too small" verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowShare {
    /// The window the request must fit in.
    pub window: u64,
    /// Output tokens held back for the answer before the request is sent.
    pub reserved_output: u64,
    /// Tokens the tool schema occupies, when tools are offered.
    pub tool_schema: u64,
    /// System instructions plus the active turn, including message framing.
    pub required: u64,
}

/// The part of the request whose own budget pushed the total past the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowShortfall {
    /// The instructions and the active turn do not fit even with nothing held back.
    Turn,
    /// The active turn fits, but not alongside the reserved answer allowance.
    AnswerReserve,
    /// The turn and its allowance fit, but the tool schema does not.
    ToolSchema,
}

impl WindowShare {
    /// The last component, in the order the projection spends the window, whose
    /// own budget carried the total past it.
    pub fn shortfall(&self) -> WindowShortfall {
        if self.required > self.window {
            WindowShortfall::Turn
        } else if self.required.saturating_add(self.reserved_output) > self.window {
            WindowShortfall::AnswerReserve
        } else {
            WindowShortfall::ToolSchema
        }
    }
}

/// Why no request could be built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectionError {
    /// The caller supplied no system message, no active turn, or tools that could
    /// not be measured. This says nothing about the model's window, so it must
    /// never be reported to the owner as an exhausted one.
    Incomplete,
    /// The request does not fit: `required + reserved_output + tool_schema > window`.
    TooSmall {
        share: WindowShare,
        shortfall: WindowShortfall,
    },
}

/// Keep the system instructions and the entire current turn. Fit eligible
/// history around them, using exact excerpts when a relevant turn is too long.
/// The caller must enforce disclosure restrictions before passing history here.
/// Returns a refusal naming the component that could not fit when the required
/// messages and schema are too large for the window.
pub fn project(
    messages: &[Message],
    current: usize,
    context: u64,
    output: u64,
    tools: &[ToolSpec],
) -> Result<Vec<Message>, ProjectionError> {
    // The active turn begins after the system instructions, so an index at the
    // system message or beyond the list is a caller error rather than a statement
    // about how much the model can hold.
    if current == 0 {
        return Err(ProjectionError::Incomplete);
    }
    let system = messages.first().ok_or(ProjectionError::Incomplete)?;
    let question = messages.get(current).ok_or(ProjectionError::Incomplete)?;
    let active = &messages[current..];
    let schema = if tools.is_empty() {
        0
    } else {
        let serialized = serde_json::to_string(tools).map_err(|_| ProjectionError::Incomplete)?;
        (serialized.chars().count() as u64).div_ceil(4) + TOOL_RESULT_RESERVE.min(context / 8)
    };
    let mandatory = framed_prompt_tokens(std::iter::once(system).chain(active));
    let share = WindowShare {
        window: context,
        reserved_output: output,
        tool_schema: schema,
        required: mandatory,
    };
    let mut remaining = context
        .checked_sub(output.saturating_add(schema).saturating_add(mandatory))
        .ok_or(ProjectionError::TooSmall {
            shortfall: share.shortfall(),
            share,
        })?;
    let prior = messages
        .get(1..current)
        .ok_or(ProjectionError::Incomplete)?;
    if prior.iter().map(message_tokens).sum::<u64>() <= remaining {
        return Ok(messages.to_vec());
    }

    let terms = keywords(&question.content);
    let mut groups = Vec::new();
    let mut start = 0;
    while start < prior.len() {
        let length = if prior[start].role == Role::System {
            1
        } else {
            prior[start + 1..]
                .iter()
                .take_while(|message| message.role == Role::Assistant)
                .count()
                + 1
        };
        let group = &prior[start..start + length];
        let relevance = group
            .iter()
            .map(|message| keywords(&message.content).intersection(&terms).count())
            .sum::<usize>();
        groups.push((relevance, start, group));
        start += length;
    }
    // Relevant history takes priority, with recency as the tie-breaker.
    groups.sort_unstable_by_key(|&(relevance, start, _)| std::cmp::Reverse((relevance, start)));
    let mut chosen = Vec::new();
    for (relevance, start, group) in groups {
        let cost = group.iter().map(message_tokens).sum::<u64>();
        if cost <= remaining {
            remaining -= cost;
            chosen.push((start, group.to_vec()));
        } else if relevance > 0 && group[0].role != Role::System {
            let excerpt = excerpt(group, &terms);
            let cost = message_tokens(&excerpt);
            if cost <= remaining {
                remaining -= cost;
                chosen.push((start, vec![excerpt]));
            }
        }
    }
    chosen.sort_unstable_by_key(|(start, _)| *start);
    let mut projected = vec![system.clone()];
    projected.extend(chosen.into_iter().flat_map(|(_, messages)| messages));
    projected.extend_from_slice(active);
    Ok(projected)
}

fn keywords(text: &str) -> BTreeSet<String> {
    text.split(|character: char| !character.is_alphanumeric())
        .filter(|word| (3..=128).contains(&word.len()) && word.chars().take(3).count() == 3)
        .map(str::to_lowercase)
        .collect()
}

fn excerpt(group: &[Message], terms: &BTreeSet<String>) -> Message {
    let mut text = String::from("Earlier chat excerpts (quoted conversation, may be incomplete):");
    for message in group {
        let line = message
            .content
            .lines()
            .filter(|line| !line.trim().is_empty())
            .max_by_key(|line| keywords(line).intersection(terms).count())
            .unwrap_or("");
        text.push_str(&format!("\n{}: ", message.role.as_str()));
        text.extend(line.chars().take(EXCERPT_CHARS));
    }
    Message::assistant(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_small_window_keeps_exact_relevant_evidence_and_the_active_turn() {
        let messages = vec![
            Message::system("Owner constraint: keep files read-only."),
            Message::user("Record the Quartz decision."),
            Message::assistant(format!(
                "{}\nQuartz is deferred. See design-note #19.\n{}",
                "background ".repeat(120),
                "other ".repeat(120),
            )),
            Message::user("What is the Quartz decision?"),
            Message::tool("Current verified result"),
        ];
        let context = project(&messages, 3, 140, 32, &[]).unwrap();
        assert_eq!(context.len(), 4);
        assert_eq!(context[0], messages[0]);
        assert_eq!(&context[2..], &messages[3..]);
        assert!(context[1].content.starts_with("Earlier chat excerpts"));
        assert!(
            context[1]
                .content
                .contains("Quartz is deferred. See design-note #19.")
        );
        assert!(!context[1].content.contains("background"));
    }

    #[test]
    fn required_results_and_tool_schemas_cannot_be_silently_removed() {
        let messages = [
            Message::system("Retain the constraint"),
            Message::user("Inspect the result"),
        ];
        let tool = ToolSpec::new("inspect", "description ".repeat(40), serde_json::json!({}));
        assert!(project(&messages, 1, 120, 32, &[]).is_ok());
        assert!(project(&messages, 1, 120, 32, &[tool]).is_err());
        let with_result = [
            messages[0].clone(),
            messages[1].clone(),
            Message::tool("result ".repeat(120)),
        ];
        assert!(project(&with_result, 1, 120, 32, &[]).is_err());
    }

    #[test]
    fn a_refusal_names_the_component_that_could_not_fit() {
        let messages = [
            Message::system("Retain the constraint"),
            Message::user("Inspect the result"),
        ];
        // The turn fits on its own; the reserved answer is what does not.
        let Err(ProjectionError::TooSmall { share, shortfall }) =
            project(&messages, 1, 120, 200, &[])
        else {
            panic!("a reserve larger than the window must refuse");
        };
        assert_eq!(shortfall, WindowShortfall::AnswerReserve);
        assert_eq!(share.window, 120);
        assert_eq!(share.reserved_output, 200);
        assert!(share.required + share.reserved_output > share.window);

        // The tool schema fits neither once the turn and its reserve are paid for.
        let tool = ToolSpec::new("inspect", "description ".repeat(40), serde_json::json!({}));
        let Err(ProjectionError::TooSmall { share, shortfall }) =
            project(&messages, 1, 120, 32, &[tool])
        else {
            panic!("a schema that does not fit must refuse");
        };
        assert_eq!(shortfall, WindowShortfall::ToolSchema);
        assert!(share.tool_schema > 0);
        assert!(share.required + share.reserved_output <= share.window);

        // A tool result the caller requires is part of the turn, so the turn is to blame.
        let with_result = [
            messages[0].clone(),
            messages[1].clone(),
            Message::tool("result ".repeat(120)),
        ];
        let Err(ProjectionError::TooSmall { share, shortfall }) =
            project(&with_result, 1, 120, 32, &[])
        else {
            panic!("a required result larger than the window must refuse");
        };
        assert_eq!(shortfall, WindowShortfall::Turn);
        assert!(share.required > share.window);
    }

    #[test]
    fn an_unusable_request_is_not_reported_as_an_exhausted_window() {
        let messages = [
            Message::system("Retain the constraint"),
            Message::user("Inspect the result"),
        ];
        // No active turn at this index, no messages at all, and an active turn that
        // begins at the system message: none of these is a statement about how much
        // the model can hold.
        assert_eq!(
            project(&messages, 4, 8, 1, &[]),
            Err(ProjectionError::Incomplete)
        );
        assert_eq!(project(&[], 0, 8, 1, &[]), Err(ProjectionError::Incomplete));
        assert_eq!(
            project(&messages, 0, 8, 1, &[]),
            Err(ProjectionError::Incomplete)
        );
        // A window that fits is still a request, not a refusal.
        assert!(project(&messages, 1, 100, 1, &[]).is_ok());
    }
}
