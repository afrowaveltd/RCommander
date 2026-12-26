//! Provider-neutral visual helper interface and the documented MolmoWeb2 protocol.
//!
//! The MolmoWeb2 message format and `computer_use` tool-call grammar follow the
//! official `allenai/molmoweb` reference (`agent/molmoweb2_vllm.py`, read 2026-12-26):
//! system message `molmoweb`, the newest user turn carries the screenshot as a data URL
//! followed by `\n` + text, coordinates are in a 0..1000 display space, and the model
//! replies with thoughts plus one `<tool_call>` to `computer_use`.
//!
//! Actual model transport is deliberately separated: a caller must provide an approved
//! transport (for example the admitted provider connection) instead of this module
//! creating a raw network client. If no MolmoWeb2 model is installed/configured, the
//! existing provider-neutral visual observation modes remain available without it.

use crate::browser_tool::BrowserToolAction;
use serde_json::{Value, json};

pub const MOLMOWEB2_SYSTEM_MESSAGE: &str = "molmoweb";
pub const MOLMOWEB2_DISPLAY_SIZE: u32 = 1000;
pub const MOLMOWEB2_USER_MESSAGE: &str =
    "Here is the next screenshot. Think about what to do next.";
pub const MOLMOWEB2_MAX_URL_LENGTH: usize = 100;
pub const MOLMOWEB2_MAX_PAST_STEPS: usize = 30;
pub const MOLMOWEB2_MAX_TOKENS: u32 = 4096;
pub const MOLMOWEB2_MODEL_DEFAULT: &str = "molmoweb2";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VisualProviderError {
    Protocol(String),
    Unsupported(String),
    Transport(String),
    InvalidRequest(String),
}

impl std::fmt::Display for VisualProviderError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Protocol(reason) => write!(formatter, "visual_protocol: {reason}"),
            Self::Unsupported(reason) => write!(formatter, "visual_unsupported: {reason}"),
            Self::Transport(reason) => write!(formatter, "visual_transport: {reason}"),
            Self::InvalidRequest(reason) => write!(formatter, "visual_invalid_request: {reason}"),
        }
    }
}

impl std::error::Error for VisualProviderError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisualHelperCapabilities {
    pub vision: bool,
    pub display_size: u32,
    pub requires_screenshot: bool,
    /// The model can point at coordinates in screenshot space.
    pub supports_grounding: bool,
    /// The transport reports provider usage (otherwise runtime estimates must be explicit).
    pub reports_usage: bool,
    pub supports_tools: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisualStep {
    pub observation: String,
    pub action: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisualHelperRequest {
    pub goal: String,
    pub past_steps: Vec<VisualStep>,
    pub observation: String,
    pub url: String,
    /// Already masked screenshot bytes, base64 (never raw pre-masking pixels).
    pub screenshot_png_base64: String,
    pub image_width_px: u32,
    pub image_height_px: u32,
    /// Revision of the observation the screenshot belongs to; clicks must carry it.
    pub screenshot_revision: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VisualUsage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    /// True when values are local estimates; false when reported by the provider.
    pub estimated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VisualHelperAction {
    VisualClick { x: u32, y: u32, revision: u64 },
    TypeFocused { text: String },
    PressKey { key: String },
    Scroll { delta: i32 },
    Navigate { url: String },
    Back,
    Wait,
    Terminate { answer: String },
    Invalid { reason: String },
}

impl VisualHelperAction {
    pub fn code(&self) -> &'static str {
        match self {
            Self::VisualClick { .. } => "visual_click",
            Self::TypeFocused { .. } => "type_focused",
            Self::PressKey { .. } => "press_key",
            Self::Scroll { .. } => "scroll",
            Self::Navigate { .. } => "navigate",
            Self::Back => "back",
            Self::Wait => "wait",
            Self::Terminate { .. } => "terminate",
            Self::Invalid { .. } => "invalid",
        }
    }

    /// Convert a helper action into the shared browser tool protocol. Termination and
    /// invalid actions have no browser tool action (the caller reports/answers instead).
    pub fn to_tool_action(&self) -> Option<BrowserToolAction> {
        match self {
            Self::VisualClick { x, y, revision } => Some(BrowserToolAction::VisualClick {
                x: *x,
                y: *y,
                revision: *revision,
            }),
            Self::TypeFocused { text } if !text.is_empty() => {
                Some(BrowserToolAction::TypeFocused { text: text.clone() })
            }
            Self::PressKey { key } if !key.trim().is_empty() => {
                Some(BrowserToolAction::PressKey { key: key.clone() })
            }
            Self::Scroll { delta } => Some(BrowserToolAction::Scroll { delta: *delta }),
            Self::Navigate { url } => Some(BrowserToolAction::Navigate { url: url.clone() }),
            Self::Back => Some(BrowserToolAction::Back),
            Self::Wait => Some(BrowserToolAction::Observe),
            Self::Terminate { .. } | Self::Invalid { .. } => None,
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisualHelperReply {
    pub provider: String,
    pub thoughts: String,
    pub action: VisualHelperAction,
    pub usage: VisualUsage,
}

pub trait VisualProvider: Send + Sync {
    fn name(&self) -> &str;
    fn capabilities(&self) -> VisualHelperCapabilities;
    fn predict(
        &self,
        request: &VisualHelperRequest,
    ) -> Result<VisualHelperReply, VisualProviderError>;
}

/// Transport boundary for a provider adapter. Implementations must use an approved,
/// brokered connection (never a raw unapproved network call inside this module).
pub trait VisualCompletionTransport: Send + Sync {
    fn complete(&self, model: &str, request_body: &Value) -> Result<Value, String>;
}

pub fn trimmed_url(url: &str) -> String {
    if url.chars().count() <= MOLMOWEB2_MAX_URL_LENGTH {
        url.to_string()
    } else {
        let truncated: String = url.chars().take(MOLMOWEB2_MAX_URL_LENGTH).collect();
        format!("{truncated}...")
    }
}

fn quote_plus(text: &str) -> String {
    let mut encoded = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte as char);
            }
            b' ' => encoded.push('+'),
            other => encoded.push_str(&format!("%{other:02X}")),
        }
    }
    encoded
}

pub fn normalize_visit_url(url: &str) -> String {
    let trimmed = url.trim();
    if trimmed.starts_with("https://")
        || trimmed.starts_with("http://")
        || trimmed.starts_with("file://")
        || trimmed.starts_with("about:")
    {
        return trimmed.to_string();
    }
    if trimmed.contains(' ') {
        return format!(
            "https://www.bing.com/search?q={}&FORM=QBLH",
            quote_plus(trimmed)
        );
    }
    format!("https://{trimmed}")
}

/// Build the documented MolmoWeb2 chat-completions messages. Only the newest user turn
/// carries the screenshot; at most the goal pair plus MAX_PAST_STEPS steps are kept.
pub fn build_molmo_messages(request: &VisualHelperRequest) -> Vec<Value> {
    let mut messages = vec![json!({
        "role": "system",
        "content": MOLMOWEB2_SYSTEM_MESSAGE,
    })];
    messages.push(json!({"role": "user", "content": request.goal}));
    let keep_from = request
        .past_steps
        .len()
        .saturating_sub(MOLMOWEB2_MAX_PAST_STEPS);
    for step in &request.past_steps[keep_from..] {
        messages.push(json!({"role": "assistant", "content": step.action}));
        messages.push(json!({"role": "user", "content": step.observation}));
    }
    let prefix = if request.url.is_empty() {
        String::new()
    } else {
        format!("Current URL: {}\n", trimmed_url(&request.url))
    };
    let mut text = format!(
        "{prefix}{}\n{MOLMOWEB2_USER_MESSAGE}",
        request.observation.trim()
    );
    // Official format places "\n" + user text in a second content part after the image URL.
    text = format!("\n{text}");
    messages.push(json!({
        "role": "user",
        "content": [
            {
                "type": "image_url",
                "image_url": {
                    "url": format!("data:image/png;base64,{}", request.screenshot_png_base64),
                },
            },
            {"type": "text", "text": text},
        ],
    }));
    messages
}

pub fn build_molmo_chat_body(model: &str, request: &VisualHelperRequest) -> Value {
    json!({
        "model": model,
        "messages": build_molmo_messages(request),
        "temperature": 0.0,
        "top_p": 1.0,
        "max_tokens": MOLMOWEB2_MAX_TOKENS,
        "stream": false,
        "chat_template_kwargs": {"enable_thinking": false},
    })
}

/// Split a MolmoWeb2 response into thoughts and the `computer_use` arguments object.
pub fn parse_molmo_output(raw: &str) -> (String, Option<Value>) {
    let start = raw.find("<tool_call>");
    let thoughts = match start {
        Some(index) => &raw[..index],
        None => raw,
    }
    .replace(" thinking", "")
    .replace("</think>", "");
    let thoughts = thoughts.trim().to_string();
    let Some(start) = start else {
        return (thoughts, None);
    };
    let after = &raw[start + "<tool_call>".len()..];
    let Some(end) = after.find("</tool_call>") else {
        return (thoughts, None);
    };
    let body = after[..end].trim();
    let Ok(call) = serde_json::from_str::<Value>(body) else {
        return (thoughts, None);
    };
    let arguments = call.get("arguments").cloned();
    (thoughts, arguments.filter(Value::is_object))
}

/// Parse one model output into a runtime action using the documented grammar.
pub fn parse_molmo_action(
    raw: &str,
    revision: u64,
    image_height_px: u32,
) -> (String, VisualHelperAction) {
    let (thoughts, arguments) = parse_molmo_output(raw);
    let Some(args) = arguments else {
        return (
            thoughts,
            VisualHelperAction::Invalid {
                reason: "missing_tool_call".into(),
            },
        );
    };
    let action_name = args.get("action").and_then(Value::as_str).unwrap_or("");
    let invalid = |reason: &str| VisualHelperAction::Invalid {
        reason: reason.into(),
    };
    let action = match action_name {
        "left_click" | "right_click" | "double_click" | "triple_click" => {
            // Runtime supports a left visual click; other buttons are reported explicitly
            // instead of silently clicking the wrong way. Double/triple click are likewise
            // refused until the shared browser protocol can express them faithfully.
            if action_name != "left_click" {
                invalid("unsupported_click_type")
            } else if let Some(coordinate) = args.get("coordinate").and_then(Value::as_array)
                && coordinate.len() == 2
                && let (Some(x), Some(y)) = (coordinate[0].as_f64(), coordinate[1].as_f64())
                && x.is_finite()
                && y.is_finite()
            {
                let x = x.round().clamp(0.0, MOLMOWEB2_DISPLAY_SIZE as f64) as u32;
                let y = y.round().clamp(0.0, MOLMOWEB2_DISPLAY_SIZE as f64) as u32;
                VisualHelperAction::VisualClick { x, y, revision }
            } else {
                invalid("bad_coordinate")
            }
        }
        "key" => {
            let keys: Vec<String> = match args.get("keys") {
                Some(Value::String(text)) => vec![text.clone()],
                Some(Value::Array(values)) => values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect(),
                _ => Vec::new(),
            };
            if keys.is_empty() {
                invalid("bad_keys")
            } else {
                VisualHelperAction::PressKey {
                    key: keys.join("+"),
                }
            }
        }
        "type" => VisualHelperAction::TypeFocused {
            text: args
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        },
        "scroll" => {
            let pixels = args.get("pixels").and_then(Value::as_f64).unwrap_or(0.0);
            let delta_y_px =
                -(pixels * image_height_px as f64 / MOLMOWEB2_DISPLAY_SIZE as f64).round() as i32;
            VisualHelperAction::Scroll {
                delta: (delta_y_px / 80).clamp(-20, 20),
            }
        }
        "visit_url" => match args.get("url").and_then(Value::as_str) {
            Some(url) if !url.trim().is_empty() => VisualHelperAction::Navigate {
                url: normalize_visit_url(url),
            },
            _ => invalid("missing_url"),
        },
        "history_back" => VisualHelperAction::Back,
        "wait" => VisualHelperAction::Wait,
        "terminate" => VisualHelperAction::Terminate {
            answer: args
                .get("answer")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        },
        _ => invalid("unknown_action"),
    };
    (thoughts, action)
}

pub fn parse_molmo_completion(
    body: &Value,
    provider: &str,
    revision: u64,
    image_height_px: u32,
) -> Result<VisualHelperReply, VisualProviderError> {
    let content = body
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .and_then(|message| message.get("content"))
        .and_then(Value::as_str)
        .ok_or_else(|| VisualProviderError::Protocol("missing_choice_content".into()))?;
    let (thoughts, action) = parse_molmo_action(content, revision, image_height_px);
    let usage = body.get("usage").map(|usage| VisualUsage {
        input_tokens: usage.get("prompt_tokens").and_then(Value::as_u64),
        output_tokens: usage.get("completion_tokens").and_then(Value::as_u64),
        estimated: false,
    });
    Ok(VisualHelperReply {
        provider: provider.to_string(),
        thoughts,
        action,
        usage: usage.unwrap_or_default(),
    })
}

pub struct MolmoWeb2Provider<T: VisualCompletionTransport> {
    transport: T,
    model: String,
}

impl<T: VisualCompletionTransport> MolmoWeb2Provider<T> {
    pub fn new(transport: T, model: impl Into<String>) -> Self {
        Self {
            transport,
            model: model.into(),
        }
    }
}

impl<T: VisualCompletionTransport> VisualProvider for MolmoWeb2Provider<T> {
    fn name(&self) -> &str {
        "molmoweb2"
    }

    fn capabilities(&self) -> VisualHelperCapabilities {
        VisualHelperCapabilities {
            vision: true,
            display_size: MOLMOWEB2_DISPLAY_SIZE,
            requires_screenshot: true,
            supports_grounding: true,
            reports_usage: false,
            supports_tools: true,
        }
    }

    fn predict(
        &self,
        request: &VisualHelperRequest,
    ) -> Result<VisualHelperReply, VisualProviderError> {
        if request.screenshot_png_base64.trim().is_empty()
            || request.image_width_px == 0
            || request.image_height_px == 0
        {
            return Err(VisualProviderError::InvalidRequest(
                "masked_screenshot_required".into(),
            ));
        }
        let body = build_molmo_chat_body(&self.model, request);
        let response = self
            .transport
            .complete(&self.model, &body)
            .map_err(VisualProviderError::Transport)?;
        parse_molmo_completion(
            &response,
            self.name(),
            request.screenshot_revision,
            request.image_height_px,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn request(steps: usize) -> VisualHelperRequest {
        VisualHelperRequest {
            goal: "Find the download link".into(),
            past_steps: (0..steps)
                .map(|index| VisualStep {
                    observation: format!("step {index}"),
                    action: format!("action {index}"),
                })
                .collect(),
            observation: "I clicked at (500, 250).".into(),
            url: "https://example.test/a/very/long/url/that/exceeds/one/hundred/characters/definitely/more/than/enough/here".into(),
            screenshot_png_base64: "iVBORw0KGgoMASKED".into(),
            image_width_px: 1280,
            image_height_px: 720,
            screenshot_revision: 42,
        }
    }

    #[test]
    fn molmo_messages_follow_documented_format_and_limit_history() {
        let messages = build_molmo_messages(&request(40));
        let array = &messages;
        assert_eq!(array[0]["role"], "system");
        assert_eq!(array[0]["content"], "molmoweb");
        assert_eq!(array[1]["role"], "user");
        assert_eq!(array[1]["content"], "Find the download link");
        // Goal pair + 30 steps * 2 + current turn = 63 messages.
        assert_eq!(array.len(), 2 + 60 + 1);
        assert_eq!(array[2]["content"], "action 10");
        let current = array.last().unwrap();
        assert_eq!(current["role"], "user");
        let parts = current["content"].as_array().unwrap();
        assert_eq!(parts[0]["type"], "image_url");
        assert!(
            parts[0]["image_url"]["url"]
                .as_str()
                .unwrap()
                .starts_with("data:image/png;base64,")
        );
        let text = parts[1]["text"].as_str().unwrap();
        assert!(text.starts_with('\n'));
        assert!(text.contains("Current URL: https://example.test/a/very/long/url"));
        assert!(text.contains("...\n"));
        assert!(text.ends_with(MOLMOWEB2_USER_MESSAGE));
        let body = build_molmo_chat_body("molmoweb2", &request(1));
        assert_eq!(body["model"], "molmoweb2");
        assert_eq!(body["temperature"], 0.0);
        assert_eq!(body["max_tokens"], 4096);
        assert_eq!(body["chat_template_kwargs"]["enable_thinking"], false);
    }

    #[test]
    fn molmo_output_parser_handles_documented_tool_calls_and_rejects_bad_output() {
        let raw = "I should open the result. <tool_call>{\"name\":\"computer_use\",\"arguments\":{\"action\":\"left_click\",\"coordinate\":[500,250]}}</tool_call>";
        let (thoughts, action) = parse_molmo_action(raw, 42, 720);
        assert_eq!(thoughts, "I should open the result.");
        assert_eq!(
            action,
            VisualHelperAction::VisualClick {
                x: 500,
                y: 250,
                revision: 42
            }
        );
        let click = action.to_tool_action().unwrap();
        assert_eq!(
            click,
            BrowserToolAction::VisualClick {
                x: 500,
                y: 250,
                revision: 42
            }
        );
        let cases: [(&str, &str); 9] = [
            (r#"{"action":"key","keys":["Control","A"]}"#, "press_key"),
            (r#"{"action":"type","text":"hello"}"#, "type_focused"),
            (r#"{"action":"scroll","pixels":-1000}"#, "scroll"),
            (r#"{"action":"visit_url","url":"example.com"}"#, "navigate"),
            (r#"{"action":"history_back"}"#, "back"),
            (r#"{"action":"wait"}"#, "wait"),
            (r#"{"action":"terminate","answer":"done"}"#, "terminate"),
            (
                r#"{"action":"right_click","coordinate":[10,10]}"#,
                "invalid",
            ),
            (r#"{"action":"left_click","coordinate":[10]}"#, "invalid"),
        ];
        for (arguments, expected_code) in cases {
            let raw = format!(
                "<tool_call>{{\"name\":\"computer_use\",\"arguments\":{arguments}}}</tool_call>"
            );
            let (_, action) = parse_molmo_action(&raw, 7, 720);
            assert_eq!(action.code(), expected_code, "{arguments}: {action:?}");
        }
        let (_, key) = parse_molmo_action(
            "thinking <tool_call>{\"name\":\"computer_use\",\"arguments\":{\"action\":\"key\",\"keys\":\"Enter\"}}</tool_call>",
            1,
            720,
        );
        assert_eq!(
            key,
            VisualHelperAction::PressKey {
                key: "Enter".into()
            }
        );
        let (_, scroll) = parse_molmo_action(
            "<tool_call>{\"name\":\"computer_use\",\"arguments\":{\"action\":\"scroll\",\"pixels\":-1000}}</tool_call>",
            1,
            720,
        );
        // Negative pixels scroll down: 720px / 80px-per-scroll-step = 9 steps.
        assert_eq!(scroll, VisualHelperAction::Scroll { delta: 9 });
        let (_, navigate) = parse_molmo_action(
            "<tool_call>{\"name\":\"computer_use\",\"arguments\":{\"action\":\"visit_url\",\"url\":\"rust lang\"}}</tool_call>",
            1,
            720,
        );
        assert!(matches!(
            navigate,
            VisualHelperAction::Navigate { ref url }
                if url == "https://www.bing.com/search?q=rust+lang&FORM=QBLH"
        ));
        let (_, terminate) = parse_molmo_action(
            "<tool_call>{\"name\":\"computer_use\",\"arguments\":{\"action\":\"terminate\",\"answer\":\"42\"}}</tool_call>",
            1,
            720,
        );
        assert_eq!(
            terminate,
            VisualHelperAction::Terminate {
                answer: "42".into()
            }
        );
        let (_, missing) = parse_molmo_action("no tool call here", 1, 720);
        assert_eq!(
            missing,
            VisualHelperAction::Invalid {
                reason: "missing_tool_call".into()
            }
        );
        let (_, broken) = parse_molmo_action("<tool_call>{not json</tool_call>", 1, 720);
        assert_eq!(
            broken,
            VisualHelperAction::Invalid {
                reason: "missing_tool_call".into()
            }
        );
    }

    struct RecordingTransport {
        seen: Mutex<Vec<Value>>,
        response: Value,
    }

    impl VisualCompletionTransport for RecordingTransport {
        fn complete(&self, _model: &str, request_body: &Value) -> Result<Value, String> {
            self.seen.lock().unwrap().push(request_body.clone());
            Ok(self.response.clone())
        }
    }

    #[test]
    fn molmo_provider_builds_a_request_and_parses_reported_usage() {
        let transport = RecordingTransport {
            seen: Mutex::new(Vec::new()),
            response: json!({
                "choices": [{"message": {"content": "Clicking next. <tool_call>{\"name\":\"computer_use\",\"arguments\":{\"action\":\"left_click\",\"coordinate\":[400,600]}}</tool_call>"}}],
                "usage": {"prompt_tokens": 1234, "completion_tokens": 56},
            }),
        };
        let provider = MolmoWeb2Provider::new(transport, "molmoweb2");
        assert!(provider.capabilities().supports_grounding);
        let reply = provider.predict(&request(2)).unwrap();
        assert_eq!(reply.provider, "molmoweb2");
        assert_eq!(reply.thoughts, "Clicking next.");
        assert_eq!(
            reply.action,
            VisualHelperAction::VisualClick {
                x: 400,
                y: 600,
                revision: 42
            }
        );
        assert_eq!(reply.usage.input_tokens, Some(1234));
        assert_eq!(reply.usage.output_tokens, Some(56));
        assert!(!reply.usage.estimated);
        assert_eq!(provider.name(), "molmoweb2");
    }

    #[test]
    fn visual_provider_refuses_to_send_without_masked_screenshot() {
        let transport = RecordingTransport {
            seen: Mutex::new(Vec::new()),
            response: json!({"choices": []}),
        };
        let provider = MolmoWeb2Provider::new(transport, "molmoweb2");
        let mut empty = request(0);
        empty.screenshot_png_base64.clear();
        assert_eq!(
            provider.predict(&empty).unwrap_err(),
            VisualProviderError::InvalidRequest("masked_screenshot_required".into())
        );
        let bad = provider.predict(&request(0)).unwrap_err();
        assert!(matches!(bad, VisualProviderError::Protocol(_)));
        assert_eq!(provider.transport.seen.lock().unwrap().len(), 1);
    }
}
