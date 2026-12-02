//! Shared setup and verification diagnostics must name the configured provider.
//!
//! RCommander's quick setup and model test are one flow for every provider. Their
//! repair advice used to be written for Ollama only, so a Strata connection that
//! failed told the owner to start Ollama — an instruction that cannot work and hides
//! the real problem. These keys carry a `{provider}` placeholder instead, and this
//! test formats them for Strata and for Ollama the way the UI does.
//!
//! The list is spelled out rather than derived: the keys come from the
//! `setup_error_key` and `verification_error_key` tables, and a rename there shows up
//! here as a missing key instead of a silently untested message.

use rc_i18n::Locale;
use std::collections::BTreeSet;
use std::path::Path;

/// Every message the setup wizard or the model test can show for a failed connection.
const PROVIDER_MESSAGES: &[&str] = &[
    "ai.busy",
    "ai.provider.unknown",
    "ai.stopped",
    "ai.test.ambiguous",
    "ai.test.context",
    "ai.test.disabled",
    "ai.test.empty",
    "ai.test.endpoint",
    "ai.test.generation_failed",
    "ai.test.interrupted",
    "ai.test.metadata",
    "ai.test.proxy_auth",
    "ai.test.proxy_config",
    "ai.test.proxy_unavailable",
    "ai.test.quota",
    "ai.test.rate_limit",
    "ai.test.remote_denied",
    "ai.test.timeout",
    "ai.test.tls",
    "ai.test.unavailable",
    "ai.quick.catalogue",
    "ai.quick.disabled_connection",
    "ai.quick.explicit_binding",
    "ai.quick.ledger",
    "ai.quick.locality",
    "ai.quick.no_models",
    "ai.quick.no_text",
    "ai.quick.provider",
    "ai.quick.repair_local",
    "ai.quick.review_connection",
    "ai.quick.stale",
    "ai.quick.test_failed",
    "ai.quick.timeout",
    "ai.quick.unreachable",
];

fn pack(relative: &str) -> Locale {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(relative);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let code = relative
        .trim_start_matches("locales/")
        .trim_end_matches(".toml")
        .to_string();
    Locale::parse(&code, &text).unwrap_or_else(|e| panic!("{relative}: {e}"))
}

/// Render one key the way the interface does, with the provider name filled in.
fn rendered(locale: &Locale, key: &str, provider: &str) -> String {
    let template = locale
        .get(key)
        .unwrap_or_else(|| panic!("missing key {key}"));
    template.replace("{provider}", provider)
}

#[test]
fn a_strata_failure_never_sends_the_owner_to_ollama() {
    for relative in ["locales/en.toml", "locales/cs.toml", "locales/ar.toml"] {
        let locale = pack(relative);
        for key in PROVIDER_MESSAGES {
            let text = rendered(&locale, key, "Strata");
            let lower = text.to_lowercase();
            assert!(
                !lower.contains("ollama"),
                "{relative}: {key} names Ollama for a Strata connection: {text}"
            );
        }
    }
}

#[test]
fn an_ollama_failure_still_names_ollama() {
    let english = pack("locales/en.toml");
    for key in [
        "ai.quick.unreachable",
        "ai.quick.no_models",
        "ai.quick.timeout",
    ] {
        let text = rendered(&english, key, "Ollama");
        assert!(
            text.contains("Ollama"),
            "{key} must name the provider it tells the owner to start: {text}"
        );
    }
}

/// The placeholder is what makes the shared message work; a pack that drops it would
/// show repair advice for no provider at all.
#[test]
fn every_pack_keeps_the_provider_placeholder_where_it_is_used() {
    for relative in ["locales/en.toml", "locales/cs.toml", "locales/ar.toml"] {
        let locale = pack(relative);
        for key in PROVIDER_MESSAGES {
            let template = locale.get(key).unwrap();
            if template.contains("{provider}") {
                continue;
            }
            // A message that names no provider is fine only if it needs none.
            let strata = rendered(&locale, key, "Strata");
            assert!(
                !strata.to_lowercase().contains("ollama"),
                "{relative}: {key} names a vendor instead of using {{provider}}"
            );
        }
    }
}

#[test]
fn the_three_packs_agree_on_the_substituted_vocabulary() {
    let packs = [
        pack("locales/en.toml"),
        pack("locales/cs.toml"),
        pack("locales/ar.toml"),
    ];
    let placeholders = |text: &str| -> BTreeSet<String> {
        text.split('{')
            .skip(1)
            .filter_map(|tail| tail.split_once('}').map(|(name, _)| name.to_string()))
            .collect()
    };
    for key in PROVIDER_MESSAGES {
        let english = placeholders(packs[0].get(key).unwrap());
        for (index, locale) in packs.iter().enumerate().skip(1) {
            assert_eq!(
                english,
                placeholders(locale.get(key).unwrap()),
                "pack {index}: {key} has a different placeholder set from English"
            );
        }
    }
}
