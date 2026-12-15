//! Translate Ollama discovery metadata into the shared generation capabilities.

use rc_core::generation::{
    GenerationCapabilities, ModelMemory, ReasoningControl, ReasoningOptions, Support,
};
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
        memory: cache_cost(model_info),
        reasoning: thinking(thinking_metadata),
        ..GenerationCapabilities::default()
    }
}

/// Cache bytes one token of context costs, derived from the model's own architecture metadata.
///
/// A transformer keeps one key and one value vector per layer and KV head, at the head width, in the
/// engine's working precision. Ollama reports every figure that needs (`block_count`,
/// `attention.head_count_kv`, `embedding_length` or the two head lengths), so this is a derivation
/// from the model's own numbers rather than a constant: granite 4.1 8B comes out at 160 KiB per token,
/// which is what the runner's own memory figure confirms at 131,072 tokens.
///
/// `None` when any input is missing: an engine whose cache cost cannot be derived must fall back to the
/// stated conservative window rather than be handed an invented one.
fn cache_cost(model_info: &Value) -> ModelMemory {
    let Some(architecture) = model_info["general.architecture"].as_str() else {
        return ModelMemory::default();
    };
    let number = |suffix: &str| model_info[format!("{architecture}.{suffix}")].as_u64();
    let (Some(layers), Some(heads), Some(kv_heads)) = (
        number("block_count"),
        number("attention.head_count"),
        match &model_info[format!("{architecture}.attention.head_count_kv")] {
            // Grouped-query models state one figure; some state a list per layer.
            Value::Number(_) => number("attention.head_count_kv"),
            Value::Array(values) => values.iter().filter_map(Value::as_u64).max(),
            _ => None,
        },
    ) else {
        return ModelMemory::default();
    };
    let head_dim = number("attention.key_length")
        .or_else(|| {
            number("embedding_length")
                .filter(|_| heads > 0)
                .map(|width| width / heads)
        })
        .filter(|dim| *dim > 0);
    let Some(head_dim) = head_dim else {
        return ModelMemory::default();
    };
    // Two vectors (key and value) per layer and KV head, at two bytes each in the usual f16 cache.
    let per_token = layers
        .saturating_mul(kv_heads.max(1))
        .saturating_mul(head_dim)
        .saturating_mul(2 * KV_CACHE_BYTES_PER_VALUE);
    ModelMemory {
        weights_bytes: None,
        kv_bytes_per_token: (per_token > 0).then_some(per_token),
    }
}

/// Bytes one cached value occupies in the engine's working precision.
const KV_CACHE_BYTES_PER_VALUE: u64 = 2;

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
