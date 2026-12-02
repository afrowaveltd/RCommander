//! Shared Chat Completions message framing and plain/streamed response parsing.

use crate::{ChatReply, ChatRequest, GenerationMetrics, LlmError, Message, StreamEvent, ToolCall};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn request_body(request: &ChatRequest, stream: bool) -> Value {
    let mut body = json!({
        "model": request.model,
        "messages": request.messages.iter().map(message).collect::<Vec<_>>(),
        "stream": stream,
    });
    if let Some(limit) = request.max_output_tokens {
        body["max_tokens"] = json!(limit);
    }
    if let Some(temperature) = request.temperature {
        body["temperature"] = json!(temperature);
    }
    if !request.tools.is_empty() {
        body["tools"] = json!(request.tools.iter().map(|tool| json!({
            "type": "function",
            "function": {"name":tool.name, "description":tool.description, "parameters":tool.parameters}
        })).collect::<Vec<_>>());
    }
    body
}

fn message(message: &Message) -> Value {
    let mut value = json!({"role": message.role.as_str(), "content": message.content});
    if let Some(id) = &message.tool_call_id {
        value["tool_call_id"] = json!(id);
    }
    if !message.tool_calls.is_empty() {
        value["tool_calls"] = json!(
            message
                .tool_calls
                .iter()
                .map(|call| json!({
                    "id": call.id, "type": "function",
                    "function": {"name":call.name, "arguments":call.arguments.to_string()},
                }))
                .collect::<Vec<_>>()
        );
    }
    value
}

#[derive(Default)]
struct CallParts {
    id: String,
    name: String,
    arguments: String,
}

pub(super) struct Completion {
    reply: ChatReply,
    calls: BTreeMap<u64, CallParts>,
    ended: bool,
}

impl Completion {
    pub(super) fn new(model: &str) -> Self {
        Self {
            reply: ChatReply {
                content: String::new(),
                model: model.to_string(),
                done_reason: None,
                prompt_tokens: None,
                answer_tokens: None,
                tool_calls: Vec::new(),
            },
            calls: BTreeMap::new(),
            ended: false,
        }
    }

    /// Process one data record. Comments and other event-stream metadata carry no output.
    pub(super) fn line(
        &mut self,
        line: &str,
        on_event: &mut dyn FnMut(StreamEvent<'_>),
    ) -> Result<bool, LlmError> {
        let Some(data) = line.strip_prefix("data:").map(str::trim) else {
            // `: keep-alive` is the server proving the request is still alive while
            // it works. It is liveness without output.
            if line.trim().starts_with(':') && line.trim().len() > 1 {
                on_event(StreamEvent::Activity);
            }
            return Ok(false);
        };
        if data == "[DONE]" {
            self.ended = true;
            return Ok(true);
        }
        let value = parse(data)?;
        // Every record is liveness, including one that carries only hidden reasoning,
        // usage or an empty role delta: a thinking model can produce no visible content
        // for minutes, and the caller's inactivity timer must not cancel it.
        on_event(StreamEvent::Activity);
        self.record(&value, "delta", on_event)?;
        Ok(false)
    }

    pub(super) fn plain(mut self, body: &str) -> Result<ChatReply, LlmError> {
        self.record(&parse(body)?, "message", &mut |_| {})?;
        self.ended = true;
        self.finish()
    }

    fn record(
        &mut self,
        record: &Value,
        message_key: &str,
        on_event: &mut dyn FnMut(StreamEvent<'_>),
    ) -> Result<(), LlmError> {
        if record.get("error").is_some_and(|error| !error.is_null()) {
            return Err(LlmError::new(
                "the provider terminated the completion with an error",
            ));
        }
        if record["model"]
            .as_str()
            .is_some_and(|model| model != self.reply.model)
        {
            return Err(LlmError::new(
                "the answering model differs from the selected loaded model",
            ));
        }
        let usage = &record["usage"];
        let timing = |key| {
            record["timings"][key]
                .as_f64()
                .and_then(|ms| std::time::Duration::try_from_secs_f64(ms / 1000.0).ok())
        };
        let metrics = GenerationMetrics {
            prompt_duration: timing("prompt_ms"),
            generation_duration: timing("predicted_ms"),
            reasoning_tokens: usage["completion_tokens_details"]["reasoning_tokens"].as_u64(),
        };
        if metrics != GenerationMetrics::default() {
            on_event(StreamEvent::Metrics(metrics));
        }
        self.reply.prompt_tokens = usage["prompt_tokens"].as_u64().or(self.reply.prompt_tokens);
        self.reply.answer_tokens = usage["completion_tokens"]
            .as_u64()
            .or(self.reply.answer_tokens);
        let Some(choice) = record["choices"].as_array().and_then(|choices| {
            choices
                .iter()
                .find(|choice| choice["index"].as_u64() == Some(0))
        }) else {
            return Ok(());
        };
        let message = &choice[message_key];
        if let Some(text) = message["content"].as_str().filter(|text| !text.is_empty()) {
            self.reply.content.push_str(text);
            on_event(StreamEvent::Text(text));
        }
        if let Some(calls) = message["tool_calls"].as_array() {
            for (position, call) in calls.iter().enumerate() {
                if call["type"].as_str().is_some_and(|kind| kind != "function") {
                    return Err(LlmError::new("unsupported Chat Completions tool type"));
                }
                let index = call["index"].as_u64().unwrap_or(position as u64);
                if index >= 64 {
                    return Err(LlmError::new("the provider supplied too many tool calls"));
                }
                let parts = self.calls.entry(index).or_default();
                if let Some(id) = call["id"].as_str() {
                    if !parts.id.is_empty() && parts.id != id {
                        return Err(LlmError::new("conflicting tool identifiers in the stream"));
                    }
                    parts.id = id.to_string();
                }
                if let Some(name) = call["function"]["name"].as_str() {
                    parts.name.push_str(name);
                }
                if let Some(args) = call["function"]["arguments"].as_str() {
                    parts.arguments.push_str(args);
                }
            }
        }
        if let Some(reason) = choice["finish_reason"].as_str() {
            self.reply.done_reason = Some(reason.to_string());
        }
        Ok(())
    }

    pub(super) fn finish(mut self) -> Result<ChatReply, LlmError> {
        if !self.ended || self.reply.done_reason.is_none() {
            return Err(LlmError::new("model response ended before completion"));
        }
        let mut ids = BTreeSet::new();
        for parts in self.calls.into_values() {
            if parts.name.is_empty() || parts.id.is_empty() || !ids.insert(parts.id.clone()) {
                return Err(LlmError::new(
                    "incomplete or duplicate structured tool call",
                ));
            }
            let arguments =
                serde_json::from_str(&parts.arguments).unwrap_or(Value::String(parts.arguments));
            let mut call = ToolCall::new(parts.name, arguments);
            call.id = Some(parts.id);
            self.reply.tool_calls.push(call);
        }
        Ok(self.reply)
    }
}

fn parse(body: &str) -> Result<Value, LlmError> {
    serde_json::from_str(body).map_err(|_| LlmError::new("invalid Chat Completions JSON"))
}
