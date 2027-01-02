//! Guard against untranslated UI keys.
//!
//! The UI asks the translator for a key; a key that is missing from a language
//! pack silently falls back to the key itself, which is how labels such as
//! `cmd.config` ended up in the menus. This test reads the actual UI sources (they
//! are compiled into the test binary with `include_str!`) and fails when a key the
//! interface uses is absent from a pack, or when the two packs drift apart.

use std::collections::BTreeSet;

/// UI sources whose `t("…")`/`tf("…")` keys must exist in every pack.
const SOURCES: &[&str] = &[
    include_str!("../src/ui/app.rs"),
    include_str!("../src/ui/dialogs.rs"),
    include_str!("../src/ui/panel_view.rs"),
    include_str!("../src/ui/help_window.rs"),
    include_str!("../src/ui/viewer_window.rs"),
    include_str!("../src/ui/transfer_window.rs"),
    include_str!("../src/ui/agent_panel.rs"),
    include_str!("../src/model/commands.rs"),
    include_str!("../src/model/mod.rs"),
    include_str!("../src/model/dialogs.rs"),
    include_str!("../src/model/policy.rs"),
    include_str!("../src/model/chat.rs"),
    include_str!("../src/model/chat/remote.rs"),
    include_str!("../src/model/chat/document.rs"),
    include_str!("../src/model/ai.rs"),
    include_str!("../src/model/local_service.rs"),
    include_str!("../src/ui/chat_window.rs"),
    include_str!("../src/ui/chat_window/analysis.rs"),
    include_str!("../src/ui/workload_view.rs"),
    include_str!("../src/ui/workplace_view.rs"),
    include_str!("../src/ui/orders_view.rs"),
    include_str!("../src/model/workplacepane.rs"),
    include_str!("../src/ui/provider_view.rs"),
    include_str!("../src/ui/assignment_review.rs"),
    include_str!("../src/ui/model_library_view.rs"),
    include_str!("../src/ui/panel_bar.rs"),
    include_str!("../src/model/panel_surfaces.rs"),
    include_str!("../src/ui/install_view.rs"),
    include_str!("../src/ui/remove_view.rs"),
    include_str!("../src/model/remove.rs"),
    include_str!("../src/model/reveal.rs"),
    include_str!("../src/model/search.rs"),
    include_str!("../src/model/install.rs"),
    include_str!("../src/model/routing.rs"),
    include_str!("../src/ui/billing_view.rs"),
    include_str!("../src/model/workloadrun.rs"),
    include_str!("../src/model/browser_board.rs"),
    include_str!("../src/agent_host.rs"),
    include_str!("../src/ui/setup_guide_view.rs"),
    include_str!("../src/ui/setup_assistant_view.rs"),
    include_str!("../src/ui/agent_proposal_view.rs"),
    include_str!("../src/model/setup_guide.rs"),
    include_str!("../src/model/setup_assistant.rs"),
    include_str!("../src/ui/home_view.rs"),
    include_str!("../src/ui/toolkit_view.rs"),
    include_str!("../src/model/toolkits.rs"),
    include_str!("../src/model/home.rs"),
    include_str!("../src/model/household.rs"),
    include_str!("../src/ui/activity_view.rs"),
    include_str!("../src/ui/preview_share_view.rs"),
    include_str!("../src/model/activity.rs"),
    include_str!("../src/model/preview_share.rs"),
];

/// Keys that appear as static strings in the sources but are not translation keys.
const NOT_KEYS: &[&str] = &[
    "a.tar.gz",
    "a.txt",
    "a.zip",
    "f.txt",
    "report.txt",
    "status.of",
    "x.txt",
];

fn packs() -> Vec<(String, BTreeSet<String>)> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    ["locales/en.toml", "locales/cs.toml"]
        .iter()
        .map(|relative| {
            let path = root.join(relative);
            let text = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            let value: toml::Value =
                toml::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            let strings = value
                .get("strings")
                .and_then(|s| s.as_table())
                .unwrap_or_else(|| panic!("{} has no [strings]", path.display()));
            (relative.to_string(), strings.keys().cloned().collect())
        })
        .collect()
}

/// Extract dotted keys passed to `t("…")`, `tf("…")` and the label tables.
fn used_keys() -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    for source in SOURCES {
        for pattern in [".t(\"", ".tf(\"", "label_key: \"", "title_key: \""] {
            let mut rest = *source;
            while let Some(position) = rest.find(pattern) {
                rest = &rest[position + pattern.len()..];
                let end = match rest.find('"') {
                    Some(end) => end,
                    None => break,
                };
                let key = &rest[..end];
                if key.contains('.')
                    && key.chars().next().is_some_and(|c| c.is_ascii_lowercase())
                    && !NOT_KEYS.contains(&key)
                {
                    keys.insert(key.to_string());
                }
            }
        }
    }
    keys
}

#[test]
fn every_ui_key_exists_in_both_language_packs() {
    let keys = used_keys();
    assert!(
        keys.len() > 100,
        "expected to find the UI vocabulary, found {} keys",
        keys.len()
    );
    for (name, available) in packs() {
        let missing: Vec<&String> = keys
            .iter()
            .filter(|key| !available.contains(*key))
            .collect();
        assert!(
            missing.is_empty(),
            "{name} is missing {} UI keys: {missing:#?}",
            missing.len()
        );
    }
}

#[test]
fn the_two_packs_offer_the_same_vocabulary() {
    let packs = packs();
    let (english_name, english) = &packs[0];
    let (czech_name, czech) = &packs[1];
    let only_english: Vec<&String> = english.difference(czech).collect();
    let only_czech: Vec<&String> = czech.difference(english).collect();
    assert!(
        only_english.is_empty(),
        "{english_name} has keys {czech_name} lacks: {only_english:#?}"
    );
    assert!(
        only_czech.is_empty(),
        "{czech_name} has keys {english_name} lacks: {only_czech:#?}"
    );
}

#[test]
fn no_pack_value_is_empty_or_still_a_key() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for relative in ["locales/en.toml", "locales/cs.toml"] {
        let text = std::fs::read_to_string(root.join(relative)).unwrap();
        let value: toml::Value = toml::from_str(&text).unwrap();
        let strings = value.get("strings").and_then(|s| s.as_table()).unwrap();
        for (key, value) in strings {
            let text = value
                .as_str()
                .unwrap_or_else(|| panic!("{relative}: {key} is not a string"));
            assert!(!text.trim().is_empty(), "{relative}: {key} is empty");
            assert_ne!(text, key, "{relative}: {key} is not translated");
        }
    }
}

#[test]
fn no_pack_repeats_a_key() {
    // A duplicate key makes the TOML invalid, and the pack disappears at runtime
    // without any other test noticing — this is what happened once with `git.pushed`.
    for (name, text) in [
        ("en", include_str!("../../../locales/en.toml")),
        ("cs", include_str!("../../../locales/cs.toml")),
        ("crate en", include_str!("../../rc-i18n/locales/en.toml")),
        ("crate cs", include_str!("../../rc-i18n/locales/cs.toml")),
    ] {
        let mut seen = std::collections::HashSet::new();
        for line in text.lines() {
            let Some(rest) = line.strip_prefix('"') else {
                continue;
            };
            let Some((key, _)) = rest.split_once("\" ") else {
                continue;
            };
            assert!(
                seen.insert(key.to_string()),
                "{name}: duplicate key “{key}”"
            );
        }
        assert!(!seen.is_empty(), "{name}: the pack is empty");
    }
}

/// The approval dialog builds its risk statements from a table of keys, so the scanner above
/// cannot see them: every operation must have both statements in every pack.
#[test]
fn every_risk_statement_is_translated() {
    use rc_core::policy::Operation;
    let packs = packs();
    let operations = [
        Operation::Read,
        Operation::Write,
        Operation::Create,
        Operation::Delete,
        Operation::Rename,
        Operation::Execute,
        Operation::Publish,
        Operation::Network,
        Operation::Privileged,
    ];
    for operation in operations {
        let pending = rcommander::model::policy::PendingApproval {
            operation,
            target: "/tmp/x".to_string(),
            destination: String::new(),
            origin: "agent".to_string(),
            explanation: String::new(),
            irreversible: true,
        };
        let mut keys: Vec<String> = pending
            .consequence_keys()
            .into_iter()
            .map(str::to_string)
            .collect();
        keys.push(pending.always_scope_key().to_string());
        for key in keys {
            for (name, available) in &packs {
                assert!(
                    available.contains(&key),
                    "{key} (for {operation:?}) is missing from {name}"
                );
            }
        }
    }
}

#[test]
fn toolkit_keys_exist_in_czech_arabic_both_trees_and_arabic_is_rtl() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let read = |relative: &str| -> toml::Value {
        toml::from_str(&std::fs::read_to_string(root.join(relative)).unwrap()).unwrap()
    };
    for tree in ["locales", "crates/rc-i18n/locales"] {
        let en = read(&format!("{tree}/en.toml"));
        let cs = read(&format!("{tree}/cs.toml"));
        let ar = read(&format!("{tree}/ar.toml"));
        let en_strings = en["strings"].as_table().unwrap();
        let cs_strings = cs["strings"].as_table().unwrap();
        let ar_strings = ar["strings"].as_table().unwrap();
        let toolkit_keys: Vec<&String> = en_strings
            .keys()
            .filter(|key| key.starts_with("toolkit."))
            .collect();
        assert!(
            toolkit_keys.len() >= 40,
            "{tree}: expected toolkit vocabulary"
        );
        for key in toolkit_keys {
            assert!(cs_strings.contains_key(key), "{tree}: cs missing {key}");
            assert!(ar_strings.contains_key(key), "{tree}: ar missing {key}");
            assert!(!ar_strings[key].as_str().unwrap().trim().is_empty());
            assert!(!cs_strings[key].as_str().unwrap().trim().is_empty());
        }
    }
    assert!(rc_i18n::direction_for_code("ar").is_rtl());
    assert!(!rc_i18n::direction_for_code("cs").is_rtl());
}

#[test]
fn capability_keys_exist_in_czech_arabic_both_trees() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let read = |relative: &str| -> toml::Value {
        toml::from_str(&std::fs::read_to_string(root.join(relative)).unwrap()).unwrap()
    };
    for tree in ["locales", "crates/rc-i18n/locales"] {
        let en = read(&format!("{tree}/en.toml"));
        let cs = read(&format!("{tree}/cs.toml"));
        let ar = read(&format!("{tree}/ar.toml"));
        let en_strings = en["strings"].as_table().unwrap();
        let cs_strings = cs["strings"].as_table().unwrap();
        let ar_strings = ar["strings"].as_table().unwrap();
        let capability_keys: Vec<&String> = en_strings
            .keys()
            .filter(|key| key.starts_with("capability."))
            .collect();
        assert!(
            capability_keys.len() >= 120,
            "{tree}: expected capability vocabulary"
        );
        for key in capability_keys {
            assert!(cs_strings.contains_key(key), "{tree}: cs missing {key}");
            assert!(ar_strings.contains_key(key), "{tree}: ar missing {key}");
            assert!(!ar_strings[key].as_str().unwrap().trim().is_empty());
            assert!(!cs_strings[key].as_str().unwrap().trim().is_empty());
        }
    }
}

#[test]
fn coreux3_transfer_queue_and_control_keys_exist_in_en_cs_ar_both_trees() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let read = |relative: &str| -> toml::Value {
        toml::from_str(&std::fs::read_to_string(root.join(relative)).unwrap()).unwrap()
    };
    let keys = [
        "transfer.state.planning",
        "transfer.control.cancel_plan",
        "transfer.queue.planned",
        "transfer.queue.waiting_retry",
        "transfer.queue.waiting_higher_priority",
        "transfer.queue.waiting_capacity",
        "transfer.queue.waiting_bottleneck",
        "transfer.queue.waiting_large_file",
        "transfer.field.requested_priority",
        "transfer.field.effective_priority",
        "transfer.field.not_applied",
        "transfer.field.requested_rate",
        "transfer.field.effective_rate",
        "transfer.note.large_file",
        "transfer.error.transfer_cancelled",
        "transfer.error.transfer_revision_conflict",
        "transfer.error.transfer_state_changed",
        "transfer.control.details",
        "transfer.details.title",
        "transfer.item_state.queued",
        "transfer.item_state.running",
        "transfer.item_state.succeeded",
        "transfer.item_state.skipped",
        "transfer.item_state.failed",
        "transfer.item_state.published",
        "transfer.item_state.not_run",
    ];
    for tree in ["locales", "crates/rc-i18n/locales"] {
        let en = read(&format!("{tree}/en.toml"));
        let cs = read(&format!("{tree}/cs.toml"));
        let ar = read(&format!("{tree}/ar.toml"));
        let en_strings = en["strings"].as_table().unwrap();
        let cs_strings = cs["strings"].as_table().unwrap();
        let ar_strings = ar["strings"].as_table().unwrap();
        for key in keys {
            for (name, strings) in [("en", en_strings), ("cs", cs_strings), ("ar", ar_strings)] {
                let value = strings
                    .get(key)
                    .and_then(|v| v.as_str())
                    .unwrap_or_else(|| panic!("{tree}: {name} missing {key}"));
                assert!(!value.trim().is_empty(), "{tree}: {name} empty {key}");
            }
        }
    }
    assert!(rc_i18n::direction_for_code("ar").is_rtl());
}
