use super::*;
use crate::external_sessions::ExternalSessionService;
use crate::household::lease;
use crate::household::package::{
    RestoreOptions, export_package, preview_restore, restore_package,
    test_only_rewrite_package_manifest, test_only_write_hostile_archive,
    test_only_write_symlink_archive, verify_package,
};
use crate::household::snapshot::{
    SnapshotKind, automatic_tick, create_snapshot, snapshot_status, update_policy, verify_snapshot,
};
use crate::mailbox::{
    CreateMailboxRequest, MailboxDraftRequest, MailboxFolder, MailboxListQuery, MailboxOwnerKind,
    MailboxSendRequest, MailboxService,
};
use crate::memory::{
    AddAlbumItemRequest, AlbumItemKind, CreateAlbumRequest, MemoryAuthor, MemoryDraft, MemoryKind,
    MemoryNature, MemoryProvenance, MemoryScope, MemorySearchQuery,
};
use crate::residence::{CreateResidentRequest, ResidenceService, ResidentKind, RoomUpdateRequest};
use crate::session_store::{SESSION_DATABASE_FILE, profile_identity};
use std::path::PathBuf;
use tempfile::TempDir;

struct HostFixture {
    dir: TempDir,
    profile_dir: PathBuf,
    store: SqliteTaskStore,
    external: ExternalSessionService,
}

impl HostFixture {
    fn new() -> Self {
        Self::at(tempfile::tempdir().unwrap())
    }

    fn at(dir: TempDir) -> Self {
        let profile_dir = dir.path().join("profile");
        std::fs::create_dir_all(&profile_dir).unwrap();
        let profile_id = profile_identity(&profile_dir);
        let store =
            SqliteTaskStore::open_for_profile(profile_dir.join(SESSION_DATABASE_FILE), &profile_id)
                .unwrap();
        let external = ExternalSessionService::new(
            store.clone(),
            profile_dir.join("task-evidence"),
            profile_id.clone(),
        );
        Self {
            dir,
            profile_dir,
            store,
            external,
        }
    }

    fn residence(&self) -> ResidenceService {
        ResidenceService::new(
            self.store.clone(),
            self.external.clone(),
            self.profile_dir.clone(),
        )
    }

    fn mailboxes(&self) -> MailboxService {
        MailboxService::new(self.store.clone(), self.external.clone())
    }

    fn runtime(&self) -> HouseholdRuntime {
        HouseholdRuntime::resolve(&self.profile_dir, self.store.clone(), false).unwrap()
    }
}

fn seed_profile_household(host: &HostFixture) -> (String, String) {
    let residence = host.residence();
    let human = residence
        .create_resident(
            CreateResidentRequest {
                owner_kind: ResidentKind::Human,
                owner_id: "owner".into(),
                display_name: "Slávek".into(),
                room_name: Some("Study".into()),
                storage_quota_bytes: None,
                create_default_folders: true,
            },
            1_700_000_000,
        )
        .unwrap();
    let agent = residence
        .create_resident(
            CreateResidentRequest {
                owner_kind: ResidentKind::Agent,
                owner_id: "agent.alpha".into(),
                display_name: "Alpha".into(),
                room_name: None,
                storage_quota_bytes: None,
                create_default_folders: true,
            },
            1_700_000_001,
        )
        .unwrap();
    residence
        .update_room(
            &agent.resident_id,
            RoomUpdateRequest {
                room_name: Some("Alpha's room".into()),
                description: Some("A room that must survive migration".into()),
                avatar_text: Some("A".into()),
                expected_revision: None,
            },
            1_700_000_002,
        )
        .unwrap();
    residence
        .storage_write_text(
            &agent.resident_id,
            "Personal/keepsake.txt",
            "kept across restore",
            1_700_000_003,
        )
        .unwrap();
    residence
        .storage_write_text(
            &agent.resident_id,
            "Pictures/icon.svg",
            "<svg/>",
            1_700_000_004,
        )
        .unwrap();
    let mailboxes = host.mailboxes();
    let human_mailbox = mailboxes
        .create_mailbox(
            CreateMailboxRequest {
                owner_kind: MailboxOwnerKind::Human,
                owner_id: "owner".into(),
                display_name: "Slávek".into(),
                local_part: None,
                aliases: Vec::new(),
                capacity_bytes: None,
            },
            1_700_000_010,
        )
        .unwrap();
    let agent_mailbox = mailboxes
        .create_mailbox(
            CreateMailboxRequest {
                owner_kind: MailboxOwnerKind::Agent,
                owner_id: "agent.alpha".into(),
                display_name: "Alpha".into(),
                local_part: None,
                aliases: Vec::new(),
                capacity_bytes: None,
            },
            1_700_000_011,
        )
        .unwrap();
    mailboxes
        .send_message(
            &human_mailbox.mailbox_id,
            MailboxSendRequest {
                to: vec!["agent.alpha".into()],
                subject: "Welcome".into(),
                body: "A letter that must survive backup and restore".into(),
                idempotency_key: "seed-letter-1".into(),
                ..Default::default()
            },
            1_700_000_012,
        )
        .unwrap();
    mailboxes
        .save_draft(
            &agent_mailbox.mailbox_id,
            MailboxDraftRequest {
                to: vec!["owner".into()],
                subject: "Draft reply".into(),
                body: "A private draft that must survive".into(),
                ..Default::default()
            },
            1_700_000_013,
        )
        .unwrap();
    std::fs::write(
        host.profile_dir.join(HOUSEHOLD_SOUL_FILE),
        b"{\"version\":1,\"profiles\":[],\"history\":{},\"selections\":{},\"defaults\":{}}",
    )
    .unwrap();
    (human.resident_id, agent.resident_id)
}

#[test]
fn portable_household_has_stable_identity_and_refuses_unsafe_initialization() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("shared").join("token-house");
    let manifest = create_portable_household(&root, "Our House", 1_700_000_000).unwrap();
    assert!(manifest.household_id.starts_with("hh:"));
    assert!(root.join(HOUSEHOLD_MANIFEST_FILE).is_file());
    assert!(root.join(HOUSEHOLD_DATABASE_FILE).is_file());
    let reopened = read_manifest(&root).unwrap();
    assert_eq!(reopened.household_id, manifest.household_id);
    let runtime = HouseholdRuntime::open_portable(&root, false, 1_700_000_100).unwrap();
    assert_eq!(runtime.household_id, manifest.household_id);
    assert_eq!(runtime.profile_id, manifest.household_id);
    assert!(runtime.is_portable());
    drop(runtime);
    // Non-empty directory is never initialized over.
    let unrelated = dir.path().join("unrelated");
    std::fs::create_dir_all(&unrelated).unwrap();
    std::fs::write(unrelated.join("existing.txt"), b"keep").unwrap();
    let error = create_portable_household(&unrelated, "Oops", 1_700_000_000).unwrap_err();
    assert_eq!(error.code(), "household_initialization_refused");
    assert_eq!(
        std::fs::read(unrelated.join("existing.txt")).unwrap(),
        b"keep"
    );
    // A missing configured storage location never creates a replacement household.
    let host = HostFixture::new();
    HouseholdLocalConfig {
        storage_path: Some(dir.path().join("missing").to_string_lossy().to_string()),
        ..Default::default()
    }
    .save(&host.profile_dir)
    .unwrap();
    let error =
        HouseholdRuntime::resolve(&host.profile_dir, host.store.clone(), false).unwrap_err();
    assert_eq!(error.code(), "household_unavailable");
    assert!(!dir.path().join("missing").exists());
}

#[test]
fn profile_adoption_copies_229_210_data_non_destructively_and_reopens_from_second_host() {
    let host = HostFixture::new();
    let (human_id, agent_id) = seed_profile_household(&host);
    let storage = host.dir.path().join("shared-household");
    let status = configure_storage(
        &host.profile_dir,
        &host.store,
        &storage,
        ConfigureStorageOptions {
            adopt_profile: true,
            confirm: true,
            recover_unclean: false,
            now: 1_700_000_100,
        },
    )
    .unwrap();
    assert_eq!(status.storage_mode, "portable");
    assert_eq!(status.residents, 2);
    assert_eq!(status.mailboxes, 2);
    assert_eq!(status.messages, 1);
    let household_id = status.household_id.clone().unwrap();
    // Original profile-local data and files remain preserved (non-destructive adoption).
    assert!(
        host.profile_dir
            .join("token-house")
            .join("residents")
            .exists()
    );
    assert!(host.store.database().schema_version().is_ok());
    // Pre-migration snapshot exists in legacy snapshot directory and verifies.
    let legacy_snaps = legacy_snapshots_dir(&host.profile_dir);
    let snapshot_files: Vec<_> = std::fs::read_dir(&legacy_snaps)
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".rchh"))
        .collect();
    assert_eq!(snapshot_files.len(), 1);
    assert!(verify_package(&snapshot_files[0].path()).unwrap().valid);
    // Same identities, room, files, mailbox and draft exist in portable storage.
    let portable = HouseholdRuntime::open_portable(&storage, false, 1_700_000_200).unwrap();
    assert_eq!(portable.household_id, household_id);
    let residence = ResidenceService::with_storage_boot_id(
        portable.store.clone(),
        host.external.clone(),
        portable.data_root.clone(),
        portable.profile_id.clone(),
        "boot-portable",
    );
    assert_eq!(
        residence.resident(&human_id).unwrap().display_name,
        "Slávek"
    );
    assert_eq!(residence.room(&agent_id).unwrap().room_name, "Alpha's room");
    let kept = residence
        .storage_read_text(&agent_id, "Personal/keepsake.txt")
        .unwrap();
    assert_eq!(kept["content"], "kept across restore");
    let mailboxes = MailboxService::with_storage(
        portable.store.clone(),
        host.external.clone(),
        portable.profile_id.clone(),
    );
    let page = mailboxes
        .list_messages(
            &mailboxes
                .mailbox_for_owner(MailboxOwnerKind::Agent, "agent.alpha")
                .unwrap()
                .unwrap()
                .mailbox_id,
            MailboxListQuery::default(),
        )
        .unwrap();
    assert!(
        page.messages
            .iter()
            .any(|message| message["subject"] == "Welcome")
    );
    let drafts = mailboxes
        .list_messages(
            &mailboxes
                .mailbox_for_owner(MailboxOwnerKind::Agent, "agent.alpha")
                .unwrap()
                .unwrap()
                .mailbox_id,
            MailboxListQuery {
                folder: Some(MailboxFolder::Drafts),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(
        drafts
            .drafts
            .iter()
            .any(|draft| draft["subject"] == "Draft reply")
    );
    drop(portable);

    // A second host (different profile path, as on another OS) opens the same household directory.
    let second = HostFixture::new();
    HouseholdLocalConfig {
        storage_path: Some(storage.to_string_lossy().to_string()),
        ..Default::default()
    }
    .save(&second.profile_dir)
    .unwrap();
    let runtime =
        HouseholdRuntime::resolve(&second.profile_dir, second.store.clone(), false).unwrap();
    assert_eq!(runtime.household_id, household_id);
    let residence = ResidenceService::with_storage_boot_id(
        runtime.store.clone(),
        second.external.clone(),
        runtime.data_root.clone(),
        runtime.profile_id.clone(),
        "boot-second",
    );
    assert_eq!(
        residence.resident(&human_id).unwrap().display_name,
        "Slávek"
    );
    residence
        .storage_write_text(
            &agent_id,
            "Personal/from-linux.txt",
            "written on second host",
            1_700_000_300,
        )
        .unwrap();
    drop(runtime);
    // Re-open on the first profile and see the second host's file.
    let runtime = HouseholdRuntime::resolve(&host.profile_dir, host.store.clone(), false).unwrap();
    let residence = ResidenceService::with_storage_boot_id(
        runtime.store.clone(),
        host.external.clone(),
        runtime.data_root.clone(),
        runtime.profile_id.clone(),
        "boot-first",
    );
    assert_eq!(
        residence
            .storage_read_text(&agent_id, "Personal/from-linux.txt")
            .unwrap()["content"],
        "written on second host"
    );
    // Switching to an existing household while the profile still has legacy data is refused.
    let other_host = HostFixture::new();
    seed_profile_household(&other_host);
    let error = configure_storage(
        &other_host.profile_dir,
        &other_host.store,
        &storage,
        ConfigureStorageOptions {
            adopt_profile: false,
            confirm: true,
            recover_unclean: false,
            now: 1_700_000_400,
        },
    )
    .unwrap_err();
    assert_eq!(error.code(), "household_identity_conflict");
}

#[test]
fn move_house_out_verify_preview_and_restore_into_clean_profile_preserves_everything() {
    let host = HostFixture::new();
    let (human_id, agent_id) = seed_profile_household(&host);
    let storage = host.dir.path().join("household");
    configure_storage(
        &host.profile_dir,
        &host.store,
        &storage,
        ConfigureStorageOptions {
            adopt_profile: true,
            confirm: true,
            recover_unclean: false,
            now: 1_700_000_100,
        },
    )
    .unwrap();
    let runtime = HouseholdRuntime::resolve(&host.profile_dir, host.store.clone(), false).unwrap();
    let household_id = runtime.household_id.clone();
    let package = host.dir.path().join("move-out.rchh");
    let verification = export_package(&runtime, &package, None, 1_700_000_500).unwrap();
    assert!(verification.valid);
    assert_eq!(verification.household_id, household_id);
    assert_eq!(verification.tables["residents"], 2);
    assert_eq!(verification.tables["mailbox_messages"], 1);
    assert_eq!(verification.files, 4); // database + SOUL + keepsake + svg
    drop(runtime);
    // Source household still intact after Move House Out.
    assert!(storage.join(HOUSEHOLD_MANIFEST_FILE).is_file());
    assert!(storage.join(HOUSEHOLD_DATABASE_FILE).is_file());
    let package_hash_before = sha256_hex(&std::fs::read(&package).unwrap());

    let clean = HostFixture::new();
    let preview = preview_restore(&clean.profile_dir, &clean.store, &package, None).unwrap();
    assert!(preview.can_restore, "{:?}", preview.conflicts);
    assert!(
        preview
            .requirements
            .iter()
            .any(|item| item.contains("models"))
    );
    assert_eq!(preview.verification.household_id, household_id);
    let receipt = restore_package(
        &clean.profile_dir,
        &clean.store,
        &package,
        RestoreOptions {
            target_storage: None,
            confirm: true,
            now: 1_700_000_600,
            available_bytes_override: None,
        },
    )
    .unwrap();
    assert!(receipt.activated);
    assert_eq!(receipt.household_id, household_id);
    assert_eq!(receipt.restored_tables["residents"], 2);
    assert_eq!(
        sha256_hex(&std::fs::read(&package).unwrap()),
        package_hash_before
    );
    // Clean profile activated portable household with the same identities and data.
    let restored =
        HouseholdRuntime::resolve(&clean.profile_dir, clean.store.clone(), false).unwrap();
    assert_eq!(restored.household_id, household_id);
    assert_eq!(
        restored.storage_path.as_deref(),
        Some(clean.profile_dir.join("household").as_path())
    );
    let residence = ResidenceService::with_storage_boot_id(
        restored.store.clone(),
        clean.external.clone(),
        restored.data_root.clone(),
        restored.profile_id.clone(),
        "boot-restored",
    );
    assert_eq!(
        residence.resident(&human_id).unwrap().display_name,
        "Slávek"
    );
    assert_eq!(
        residence.room(&agent_id).unwrap().description.as_deref(),
        Some("A room that must survive migration")
    );
    assert_eq!(
        residence
            .storage_read_text(&agent_id, "Personal/keepsake.txt")
            .unwrap()["content"],
        "kept across restore"
    );
    let mailboxes = MailboxService::with_storage(
        restored.store.clone(),
        clean.external.clone(),
        restored.profile_id.clone(),
    );
    let mailbox = mailboxes
        .mailbox_for_owner(MailboxOwnerKind::Agent, "agent.alpha")
        .unwrap()
        .unwrap();
    let page = mailboxes
        .list_messages(&mailbox.mailbox_id, MailboxListQuery::default())
        .unwrap();
    assert_eq!(page.messages.len(), 1);
    assert!(page.messages[0]["subject"] == "Welcome");
    let drafts = mailboxes
        .list_messages(
            &mailbox.mailbox_id,
            MailboxListQuery {
                folder: Some(MailboxFolder::Drafts),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(drafts.drafts.len(), 1);
    assert!(restored.soul_path().is_file());
    // Same restore into a profile that already has household data is refused without overwrite.
    let dirty = HostFixture::new();
    seed_profile_household(&dirty);
    let error = restore_package(
        &dirty.profile_dir,
        &dirty.store,
        &package,
        RestoreOptions {
            target_storage: None,
            confirm: true,
            now: 1_700_000_700,
            available_bytes_override: None,
        },
    )
    .unwrap_err();
    assert_eq!(error.code(), "household_restore_conflict");
    // Restoring without confirmation is refused.
    let clean2 = HostFixture::new();
    let error = restore_package(
        &clean2.profile_dir,
        &clean2.store,
        &package,
        RestoreOptions {
            target_storage: None,
            confirm: false,
            now: 1_700_000_700,
            available_bytes_override: None,
        },
    )
    .unwrap_err();
    assert_eq!(error.code(), "household_confirmation_required");
    // Target existing non-empty directory is never overwritten.
    let blocked = HostFixture::new();
    let blocked_target = blocked.dir.path().join("occupied");
    std::fs::create_dir_all(&blocked_target).unwrap();
    std::fs::write(blocked_target.join("keep.txt"), b"keep").unwrap();
    let error = restore_package(
        &blocked.profile_dir,
        &blocked.store,
        &package,
        RestoreOptions {
            target_storage: Some(blocked_target.clone()),
            confirm: true,
            now: 1_700_000_700,
            available_bytes_override: None,
        },
    )
    .unwrap_err();
    assert_eq!(error.code(), "household_restore_conflict");
    assert_eq!(
        std::fs::read(blocked_target.join("keep.txt")).unwrap(),
        b"keep"
    );
}

#[test]
fn corrupt_truncated_unsafe_and_unsupported_packages_are_refused() {
    let host = HostFixture::new();
    seed_profile_household(&host);
    let runtime = host.runtime();
    let package = host.dir.path().join("good.rchh");
    export_package(&runtime, &package, None, 1_700_000_100).unwrap();
    assert!(verify_package(&package).is_ok());
    let bytes = std::fs::read(&package).unwrap();
    // Truncated archive.
    let truncated = host.dir.path().join("truncated.rchh");
    std::fs::write(&truncated, &bytes[..bytes.len() / 2]).unwrap();
    assert_eq!(
        verify_package(&truncated).unwrap_err().code(),
        "household_package_invalid"
    );
    // Corrupted member bytes.
    let mut corrupted = bytes.clone();
    let len = corrupted.len();
    corrupted[len - 50] ^= 0x55;
    let corrupt_path = host.dir.path().join("corrupt.rchh");
    std::fs::write(&corrupt_path, corrupted).unwrap();
    assert!(verify_package(&corrupt_path).is_err());
    // Hostile archive paths and symlinks are rejected before extraction.
    let hostile = host.dir.path().join("hostile.rchh");
    test_only_write_hostile_archive(
        &hostile,
        &[("manifest.json", b"{}"), ("../escape.txt", b"nope")],
    )
    .unwrap();
    assert_eq!(
        verify_package(&hostile).unwrap_err().code(),
        "household_archive_unsafe"
    );
    let absolute = host.dir.path().join("absolute.rchh");
    test_only_write_hostile_archive(
        &absolute,
        &[("manifest.json", b"{}"), ("/abs.txt", b"nope")],
    )
    .unwrap();
    assert_eq!(
        verify_package(&absolute).unwrap_err().code(),
        "household_archive_unsafe"
    );
    // Insufficient disk space refuses cleanly without touching target.
    let clean = HostFixture::new();
    let error = restore_package(
        &clean.profile_dir,
        &clean.store,
        &package,
        RestoreOptions {
            target_storage: None,
            confirm: true,
            now: 1_700_000_200,
            available_bytes_override: Some(1024),
        },
    )
    .unwrap_err();
    assert_eq!(error.code(), "household_insufficient_space");
    assert!(!clean.profile_dir.join("household").exists());
}

#[test]
fn automatic_snapshots_respect_rpo_change_detection_retention_and_failed_snapshot_preservation() {
    let host = HostFixture::new();
    let (_, agent_id) = seed_profile_household(&host);
    let runtime = host.runtime();
    let now = 1_700_000_000;
    // First tick creates a verified snapshot because state differs from none.
    let status = automatic_tick(&runtime, &host.profile_dir, now).unwrap();
    assert!(status.recovery_available);
    assert!(status.healthy, "{:?}", status.warnings);
    assert_eq!(status.snapshots.len(), 1);
    // Unchanged state deduplicates and creates no extra snapshot.
    let status2 = automatic_tick(&runtime, &host.profile_dir, now + 60).unwrap();
    assert_eq!(status2.snapshots.len(), 1);
    // A change before the interval is not yet due, but becomes due after the interval.
    let residence = ResidenceService::new(
        host.store.clone(),
        host.external.clone(),
        host.profile_dir.clone(),
    );
    residence
        .storage_write_text(&agent_id, "Personal/new.txt", "changed", now + 100)
        .unwrap();
    let status3 = automatic_tick(&runtime, &host.profile_dir, now + 120).unwrap();
    assert_eq!(status3.snapshots.len(), 1);
    let status4 = automatic_tick(&runtime, &host.profile_dir, now + 3700).unwrap();
    assert_eq!(status4.snapshots.len(), 2);
    assert!(status4.last_verified_at.unwrap() >= now + 3700);
    // Manual snapshot is retained separately; pre-migration snapshot retained once.
    let manual = create_snapshot(
        &runtime,
        &host.profile_dir,
        SnapshotKind::Manual,
        now + 3800,
    )
    .unwrap();
    assert!(manual.verified);
    let status5 = snapshot_status(
        &runtime,
        &host.profile_dir,
        &HouseholdLocalConfig::load(&host.profile_dir).unwrap(),
        now + 3900,
    )
    .unwrap();
    assert!(
        status5
            .snapshots
            .iter()
            .any(|info| info.kind == "manual" && info.file == manual.file)
    );
    // Policy update is validated and bounded.
    let bad = update_policy(
        &host.profile_dir,
        SnapshotPolicy {
            interval_seconds: 1,
            ..Default::default()
        },
    )
    .unwrap_err();
    assert_eq!(bad.code(), "household_invalid_arguments");
    let policy = update_policy(
        &host.profile_dir,
        SnapshotPolicy {
            enabled: true,
            interval_seconds: 3600,
            hourly_keep: 2,
            daily_keep: 2,
            weekly_keep: 1,
            pre_migration_keep: 1,
        },
    )
    .unwrap();
    assert_eq!(policy.hourly_keep, 2);
    // Verify a snapshot file explicitly.
    let snaps_dir = host.profile_dir.join(LEGACY_SNAPSHOT_DIR);
    assert!(verify_snapshot(&snaps_dir, &manual.file).unwrap().valid);
}

#[test]
fn lease_refuses_cross_boot_or_unclean_open_and_explicit_recovery_preserves_data() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("household");
    let manifest = create_portable_household(&root, "Shared", 1_700_000_000).unwrap();
    // Simulate a lease left open by another boot (hibernation / dual boot).
    let foreign = serde_json::json!({
        "version": 1,
        "household_id": manifest.household_id,
        "participants": [{
            "token": "foreign-token",
            "pid": 999_999,
            "host": "other-os-host",
            "boot_tag": "other-boot-id",
            "started": null,
            "opened_at": 1_700_000_000
        }]
    });
    std::fs::write(
        root.join(lease::LEASE_FILE),
        serde_json::to_vec_pretty(&foreign).unwrap(),
    )
    .unwrap();
    let error = HouseholdRuntime::open_portable(&root, false, 1_700_000_100).unwrap_err();
    assert_eq!(error.code(), "household_unclean_shutdown");
    assert!(error.message().contains("another boot") || error.message().contains("hibernation"));
    let status = lease::lease_status(&root);
    assert!(status.unclean);
    assert!(status.other_session);
    // Explicit recovery verifies and clears stale lease without touching data.
    let recovered = HouseholdRuntime::open_portable(&root, true, 1_700_000_200).unwrap();
    assert_eq!(recovered.household_id, manifest.household_id);
    drop(recovered);
    // Clean open after release succeeds.
    let reopened = HouseholdRuntime::open_portable(&root, false, 1_700_000_300).unwrap();
    assert_eq!(reopened.household_id, manifest.household_id);
    drop(reopened);
    let clean = lease::lease_status(&root);
    assert!(!clean.unclean);
    let active = HouseholdRuntime::open_portable(&root, false, 1_700_000_400).unwrap();
    assert!(active.lease_is_current());
    // Simulate another session completing recovery and removing our participant token while this
    // process was hibernated: the resumed process must detect its lost lease before working.
    let lease_path = root.join(lease::LEASE_FILE);
    let mut document: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&lease_path).unwrap()).unwrap();
    document["participants"] = serde_json::json!([]);
    std::fs::write(&lease_path, serde_json::to_vec_pretty(&document).unwrap()).unwrap();
    assert!(!active.lease_is_current());
    drop(active);
}

#[test]
fn interrupted_restore_marker_is_rolled_back_or_completed_on_recovery() {
    let host = HostFixture::new();
    seed_profile_household(&host);
    let runtime = host.runtime();
    let package = host.dir.path().join("household.rchh");
    let verification = export_package(&runtime, &package, None, 1_700_000_100).unwrap();
    let target = host.dir.path().join("restore-target");
    // Simulate a crash before activation: marker + partial staging directory.
    let stage = host.profile_dir.join(".household.restore-test");
    std::fs::create_dir_all(&stage).unwrap();
    std::fs::write(stage.join("partial.bin"), b"partial").unwrap();
    let marker = RestoreMarker {
        package_digest: verification.package_sha256.clone(),
        household_id: verification.household_id.clone(),
        target_storage: target.clone(),
        stage_path: stage.clone(),
        phase: "extracting".to_string(),
        created_at: 1_700_000_200,
    };
    atomic_write_json(&restore_marker_path(&host.profile_dir), &marker).unwrap();
    let recovery = recover_interrupted_migration(&host.profile_dir).unwrap();
    assert!(recovery.action.unwrap().contains("rolled back"));
    assert!(!stage.exists());
    assert!(!target.exists());
    assert!(!restore_marker_path(&host.profile_dir).exists());
    // Simulate a crash after atomic rename but before config activation: marker + valid target.
    let clean = HostFixture::new();
    let receipt = restore_package(
        &clean.profile_dir,
        &clean.store,
        &package,
        RestoreOptions {
            target_storage: Some(target.clone()),
            confirm: true,
            now: 1_700_000_300,
            available_bytes_override: None,
        },
    )
    .unwrap();
    assert_eq!(receipt.household_id, verification.household_id);
    // Reset local config to simulate the activation marker never being written, then recover.
    let mut config = HouseholdLocalConfig::load(&clean.profile_dir).unwrap();
    config.storage_path = None;
    config.save(&clean.profile_dir).unwrap();
    let late_marker = RestoreMarker {
        package_digest: verification.package_sha256.clone(),
        household_id: verification.household_id.clone(),
        target_storage: target.clone(),
        stage_path: stage.clone(),
        phase: "activating".to_string(),
        created_at: 1_700_000_400,
    };
    atomic_write_json(&restore_marker_path(&clean.profile_dir), &late_marker).unwrap();
    let recovery = recover_interrupted_migration(&clean.profile_dir).unwrap();
    assert!(recovery.action.unwrap().contains("completed"));
    let reopened =
        HouseholdRuntime::resolve(&clean.profile_dir, clean.store.clone(), false).unwrap();
    assert_eq!(reopened.household_id, verification.household_id);
}

#[test]
fn unsupported_schema_and_symlink_package_entries_are_refused_without_extraction() {
    let host = HostFixture::new();
    seed_profile_household(&host);
    let runtime = host.runtime();
    let package = host.dir.path().join("schema.rchh");
    export_package(&runtime, &package, None, 1_700_000_100).unwrap();
    test_only_rewrite_package_manifest(&package, |manifest| {
        manifest.source_session_schema_version = 99;
    })
    .unwrap();
    let error = verify_package(&package).unwrap_err();
    assert_eq!(error.code(), "household_package_unsupported");
    let clean = HostFixture::new();
    let preview = preview_restore(&clean.profile_dir, &clean.store, &package, None).unwrap_err();
    assert_eq!(preview.code(), "household_package_unsupported");
    assert!(!clean.profile_dir.join("household").exists());
    let symlink_archive = host.dir.path().join("symlink.rchh");
    test_only_write_symlink_archive(&symlink_archive).unwrap();
    let error = verify_package(&symlink_archive).unwrap_err();
    assert_eq!(error.code(), "household_archive_unsafe");
    // Future package format version is also refused.
    let good = host.dir.path().join("format.rchh");
    export_package(&runtime, &good, None, 1_700_000_100).unwrap();
    test_only_rewrite_package_manifest(&good, |manifest| {
        manifest.format_version = 99;
        manifest.format = "future".into();
    })
    .unwrap();
    assert_eq!(
        verify_package(&good).unwrap_err().code(),
        "household_package_invalid"
    );
}

#[test]
fn missing_storage_device_never_silently_creates_a_replacement_household() {
    let host = HostFixture::new();
    seed_profile_household(&host);
    let storage = host.dir.path().join("removable-household");
    configure_storage(
        &host.profile_dir,
        &host.store,
        &storage,
        ConfigureStorageOptions {
            adopt_profile: true,
            confirm: true,
            recover_unclean: false,
            now: 1_700_000_100,
        },
    )
    .unwrap();
    let before = std::fs::read(storage.join(HOUSEHOLD_MANIFEST_FILE)).unwrap();
    let moved = host.dir.path().join("unmounted-device");
    std::fs::rename(&storage, &moved).unwrap();
    let error =
        HouseholdRuntime::resolve(&host.profile_dir, host.store.clone(), false).unwrap_err();
    assert_eq!(error.code(), "household_unavailable");
    assert!(
        error
            .message()
            .contains("no replacement household was created")
    );
    assert!(
        !storage.exists(),
        "a replacement household directory must not be created"
    );
    let status_error = status(&host.profile_dir, &host.store, 1_700_000_200).unwrap_err();
    assert_eq!(status_error.code(), "household_unavailable");
    assert!(!storage.exists());
    // Reattach the storage: the exact original household opens again.
    std::fs::rename(&moved, &storage).unwrap();
    assert_eq!(
        std::fs::read(storage.join(HOUSEHOLD_MANIFEST_FILE)).unwrap(),
        before
    );
    let runtime = HouseholdRuntime::resolve(&host.profile_dir, host.store.clone(), false).unwrap();
    assert_eq!(
        runtime.household_id,
        read_manifest(&storage).unwrap().household_id
    );
}

#[test]
fn failed_automatic_snapshot_keeps_last_verified_recovery_point_and_reports_warning() {
    let host = HostFixture::new();
    let (_, agent_id) = seed_profile_household(&host);
    let runtime = host.runtime();
    let now = 1_700_000_000;
    let first = automatic_tick(&runtime, &host.profile_dir, now).unwrap();
    assert!(first.healthy);
    assert_eq!(first.snapshots.len(), 1);
    let first_file = first.snapshots[0].file.clone();
    // Change persistent state and fail the next due snapshot.
    let residence = ResidenceService::new(
        host.store.clone(),
        host.external.clone(),
        host.profile_dir.clone(),
    );
    residence
        .storage_write_text(&agent_id, "Personal/new.txt", "important change", now + 100)
        .unwrap();
    crate::household::snapshot::test_only_fail_next_automatic_snapshot();
    let after_failure = automatic_tick(&runtime, &host.profile_dir, now + 3700).unwrap();
    assert!(after_failure.recovery_available);
    assert!(!after_failure.healthy);
    assert!(
        after_failure
            .last_error
            .as_deref()
            .unwrap()
            .contains("household_snapshot_failed")
    );
    assert!(
        after_failure
            .warnings
            .iter()
            .any(|warning| warning.contains("last automatic snapshot failed"))
    );
    assert!(
        after_failure
            .warnings
            .iter()
            .any(|warning| warning.contains("recovery objective"))
    );
    assert_eq!(after_failure.snapshots.len(), 1);
    assert_eq!(after_failure.snapshots[0].file, first_file);
    assert!(after_failure.snapshots[0].verified);
    let snaps_dir = host.profile_dir.join(LEGACY_SNAPSHOT_DIR);
    assert!(snaps_dir.join(&first_file).is_file());
    assert!(verify_snapshot(&snaps_dir, &first_file).unwrap().valid);
    // The next healthy tick succeeds and clears the error while keeping old points.
    let recovered = automatic_tick(&runtime, &host.profile_dir, now + 3800).unwrap();
    assert!(recovered.healthy, "{:?}", recovered.warnings);
    assert!(recovered.last_error.is_none());
    assert!(recovered.snapshots.len() >= 2);
}

#[test]
fn export_refuses_existing_destination_and_leaves_no_partial_package() {
    let host = HostFixture::new();
    seed_profile_household(&host);
    let runtime = host.runtime();
    let directory = host.dir.path().join("packages");
    std::fs::create_dir_all(&directory).unwrap();
    let existing = directory.join("existing.rchh");
    std::fs::write(&existing, b"keep me").unwrap();
    let error = export_package(&runtime, &existing, None, 1_700_000_100).unwrap_err();
    assert_eq!(error.code(), "household_package_exists");
    assert_eq!(std::fs::read(&existing).unwrap(), b"keep me");
    assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);
    let fresh = directory.join("fresh.rchh");
    export_package(&runtime, &fresh, None, 1_700_000_200).unwrap();
    let names: Vec<String> = std::fs::read_dir(&directory)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(names.len(), 2);
    assert!(names.iter().all(|name| name.ends_with(".rchh")));
    assert!(verify_package(&fresh).unwrap().valid);
}

#[test]
fn interrupted_export_leaves_no_partial_or_temp_package_and_source_intact() {
    let host = HostFixture::new();
    seed_profile_household(&host);
    let runtime = host.runtime();
    let directory = host.dir.path().join("interrupted-export");
    std::fs::create_dir_all(&directory).unwrap();
    let package = directory.join("household.rchh");
    crate::household::package::test_only_fail_next_export_after_write();
    let error = export_package(&runtime, &package, None, 1_700_000_100).unwrap_err();
    assert_eq!(error.code(), "household_export_interrupted");
    assert!(!package.exists());
    assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 0);
    // Source household still verifies after the interrupted export.
    assert!(verify_household_integrity(&runtime).is_ok());
    assert_eq!(
        household_table_counts(&runtime.store).unwrap()["residents"],
        2
    );
    // A later export succeeds normally.
    let verification = export_package(&runtime, &package, None, 1_700_000_200).unwrap();
    assert!(verification.valid);
    assert!(verify_package(&package).unwrap().valid);
}

#[test]
fn active_profile_and_existing_household_target_refuse_restore_without_overwrite() {
    let host = HostFixture::new();
    seed_profile_household(&host);
    let runtime = host.runtime();
    let package = host.dir.path().join("household.rchh");
    let verification = export_package(&runtime, &package, None, 1_700_000_100).unwrap();
    assert!(verification.valid);
    // The source profile itself is active: restore must refuse and leave it untouched.
    let source_manifest_before = std::fs::read(legacy_manifest_path(&host.profile_dir)).unwrap();
    let error = restore_package(
        &host.profile_dir,
        &host.store,
        &package,
        RestoreOptions {
            target_storage: None,
            confirm: true,
            now: 1_700_000_200,
            available_bytes_override: None,
        },
    )
    .unwrap_err();
    assert_eq!(error.code(), "household_restore_conflict");
    assert_eq!(
        std::fs::read(legacy_manifest_path(&host.profile_dir)).unwrap(),
        source_manifest_before
    );
    // Existing household directory as target is never overwritten or merged.
    let clean = HostFixture::new();
    let occupied = clean.dir.path().join("other-household");
    let other_manifest = create_portable_household(&occupied, "Other", 1_700_000_000).unwrap();
    let other_before = std::fs::read(occupied.join(HOUSEHOLD_MANIFEST_FILE)).unwrap();
    let error = restore_package(
        &clean.profile_dir,
        &clean.store,
        &package,
        RestoreOptions {
            target_storage: Some(occupied.clone()),
            confirm: true,
            now: 1_700_000_300,
            available_bytes_override: None,
        },
    )
    .unwrap_err();
    assert_eq!(error.code(), "household_restore_conflict");
    assert_eq!(
        read_manifest(&occupied).unwrap().household_id,
        other_manifest.household_id
    );
    assert_eq!(
        std::fs::read(occupied.join(HOUSEHOLD_MANIFEST_FILE)).unwrap(),
        other_before
    );
}

#[test]
fn personal_memory_versions_albums_and_tombstones_survive_adoption_package_and_restore() {
    let host = HostFixture::new();
    let residence = host.residence();
    let resident = residence
        .create_resident(
            CreateResidentRequest {
                owner_kind: ResidentKind::Agent,
                owner_id: "agent.alpha".into(),
                display_name: "Alpha".into(),
                room_name: Some("Alpha".into()),
                storage_quota_bytes: None,
                create_default_folders: false,
            },
            1_700_000_000,
        )
        .unwrap();
    let author = MemoryAuthor::resident(resident.resident_id.clone());
    let legacy_runtime = host.runtime();
    let memory = legacy_runtime.memory_service();
    let entry = memory
        .create_memory(
            &resident.resident_id,
            &author,
            MemoryScope::Personal,
            MemoryDraft {
                kind: MemoryKind::Memory,
                nature: MemoryNature::Observation,
                title: "First keep".into(),
                body: "A memory that must survive adoption, backup and restore.".into(),
                tags: vec!["keepsake".into()],
                event_time: Some(1_700_000_000),
                source_refs: Vec::new(),
                provenance: MemoryProvenance {
                    model: Some("synthetic".into()),
                    ..Default::default()
                },
            },
            1_700_000_100,
        )
        .unwrap();
    memory
        .revise_memory(
            &resident.resident_id,
            &author,
            &entry.id,
            Some(1),
            MemoryDraft {
                kind: MemoryKind::Memory,
                nature: MemoryNature::Interpretation,
                title: "First keep (revised)".into(),
                body: "A later interpretation still tied to the original.".into(),
                tags: vec!["keepsake".into()],
                event_time: Some(1_700_000_000),
                source_refs: Vec::new(),
                provenance: MemoryProvenance::default(),
            },
            crate::memory::MemoryChangeKind::Revised,
            "reconsidered",
            1_700_000_200,
        )
        .unwrap();
    let album = memory
        .create_album(
            &resident.resident_id,
            &author,
            CreateAlbumRequest {
                title: "Keepsake album".into(),
                description: Some("Portable memories".into()),
                tags: vec![],
                order: None,
            },
            1_700_000_210,
        )
        .unwrap();
    memory
        .add_album_item(
            &resident.resident_id,
            &album.id,
            None,
            AddAlbumItemRequest {
                item: AlbumItemKind::Memory {
                    memory_id: entry.id.clone(),
                },
                annotation: Some("first page".into()),
                position: None,
            },
            1_700_000_211,
        )
        .unwrap();
    let forgotten = memory
        .create_memory(
            &resident.resident_id,
            &author,
            MemoryScope::Personal,
            MemoryDraft {
                kind: MemoryKind::Journal,
                nature: MemoryNature::Interpretation,
                title: "Forgotten".into(),
                body: "This must not travel as content.".into(),
                tags: vec![],
                event_time: None,
                source_refs: Vec::new(),
                provenance: MemoryProvenance::default(),
            },
            1_700_000_220,
        )
        .unwrap();
    memory
        .forget_memory(
            &resident.resident_id,
            &author,
            &forgotten.id,
            Some(1),
            Some("test forgetting".into()),
            1_700_000_221,
        )
        .unwrap();
    drop(legacy_runtime);

    // Adopt the profile into portable household storage: copies and rebinds sealed memory
    // records (including the nested version snapshot) while preserving the profile copy.
    let storage = host.dir.path().join("memory-household");
    configure_storage(
        &host.profile_dir,
        &host.store,
        &storage,
        ConfigureStorageOptions {
            adopt_profile: true,
            confirm: true,
            recover_unclean: false,
            now: 1_700_000_300,
        },
    )
    .unwrap();
    let portable = HouseholdRuntime::open_portable(&storage, false, 1_700_000_310).unwrap();
    let portable_memory = portable.memory_service();
    let restored_entry = portable_memory
        .get_memory(&resident.resident_id, &entry.id)
        .unwrap();
    assert_eq!(restored_entry.entry.record_revision, 2);
    assert_eq!(restored_entry.entry.title, "First keep (revised)");
    assert_eq!(restored_entry.version_count, 2);
    assert_eq!(
        portable_memory
            .list_versions(&resident.resident_id, &entry.id)
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        portable_memory
            .list_albums(&resident.resident_id)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        portable_memory
            .stats(&resident.resident_id)
            .unwrap()
            .forgotten,
        1
    );
    assert_eq!(
        portable_memory
            .get_memory(&resident.resident_id, &forgotten.id)
            .unwrap_err()
            .code(),
        "memory_not_found"
    );
    assert_eq!(
        portable_memory
            .search_memories(&resident.resident_id, &MemorySearchQuery::default())
            .unwrap()
            .total,
        1
    );
    drop(portable);

    // Package and restore into a clean profile: memory, versions, album and tombstone survive.
    let package = host.dir.path().join("memory-household.rchh");
    let runtime = HouseholdRuntime::resolve(&host.profile_dir, host.store.clone(), false).unwrap();
    let verification = export_package(&runtime, &package, None, 1_700_000_400).unwrap();
    assert!(verification.valid);
    assert_eq!(verification.tables["memory_entries"], 1);
    assert_eq!(verification.tables["memory_versions"], 2);
    assert_eq!(verification.tables["memory_tombstones"], 1);
    drop(runtime);
    let clean = HostFixture::new();
    let receipt = restore_package(
        &clean.profile_dir,
        &clean.store,
        &package,
        RestoreOptions {
            target_storage: None,
            confirm: true,
            now: 1_700_000_500,
            available_bytes_override: None,
        },
    )
    .unwrap();
    assert_eq!(
        receipt.household_id,
        read_manifest(&storage).unwrap().household_id
    );
    let restored_runtime =
        HouseholdRuntime::resolve(&clean.profile_dir, clean.store.clone(), false).unwrap();
    let restored_memory = restored_runtime.memory_service();
    let detail = restored_memory
        .get_memory(&resident.resident_id, &entry.id)
        .unwrap();
    assert_eq!(detail.entry.title, "First keep (revised)");
    assert_eq!(detail.version_count, 2);
    assert!(detail.entry.verify_digest());
    assert_eq!(
        restored_memory
            .browse_album(&resident.resident_id, &album.id)
            .unwrap()
            .items[0]
            .availability,
        "available"
    );
    assert_eq!(
        restored_memory
            .stats(&resident.resident_id)
            .unwrap()
            .forgotten,
        1
    );
    assert_eq!(
        restored_memory
            .get_memory(&resident.resident_id, &forgotten.id)
            .unwrap_err()
            .code(),
        "memory_not_found"
    );
}

#[test]
fn older_2e11_household_packages_without_memory_tables_remain_restorable() {
    let host = HostFixture::new();
    let (_, agent_id) = seed_profile_household(&host);
    let runtime = host.runtime();
    let package = host.dir.path().join("old-2e11.rchh");
    export_package(&runtime, &package, None, 1_700_000_600).unwrap();
    drop(runtime);
    // Simulate an older 2E.11 package whose manifest did not know the memory tables and used
    // package format version 1 / schema version 12. All memory tables are empty in this household.
    test_only_rewrite_package_manifest(&package, |manifest| {
        manifest.format_version = 1;
        manifest.source_session_schema_version = 12;
        manifest
            .contents
            .tables
            .retain(|table, _| !table.starts_with("memory_"));
    })
    .unwrap();
    let verification = verify_package(&package).unwrap();
    assert!(verification.valid);
    assert_eq!(verification.format_version, 1);
    assert!(!verification.tables.contains_key("memory_entries"));
    let clean = HostFixture::new();
    let preview = preview_restore(&clean.profile_dir, &clean.store, &package, None).unwrap();
    assert!(preview.can_restore, "{:?}", preview.conflicts);
    restore_package(
        &clean.profile_dir,
        &clean.store,
        &package,
        RestoreOptions {
            target_storage: None,
            confirm: true,
            now: 1_700_000_700,
            available_bytes_override: None,
        },
    )
    .unwrap();
    let restored =
        HouseholdRuntime::resolve(&clean.profile_dir, clean.store.clone(), false).unwrap();
    let residence = ResidenceService::with_storage_boot_id(
        restored.store.clone(),
        clean.external.clone(),
        restored.data_root.clone(),
        restored.profile_id.clone(),
        "boot-old-package",
    );
    assert_eq!(residence.resident(&agent_id).unwrap().display_name, "Alpha");
    assert_eq!(
        restored.memory_service().stats(&agent_id).unwrap().active,
        0
    );
}

#[test]
fn retention_keeps_two_hourly_two_daily_one_weekly_one_pre_migration_and_manual() {
    let dir = tempfile::tempdir().unwrap();
    let snapshots = dir.path().join("snapshots");
    std::fs::create_dir_all(&snapshots).unwrap();
    let mut entries = Vec::new();
    let base = 1_700_000_000i64;
    let mut push = |file: &str, kind: SnapshotKind, at: i64| {
        std::fs::write(snapshots.join(file), b"x").unwrap();
        entries.push(crate::household::SnapshotEntry {
            file: file.to_string(),
            kind,
            created_at: at,
            size_bytes: 1,
            sha256: "x".into(),
            fingerprint: format!("fp-{at}"),
            verified: true,
            household_id: "hh:0123456789abcdef01234567".into(),
        });
    };
    for index in 0..8 {
        push(
            &format!("hourly-{index}.rchh"),
            SnapshotKind::Hourly,
            base + index * 3600,
        );
    }
    push("pre.rchh", SnapshotKind::PreMigration, base + 10 * 3600);
    push("manual.rchh", SnapshotKind::Manual, base - 100);
    let mut kept = entries.clone();
    let policy = SnapshotPolicy::default();
    assert!(snapshot::test_only_prune(&snapshots, &mut kept, &policy));
    let names: std::collections::BTreeSet<&str> =
        kept.iter().map(|entry| entry.file.as_str()).collect();
    assert!(names.contains("pre.rchh"));
    assert!(names.contains("manual.rchh"));
    // newest verified recovery point never deleted
    assert!(names.contains("hourly-7.rchh"));
    let auto_count = kept
        .iter()
        .filter(|entry| entry.kind == SnapshotKind::Hourly)
        .count();
    assert!(
        auto_count <= 5,
        "retention kept {auto_count} automatic snapshots"
    );
    assert!(auto_count >= 2);
    assert_eq!(
        kept.iter()
            .filter(|entry| entry.kind == SnapshotKind::PreMigration)
            .count(),
        1
    );
    assert_eq!(
        kept.iter()
            .filter(|entry| entry.kind == SnapshotKind::Manual)
            .count(),
        1
    );
    // Files for pruned entries are removed; kept files still exist.
    for entry in &kept {
        assert!(snapshots.join(&entry.file).exists());
    }
    let total_files = std::fs::read_dir(&snapshots).unwrap().count();
    assert_eq!(total_files, kept.len());
}

#[test]
fn household_status_reports_counts_health_storage_and_exclusions() {
    let host = HostFixture::new();
    seed_profile_household(&host);
    let status = status(&host.profile_dir, &host.store, 1_700_000_100).unwrap();
    assert_eq!(status.storage_mode, "profile_local");
    assert_eq!(status.residents, 2);
    assert_eq!(status.mailboxes, 2);
    assert_eq!(status.messages, 1);
    assert_eq!(status.personal_files, 2);
    assert!(
        status
            .excluded
            .iter()
            .any(|item| item.contains("credentials"))
    );
    assert!(status.unsupported.iter().any(|item| item.contains("AM.5")));
    assert!(
        status
            .warnings
            .iter()
            .any(|warning| warning.contains("no verified household snapshot"))
    );
    let recovered = recover(&host.profile_dir, &host.store, 1_700_000_200).unwrap();
    assert_eq!(recovered.household_id, status.household_id);
}

#[test]
fn house_can_check_out_and_check_in_independent_households_without_merging_or_deleting() {
    let shared = tempfile::tempdir().unwrap();
    let household_a = shared.path().join("household-a");
    let household_b = shared.path().join("household-b");
    let manifest_a = create_portable_household(&household_a, "Family A", 1_700_000_000).unwrap();
    let manifest_b = create_portable_household(&household_b, "Guest B", 1_700_000_000).unwrap();
    let host = HostFixture::new();
    let opened_a = configure_storage(
        &host.profile_dir,
        &host.store,
        &household_a,
        ConfigureStorageOptions {
            adopt_profile: false,
            confirm: true,
            recover_unclean: false,
            now: 1_700_000_100,
        },
    )
    .unwrap();
    assert_eq!(
        opened_a.household_id.as_deref(),
        Some(manifest_a.household_id.as_str())
    );
    // Add a resident only to household A.
    let runtime_a = HouseholdRuntime::open_portable(&household_a, false, 1_700_000_150).unwrap();
    let residence_a = runtime_a.residence_service_with_boot(&host.external, "boot-a");
    let resident = residence_a
        .create_resident(
            CreateResidentRequest {
                owner_kind: ResidentKind::Agent,
                owner_id: "agent.a".into(),
                display_name: "Astra A".into(),
                room_name: Some("Room A".into()),
                storage_quota_bytes: None,
                create_default_folders: true,
            },
            1_700_000_160,
        )
        .unwrap();
    drop(runtime_a);
    let a_manifest_before = std::fs::read(household_a.join(HOUSEHOLD_MANIFEST_FILE)).unwrap();
    // Check in an independent household B in the same host profile: strict separation.
    let opened_b = configure_storage(
        &host.profile_dir,
        &host.store,
        &household_b,
        ConfigureStorageOptions {
            adopt_profile: false,
            confirm: true,
            recover_unclean: false,
            now: 1_700_000_200,
        },
    )
    .unwrap();
    assert_eq!(
        opened_b.household_id.as_deref(),
        Some(manifest_b.household_id.as_str())
    );
    assert_eq!(opened_b.residents, 0);
    assert_eq!(opened_b.mailboxes, 0);
    // Household A is still intact and retains its resident; nothing was merged or deleted.
    let runtime_a = HouseholdRuntime::open_portable(&household_a, false, 1_700_000_250).unwrap();
    assert_eq!(runtime_a.household_id, manifest_a.household_id);
    let residence_a = runtime_a.residence_service_with_boot(&host.external, "boot-a");
    assert_eq!(
        residence_a
            .resident(&resident.resident_id)
            .unwrap()
            .display_name,
        "Astra A"
    );
    drop(runtime_a);
    assert_eq!(
        std::fs::read(household_a.join(HOUSEHOLD_MANIFEST_FILE)).unwrap(),
        a_manifest_before
    );
    // Check household A back in: same identity, same resident, still separate from B.
    let reopened_a = configure_storage(
        &host.profile_dir,
        &host.store,
        &household_a,
        ConfigureStorageOptions {
            adopt_profile: false,
            confirm: true,
            recover_unclean: false,
            now: 1_700_000_300,
        },
    )
    .unwrap();
    assert_eq!(
        reopened_a.household_id.as_deref(),
        Some(manifest_a.household_id.as_str())
    );
    assert_eq!(reopened_a.residents, 1);
    let runtime_b = HouseholdRuntime::open_portable(&household_b, false, 1_700_000_350).unwrap();
    assert_eq!(runtime_b.household_id, manifest_b.household_id);
    let residence_b = runtime_b.residence_service_with_boot(&host.external, "boot-b");
    assert!(residence_b.resident(&resident.resident_id).is_err());
    drop(runtime_b);
}
