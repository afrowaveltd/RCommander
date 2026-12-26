//! Opt-in live check against an installed LocalMaxxer engine.
//!
//! Handshake, model discovery and hardware probe only touch the installed
//! executable; no model is loaded and no generation is started. Run with:
//!
//! ```text
//! RCOMMANDER_LIVE_LOCALMAXXER="C:/Program Files/LocalMaxxer/resources/engine/lmx-engine.exe" \
//! cargo test --locked -p rc-llm --test localmaxxer_live -- --ignored --nocapture
//! ```
//!
//! Set `RCOMMANDER_LIVE_LOCALMAXXER_MODEL` as well to try one small bounded
//! generation with an already downloaded model. RCommander never downloads one.

use rc_llm::{ChatRequest, LocalMaxxerProvider, Message, Provider};
use std::time::Duration;

fn engine_path() -> Option<String> {
    std::env::var("RCOMMANDER_LIVE_LOCALMAXXER")
        .ok()
        .filter(|path| !path.trim().is_empty())
}

#[test]
#[ignore = "requires an installed LocalMaxxer engine chosen by the owner"]
fn live_localmaxxer_handshake_discovery_and_probe() {
    let Some(path) = engine_path() else {
        eprintln!("RCOMMANDER_LIVE_LOCALMAXXER not set");
        return;
    };
    let provider = LocalMaxxerProvider::new(path).with_timeout(Duration::from_secs(20));
    let models = provider.list_models().expect("LocalMaxxer model listing");
    println!(
        "lmx-engine version={:?} models={:?}",
        provider.engine_version(),
        models.iter().map(|model| &model.id).collect::<Vec<_>>()
    );
    assert!(
        !models.is_empty(),
        "no downloaded LocalMaxxer models reported"
    );
    assert!(models.iter().all(|model| !model.supports_tools()));
    let details = provider
        .model_details(&models[0].id)
        .expect("details")
        .expect("known model");
    assert!(details.local_weights);
    let probe = provider.probe_hardware().expect("hardware probe");
    println!("probe hw={} plan={}", probe["hw"], probe["plan"]);
    provider.shutdown();
}

#[test]
#[ignore = "requires an installed LocalMaxxer engine and explicit model authorization"]
fn live_localmaxxer_bounded_generation() {
    let Some(path) = engine_path() else {
        return;
    };
    let Some(model) = std::env::var("RCOMMANDER_LIVE_LOCALMAXXER_MODEL")
        .ok()
        .filter(|model| !model.trim().is_empty())
    else {
        eprintln!("RCOMMANDER_LIVE_LOCALMAXXER_MODEL not set; skipping generation");
        return;
    };
    let provider = LocalMaxxerProvider::new(path)
        .with_timeout(Duration::from_secs(20))
        .with_generation_timeout(Duration::from_secs(600));
    let mut request = ChatRequest::new(&model, vec![Message::user("Reply with exactly: LMX-OK")]);
    request.max_output_tokens = Some(64);
    let reply = provider.chat(&request).expect("LocalMaxxer generation");
    println!(
        "lmx reply content={:?} reasoning_chars={} prompt_tokens={:?} answer_tokens={:?}",
        reply.content,
        reply.reasoning.as_deref().map_or(0, str::len),
        reply.prompt_tokens,
        reply.answer_tokens
    );
    assert!(!reply.content.is_empty() || reply.reasoning.is_some());
    assert_eq!(provider.model_loaded(&model).unwrap(), Some(true));
    provider.shutdown();
}
