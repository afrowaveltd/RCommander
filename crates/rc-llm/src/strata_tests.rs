use super::*;
use crate::{Message, Provider, ToolSpec, tests::FakeServer};
use rc_core::generation::Support;
use std::num::NonZeroU64;

const HEALTH: &str = r#"{"status":"ok","service":"strata","model":"fixture","loaded":true,"max_context":8192,"family":null}"#;
const MODELS: &str = r#"{"data":[{"id":"fixture","owned_by":"strata","status":{"value":"loaded"},"context_length":8192,"limit":{"output":4096}},{"id":"alias","owned_by":"strata"}]}"#;
const ANSWER: &str = r#"{"model":"fixture","choices":[{"index":0,"message":{"content":"Ž visible","reasoning_content":"hidden"},"finish_reason":"stop"}],"usage":{"prompt_tokens":50,"completion_tokens":12}}"#;

/// The reasoning dialect the served template actually renders: it names its own
/// effort levels and lets a caller switch thinking off. Two builds of the same
/// protocol serve the same template, so the build number is not the evidence.
const EFFORT_TEMPLATE: &str = "{%- if enable_thinking is undefined or enable_thinking is true %}{%- set resolved_reasoning_effort = reasoning_effort|default('xhigh') %}{%- if resolved_reasoning_effort not in ('xhigh', 'medium', 'low') %}{{- raise_exception('Unexpected reasoning effort') }}{%- endif %}{%- endif %}";
const PLAIN_TEMPLATE: &str = "{%- for message in messages %}{{- message.content }}{%- endfor %}";

/// A server whose properties are built here, so one field can differ per case.
fn server(build: &str, template: &str, answer: &str) -> FakeServer {
    let props = serde_json::json!({
        "model_alias": "fixture",
        "is_sleeping": false,
        "model_path": "/synthetic/weights",
        "build_info": build,
        "chat_template": template,
        "default_generation_settings": {"n_ctx": 8192},
        "chat_template_caps": {"supports_tools": true, "supports_tool_calls": true},
    });
    FakeServer::start(vec![
        ("/health".into(), 200, HEALTH.into()),
        ("/v1/models".into(), 200, MODELS.into()),
        ("/props".into(), 200, props.to_string()),
        ("/v1/chat/completions".into(), 200, answer.into()),
    ])
}

fn fixture(answer: &str) -> FakeServer {
    server("Strata 0.1.70", EFFORT_TEMPLATE, answer)
}

#[test]
fn reviewed_strata_stream_uses_only_the_approved_chat_endpoint() {
    use rc_core::{policy::Policy, providers::ProviderKind};
    use rc_network::{dns::SystemResolver, egress::EgressBroker};
    use std::sync::Arc;

    let response = concat!(
        "data: {\"model\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"visible\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    let host = fixture(response);
    let provider = StrataProvider::new(format!("{}/v1", host.base_url));
    let broker = Arc::new(EgressBroker::new(
        Arc::new(Policy::for_user_profile(None)),
        Arc::new(SystemResolver),
    ));
    let destination =
        crate::inference_destination(ProviderKind::Strata, provider.base_url()).unwrap();
    let access = broker.approve_inference(destination, "fixture", 1).unwrap();
    let request = ChatRequest::new("fixture", vec![Message::user("approved excerpt")]);
    let reply = provider
        .chat_reviewed(&access, &request, &StreamControl::default(), &mut |_| {})
        .unwrap();
    assert_eq!(reply.content, "visible");
    let requests = host.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].starts_with("/v1/chat/completions "));
    assert!(requests[0].contains("approved excerpt"));
}

#[test]
fn strata_discovery_checks_the_brand_loaded_identity_and_exact_model() {
    let host = fixture(ANSWER);
    let provider = StrataProvider::new(format!("{}/v1", host.base_url));
    let models = provider.list_models().unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "fixture");
    assert!(models[0].supports_tools());
    assert!(
        provider
            .model_details("fixture")
            .unwrap()
            .unwrap()
            .local_weights
    );
    assert!(provider.model_details("alias").is_err());
    let cap = provider.generation_capabilities("fixture").unwrap();
    assert_eq!(cap.effective_context.unwrap().tokens.get(), 8192);
    assert_eq!(cap.max_generated.unwrap().get(), 4096);
    assert_eq!(cap.runtime_context, Support::Unavailable);
    let Support::Available(reasoning) = cap.reasoning else {
        panic!("missing local dialect");
    };
    assert!(reasoning.off);
    assert_eq!(reasoning.efforts, ["low", "medium", "high"]);
    assert!(reasoning.budget.is_some());
    assert!(
        !host
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.contains("/chat/completions"))
    );
}

#[test]
fn a_different_service_or_model_never_receives_the_question() {
    let impostor = FakeServer::start(vec![(
        "/health".into(),
        200,
        r#"{"status":"ok","loaded":true,"model":"fixture"}"#.into(),
    )]);
    assert!(
        StrataProvider::new(&impostor.base_url)
            .list_models()
            .is_err()
    );
    assert_eq!(*impostor.requests.lock().unwrap(), ["/health "]);
    let host = fixture(ANSWER);
    let error = StrataProvider::new(&host.base_url)
        .chat(&ChatRequest::new(
            "alias",
            vec![Message::user("fixture question")],
        ))
        .unwrap_err();
    assert!(error.to_string().contains("loaded"));
    assert!(
        !host
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.contains("fixture question"))
    );
}

#[test]
fn strata_wire_sends_only_supported_controls_and_returns_visible_usage() {
    let host = fixture(ANSWER);
    let provider = StrataProvider::new(&host.base_url);
    let mut request = ChatRequest::new("fixture", vec![Message::user("synthetic question")])
        .max_output_tokens(80);
    request.reasoning = Some(ReasoningControl::Effort("medium".into()));
    let answer = provider.chat(&request).unwrap();
    assert_eq!(answer.content, "Ž visible");
    assert_eq!(answer.prompt_tokens, Some(50));
    assert_eq!(answer.answer_tokens, Some(12));
    let requests = host.requests.lock().unwrap();
    let posted = requests
        .last()
        .unwrap()
        .strip_prefix("/v1/chat/completions ")
        .unwrap();
    let body: serde_json::Value = serde_json::from_str(posted).unwrap();
    assert_eq!(body["max_tokens"], 80);
    assert_eq!(body["reasoning_effort"], "medium");
    assert!(body.get("strata_mcp").is_none());
    assert!(body.get("options").is_none());
    drop(requests);
    request.requested_runtime_context = NonZeroU64::new(16_384);
    assert!(provider.chat(&request).is_err());
    assert_eq!(
        host.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|line| line.starts_with("/v1/chat/completions "))
            .count(),
        1
    );
}

#[test]
fn strata_stream_requires_terminal_event_and_correlates_structured_calls() {
    let chunks = concat!(
        "data: {\"model\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"hidden\"}}]}\n\n",
        "data: {\"model\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"visible\"}}]}\n\n",
        "data: {\"model\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"fixture_tool\",\"arguments\":\"{\\\"v\\\":\"}}]}}]}\n\n",
        "data: {\"model\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"1}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: {\"model\":\"fixture\",\"choices\":[],\"usage\":{\"prompt_tokens\":50,\"completion_tokens\":12}}\n\n",
    );
    let request =
        ChatRequest::new("fixture", vec![Message::user("test")]).tools(vec![ToolSpec::new(
            "fixture_tool",
            "fixture",
            serde_json::json!({"type":"object"}),
        )]);
    for done in [false, true] {
        let wire = format!("{chunks}{}", if done { "data: [DONE]\n\n" } else { "" });
        let host = fixture(&wire);
        let mut visible = String::new();
        let reply = StrataProvider::new(&host.base_url)
            .chat_stream(&request, &mut |text| visible.push_str(text));
        assert_eq!(visible, "visible");
        if done {
            let reply = reply.unwrap();
            assert_eq!(reply.answer_tokens, Some(12));
            assert_eq!(reply.tool_calls[0].id.as_deref(), Some("call_1"));
            assert_eq!(reply.tool_calls[0].arguments["v"], 1);
        } else {
            assert!(reply.unwrap_err().to_string().contains("completion"));
        }
    }
}

#[test]
fn strata_keeps_tool_results_correlated_and_cancellation_local() {
    let host = fixture(ANSWER);
    let provider = StrataProvider::new(&host.base_url);
    let mut call = crate::ToolCall::new("fixture_tool", serde_json::json!({"v":1}));
    call.id = Some("call_1".into());
    let request = ChatRequest::new(
        "fixture",
        vec![
            Message::user("fixture"),
            Message::assistant("").with_tool_calls(vec![call.clone()]),
            Message::tool("verified source result").for_tool_call(&call),
        ],
    );
    let cancelled = StreamControl::default();
    cancelled.cancel();
    assert!(
        provider
            .chat_stream_controlled(&request, &cancelled, &mut |_| {})
            .is_err()
    );
    assert!(host.requests.lock().unwrap().is_empty());
    assert_eq!(provider.chat(&request).unwrap().content, "Ž visible");
    let requests = host.requests.lock().unwrap();
    let posted = requests
        .last()
        .unwrap()
        .strip_prefix("/v1/chat/completions ")
        .unwrap();
    let body: serde_json::Value = serde_json::from_str(posted).unwrap();
    assert_eq!(body["messages"][1]["tool_calls"][0]["id"], "call_1");
    assert_eq!(body["messages"][2]["tool_call_id"], "call_1");
}

#[test]
fn strata_keeps_bearer_keys_off_the_identity_probe() {
    let host = fixture(ANSWER);
    let provider = StrataProvider::new(&host.base_url).with_api_key("fixture-bearer");
    assert!(!format!("{provider:?}").contains("fixture-bearer"));
    provider
        .chat(&ChatRequest::new("fixture", vec![Message::user("fixture")]))
        .unwrap();
    let headers = host.request_headers.lock().unwrap();
    assert_eq!(headers.len(), 4);
    assert!(!headers[0].contains("fixture-bearer"));
    assert!(
        headers[1..]
            .iter()
            .all(|headers| headers.contains("Bearer fixture-bearer"))
    );

    let wrong = FakeServer::start(vec![("/health".into(), 200, r#"{"status":"ok"}"#.into())]);
    assert!(
        StrataProvider::new(&wrong.base_url)
            .with_api_key("fixture-bearer")
            .list_models()
            .is_err()
    );
    let headers = wrong.request_headers.lock().unwrap();
    assert_eq!(headers.len(), 1);
    assert!(!headers[0].contains("fixture-bearer"));
}

#[test]
fn strata_preserves_native_prefill_decode_and_reasoning_measurements() {
    let events = concat!(
        "data: {\"model\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"visible\"},\"finish_reason\":\"stop\"}],\"timings\":{\"prompt_ms\":12.5,\"predicted_ms\":77.25}}\n\n",
        "data: {\"model\":\"fixture\",\"choices\":[],\"usage\":{\"completion_tokens\":12,\"completion_tokens_details\":{\"reasoning_tokens\":4}}}\n\n",
        "data: [DONE]\n\n",
    );
    let host = fixture(events);
    let request = ChatRequest::new("fixture", vec![Message::user("fixture")]);
    let mut measurements = Vec::new();
    let provider = StrataProvider::new(&host.base_url);
    provider
        .chat_stream_controlled(&request, &StreamControl::default(), &mut |event| {
            if let StreamEvent::Metrics(metrics) = event {
                measurements.push(metrics);
            }
        })
        .unwrap();
    assert_eq!(measurements.len(), 2);
    assert_eq!(measurements[0].prompt_duration.unwrap().as_micros(), 12_500);
    assert_eq!(
        measurements[0].generation_duration.unwrap().as_micros(),
        77_250
    );
    assert_eq!(measurements[0].reasoning_tokens, None);
    assert_eq!(measurements[1].reasoning_tokens, Some(4));
}

#[test]
fn strata_cancellation_stops_delivery_after_the_current_chunk() {
    let events = concat!(
        "data: {\"model\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"first\"}}]}\n\n",
        "data: {\"model\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"second\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    let host = fixture(events);
    let provider = StrataProvider::new(&host.base_url);
    let request = ChatRequest::new("fixture", vec![Message::user("fixture")]);
    let control = StreamControl::default();
    let mut visible = String::new();
    assert!(
        provider
            .chat_stream_controlled(&request, &control, &mut |event| {
                if let StreamEvent::Text(text) = event {
                    visible.push_str(text);
                    control.cancel();
                }
            })
            .is_err()
    );
    assert_eq!(visible, "first");
}

#[test]
fn strata_reads_the_reasoning_dialect_from_the_served_template() {
    // The owner's running engine reports build 0.1.69 and renders a template that
    // validates `reasoning_effort` itself. Refusing the controls because a newer
    // build number exists would take the working setting away from that server.
    let older = server("Strata 0.1.69", EFFORT_TEMPLATE, ANSWER);
    let Support::Available(options) = StrataProvider::new(&older.base_url)
        .generation_capabilities("fixture")
        .unwrap()
        .reasoning
    else {
        panic!("a template that declares its effort levels must advertise them");
    };
    assert!(options.off);
    assert_eq!(options.efforts, ["low", "medium", "high"]);
    assert_eq!(options.lowest_effort.as_deref(), Some("low"));

    // A template that does not mention the setting cannot be assumed to render it.
    let plain = server("Strata 0.1.70", PLAIN_TEMPLATE, ANSWER);
    assert_eq!(
        StrataProvider::new(&plain.base_url)
            .generation_capabilities("fixture")
            .unwrap()
            .reasoning,
        Support::Unknown
    );
}

#[test]
fn strata_reports_activity_for_reasoning_only_traffic_without_showing_it() {
    // Thinking arrives as `reasoning_content` and the server keeps the socket warm
    // with comment lines. Both prove the request is alive, so the caller's
    // inactivity timer must see them; neither may become answer text.
    let events = concat!(
        ": keep-alive\n\n",
        "data: {\"model\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"hidden thinking\"}}]}\n\n",
        "data: {\"model\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"visible\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    let host = fixture(events);
    let request = ChatRequest::new("fixture", vec![Message::user("fixture")]);
    let mut activity = 0;
    let mut visible = String::new();
    StrataProvider::new(&host.base_url)
        .chat_stream_controlled(
            &request,
            &StreamControl::default(),
            &mut |event| match event {
                StreamEvent::Activity => activity += 1,
                StreamEvent::Text(text) => visible.push_str(text),
                _ => {}
            },
        )
        .unwrap();
    assert_eq!(visible, "visible", "hidden reasoning must not be shown");
    assert!(
        activity >= 3,
        "keep-alive and reasoning-only lines must count as activity, saw {activity}"
    );
}

#[test]
fn strata_desktop_host_v1_surface_is_detected_without_engine_health_or_props() {
    const HOST_MODELS: &str = r#"{"object":"list","data":[{"id":"fixture","object":"model","owned_by":"strata","status":{"value":"loaded"},"context_length":4096,"architecture":{"input_modalities":["text","image"],"output_modalities":["text"]},"meta":{"instanceId":"s1","n_ctx":4096}},{"id":"fixture","object":"model","owned_by":"strata","alias_of":"fixture","status":{"value":"loaded"}}]}"#;
    let host = FakeServer::start(vec![
        ("/health".into(), 404, r#"{"error":"not found"}"#.into()),
        ("/v1/models".into(), 200, HOST_MODELS.into()),
        ("/v1/chat/completions".into(), 200, ANSWER.into()),
    ]);
    let provider =
        StrataProvider::new(format!("{}/v1", host.base_url)).with_api_key("fixture-bearer");
    let models = provider.list_models().unwrap();
    assert_eq!(
        provider.last_surface(),
        Some(crate::ProviderSurface::DesktopHost)
    );
    assert_eq!(
        models.len(),
        1,
        "duplicate alias row does not duplicate the model"
    );
    assert_eq!(models[0].id, "fixture");
    assert!(
        !models[0].supports_tools(),
        "tools stay unconfirmed without /props evidence"
    );
    let capabilities = provider.generation_capabilities("fixture").unwrap();
    assert_eq!(capabilities.effective_context.unwrap().tokens.get(), 4096);
    assert_eq!(capabilities.reasoning, Support::Unknown);
    assert!(
        provider
            .model_details("fixture")
            .unwrap()
            .unwrap()
            .local_weights
    );
    let reply = provider
        .chat(&ChatRequest::new(
            "fixture",
            vec![Message::user("host-mode question")],
        ))
        .unwrap();
    assert_eq!(reply.content, "Ž visible");
    let requests = host.requests.lock().unwrap();
    assert!(
        requests
            .iter()
            .any(|request| request.starts_with("/health "))
    );
    assert!(
        requests
            .iter()
            .any(|request| request.starts_with("/v1/models "))
    );
    assert!(!requests.iter().any(|request| request.contains("/props")));
    drop(requests);
    let headers = host.request_headers.lock().unwrap();
    assert!(headers.len() >= 2);
    let expected = ["Bearer ", "fixture", "-bearer"].concat();
    assert!(headers.iter().any(|headers| headers.contains(&expected)));
    assert!(
        headers.iter().any(|headers| !headers.contains(&expected)),
        "the unprotected /health probe must not carry the bearer key"
    );

    // A tool request is refused because the desktop host provided no template evidence.
    let tool = ChatRequest {
        tools: vec![ToolSpec {
            name: "fixture_tool".into(),
            description: "fixture".into(),
            parameters: serde_json::json!({"type":"object"}),
        }],
        ..ChatRequest::new("fixture", vec![Message::user("tool question")])
    };
    assert!(provider.chat(&tool).is_err());
    assert!(
        !host
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.contains("tool question"))
    );
}

#[test]
fn direct_engine_surface_is_reported_when_health_and_props_answer() {
    let host = fixture(ANSWER);
    let provider = StrataProvider::new(format!("{}/v1", host.base_url));
    let _ = provider.list_models().unwrap();
    assert_eq!(
        provider.last_surface(),
        Some(crate::ProviderSurface::DirectEngine)
    );
}
