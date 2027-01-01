//! Separate-process owner CLI acceptance test for KIT.2 capability routing and workshops.

use serde_json::Value;
use std::path::Path;
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_rcommander")
}

fn invoke(profile: &Path, args: &[&str]) -> (bool, Value, String) {
    let output = Command::new(bin())
        .args(args)
        .env("RCOMMANDER_CONFIG_DIR", profile)
        .output()
        .expect("run rcommander");
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let value: Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|_| {
        panic!(
            "expected JSON from {:?} (status {:?})\nstdout: {stdout}\nstderr: {stderr}",
            args,
            output.status.code()
        )
    });
    (output.status.success(), value, stderr)
}

fn run(profile: &Path, args: &[&str]) -> Value {
    let (ok, value, stderr) = invoke(profile, args);
    assert!(ok, "command {:?} failed: {value}\nstderr: {stderr}", args);
    value
}

#[test]
fn owner_cli_routes_real_local_translation_reports_photo_offer_and_runs_workshop_lifecycle() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();

    let providers = run(&profile, &["capability", "providers", "--json"]);
    assert_eq!(providers["ok"], true);
    let list = providers["providers"].as_array().unwrap();
    assert!(list.iter().any(|row| row["provider_id"]
        == "native.local_lexicon.translate_text_from_to"
        && row["readiness"] == "ready"
        && row["locality"] == "local"));
    assert!(
        list.iter()
            .any(|row| row["provider_id"].as_str().unwrap().contains("argos")
                && row["readiness"] == "unavailable")
    );

    // Mutating execution requires --confirm.
    let (ok, denied, _) = invoke(
        &profile,
        &[
            "capability",
            "execute",
            "--capability",
            "translate_text_from_to",
            "--text",
            "Please",
            "--from",
            "en",
            "--to",
            "cs",
            "--local-only",
            "--private",
            "--json",
        ],
    );
    assert!(!ok);
    assert_eq!(denied["error"]["code"], "usage");

    let executed = run(
        &profile,
        &[
            "capability",
            "execute",
            "--capability",
            "translate_text_from_to",
            "--text",
            "Please",
            "--from",
            "en",
            "--to",
            "cs",
            "--local-only",
            "--private",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(executed["ok"], true);
    assert_eq!(executed["execution"]["status"], "executed");
    assert_eq!(executed["execution"]["output"]["text"], "Prosím");
    assert_eq!(executed["content_trust"], "data_only");
    assert_eq!(executed["inference_used"], false);

    let photo = run(
        &profile,
        &[
            "capability",
            "resolve-missing",
            "--capability",
            "image.edit",
            "--json",
        ],
    );
    assert_eq!(
        photo["resolution"]["status"],
        "obtainable_through_installation"
    );
    assert_eq!(
        photo["resolution"]["acquisition_proposal"]["application"],
        "PhotoCraft"
    );
    assert_eq!(photo["resolution"]["workshop_recommended"], false);

    // Missing harmless capability -> consent-gated workshop -> verify -> approve -> invoke.
    let proposed = run(
        &profile,
        &[
            "capability",
            "workshop-propose",
            "--capability",
            "text.reverse_words",
            "--criteria",
            "returns reversed words",
            "--distribution",
            "personal",
            "--confirm",
            "--json",
        ],
    );
    let workshop_id = proposed["workshop"]["id"].as_str().unwrap().to_string();
    assert!(proposed["workshop"]["linked_task_id"].is_null());
    let consented = run(
        &profile,
        &[
            "capability",
            "workshop-consent",
            "--workshop",
            &workshop_id,
            "--accept-scope",
            "--accepted-by",
            "owner",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(consented["workshop"]["state"], "in_progress");
    assert!(consented["workshop"]["linked_task_id"].is_string());
    for operation in ["workshop-artifact", "workshop-verify"] {
        let value = run(
            &profile,
            &[
                "capability",
                operation,
                "--workshop",
                &workshop_id,
                "--confirm",
                "--json",
            ],
        );
        assert!(value["workshop"]["state"].is_string());
    }
    let approved = run(
        &profile,
        &[
            "capability",
            "workshop-approve",
            "--workshop",
            &workshop_id,
            "--confirm",
            "--json",
        ],
    );
    let registration_id = approved["registration"]["id"].as_str().unwrap().to_string();
    assert_eq!(approved["registration"]["lifecycle_state"], "active");
    let reverse = run(
        &profile,
        &[
            "capability",
            "execute",
            "--capability",
            "text.reverse_words",
            "--action",
            "reverse_words",
            "--text",
            "one two three",
            "--local-only",
            "--private",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(reverse["execution"]["output"]["text"], "three two one");
    let disabled = run(
        &profile,
        &[
            "capability",
            "workshop-disable",
            "--registration",
            &registration_id,
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(disabled["registration"]["lifecycle_state"], "disabled");
    let after = run(
        &profile,
        &[
            "capability",
            "execute",
            "--capability",
            "text.reverse_words",
            "--action",
            "reverse_words",
            "--text",
            "one two three",
            "--local-only",
            "--private",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(after["ok"], false);
    assert_eq!(after["execution"]["status"], "unavailable");
    let registrations = run(&profile, &["capability", "registrations", "--json"]);
    assert!(
        registrations["registrations"]
            .as_array()
            .unwrap()
            .iter()
            .any(
                |row| row["id"] == registration_id.as_str() && row["lifecycle_state"] == "disabled"
            )
    );
}
