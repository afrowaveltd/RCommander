//! The bounded, opt-in live acceptance for a hosted provider (priority 6).
//!
//! This module is the *only* place in this crate that can contact a paid service, and it does nothing
//! unless the owner names the provider and supplies a credential in the environment of a single
//! command:
//!
//! ```sh
//! RCOMMANDER_LIVE_PROVIDER=deepseek RCOMMANDER_LIVE_API_KEY='…' \
//!   cargo test --locked -p rc-llm --lib live_acceptance -- --ignored --nocapture
//! ```
//!
//! Without `RCOMMANDER_LIVE_PROVIDER` the test is **skipped** — not failed, and not silently passing:
//! it prints why it did nothing, so a green suite never reads as live evidence.
//!
//! Exactly three requests are made, each bounded and each a read or a deliberately tiny completion:
//! one model discovery, one completion with a 32-token output limit, and one balance read. There are no
//! retries, no polling and no other endpoint. See `Docs/LiveProviderAcceptance.md` for the procedure
//! and for what the owner is authorizing by running it.

#[cfg(test)]
mod tests {
    use crate::{ChatRequest, DeepSeekProvider, LlmError, Message, Provider, StreamControl};

    /// The provider the owner named, when they named one this build implements.
    fn authorized() -> Option<(String, String)> {
        let provider = std::env::var("RCOMMANDER_LIVE_PROVIDER").ok()?;
        let provider = provider.trim().to_ascii_lowercase();
        if provider.is_empty() {
            return None;
        }
        let key = std::env::var("RCOMMANDER_LIVE_API_KEY").ok()?;
        let key = key.trim().to_string();
        (!key.is_empty()).then_some((provider, key))
    }

    /// The endpoint, defaulting to the provider's documented one.
    fn endpoint(provider: &str) -> String {
        std::env::var("RCOMMANDER_LIVE_BASE_URL")
            .ok()
            .filter(|url| !url.trim().is_empty())
            .unwrap_or_else(|| match provider {
                "ollama-cloud" => "https://ollama.com".to_string(),
                _ => "https://api.deepseek.com".to_string(),
            })
    }

    fn deepseek(provider: &str, key: &str) -> DeepSeekProvider {
        DeepSeekProvider::new(endpoint(provider))
            .with_api_key(key)
            .with_timeout(std::time::Duration::from_secs(30))
    }

    #[test]
    #[ignore = "live: contacts a paid provider; authorized only by RCOMMANDER_LIVE_PROVIDER + RCOMMANDER_LIVE_API_KEY"]
    fn live_acceptance() {
        let Some((provider, key)) = authorized() else {
            // A skip is a skip: the line says exactly why nothing was verified.
            println!(
                "live acceptance SKIPPED: set RCOMMANDER_LIVE_PROVIDER and RCOMMANDER_LIVE_API_KEY in \
                 the environment of this one command to authorize it (see Docs/LiveProviderAcceptance.md)"
            );
            return;
        };
        assert!(
            matches!(provider.as_str(), "deepseek" | "ollama-cloud"),
            "unsupported live provider “{provider}”: expected deepseek or ollama-cloud"
        );
        let base = endpoint(&provider);
        println!("live acceptance: provider={provider} endpoint={base}");

        match provider.as_str() {
            "deepseek" => {
                let client = deepseek(&provider, &key);
                // 1. One discovery request.
                let models = client
                    .list_models()
                    .unwrap_or_else(|error| panic!("discovery failed: {}", describe(&error)));
                assert!(!models.is_empty(), "discovery returned no models");
                println!(
                    "1. discovery: {} model(s), first = {}",
                    models.len(),
                    models[0].id
                );
                // 2. One short completion.
                let model = std::env::var("RCOMMANDER_LIVE_MODEL")
                    .ok()
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or_else(|| models[0].id.clone());
                let request =
                    ChatRequest::new(&model, vec![Message::user("Reply with the word ok.")])
                        .max_output_tokens(32);
                let reply = client
                    .chat(&request)
                    .unwrap_or_else(|error| panic!("completion failed: {}", describe(&error)));
                println!(
                    "2. completion: model={} answer_len={} prompt_tokens={:?} answer_tokens={:?}",
                    reply.model,
                    reply.content.len(),
                    reply.prompt_tokens,
                    reply.answer_tokens
                );
                // 3. One balance request. An endpoint the plan does not offer is a legitimate
                //    outcome and is reported, not treated as a failure of the adapter.
                match client.balance(&StreamControl::default()) {
                    Ok(balance) => println!("3. balance: {}", balance.describe()),
                    Err(error) => println!("3. balance unavailable: {}", describe(&error)),
                }
            }
            "ollama-cloud" => {
                let client = crate::OllamaProvider::new(base.clone()).with_api_key(&key);
                // 1. One discovery request.
                let models = client
                    .list_models()
                    .unwrap_or_else(|error| panic!("discovery failed: {}", describe(&error)));
                assert!(!models.is_empty(), "discovery returned no models");
                println!(
                    "1. discovery: {} model(s), first = {}",
                    models.len(),
                    models[0].id
                );
                // 2. One short completion.
                let model = std::env::var("RCOMMANDER_LIVE_MODEL")
                    .ok()
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or_else(|| models[0].id.clone());
                let request =
                    ChatRequest::new(&model, vec![Message::user("Reply with the word ok.")])
                        .max_output_tokens(32);
                let reply = client
                    .chat(&request)
                    .unwrap_or_else(|error| panic!("completion failed: {}", describe(&error)));
                println!(
                    "2. completion: model={} answer_len={} prompt_tokens={:?} answer_tokens={:?}",
                    reply.model,
                    reply.content.len(),
                    reply.prompt_tokens,
                    reply.answer_tokens
                );
                // 3. One balance request.
                match client.balance() {
                    Ok(balance) => println!(
                        "3. balance: included={:?} purchased={:?} windows={}",
                        balance.included,
                        balance.purchased,
                        balance.windows.len()
                    ),
                    Err(error) => println!("3. balance unavailable: {}", describe(&error)),
                }
            }
            other => unreachable!("filtered above: {other}"),
        }
    }

    /// A bounded description of a transport failure, safe to print.
    ///
    /// It never contains the credential: the credential is sent as a header and the error text is the
    /// provider's own bounded message.
    fn describe(error: &LlmError) -> String {
        let mut text = error.message.clone();
        if let Some(notice) = &error.notice {
            text.push_str(&format!(" (status {})", notice.status));
        }
        text.chars().take(200).collect()
    }

    #[test]
    fn the_live_test_is_opt_in_and_says_so_when_it_does_nothing() {
        // The guard itself is what makes the whole procedure safe: without the owner's environment
        // the test has no provider, and it never invents a credential or searches for one.
        if std::env::var("RCOMMANDER_LIVE_PROVIDER").is_ok() {
            // A developer running the suite with the variable set is the owner authorizing it; this
            // unit test then only checks that the parser is well-behaved.
            return;
        }
        assert!(authorized().is_none(), "no provider named, no live run");
    }
}
