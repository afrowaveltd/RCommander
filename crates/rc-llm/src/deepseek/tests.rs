//! DeepSeek adapter tests against an in-process server: the transport is real, the destination is a
//! socket in this process, and no paid inference is ever requested.
//!
//! What these tests establish is the *protocol* this build implements: the documented paths, the
//! bearer credential over an allowed transport, discovery, reasoning separation, streaming usage,
//! structured errors and the read-only balance. What they cannot establish is that DeepSeek's live
//! service answers exactly this way today, which is why the live check is a separate, optional,
//! explicitly authorized test.

use super::*;
use crate::tests::FakeServer;
use rc_core::generation::ContextSource;

const MODELS: &str = r#"{"object":"list","data":[
 {"id":"deepseek-flash","object":"model","owned_by":"deepseek","name":"DeepSeek-V4.1-Flash",
  "context_window":131072,"max_output_tokens":8192},
 {"id":"deepseek-v4-pro","object":"model","owned_by":"deepseek","name":"DeepSeek-V4-Pro",
  "context_window":393216,"max_output_tokens":65536,"reasoning_effort":{"low":true}}
]}"#;

/// The documented `/models` example, read on 2026-12-10 from
/// <https://api-docs.deepseek.com/api/list-models/>.
///
/// Copied rather than paraphrased: the documented example is the one shape this adapter has to
/// accept, and a fixture written from memory is how an adapter ends up agreeing with itself instead
/// of with its provider.
const DOCUMENTED_MODELS: &str = r#"{"object":"list","data":[
 {"id":"deepseek-flash","object":"model","owned_by":"deepseek","name":"DeepSeek-V4.1-Flash",
  "context_window":1048576,"max_output_tokens":393216,
  "input_modalities":["text","image"],"output_modalities":["text"],
  "effort":{"supported_levels":["low","high","max"],"default_level":"high"},
  "api_capabilities":{"anthropic_messages":{"system_prompt_update":"in-history","tool_update":"addition-only"}}},
 {"id":"deepseek-v4-pro","object":"model","owned_by":"deepseek","name":"DeepSeek-V4-Pro",
  "context_window":1048576,"max_output_tokens":393216,
  "effort":{"supported_levels":["low","high","max"],"default_level":"high"}}
]}"#;

const CHAT: &str = r#"{"id":"abc","object":"chat.completion","model":"deepseek-flash",
 "choices":[{"index":0,"message":{"role":"assistant","content":"the answer",
   "reasoning_content":"first I considered"},"finish_reason":"stop"}],
 "usage":{"prompt_tokens":7,"completion_tokens":11,"total_tokens":18,
   "prompt_cache_hit_tokens":0,"prompt_cache_miss_tokens":7,
   "prompt_tokens_details":{"cached_tokens":0},
   "completion_tokens_details":{"reasoning_tokens":4}}}"#;

const STREAM: &str = "data: {\"id\":\"abc\",\"object\":\"chat.completion.chunk\",\"model\":\"deepseek-flash\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"thinking\"}}]}\n\n\
data: {\"id\":\"abc\",\"object\":\"chat.completion.chunk\",\"model\":\"deepseek-flash\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"the \"}}]}\n\n\
data: {\"id\":\"abc\",\"object\":\"chat.completion.chunk\",\"model\":\"deepseek-flash\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"answer\"},\"finish_reason\":\"stop\"}]}\n\n\
data: {\"id\":\"abc\",\"object\":\"chat.completion.chunk\",\"model\":\"deepseek-flash\",\"choices\":[],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":11,\"total_tokens\":18,\"completion_tokens_details\":{\"reasoning_tokens\":4}}}\n\n\
data: [DONE]\n\n";

const BALANCE: &str = r#"{"is_available":true,"balance_infos":[
 {"currency":"CNY","total_balance":"110.00","granted_balance":"10.00","topped_up_balance":"100.00"}
]}"#;

fn provider(server: &FakeServer, key: Option<&str>) -> DeepSeekProvider {
    let mut provider = DeepSeekProvider::new(&server.base_url);
    if let Some(key) = key {
        provider = provider.with_api_key(key);
    }
    provider
}

fn request() -> ChatRequest {
    ChatRequest::new("deepseek-flash", vec![crate::Message::user("hello")]).max_output_tokens(64)
}

#[test]
fn discovery_reads_the_documented_model_list_and_its_stated_limits() {
    let server = FakeServer::start(vec![("/models".to_string(), 200, MODELS.to_string())]);
    let provider = provider(&server, Some("sk-test"));
    let models = provider.list_models().unwrap();
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].id, "deepseek-flash");
    let advertised = serde_json::to_value(&models[0]).unwrap();
    assert_eq!(advertised["context_tokens"], 131_072);
    // A hosted model occupies no local disk and the adapter does not invent a size.
    assert_eq!(models[0].size, None);
    assert_eq!(provider.kind(), "deepseek");
    // The credential was sent, over a loopback address the adapter allows for a fixture.
    let headers = server.request_headers.lock().unwrap().clone();
    assert!(
        headers[0]
            .to_ascii_lowercase()
            .contains("authorization: bearer sk-test"),
        "{:?}",
        headers[0]
    );
    // The limits are exactly the provider's numbers.
    let generation = provider.generation_capabilities("deepseek-v4-pro").unwrap();
    let context = generation
        .effective_context
        .expect("the provider states it");
    assert_eq!(context.tokens.get(), 393_216);
    assert_eq!(context.source, ContextSource::ProviderReported);
    assert_eq!(
        generation.max_generated.map(|limit| limit.get()),
        Some(65_536)
    );
    // A model the provider does not list has no reported limits, rather than invented ones.
    let unknown = provider.generation_capabilities("not-a-model").unwrap();
    assert!(unknown.effective_context.is_none());
    assert!(unknown.max_generated.is_none());
}

#[test]
fn discovery_recognizes_effort_levels_without_a_legacy_thinking_flag() {
    let list = serde_json::from_str(DOCUMENTED_MODELS).unwrap();
    let models = super::parse_models(&list);
    assert!(models[0].capabilities.iter().any(|name| name == "thinking"));
}

#[test]
fn the_documented_effort_levels_are_read_as_reasoning_support() {
    // The adapter used to look only for `reasoning_effort` and `thinking`, neither of which the
    // documented model list has, so a model whose provider says exactly which effort levels it
    // accepts was reported as having no reasoning control at all.
    let server = FakeServer::start(vec![(
        "/models".to_string(),
        200,
        DOCUMENTED_MODELS.to_string(),
    )]);
    let provider = provider(&server, Some("sk-test"));
    let generation = provider.generation_capabilities("deepseek-flash").unwrap();
    let rc_core::generation::Support::Available(options) = generation.reasoning else {
        panic!(
            "the documented effort levels are reasoning support: {:?}",
            generation.reasoning
        );
    };
    // Exactly the levels the provider lists, in the order it lists them.
    assert_eq!(options.efforts, ["low", "high", "max"]);
    // `supported_levels` excludes `none`, which is documented as turning thinking off, so its
    // absence from the list is the statement that reasoning can be disabled.
    assert!(
        options.off,
        "the documented `none` level turns thinking off"
    );
    assert!(options.on);
    // The server's own default, as a control this build can send.
    assert_eq!(
        options.default,
        Some(rc_core::generation::ReasoningControl::Effort("high".into()))
    );
    // The list is a display order, not an effort ranking: no "lowest" is invented from it.
    assert_eq!(options.lowest_effort, None);
    // The window and output limit are the documented ones, and the window counts input *and*
    // output, which is why every budget in this build reserves the output inside it.
    assert_eq!(
        generation
            .effective_context
            .map(|context| context.tokens.get()),
        Some(1_048_576)
    );
    assert_eq!(
        generation.max_generated.map(|limit| limit.get()),
        Some(393_216)
    );
    assert_eq!(
        generation.effective_context.map(|context| context.source),
        Some(ContextSource::ProviderReported)
    );
}

#[test]
fn a_default_effort_the_model_does_not_list_is_not_offered() {
    // The documentation says `default_level` is always one of `supported_levels`. A server that
    // breaks that is not trusted with it: offering a level the model may reject is worse than
    // offering none, because the owner would read a failure as a bug in this build.
    let body = r#"{"object":"list","data":[
     {"id":"m","object":"model","owned_by":"deepseek",
      "effort":{"supported_levels":["low","high"],"default_level":"max"}}]}"#;
    let server = FakeServer::start(vec![("/models".to_string(), 200, body.to_string())]);
    let provider = provider(&server, Some("sk-test"));
    let generation = provider.generation_capabilities("m").unwrap();
    let rc_core::generation::Support::Available(options) = generation.reasoning else {
        panic!("the levels are still supported: {:?}", generation.reasoning);
    };
    assert_eq!(options.efforts, ["low", "high"]);
    assert_eq!(
        options.default, None,
        "a default outside the list is dropped"
    );
}

#[test]
fn a_model_without_a_documented_effort_object_reports_no_effort_levels() {
    let server = FakeServer::start(vec![("/models".to_string(), 200, MODELS.to_string())]);
    let provider = provider(&server, Some("sk-test"));
    let generation = provider.generation_capabilities("deepseek-flash").unwrap();
    assert!(
        !matches!(
            generation.reasoning,
            rc_core::generation::Support::Available(_)
        ),
        "a model that lists no levels has none: {:?}",
        generation.reasoning
    );
}

#[test]
fn a_chat_answer_separates_reasoning_from_the_answer_and_reports_usage() {
    let server = FakeServer::start(vec![(
        "/chat/completions".to_string(),
        200,
        CHAT.to_string(),
    )]);
    let provider = provider(&server, Some("sk-test"));
    let reply = provider.chat(&request()).unwrap();
    // The answer is the answer; the reasoning is its own field, never merged into it.
    assert_eq!(reply.content, "the answer");
    assert_eq!(reply.reasoning.as_deref(), Some("first I considered"));
    assert_eq!(reply.prompt_tokens, Some(7));
    assert_eq!(reply.answer_tokens, Some(11));
    assert_eq!(reply.done_reason.as_deref(), Some("stop"));
    // The documented request shape: the model, the messages and the output limit.
    let sent = server.requests.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].starts_with("/chat/completions "), "{}", sent[0]);
    assert!(
        sent[0].contains("\"model\":\"deepseek-flash\""),
        "{}",
        sent[0]
    );
    assert!(sent[0].contains("\"max_tokens\":64"), "{}", sent[0]);
}

#[test]
fn streaming_forwards_reasoning_and_usage_separately() {
    let server = FakeServer::start(vec![(
        "/chat/completions".to_string(),
        200,
        STREAM.to_string(),
    )]);
    let provider = provider(&server, Some("sk-test"));
    let control = StreamControl::default();
    let mut text = String::new();
    let mut reasoning = String::new();
    let mut usage = None;
    let reply = provider
        .chat_stream_controlled(&request(), &control, &mut |event| match event {
            StreamEvent::Text(piece) => text.push_str(piece),
            StreamEvent::Reasoning(piece) => reasoning.push_str(piece),
            StreamEvent::Metrics(metrics) => usage = Some(metrics),
            _ => {}
        })
        .unwrap();
    assert_eq!(text, "the answer");
    assert_eq!(reasoning, "thinking");
    assert_eq!(reply.content, "the answer");
    assert_eq!(reply.reasoning.as_deref(), Some("thinking"));
    // The final chunk's usage reaches the reply, which is where this crate reports token counts,
    // and the reasoning share is kept separately rather than folded into the answer.
    let metrics = usage.expect("the streaming chunks reported metrics");
    assert_eq!(reply.prompt_tokens, Some(7));
    assert_eq!(reply.answer_tokens, Some(11));
    assert_eq!(metrics.reasoning_tokens, Some(4));
    // The request asked for the usage chunk, which is what makes the accounting possible at all.
    let sent = server.requests.lock().unwrap().clone();
    assert!(sent[0].contains("include_usage"), "{}", sent[0]);
}

#[test]
fn the_balance_is_read_only_and_stays_a_currency_amount() {
    let server = FakeServer::start(vec![(
        "/user/balance".to_string(),
        200,
        BALANCE.to_string(),
    )]);
    let provider = provider(&server, Some("sk-test"));
    let balance = provider.balance(&StreamControl::default()).unwrap();
    assert!(balance.available);
    assert_eq!(balance.lines.len(), 1);
    assert_eq!(balance.lines[0].currency, "CNY");
    // The provider's own text is kept as its own text: this build does not recompute a balance.
    assert_eq!(balance.lines[0].total, "110.00");
    assert_eq!(balance.lines[0].granted.as_deref(), Some("10.00"));
    assert_eq!(balance.lines[0].topped_up.as_deref(), Some("100.00"));
    assert!(balance.describe().contains("110.00 CNY"));
    // Reading the balance is a GET: nothing is consumed, topped up or reset.
    let sent = server.requests.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].starts_with("/user/balance "), "{}", sent[0]);
    assert!(!sent[0].contains("topped_up") && !sent[0].contains("POST"));
}

#[test]
fn a_balance_the_provider_did_not_state_stays_unstated() {
    let server = FakeServer::start(vec![(
        "/user/balance".to_string(),
        200,
        r#"{"is_available":false}"#.to_string(),
    )]);
    let provider = provider(&server, Some("sk-test"));
    let balance = provider.balance(&StreamControl::default()).unwrap();
    assert!(!balance.available);
    assert!(balance.lines.is_empty());
    assert!(balance.describe().contains("not available"));
    // An answer that omits availability is not read as available.
    let parsed = parse_balance(&serde_json::json!({"balance_infos": []}));
    assert!(!parsed.available);
}

#[test]
fn a_provider_error_is_reported_as_a_structured_refusal() {
    // A 401 is a provider answer, not a transport failure, and the body's error is kept as bounded
    // evidence rather than as a message this build invented.
    let server = FakeServer::start(vec![(
        "/chat/completions".to_string(),
        401,
        r#"{"error":{"message":"Authentication Fails","type":"authentication_error"}}"#.to_string(),
    )]);
    let provider = provider(&server, Some("sk-wrong"));
    let error = provider.chat(&request()).unwrap_err();
    let notice = error.notice.expect("the provider's answer is evidence");
    assert_eq!(notice.status, 401);
    assert!(!notice.is_rate_limited());
    assert!(error.message.contains("401"), "{}", error.message);
    assert!(
        error.transport.is_none(),
        "an answer is not a transport failure"
    );
}

#[test]
fn a_rate_limit_is_distinguishable_from_an_ordinary_failure() {
    let server = FakeServer::start(vec![(
        "/chat/completions".to_string(),
        429,
        r#"{"error":{"message":"Rate limit reached"}}"#.to_string(),
    )]);
    let provider = provider(&server, Some("sk-test"));
    let error = provider.chat(&request()).unwrap_err();
    let notice = error.notice.expect("the provider answered");
    assert!(notice.is_rate_limited());
}

#[test]
fn a_credential_is_never_sent_over_plaintext_to_another_host() {
    // The endpoint validation is structural: a bearer token over http to a remote address would be a
    // downgrade, so the adapter refuses before opening the connection.
    let provider = DeepSeekProvider::new("http://api.deepseek.example").with_api_key("sk-secret");
    let error = provider.chat(&request()).unwrap_err();
    assert!(
        error.message.contains("HTTPS"),
        "the refusal says why: {}",
        error.message
    );
    // The documented origin, and a configured /v1 suffix, are both accepted.
    assert_eq!(
        DeepSeekProvider::new("https://api.deepseek.com/").base_url(),
        "https://api.deepseek.com"
    );
    assert_eq!(
        DeepSeekProvider::new("https://api.deepseek.com/v1").base_url(),
        "https://api.deepseek.com"
    );
}

#[test]
fn an_invalid_generation_limit_is_refused_before_anything_is_sent() {
    let server = FakeServer::start(vec![]);
    let provider = provider(&server, Some("sk-test"));
    let mut zero = request();
    zero.max_output_tokens = Some(0);
    assert!(provider.chat(&zero).is_err());
    assert!(
        server.requests.lock().unwrap().is_empty(),
        "nothing was sent for a request this build refuses"
    );
}

#[test]
fn a_cancelled_stream_stops_without_claiming_an_answer() {
    let server = FakeServer::start(vec![(
        "/chat/completions".to_string(),
        200,
        STREAM.to_string(),
    )]);
    let provider = provider(&server, Some("sk-test"));
    let control = StreamControl::default();
    control.cancel();
    let reply = provider.chat_stream_controlled(&request(), &control, &mut |_| {});
    assert!(reply.is_err(), "a cancelled stream is not an answer");
}

#[test]
fn discovery_without_an_api_key_still_reads_what_the_provider_offers() {
    // The adapter does not require a credential to *parse* an answer; whether a key is needed is the
    // provider's decision, and a 401 is reported as one.
    let server = FakeServer::start(vec![("/models".to_string(), 200, MODELS.to_string())]);
    let models = DeepSeekProvider::new(&server.base_url)
        .list_models()
        .unwrap();
    assert_eq!(models.len(), 2);
    let headers = server.request_headers.lock().unwrap().clone();
    assert!(
        !headers[0].to_ascii_lowercase().contains("authorization"),
        "no credential, no header: {:?}",
        headers[0]
    );
}

#[test]
fn a_redirect_is_refused_and_never_carries_the_credential_further() {
    // The transport refuses a redirect ("HTTP redirect requires new destination authorization"), so a
    // provider or a proxy cannot use one to move a bearer token to a destination the owner never
    // approved. The refusal names the location and does not carry the credential.
    let server = FakeServer::start(vec![("/chat/completions".to_string(), 302, String::new())]);
    let provider = provider(&server, Some("sk-secret"));
    let error = provider.chat(&request()).unwrap_err();
    assert_eq!(
        error.transport,
        Some(http::HttpErrorKind::Redirect),
        "a redirect is its own transport outcome: {error:?}"
    );
    // The refusal's own words say a new destination authorization is needed, and the message never
    // carries the credential.
    assert!(
        error.message.to_lowercase().contains("redirect"),
        "{}",
        error.message
    );
    assert!(!error.message.contains("sk-secret"), "{}", error.message);
    // Only one request left this process: the client did not follow the redirect itself.
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}

#[test]
fn reviewed_deepseek_stream_checks_the_binding_before_sending_credentials() {
    let server = FakeServer::start(vec![("/chat/completions".into(), 200, STREAM.into())]);
    let other_server = FakeServer::start(vec![]);
    let approved = provider(&server, Some("sk-test"));
    let other = provider(&other_server, Some("sk-other"));
    let request = request();
    let substituted = ChatRequest::new("other-model", request.messages.clone());
    let access = crate::tests::approve_fixture_inference(&approved, &request.model);
    for (adapter, message) in [(&approved, &substituted), (&other, &request)] {
        let error = adapter
            .chat_reviewed(&access, message, &StreamControl::default(), &mut |_| {})
            .unwrap_err();
        assert!(
            error.to_string().contains("reviewed inference scope"),
            "{error}"
        );
    }
    assert!(server.requests.lock().unwrap().is_empty());
    assert!(other_server.requests.lock().unwrap().is_empty());
    let mut streamed = String::new();
    let reply = approved
        .chat_reviewed(&access, &request, &StreamControl::default(), &mut |event| {
            if let StreamEvent::Text(piece) = event {
                streamed.push_str(piece);
            }
        })
        .unwrap();
    assert_eq!(streamed, "the answer");
    assert_eq!(reply.content, streamed);
    assert_eq!(reply.answer_tokens, Some(11));
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let (path, body) = requests[0].split_once(' ').unwrap();
    assert_eq!(path, "/chat/completions");
    let body: serde_json::Value = serde_json::from_str(body).unwrap();
    assert_eq!(body["model"], "deepseek-flash");
    assert_eq!(body["stream_options"]["include_usage"], true);
    assert!(
        server.request_headers.lock().unwrap()[0]
            .to_ascii_lowercase()
            .contains("authorization: bearer sk-test")
    );
}
