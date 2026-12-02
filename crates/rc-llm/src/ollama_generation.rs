//! Translate Ollama discovery metadata into the shared generation capabilities.

use rc_core::generation::{GenerationCapabilities, ReasoningControl, ReasoningOptions, Support};
use serde_json::Value;
use std::num::NonZeroU64;

pub(super) fn capabilities(
    model_info: &Value,
    thinking_metadata: &Value,
    local_weights: bool,
) -> GenerationCapabilities {
    let architecture_context = model_info["general.architecture"]
        .as_str()
        .and_then(|name| model_info[format!("{name}.context_length")].as_u64())
        .and_then(NonZeroU64::new);
    let runtime_context = if local_weights {
        architecture_context.map_or(Support::Unknown, |ceiling| {
            let native_maximum = NonZeroU64::new(i32::MAX as u64).unwrap();
            Support::Available(NonZeroU64::MIN..=ceiling.min(native_maximum))
        })
    } else {
        Support::Unknown
    };
    GenerationCapabilities {
        architecture_context,
        runtime_context,
        reasoning: thinking(thinking_metadata),
        ..GenerationCapabilities::default()
    }
}

fn thinking(metadata: &Value) -> Support<ReasoningOptions> {
    let Some(values) = metadata["values"]
        .as_array()
        .filter(|values| !values.is_empty())
    else {
        return Support::Unknown;
    };
    let Some(controls) = values.iter().map(control).collect::<Option<Vec<_>>>() else {
        return Support::Unknown;
    };
    if controls.iter().all(|value| *value == ReasoningControl::Off) {
        return Support::Unavailable;
    }
    let off = controls.contains(&ReasoningControl::Off);
    let on = controls.contains(&ReasoningControl::On);
    let default = control(&metadata["default"]).filter(|value| controls.contains(value));
    let efforts: Vec<_> = controls
        .into_iter()
        .filter_map(|value| match value {
            ReasoningControl::Effort(level) => Some(level),
            _ => None,
        })
        .collect();
    // Model-defined names have no general ordering. The documented levels
    // have a known ordering when all returned names belong to that set.
    let lowest_effort = ["low", "medium", "high"]
        .into_iter()
        .find(|level| efforts.iter().any(|effort| effort == level))
        .filter(|_| {
            efforts
                .iter()
                .all(|effort| matches!(effort.as_str(), "low" | "medium" | "high"))
        })
        .map(str::to_string);
    Support::Available(ReasoningOptions {
        off,
        on,
        efforts,
        lowest_effort,
        default,
        budget: None,
    })
}

fn control(value: &Value) -> Option<ReasoningControl> {
    match value {
        Value::Bool(false) => Some(ReasoningControl::Off),
        Value::Bool(true) => Some(ReasoningControl::On),
        Value::String(level) if !level.trim().is_empty() => {
            Some(ReasoningControl::Effort(level.clone()))
        }
        _ => None,
    }
}
