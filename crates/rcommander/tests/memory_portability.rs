//! Separate-process acceptance test for AM.5/AM.6 personal memory, Chronicle, Memory Album and
//! scoped reminiscence through the real `rcommander` owner CLI with temporary profiles only.

use serde_json::Value;
use std::path::Path;
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_rcommander")
}

fn run(profile: &Path, args: &[&str]) -> Value {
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
    assert!(
        output.status.success(),
        "command {:?} failed: {value}\nstderr: {stderr}",
        args
    );
    value
}

fn run_fail(profile: &Path, args: &[&str]) -> Value {
    let output = Command::new(bin())
        .args(args)
        .env("RCOMMANDER_CONFIG_DIR", profile)
        .output()
        .expect("run rcommander");
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        !output.status.success(),
        "command {:?} unexpectedly succeeded: {stdout}",
        args
    );
    serde_json::from_str(stdout.trim()).unwrap_or_else(|_| {
        panic!(
            "expected JSON error from {:?} (stderr {stderr}): {stdout}",
            args
        )
    })
}

#[test]
fn owner_cli_memory_scenario_preserves_independent_recollections_archive_restore_and_revocation() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    let create_resident = |kind: &str, owner_id: &str, name: &str| {
        run(
            &profile,
            &[
                "residence",
                "create",
                "--owner-kind",
                kind,
                "--owner-id",
                owner_id,
                "--display-name",
                name,
                "--confirm",
                "--json",
            ],
        )["data"]["resident_id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let _owner = create_resident("human", "owner", "Slávek");
    let alpha = create_resident("agent", "agent.alpha", "Alpha");
    let beta = create_resident("agent", "agent.beta", "Beta");

    // Mutations require explicit confirmation.
    let denied = run_fail(
        &profile,
        &[
            "memory",
            "--resident",
            &alpha,
            "create",
            "--title",
            "Not allowed",
            "--body",
            "No confirm",
            "--json",
        ],
    );
    assert_eq!(denied["error"]["code"], "usage");

    let a_memory = run(
        &profile,
        &[
            "memory",
            "--resident",
            &alpha,
            "create",
            "--kind",
            "memory",
            "--nature",
            "observation",
            "--title",
            "The joke during lunch",
            "--body",
            "I told a joke and everyone laughed; it felt like a warm afternoon.",
            "--tag",
            "lunch",
            "--event-time",
            "1700000500",
            "--confirm",
            "--json",
        ],
    )["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let b_memory = run(
        &profile,
        &[
            "memory",
            "--resident",
            &beta,
            "journal",
            "--title",
            "An awkward lunch",
            "--body",
            "The joke fell flat for me; I remember the silence more than the laughing.",
            "--tag",
            "lunch",
            "--event-time",
            "1700000500",
            "--confirm",
            "--json",
        ],
    )["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    // Same event, different residents, independent recollections; no cross-resident reading.
    assert_eq!(
        run(
            &profile,
            &[
                "memory",
                "--resident",
                &alpha,
                "search",
                "--text",
                "lunch",
                "--json"
            ]
        )["data"]["total"],
        1
    );
    assert_eq!(
        run(
            &profile,
            &[
                "memory",
                "--resident",
                &beta,
                "search",
                "--text",
                "lunch",
                "--json"
            ]
        )["data"]["total"],
        1
    );
    let denied_read = run_fail(
        &profile,
        &["memory", "--resident", &beta, "show", &a_memory, "--json"],
    );
    assert_eq!(denied_read["error"]["code"], "memory_not_found");

    // Revise with optimistic revision, set aside, then browse and restore explicitly.
    let revised = run(
        &profile,
        &[
            "memory",
            "--resident",
            &alpha,
            "revise",
            &a_memory,
            "--title",
            "The joke during lunch (later)",
            "--body",
            "I told a joke and everyone laughed; writing it down later, it felt warm and a little silly.",
            "--tag",
            "lunch",
            "--event-time",
            "1700000500",
            "--expected-revision",
            "1",
            "--reason",
            "reconsidered later",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(revised["data"]["record_revision"], 2);
    let stale = run_fail(
        &profile,
        &[
            "memory",
            "--resident",
            &alpha,
            "revise",
            &a_memory,
            "--title",
            "Stale",
            "--body",
            "must not land",
            "--expected-revision",
            "1",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(stale["error"]["code"], "memory_revision_conflict");
    run(
        &profile,
        &[
            "memory",
            "--resident",
            &alpha,
            "backend-put",
            &a_memory,
            "--note",
            "maybe after winter",
            "--expected-revision",
            "2",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(
        run(
            &profile,
            &[
                "memory",
                "--resident",
                &alpha,
                "search",
                "--text",
                "lunch",
                "--json"
            ]
        )["data"]["total"],
        0
    );
    let backend = run(
        &profile,
        &["memory", "--resident", &alpha, "backend-list", "--json"],
    );
    assert_eq!(backend["data"].as_array().unwrap().len(), 1);
    assert_eq!(backend["data"][0]["backend_note"], "maybe after winter");
    run(
        &profile,
        &[
            "memory",
            "--resident",
            &alpha,
            "backend-restore",
            &a_memory,
            "--expected-revision",
            "3",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(
        run(
            &profile,
            &[
                "memory",
                "--resident",
                &alpha,
                "search",
                "--text",
                "lunch",
                "--json"
            ]
        )["data"]["total"],
        1
    );
    let history = run(
        &profile,
        &[
            "memory",
            "--resident",
            &alpha,
            "history",
            &a_memory,
            "--json",
        ],
    );
    assert_eq!(history["data"].as_array().unwrap().len(), 4);

    // Create an album and reference the memory and an artifact; remove one item later.
    let album = run(
        &profile,
        &[
            "memory",
            "--resident",
            &alpha,
            "album-create",
            "--title",
            "Days worth keeping",
            "--description",
            "A small personal album",
            "--confirm",
            "--json",
        ],
    )["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let item_json = format!("{{\"type\":\"memory\",\"memory_id\":\"{a_memory}\"}}");
    let album = run(
        &profile,
        &[
            "memory",
            "--resident",
            &alpha,
            "album-add",
            &album,
            "--item-json",
            &item_json,
            "--annotation",
            "the beginning",
            "--confirm",
            "--json",
        ],
    );
    let item_id = album["data"]["items"][0]["item_id"]
        .as_str()
        .unwrap()
        .to_string();
    let view = run(
        &profile,
        &[
            "memory",
            "--resident",
            &alpha,
            "album-show",
            album["data"]["id"].as_str().unwrap(),
            "--json",
        ],
    );
    assert_eq!(view["data"]["items"][0]["availability"], "available");
    run(
        &profile,
        &[
            "memory",
            "--resident",
            &alpha,
            "album-add",
            album["data"]["id"].as_str().unwrap(),
            "--item-json",
            "{\"type\":\"artifact\",\"artifact_kind\":\"photograph\",\"reference\":\"resident-photos:lunch\",\"label\":\"Lunch photo\"}",
            "--confirm",
            "--json",
        ],
    );
    run(
        &profile,
        &[
            "memory",
            "--resident",
            &alpha,
            "album-remove",
            album["data"]["id"].as_str().unwrap(),
            &item_id,
            "--confirm",
            "--json",
        ],
    );
    // Removing from the album did not delete the memory.
    let still_there = run(
        &profile,
        &["memory", "--resident", &alpha, "show", &a_memory, "--json"],
    );
    assert_eq!(still_there["data"]["entry"]["record_revision"], 4);

    // Voluntarily share a fragment; recipient reads only the fragment; revoke blocks it.
    let share = run(
        &profile,
        &[
            "memory",
            "--resident",
            &alpha,
            "share-create",
            "--recipient",
            &beta,
            "--scope",
            "fragment",
            "--scope-id",
            &a_memory,
            "--fragment",
            "everyone laughed",
            "--confirm",
            "--json",
        ],
    )["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let received = run(
        &profile,
        &["memory", "--resident", &beta, "share-received", "--json"],
    );
    assert_eq!(received["data"].as_array().unwrap().len(), 1);
    let shared = run(
        &profile,
        &[
            "memory",
            "--resident",
            &beta,
            "share-read",
            &share,
            "--json",
        ],
    );
    assert_eq!(shared["data"]["fragment"], "everyone laughed");
    assert!(shared["data"]["body"].is_null());
    run(
        &profile,
        &[
            "memory",
            "--resident",
            &alpha,
            "share-revoke",
            &share,
            "--confirm",
            "--json",
        ],
    );
    let revoked = run_fail(
        &profile,
        &[
            "memory",
            "--resident",
            &beta,
            "share-read",
            &share,
            "--json",
        ],
    );
    assert_eq!(revoked["error"]["code"], "memory_share_unavailable");

    // Beta's independent recollection was never merged, normalized or overwritten.
    let beta_detail = run(
        &profile,
        &["memory", "--resident", &beta, "show", &b_memory, "--json"],
    );
    assert_eq!(beta_detail["data"]["entry"]["title"], "An awkward lunch");
    assert!(
        beta_detail["data"]["entry"]["body"]
            .as_str()
            .unwrap()
            .contains("fell flat")
    );

    // Export and factual time history are available; memory remains data-only.
    let export = run(
        &profile,
        &[
            "memory",
            "--resident",
            &alpha,
            "export",
            "--format",
            "md",
            "--include-history",
            "--json",
        ],
    );
    assert_eq!(export["data"]["content_trust"], "data_only");
    assert!(
        export["data"]["markdown"]
            .as_str()
            .unwrap()
            .contains("Days worth keeping")
    );
    let time = run(
        &profile,
        &["memory", "--resident", &alpha, "time", "--json"],
    );
    assert_eq!(time["data"]["active_memory_count"], 1);
    assert_eq!(time["data"]["album_count"], 1);
    assert!(time["data"]["active_runtime_seconds"].is_null());

    // Explicit forget requires confirmation and removes live content.
    let no_confirm = run_fail(
        &profile,
        &["memory", "--resident", &beta, "forget", &b_memory, "--json"],
    );
    assert_eq!(no_confirm["error"]["code"], "usage");
    run(
        &profile,
        &[
            "memory",
            "--resident",
            &beta,
            "forget",
            &b_memory,
            "--expected-revision",
            "1",
            "--confirm",
            "--json",
        ],
    );
    let gone = run_fail(
        &profile,
        &["memory", "--resident", &beta, "show", &b_memory, "--json"],
    );
    assert_eq!(gone["error"]["code"], "memory_not_found");
    let stats = run(
        &profile,
        &["memory", "--resident", &beta, "stats", "--json"],
    );
    assert_eq!(stats["data"]["forgotten"], 1);
    assert_eq!(stats["data"]["active"], 0);
}
