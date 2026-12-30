//! Separate-process acceptance test for Milestone 2E.11 household preservation, relocation and
//! recovery using the real `rcommander` binary and temporary profiles only.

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
    assert!(
        !output.status.success(),
        "command {:?} unexpectedly succeeded: {stdout}",
        args
    );
    serde_json::from_str(stdout.trim())
        .unwrap_or_else(|_| panic!("expected JSON error from {:?}: {stdout}", args))
}

#[test]
fn owner_cli_moves_a_household_between_profiles_with_verified_backup_and_restore() {
    let root = tempfile::tempdir().unwrap();
    let profile_a = root.path().join("host-a-profile");
    let profile_b = root.path().join("host-b-profile");
    let storage = root.path().join("shared").join("token-house");
    std::fs::create_dir_all(&profile_a).unwrap();

    // Seed 2E.10 data through the separate owner CLI processes.
    let human = run(
        &profile_a,
        &[
            "residence",
            "create",
            "--owner-kind",
            "human",
            "--owner-id",
            "owner",
            "--display-name",
            "Slávek",
            "--room-name",
            "Study",
            "--confirm",
            "--json",
        ],
    );
    let human_id = human["data"]["resident_id"].as_str().unwrap().to_string();
    let agent = run(
        &profile_a,
        &[
            "residence",
            "create",
            "--owner-kind",
            "agent",
            "--owner-id",
            "agent.alpha",
            "--display-name",
            "Alpha",
            "--confirm",
            "--json",
        ],
    );
    let agent_id = agent["data"]["resident_id"].as_str().unwrap().to_string();
    run(
        &profile_a,
        &[
            "residence",
            "set-room",
            &agent_id,
            "--room-name",
            "Alpha's room",
            "--description",
            "Kept across relocation",
            "--confirm",
            "--json",
        ],
    );
    run(
        &profile_a,
        &[
            "residence",
            "storage-write",
            &agent_id,
            "--path",
            "Personal/keepsake.txt",
            "--content",
            "portable memory",
            "--confirm",
            "--json",
        ],
    );
    let human_mailbox = run(
        &profile_a,
        &[
            "mailbox",
            "create",
            "--owner-kind",
            "human",
            "--owner-id",
            "owner",
            "--display-name",
            "Slávek",
            "--confirm",
            "--json",
        ],
    );
    let human_mailbox_id = human_mailbox["data"]["mailbox_id"]
        .as_str()
        .unwrap()
        .to_string();
    let agent_mailbox = run(
        &profile_a,
        &[
            "mailbox",
            "create",
            "--owner-kind",
            "agent",
            "--owner-id",
            "agent.alpha",
            "--display-name",
            "Alpha",
            "--confirm",
            "--json",
        ],
    );
    let agent_mailbox_id = agent_mailbox["data"]["mailbox_id"]
        .as_str()
        .unwrap()
        .to_string();
    run(
        &profile_a,
        &[
            "mailbox",
            "send",
            "--from",
            &human_mailbox_id,
            "--to",
            "agent.alpha",
            "--subject",
            "Welcome",
            "--body",
            "A portable letter",
            "--idempotency-key",
            "letter-1",
            "--confirm",
            "--json",
        ],
    );
    std::fs::write(
        profile_a.join("agent_souls.json"),
        b"{\"version\":1,\"profiles\":[]}",
    )
    .unwrap();

    // Status before adoption: profile-local household (compatible with 2E.9/2E.10).
    let status = run(&profile_a, &["household", "status", "--json"]);
    assert_eq!(status["data"]["storage_mode"], "profile_local");
    assert_eq!(status["data"]["residents"], 2);
    assert_eq!(status["data"]["messages"], 1);
    // Mutating CLI commands trigger the automatic snapshot tick, so a verified recovery point
    // already exists even before explicit storage adoption.
    assert!(
        status["data"]["snapshots"]["recovery_available"]
            .as_bool()
            .unwrap()
    );

    // Adopt into independent portable storage without confirmation fails cleanly.
    let storage_string = storage.to_string_lossy().to_string();
    let refused = run_fail(
        &profile_a,
        &[
            "household",
            "storage",
            "set",
            &storage_string,
            "--adopt-profile",
            "--json",
        ],
    );
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("--confirm")
    );
    let adopted = run(
        &profile_a,
        &[
            "household",
            "storage",
            "set",
            &storage_string,
            "--adopt-profile",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(adopted["data"]["storage_mode"], "portable");
    let household_id = adopted["data"]["household_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(adopted["data"]["residents"], 2);
    assert_eq!(adopted["data"]["mailboxes"], 2);
    assert_eq!(adopted["data"]["messages"], 1);
    assert!(
        adopted["data"]["snapshots"]["recovery_available"]
            .as_bool()
            .unwrap()
    );
    assert!(storage.join("household.json").is_file());
    assert!(storage.join("household.sqlite3").is_file());
    // Original profile-local files are preserved.
    assert!(profile_a.join("token-house").is_dir());

    // Read data through the active portable household.
    let kept = run(
        &profile_a,
        &[
            "residence",
            "storage-read",
            &agent_id,
            "--path",
            "Personal/keepsake.txt",
            "--json",
        ],
    );
    assert_eq!(kept["data"]["content"], "portable memory");
    let page = run(
        &profile_a,
        &["mailbox", "list-messages", &agent_mailbox_id, "--json"],
    );
    assert!(
        page["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["subject"] == "Welcome")
    );

    // Move House Out: pre-migration snapshot plus verified package; source stays intact.
    let package = root.path().join("move-house.rchh");
    let package_string = package.to_string_lossy().to_string();
    let move_out = run(
        &profile_a,
        &[
            "household",
            "move-out",
            &package_string,
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(move_out["data"]["verification"]["valid"], true);
    assert_eq!(
        move_out["data"]["verification"]["household_id"],
        household_id
    );
    assert_eq!(move_out["data"]["verification"]["tables"]["residents"], 2);
    assert_eq!(move_out["data"]["source_untouched"], true);
    assert!(
        move_out["data"]["pre_migration_snapshot"]
            .as_str()
            .unwrap()
            .ends_with(".rchh")
    );
    assert!(storage.join("household.json").is_file());
    let package_bytes_before = std::fs::read(&package).unwrap();

    // Verify and preview into the clean second profile.
    let verified = run(
        &profile_a,
        &["household", "verify", &package_string, "--json"],
    );
    assert_eq!(verified["data"]["valid"], true);
    assert_eq!(verified["data"]["household_id"], household_id);
    let preview = run(
        &profile_b,
        &["household", "preview", &package_string, "--json"],
    );
    assert_eq!(preview["data"]["can_restore"], true, "{preview}");
    assert!(
        preview["data"]["requirements"]
            .as_array()
            .unwrap()
            .iter()
            .any(|requirement| requirement.as_str().unwrap_or("").contains("models"))
    );

    // Move House In requires confirmation, then restores into the clean profile.
    let refused_restore = run_fail(
        &profile_b,
        &["household", "move-in", &package_string, "--json"],
    );
    assert!(
        refused_restore["error"]["message"]
            .as_str()
            .unwrap()
            .contains("--confirm")
    );
    let restored = run(
        &profile_b,
        &[
            "household",
            "move-in",
            &package_string,
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(restored["data"]["household_id"], household_id);
    assert_eq!(restored["data"]["activated"], true);
    assert_eq!(restored["data"]["previous_profile_preserved"], true);
    assert_eq!(std::fs::read(&package).unwrap(), package_bytes_before);

    let status_b = run(&profile_b, &["household", "status", "--json"]);
    assert_eq!(status_b["data"]["household_id"], household_id);
    assert_eq!(status_b["data"]["storage_mode"], "portable");
    assert_eq!(status_b["data"]["residents"], 2);
    assert_eq!(status_b["data"]["mailboxes"], 2);
    assert_eq!(status_b["data"]["messages"], 1);
    assert_eq!(status_b["data"]["personal_files"], 1);
    // Same authoritative resident identities, room state, personal file and mailbox message/draft.
    let residents = run(&profile_b, &["residence", "list", "--json"]);
    let resident_ids: Vec<String> = residents["residents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|resident| resident["resident_id"].as_str().unwrap().to_string())
        .collect();
    assert!(resident_ids.contains(&human_id));
    assert!(resident_ids.contains(&agent_id));
    let room = run(&profile_b, &["residence", "show", &agent_id, "--json"]);
    assert_eq!(room["data"]["room"]["room_name"], "Alpha's room");
    assert_eq!(
        room["data"]["room"]["description"],
        "Kept across relocation"
    );
    let kept_b = run(
        &profile_b,
        &[
            "residence",
            "storage-read",
            &agent_id,
            "--path",
            "Personal/keepsake.txt",
            "--json",
        ],
    );
    assert_eq!(kept_b["data"]["content"], "portable memory");
    let page_b = run(
        &profile_b,
        &["mailbox", "list-messages", &agent_mailbox_id, "--json"],
    );
    assert!(
        page_b["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["subject"] == "Welcome")
    );
    assert!(
        profile_b
            .join("household")
            .join("agent_souls.json")
            .is_file()
    );

    // A second restore into the now-active profile is refused; nothing is overwritten.
    let conflict = run_fail(
        &profile_b,
        &[
            "household",
            "move-in",
            &package_string,
            "--confirm",
            "--json",
        ],
    );
    assert!(
        conflict["error"]["message"]
            .as_str()
            .unwrap()
            .contains("already")
    );

    // Source profile can still open its household after import (non-destructive).
    let still_a = run(&profile_a, &["household", "status", "--json"]);
    assert_eq!(still_a["data"]["household_id"], household_id);
    assert_eq!(still_a["data"]["residents"], 2);

    // Interactive snapshot creation and verification through the owner CLI.
    let snapshot = run(
        &profile_b,
        &["household", "snapshot", "now", "--confirm", "--json"],
    );
    let snapshot_file = snapshot["data"]["file"].as_str().unwrap().to_string();
    assert!(snapshot_file.ends_with(".rchh"));
    let verified_snapshot = run(
        &profile_b,
        &["household", "snapshot", "verify", &snapshot_file, "--json"],
    );
    assert_eq!(verified_snapshot["data"]["valid"], true);
    let snapshots = run(&profile_b, &["household", "snapshots", "--json"]);
    assert!(snapshots["data"]["recovery_available"].as_bool().unwrap());
    assert!(
        snapshots["data"]["snapshots"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["file"] == snapshot_file)
    );

    // Snapshot policy update and validation.
    let policy = run(
        &profile_b,
        &[
            "household",
            "snapshot",
            "config",
            "--interval",
            "7200",
            "--hourly",
            "3",
            "--daily",
            "2",
            "--weekly",
            "1",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(policy["data"]["interval_seconds"], 7200);
    assert_eq!(policy["data"]["hourly_keep"], 3);
    let refused_policy = run_fail(
        &profile_b,
        &[
            "household",
            "snapshot",
            "config",
            "--interval",
            "10",
            "--confirm",
            "--json",
        ],
    );
    assert!(
        refused_policy["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Snapshot interval")
    );

    // Explicit verify/recover succeeds on a healthy household.
    let recovered = run(&profile_b, &["household", "recover", "--confirm", "--json"]);
    assert_eq!(recovered["data"]["household_id"], household_id);

    // House as hotel (optional multiple households): check out A, check in an independent empty
    // household, then check the original household back in. Nothing is merged or deleted.
    let checkout = run(
        &profile_a,
        &["household", "check-out", "--confirm", "--json"],
    );
    assert_eq!(checkout["data"]["closed"], true);
    assert_eq!(checkout["data"]["household_id"], household_id);
    let guest_storage = root.path().join("shared").join("guest-household");
    let guest_string = guest_storage.to_string_lossy().to_string();
    let guest = run(
        &profile_a,
        &[
            "household",
            "check-in",
            &guest_string,
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(guest["data"]["storage_mode"], "portable");
    assert_eq!(guest["data"]["residents"], 0);
    assert_ne!(guest["data"]["household_id"], household_id);
    let checkin_original = run(
        &profile_a,
        &[
            "household",
            "check-in",
            &storage_string,
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(checkin_original["data"]["household_id"], household_id);
    assert_eq!(checkin_original["data"]["residents"], 2);
    let still_original = run(&profile_a, &["household", "status", "--json"]);
    assert_eq!(still_original["data"]["household_id"], household_id);
    assert_eq!(still_original["data"]["residents"], 2);
    // Guest household remains independent and empty.
    let guest_check = run(
        &profile_a,
        &[
            "household",
            "check-in",
            &guest_string,
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(guest_check["data"]["residents"], 0);
    assert_ne!(guest_check["data"]["household_id"], household_id);
}
