//! A bounded projection of chat history for a single model request.

use rc_core::compression::{
    TechnicalCompressionOutcome, TechnicalCompressionSettings, evaluate_technical_compression,
    occupancy_percent,
};
use rc_llm::{Message, Role, ToolSpec};
use serde::{Deserialize, Serialize};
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

/// Estimated tokens by component of the projected request, or its mandatory portion
/// when the projection refused it. These are the numbers used to fit the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowShare {
    /// The window the request must fit in.
    pub window: u64,
    /// Output tokens held back for the answer before the request is sent.
    pub reserved_output: u64,
    /// Tokens the tool schema occupies, when tools are offered.
    pub tool_schema: u64,
    /// Room held back for tool results when tools are offered.
    pub tool_result_reserve: u64,
    pub instructions: u64,
    /// Current user turn and any required tool results, including framing.
    pub active_turn: u64,
    /// Retained messages and excerpts, including framing.
    pub history: u64,
}

/// The part of the request whose own budget pushed the total past the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WindowShortfall {
    /// The instructions and the active turn do not fit even with nothing held back.
    Turn,
    /// The active turn fits, but not alongside the reserved answer allowance.
    AnswerReserve,
    /// The turn and its allowance fit, but the tool schema does not.
    ToolSchema,
}

impl WindowShare {
    pub fn required(&self) -> u64 {
        self.instructions.saturating_add(self.active_turn)
    }

    /// Tokens this request actually spends inside the window, including the answer reserve.
    pub fn occupied(&self) -> u64 {
        self.required()
            .saturating_add(self.reserved_output)
            .saturating_add(self.tool_schema)
            .saturating_add(self.tool_result_reserve)
            .saturating_add(self.history)
    }

    pub fn remaining(&self) -> u64 {
        self.window.saturating_sub(self.occupied())
    }

    /// The last component, in the order the projection spends the window, whose
    /// own budget carried the total past it.
    fn shortfall(&self) -> WindowShortfall {
        if self.required() > self.window {
            WindowShortfall::Turn
        } else if self.required().saturating_add(self.reserved_output) > self.window {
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
    /// The mandatory input and reservations exceed the window.
    TooSmall {
        share: WindowShare,
        shortfall: WindowShortfall,
    },
}

/// What automatic technical history compression did to one request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TechnicalCompressionReport {
    pub trigger_percent: u8,
    pub target_percent: u8,
    /// True when the trigger was a projected overflow instead of occupancy.
    pub predictive_overflow: bool,
    pub before_percent: u8,
    pub after_percent: u8,
    pub freed_tokens: u64,
    pub target_tokens: u64,
    pub mandatory_tokens: u64,
    /// True when protected mandatory content alone exceeds the target occupancy.
    pub mandatory_exceeds_target: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Projection {
    pub messages: Vec<Message>,
    pub share: WindowShare,
    /// Present when the technical policy evaluated the request (even if nothing was freed).
    pub technical: Option<TechnicalCompressionReport>,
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
) -> Result<Projection, ProjectionError> {
    let disabled = TechnicalCompressionSettings {
        enabled: false,
        ..TechnicalCompressionSettings::default()
    };
    project_with_technical(messages, current, context, output, tools, &disabled)
}

/// Project one request and apply the independent technical-compression policy.
///
/// Mandatory content (system instructions, the whole active turn including a complete
/// analyzed document, tool schema/results reserve and the output allowance) is never removed.
/// Only older history is deterministically shortened to the configured target occupancy,
/// using the existing relevance/recency selection and exact-excerpt rules. A complete source
/// that fits with its reserves is never split by the trigger threshold.
pub fn project_with_technical(
    messages: &[Message],
    current: usize,
    context: u64,
    output: u64,
    tools: &[ToolSpec],
    settings: &TechnicalCompressionSettings,
) -> Result<Projection, ProjectionError> {
    project_internal(messages, current, context, output, tools, settings, false)
}

/// Apply the technical target even when the trigger threshold is no longer crossed.
///
/// Used after a deterministic digest/projection step added mandatory tokens back, so the
/// combined result still honours the configured target when protected content allows it.
pub fn project_within_technical_target(
    messages: &[Message],
    current: usize,
    context: u64,
    output: u64,
    tools: &[ToolSpec],
    settings: &TechnicalCompressionSettings,
) -> Result<Projection, ProjectionError> {
    project_internal(messages, current, context, output, tools, settings, true)
}

fn project_internal(
    messages: &[Message],
    current: usize,
    context: u64,
    output: u64,
    tools: &[ToolSpec],
    settings: &TechnicalCompressionSettings,
    force_target: bool,
) -> Result<Projection, ProjectionError> {
    if current == 0 {
        return Err(ProjectionError::Incomplete);
    }
    let system = messages.first().ok_or(ProjectionError::Incomplete)?;
    let question = messages.get(current).ok_or(ProjectionError::Incomplete)?;
    let active = &messages[current..];
    let (tool_schema, tool_result_reserve) = if tools.is_empty() {
        (0, 0)
    } else {
        let serialized = serde_json::to_string(tools).map_err(|_| ProjectionError::Incomplete)?;
        (
            (serialized.chars().count() as u64).div_ceil(4),
            TOOL_RESULT_RESERVE.min(context / 8),
        )
    };
    let mut share = WindowShare {
        window: context,
        reserved_output: output,
        tool_schema,
        tool_result_reserve,
        instructions: message_tokens(system),
        active_turn: framed_prompt_tokens(active),
        history: 0,
    };
    let capacity_for_history =
        context
            .checked_sub(share.occupied())
            .ok_or_else(|| ProjectionError::TooSmall {
                shortfall: share.shortfall(),
                share,
            })?;
    let prior = messages
        .get(1..current)
        .ok_or(ProjectionError::Incomplete)?;
    let prior_tokens = framed_prompt_tokens(prior);
    let mandatory = share.occupied();
    let before_total = mandatory.saturating_add(prior_tokens);
    let current_tokens = before_total.saturating_sub(share.active_turn);
    let outcome =
        evaluate_technical_compression(settings, current_tokens, share.active_turn, context);
    let target_percent = match outcome {
        TechnicalCompressionOutcome::Compress {
            trigger_percent,
            target_percent,
            ..
        } => Some((trigger_percent, target_percent)),
        TechnicalCompressionOutcome::Disabled | TechnicalCompressionOutcome::BelowThreshold => None,
    };
    let target_tokens = settings.enabled.then(|| {
        (u128::from(context) * u128::from(settings.target_percent))
            .div_ceil(100)
            .min(u128::from(u64::MAX)) as u64
    });
    let forced = force_target
        && settings.enabled
        && target_percent.is_none()
        && target_tokens.is_some_and(|target| before_total > target);
    let mut report = None;
    let history_limit = if target_percent.is_some() || forced {
        let (trigger_percent, target_percent) =
            target_percent.unwrap_or((settings.trigger_percent, settings.target_percent));
        let target_tokens = target_tokens.unwrap_or(context);
        let mandatory_exceeds_target = mandatory > target_tokens;
        let cap = target_tokens.saturating_sub(mandatory);
        report = Some(TechnicalCompressionReport {
            trigger_percent,
            target_percent,
            predictive_overflow: current_tokens.saturating_add(share.active_turn) > context,
            before_percent: occupancy_percent(before_total, context),
            after_percent: occupancy_percent(before_total, context),
            freed_tokens: 0,
            target_tokens,
            mandatory_tokens: mandatory,
            mandatory_exceeds_target,
        });
        capacity_for_history.min(cap)
    } else {
        capacity_for_history
    };
    let mut remaining = history_limit;
    share.history = if prior_tokens <= remaining {
        prior_tokens
    } else {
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
        let mut kept_tokens = 0u64;
        for &(relevance, start, group) in &groups {
            let cost = group.iter().map(message_tokens).sum::<u64>();
            if cost <= remaining {
                remaining -= cost;
                kept_tokens = kept_tokens.saturating_add(cost);
                chosen.push((start, group.to_vec()));
            } else if relevance > 0 && group[0].role != Role::System {
                let excerpt = excerpt(group, &terms);
                let cost = message_tokens(&excerpt);
                if cost <= remaining {
                    remaining -= cost;
                    kept_tokens = kept_tokens.saturating_add(cost);
                    chosen.push((start, vec![excerpt]));
                }
            }
        }
        // A target smaller than one full group must not erase the entire recent context when
        // the real window can still hold the latest group; the target is a goal, not a cap.
        if chosen.is_empty()
            && report
                .as_ref()
                .is_some_and(|report| !report.mandatory_exceeds_target)
            && let Some(&(_, start, group)) = groups.iter().max_by_key(|(_, start, _)| *start)
        {
            let cost = group.iter().map(message_tokens).sum::<u64>();
            if cost <= capacity_for_history {
                kept_tokens = cost;
                chosen.push((start, group.to_vec()));
            }
        }
        chosen.sort_unstable_by_key(|(start, _)| *start);
        let mut projected = vec![system.clone()];
        projected.extend(chosen.into_iter().flat_map(|(_, messages)| messages));
        projected.extend_from_slice(active);
        if let Some(report) = &mut report {
            report.freed_tokens = prior_tokens.saturating_sub(kept_tokens);
            report.after_percent =
                occupancy_percent(mandatory.saturating_add(kept_tokens), context);
        }
        return Ok(Projection {
            messages: projected,
            share: WindowShare {
                history: kept_tokens,
                ..share
            },
            technical: report,
        });
    };
    if let Some(report) = &mut report {
        report.freed_tokens = 0;
        report.after_percent = occupancy_percent(mandatory.saturating_add(share.history), context);
    }
    Ok(Projection {
        messages: messages.to_vec(),
        share,
        technical: report,
    })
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
    fn projected_request_reports_only_the_history_it_kept() {
        let messages = [
            Message::system("Always preserve the original."),
            Message::user("An unrelated item. ".repeat(120)),
            Message::user("Current question."),
        ];
        let tool = ToolSpec::new("inspect", "Inspect an item", serde_json::json!({}));
        let projection = project(&messages, 2, 140, 32, std::slice::from_ref(&tool)).unwrap();
        let share = projection.share;
        assert_eq!(
            projection.messages,
            [messages[0].clone(), messages[2].clone()]
        );
        assert_eq!(share.instructions, message_tokens(&messages[0]));
        assert_eq!(share.active_turn, message_tokens(&messages[2]));
        assert_eq!(share.history, 0);
        assert_eq!(
            share.tool_schema,
            (serde_json::to_string(&[tool]).unwrap().chars().count() as u64).div_ceil(4)
        );
        assert_eq!(share.tool_result_reserve, 17);
        assert_eq!(share.reserved_output, 32);
        assert_eq!(
            share.remaining(),
            140 - share.instructions - share.active_turn - share.tool_schema - 17 - 32
        );
    }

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
        let projection = project(&messages, 3, 140, 32, &[]).unwrap();
        let context = projection.messages;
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
        assert_eq!(projection.share.history, message_tokens(&context[1]));
        assert_eq!(
            projection.share.remaining(),
            140 - 32 - framed_prompt_tokens(&context)
        );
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
        assert!(share.required() + share.reserved_output > share.window);
        assert_eq!(share.remaining(), 0);

        // The tool schema fits neither once the turn and its reserve are paid for.
        let tool = ToolSpec::new("inspect", "description ".repeat(40), serde_json::json!({}));
        let Err(ProjectionError::TooSmall { share, shortfall }) =
            project(&messages, 1, 120, 32, &[tool])
        else {
            panic!("a schema that does not fit must refuse");
        };
        assert_eq!(shortfall, WindowShortfall::ToolSchema);
        assert!(share.tool_schema > 0);
        assert!(share.required() + share.reserved_output <= share.window);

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
        assert!(share.required() > share.window);
    }

    fn history_message(tokens: u64) -> Message {
        Message::user("a".repeat(((tokens.saturating_sub(4)) * 4) as usize))
    }

    #[test]
    fn technical_compression_triggers_exactly_at_90_and_shortens_history_to_60() {
        let settings = TechnicalCompressionSettings::default();
        let system = Message::system("s".repeat(40)); // 14 tokens
        let question = Message::user("q".repeat(40)); // 14 tokens
        let build = |last_history_tokens: u64| {
            let mut messages = vec![system.clone()];
            for _ in 0..7 {
                messages.push(history_message(104));
            }
            messages.push(history_message(last_history_tokens));
            messages.push(question.clone());
            messages
        };
        // mandatory = 14 + 14 + 100 output = 128 tokens.
        // 89%: 128 + 7*104 + 34 = 890
        let below = build(34);
        let projection =
            project_with_technical(&below, below.len() - 1, 1_000, 100, &[], &settings)
                .expect("89% fits");
        assert_eq!(projection.share.occupied(), 890);
        assert_eq!(projection.technical, None);
        assert_eq!(projection.messages, below);

        // exactly 90%: 128 + 7*104 + 44 = 900
        let exact = build(44);
        let projection =
            project_with_technical(&exact, exact.len() - 1, 1_000, 100, &[], &settings)
                .expect("90% compresses");
        let report = projection.technical.expect("technical report");
        assert_eq!(report.trigger_percent, 90);
        assert_eq!(report.target_percent, 60);
        assert!(!report.predictive_overflow);
        assert_eq!(report.before_percent, 90);
        assert_eq!(report.freed_tokens, 900 - 128 - projection.share.history);
        assert!(report.freed_tokens > 0);
        assert!(
            projection.share.occupied() <= 600,
            "target occupancy 60%: {}",
            projection.share.occupied()
        );
        assert_eq!(report.after_percent, 59);
        assert_eq!(projection.messages.first(), Some(&system));
        assert_eq!(projection.messages.last(), Some(&question));

        // one token over 90%: 128 + 7*104 + 45 = 901
        let over = build(45);
        let projection = project_with_technical(&over, over.len() - 1, 1_000, 100, &[], &settings)
            .expect("91% compresses");
        let report = projection.technical.expect("technical report");
        assert_eq!(report.before_percent, 91);
        assert!(projection.share.occupied() <= 600);
    }

    #[test]
    fn technical_compression_keeps_mandatory_content_and_reports_the_achievable_target() {
        let settings = TechnicalCompressionSettings::default();
        let system = Message::system("s".repeat(40));
        let document = Message::user("d".repeat(2_984)); // 750 tokens active turn
        let mut messages = vec![system.clone()];
        messages.push(history_message(100));
        messages.push(document.clone());
        // mandatory = 14 + 750 + 100 output = 864 (86%); full request = 964 (97%).
        let projection = project_with_technical(&messages, 2, 1_000, 100, &[], &settings)
            .expect("source fits and is preserved");
        assert_eq!(projection.messages.first(), Some(&system));
        assert_eq!(projection.messages.last(), Some(&document));
        assert_eq!(
            projection.messages.len(),
            2,
            "only older history was dropped"
        );
        let report = projection.technical.expect("policy evaluated");
        assert!(report.mandatory_exceeds_target);
        assert_eq!(report.mandatory_tokens, 864);
        assert_eq!(report.target_tokens, 600);
        assert_eq!(report.freed_tokens, 100);
        assert_eq!(report.after_percent, 87);
        assert_eq!(projection.share.occupied(), 864);
    }

    #[test]
    fn disabled_technical_policy_leaves_history_to_the_fit_projection() {
        let settings = TechnicalCompressionSettings {
            enabled: false,
            ..TechnicalCompressionSettings::default()
        };
        let system = Message::system("s".repeat(40));
        let question = Message::user("q".repeat(40));
        let mut messages = vec![system.clone()];
        for _ in 0..8 {
            messages.push(history_message(104));
        }
        messages.push(question.clone());
        // 128 + 832 = 960 (96%) and it still fits the window.
        let projection =
            project_with_technical(&messages, messages.len() - 1, 1_000, 100, &[], &settings)
                .expect("fits");
        assert_eq!(projection.share.occupied(), 960);
        assert_eq!(projection.messages, messages);
        assert_eq!(projection.technical, None);
    }

    #[test]
    fn predictive_overflow_below_90_compresses_older_history_before_sending() {
        let settings = TechnicalCompressionSettings::default();
        let system = Message::system("s".repeat(40));
        let question = Message::user("q".repeat(2_400)); // ~604 tokens active turn
        let mut messages = vec![system.clone()];
        for _ in 0..3 {
            messages.push(history_message(100));
        }
        messages.push(question.clone());
        // mandatory = 14 + 604 + 100 = 718; history = 300; total = 1018 > 1000.
        let projection =
            project_with_technical(&messages, messages.len() - 1, 1_000, 100, &[], &settings)
                .expect("predictive overflow compresses");
        let report = projection.technical.expect("policy evaluated");
        assert!(report.predictive_overflow);
        assert_eq!(report.before_percent, 102);
        assert_eq!(report.target_tokens, 600);
        assert!(report.mandatory_exceeds_target);
        assert!(projection.messages.contains(&question));
        assert_eq!(projection.messages.first(), Some(&system));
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
