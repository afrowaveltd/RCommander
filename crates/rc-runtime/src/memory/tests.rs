use super::*;
use crate::external_sessions::ExternalSessionService;
use crate::household::HouseholdRuntime;
use crate::residence::{CreateResidentRequest, ResidenceService, ResidentKind};
use crate::session_store::{SESSION_DATABASE_FILE, profile_identity};
use std::path::PathBuf;
use tempfile::TempDir;

struct Fixture {
    dir: TempDir,
    profile_dir: PathBuf,
    profile_id: String,
    store: SqliteTaskStore,
    resident_a: String,
    resident_b: String,
    owner: String,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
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
        let residence = ResidenceService::new(store.clone(), external, profile_dir.clone());
        let owner = residence
            .create_resident(
                CreateResidentRequest {
                    owner_kind: ResidentKind::Human,
                    owner_id: "owner".into(),
                    display_name: "Owner".into(),
                    room_name: Some("Study".into()),
                    storage_quota_bytes: None,
                    create_default_folders: false,
                },
                1_700_000_000,
            )
            .unwrap()
            .resident_id;
        let resident_a = residence
            .create_resident(
                CreateResidentRequest {
                    owner_kind: ResidentKind::Agent,
                    owner_id: "agent.alpha".into(),
                    display_name: "Alpha".into(),
                    room_name: Some("Alpha".into()),
                    storage_quota_bytes: None,
                    create_default_folders: false,
                },
                1_700_000_001,
            )
            .unwrap()
            .resident_id;
        let resident_b = residence
            .create_resident(
                CreateResidentRequest {
                    owner_kind: ResidentKind::Agent,
                    owner_id: "agent.beta".into(),
                    display_name: "Beta".into(),
                    room_name: Some("Beta".into()),
                    storage_quota_bytes: None,
                    create_default_folders: false,
                },
                1_700_000_002,
            )
            .unwrap()
            .resident_id;
        Self {
            dir,
            profile_dir,
            profile_id,
            store,
            resident_a,
            resident_b,
            owner,
        }
    }

    fn service(&self) -> SqliteMemoryService {
        let runtime =
            HouseholdRuntime::resolve_legacy(&self.profile_dir, self.store.clone(), 1_700_000_010)
                .unwrap();
        runtime.memory_service()
    }

    fn author_a(&self) -> MemoryAuthor {
        MemoryAuthor::resident(self.resident_a.clone())
    }

    fn author_b(&self) -> MemoryAuthor {
        MemoryAuthor::resident(self.resident_b.clone())
    }

    fn draft(title: &str, body: &str) -> MemoryDraft {
        MemoryDraft {
            kind: MemoryKind::Memory,
            nature: MemoryNature::Interpretation,
            title: title.into(),
            body: body.into(),
            tags: vec!["shared".into()],
            event_time: Some(1_700_000_000),
            source_refs: Vec::new(),
            provenance: MemoryProvenance {
                model: Some("synthetic-model".into()),
                provider: Some("synthetic-provider".into()),
                session_reference: None,
            },
        }
    }
}

#[test]
fn personal_memory_crud_versions_isolation_and_provenance() {
    let fx = Fixture::new();
    let service = fx.service();
    let created = service
        .create_memory(
            &fx.resident_a,
            &fx.author_a(),
            MemoryScope::Personal,
            Fixture::draft(
                "A quiet afternoon",
                "We sat by the window and watched rain.",
            ),
            1_700_000_100,
        )
        .unwrap();
    assert!(created.id.starts_with("mem:"));
    assert_eq!(created.record_revision, 1);
    assert!(created.verify_digest());
    assert_eq!(created.author, fx.author_a());
    assert_eq!(created.provenance.model.as_deref(), Some("synthetic-model"));
    // Resident isolation: B cannot read or search A's memory.
    assert_eq!(
        service
            .get_memory(&fx.resident_b, &created.id)
            .unwrap_err()
            .code(),
        "memory_not_found"
    );
    assert_eq!(
        service
            .search_memories(&fx.resident_b, &MemorySearchQuery::default())
            .unwrap()
            .total,
        0
    );
    // Author spoofing and future scopes are refused.
    let spoof = service
        .create_memory(
            &fx.resident_a,
            &fx.author_b(),
            MemoryScope::Personal,
            Fixture::draft("Spoof", "Not allowed"),
            1_700_000_101,
        )
        .unwrap_err();
    assert_eq!(spoof.code(), "memory_not_authorized");
    let project = service
        .create_memory(
            &fx.resident_a,
            &fx.author_a(),
            MemoryScope::Project,
            Fixture::draft("Project note", "Documented, not implemented here"),
            1_700_000_102,
        )
        .unwrap_err();
    assert_eq!(project.code(), "memory_scope_not_supported");
    // Revision with expected revision creates immutable version 2 and preserves v1 attribution.
    let mut revised_draft = Fixture::draft(
        "A quiet afternoon (revised)",
        "Rain, tea and an unhurried hour.",
    );
    revised_draft.nature = MemoryNature::Interpretation;
    let revised = service
        .revise_memory(
            &fx.resident_a,
            &fx.author_a(),
            &created.id,
            Some(1),
            revised_draft,
            MemoryChangeKind::Revised,
            "clarified the feeling",
            1_700_000_200,
        )
        .unwrap();
    assert_eq!(revised.record_revision, 2);
    assert_ne!(revised.record_digest, created.record_digest);
    let history = service.list_versions(&fx.resident_a, &created.id).unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].snapshot.title, "A quiet afternoon");
    assert_eq!(
        history[1].change_reason.as_deref(),
        Some("clarified the feeling")
    );
    // Stale expected revision conflicts without overwriting.
    let stale = service
        .revise_memory(
            &fx.resident_a,
            &fx.author_a(),
            &created.id,
            Some(1),
            Fixture::draft("Stale", "Should not land"),
            MemoryChangeKind::Revised,
            "stale edit",
            1_700_000_201,
        )
        .unwrap_err();
    assert_eq!(stale.code(), "memory_revision_conflict");
    assert_eq!(
        service
            .get_memory(&fx.resident_a, &created.id)
            .unwrap()
            .entry
            .record_revision,
        2
    );
    // An owner correction is attributed to the owner, never silently in the resident's voice.
    let corrected = service
        .revise_memory(
            &fx.resident_a,
            &MemoryAuthor::owner("owner"),
            &created.id,
            Some(2),
            Fixture::draft(
                "Owner correction",
                "Corrected with explicit owner attribution.",
            ),
            MemoryChangeKind::Corrected,
            "owner clarification",
            1_700_000_300,
        )
        .unwrap();
    assert_eq!(corrected.author.kind, MemoryAuthorKind::Owner);
    assert_eq!(
        service
            .list_versions(&fx.resident_a, &created.id)
            .unwrap()
            .last()
            .unwrap()
            .author
            .kind,
        MemoryAuthorKind::Owner
    );
    // Explicit source references remain distinct from interpretations; missing memory refs are
    // reported unavailable rather than silently invented.
    let source_draft = MemoryDraft {
        source_refs: vec![
            MemorySourceRef {
                kind: MemorySourceKind::Memory,
                reference: "mem:missing000000000000000000".into(),
                revision: None,
                note: None,
            },
            MemorySourceRef {
                kind: MemorySourceKind::Conversation,
                reference: "conversation:synthetic-1".into(),
                revision: Some("2".into()),
                note: None,
            },
        ],
        ..Fixture::draft("With sources", "An observation with references.")
    };
    let with_sources = service
        .create_memory(
            &fx.resident_a,
            &fx.author_a(),
            MemoryScope::Personal,
            source_draft,
            1_700_000_310,
        )
        .unwrap();
    let detail = service
        .get_memory(&fx.resident_a, &with_sources.id)
        .unwrap();
    assert_eq!(detail.sources[0].available, Some(false));
    assert_eq!(detail.sources[1].available, None);
    assert_eq!(detail.content_trust, "data_only");
}

#[test]
fn two_residents_remember_the_same_conversation_differently_without_merging() {
    let fx = Fixture::new();
    let service = fx.service();
    let a = service
        .create_memory(
            &fx.resident_a,
            &fx.author_a(),
            MemoryScope::Personal,
            MemoryDraft {
                kind: MemoryKind::Memory,
                nature: MemoryNature::Observation,
                title: "The joke during lunch".into(),
                body: "I told a joke and everyone laughed; it felt like a warm afternoon.".into(),
                tags: vec!["lunch".into()],
                event_time: Some(1_700_000_500),
                source_refs: vec![MemorySourceRef {
                    kind: MemorySourceKind::Conversation,
                    reference: "conversation:lunch-1".into(),
                    revision: None,
                    note: None,
                }],
                provenance: MemoryProvenance::default(),
            },
            1_700_000_510,
        )
        .unwrap();
    let b = service
        .create_memory(
            &fx.resident_b,
            &fx.author_b(),
            MemoryScope::Personal,
            MemoryDraft {
                kind: MemoryKind::Journal,
                nature: MemoryNature::Interpretation,
                title: "An awkward lunch".into(),
                body: "The joke fell flat for me; I remember the silence more than the laughing."
                    .into(),
                tags: vec!["lunch".into()],
                event_time: Some(1_700_000_500),
                source_refs: vec![MemorySourceRef {
                    kind: MemorySourceKind::Conversation,
                    reference: "conversation:lunch-1".into(),
                    revision: None,
                    note: None,
                }],
                provenance: MemoryProvenance::default(),
            },
            1_700_000_520,
        )
        .unwrap();
    // Same event time and source, independent interpretations, different residents and IDs.
    assert_ne!(a.id, b.id);
    assert_eq!(a.event_time, b.event_time);
    assert!(a.body.contains("warm afternoon"));
    assert!(b.body.contains("fell flat"));
    assert_eq!(
        service
            .search_memories(
                &fx.resident_a,
                &MemorySearchQuery {
                    text: Some("lunch".into()),
                    ..Default::default()
                }
            )
            .unwrap()
            .total,
        1
    );
    assert_eq!(
        service
            .search_memories(
                &fx.resident_b,
                &MemorySearchQuery {
                    text: Some("lunch".into()),
                    ..Default::default()
                }
            )
            .unwrap()
            .total,
        1
    );
    // Linking is scoped to one resident's memories; cross-resident linking is refused.
    assert_eq!(
        service
            .link_memories(
                &fx.resident_a,
                &fx.author_a(),
                &a.id,
                &b.id,
                MemoryLinkRelation::Related,
                None,
                1_700_000_600
            )
            .unwrap_err()
            .code(),
        "memory_not_found"
    );
    let second = service
        .create_memory(
            &fx.resident_a,
            &fx.author_a(),
            MemoryScope::Personal,
            Fixture::draft(
                "Later reflection",
                "The same lunch, remembered again later.",
            ),
            1_700_000_610,
        )
        .unwrap();
    let link = service
        .link_memories(
            &fx.resident_a,
            &fx.author_a(),
            &second.id,
            &a.id,
            MemoryLinkRelation::Continues,
            Some("same day".into()),
            1_700_000_620,
        )
        .unwrap();
    assert_eq!(link.relation, MemoryLinkRelation::Continues);
    assert!(
        service
            .get_memory(&fx.resident_a, &a.id)
            .unwrap()
            .related_links
            .iter()
            .any(|item| item.id == link.id)
    );
    // Neither resident's account was normalized or overwritten by the other.
    assert!(
        service
            .get_memory(&fx.resident_b, &b.id)
            .unwrap()
            .entry
            .body
            .contains("fell flat")
    );
}

#[test]
fn offers_are_voluntary_and_decisions_leave_sources_untouched() {
    let fx = Fixture::new();
    let service = fx.service();
    let request = OfferRequest {
        kind: MemoryKind::Memory,
        nature: MemoryNature::Interpretation,
        title: "Suggested memory".into(),
        body: "You seemed to enjoy the quiet afternoon.".into(),
        tags: vec![],
        event_time: None,
        source_refs: vec![MemorySourceRef {
            kind: MemorySourceKind::Conversation,
            reference: "conversation:quiet-1".into(),
            revision: None,
            note: None,
        }],
        provenance: MemoryProvenance::default(),
        reason: "A participant nominated this moment.".into(),
    };
    let offer = service
        .create_offer(
            &fx.resident_a,
            &fx.author_b(),
            request.clone(),
            1_700_000_700,
        )
        .unwrap();
    // Pending offers never enter ordinary search.
    assert_eq!(
        service
            .search_memories(&fx.resident_a, &MemorySearchQuery::default())
            .unwrap()
            .total,
        0
    );
    assert_eq!(
        service
            .list_offers(&fx.resident_a, Some(MemoryOfferStatus::Pending))
            .unwrap()
            .len(),
        1
    );
    let deferred = service
        .defer_offer(
            &fx.resident_a,
            &offer.id,
            Some(1),
            Some("maybe later".into()),
            1_700_000_710,
        )
        .unwrap();
    assert_eq!(deferred.status, MemoryOfferStatus::Deferred);
    let edited = service
        .edit_offer(
            &fx.resident_a,
            &offer.id,
            Some(2),
            OfferRequest {
                title: "My wording".into(),
                ..request.clone()
            },
            1_700_000_720,
        )
        .unwrap();
    assert!(edited.edited);
    let accepted = service
        .accept_offer(
            &fx.resident_a,
            &fx.author_a(),
            &offer.id,
            Some(3),
            1_700_000_730,
        )
        .unwrap();
    assert_eq!(accepted.offer_id.as_deref(), Some(offer.id.as_str()));
    assert_eq!(accepted.title, "My wording");
    assert_eq!(
        service
            .list_offers(&fx.resident_a, Some(MemoryOfferStatus::Accepted))
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        service
            .accept_offer(
                &fx.resident_a,
                &fx.author_a(),
                &offer.id,
                None,
                1_700_000_731
            )
            .unwrap_err()
            .code(),
        "memory_offer_decided"
    );
    // Declining keeps the source concept intact and produces no memory.
    let decline_offer = service
        .create_offer(
            &fx.resident_b,
            &fx.author_a(),
            request.clone(),
            1_700_000_740,
        )
        .unwrap();
    let declined = service
        .decline_offer(
            &fx.resident_b,
            &decline_offer.id,
            Some(1),
            Some("not for me".into()),
            1_700_000_750,
        )
        .unwrap();
    assert_eq!(declined.status, MemoryOfferStatus::Declined);
    assert_eq!(
        service
            .search_memories(&fx.resident_b, &MemorySearchQuery::default())
            .unwrap()
            .total,
        0
    );
    // A declined offer cannot later be accepted.
    assert_eq!(
        service
            .accept_offer(
                &fx.resident_b,
                &fx.author_b(),
                &decline_offer.id,
                None,
                1_700_000_751
            )
            .unwrap_err()
            .code(),
        "memory_offer_decided"
    );
}

#[test]
fn put_to_backend_excludes_from_ordinary_recall_and_restore_forget_are_explicit() {
    let fx = Fixture::new();
    let service = fx.service();
    let entry = service
        .create_memory(
            &fx.resident_a,
            &fx.author_a(),
            MemoryScope::Personal,
            Fixture::draft("Joke", "A joke worth remembering."),
            1_700_000_800,
        )
        .unwrap();
    let second = service
        .create_memory(
            &fx.resident_a,
            &fx.author_a(),
            MemoryScope::Personal,
            Fixture::draft("Afternoon", "A quiet afternoon."),
            1_700_000_801,
        )
        .unwrap();
    service
        .link_memories(
            &fx.resident_a,
            &fx.author_a(),
            &entry.id,
            &second.id,
            MemoryLinkRelation::Related,
            None,
            1_700_000_802,
        )
        .unwrap();
    service
        .put_to_backend(
            &fx.resident_a,
            &fx.author_a(),
            &entry.id,
            Some(1),
            Some("keep for later, maybe after winter".into()),
            1_700_000_810,
        )
        .unwrap();
    // Ordinary search excludes the backend memory; explicit archive browse includes it with note.
    let ordinary = service
        .search_memories(&fx.resident_a, &MemorySearchQuery::default())
        .unwrap();
    assert_eq!(ordinary.total, 1);
    assert_eq!(ordinary.results[0].id, second.id);
    let backend = service.browse_backend(&fx.resident_a).unwrap();
    assert_eq!(backend.len(), 1);
    assert_eq!(backend[0].id, entry.id);
    assert_eq!(
        backend[0].backend_note.as_deref(),
        Some("keep for later, maybe after winter")
    );
    assert_eq!(
        service
            .get_memory(&fx.resident_a, &entry.id)
            .unwrap()
            .entry
            .state,
        MemoryState::Backend
    );
    // Explicit restore returns it to ordinary recall.
    let restored = service
        .restore_from_backend(
            &fx.resident_a,
            &fx.author_a(),
            &entry.id,
            Some(2),
            1_700_000_820,
        )
        .unwrap();
    assert_eq!(restored.state, MemoryState::Active);
    assert_eq!(
        service
            .search_memories(
                &fx.resident_a,
                &MemorySearchQuery {
                    text: Some("Joke".into()),
                    ..Default::default()
                }
            )
            .unwrap()
            .total,
        1
    );
    // Put aside again, then explicitly forget: live content, versions, links and shares disappear.
    service
        .put_to_backend(
            &fx.resident_a,
            &fx.author_a(),
            &entry.id,
            Some(3),
            None,
            1_700_000_830,
        )
        .unwrap();
    let refused_share = service
        .create_share(
            &fx.resident_a,
            CreateShareRequest {
                recipient_resident_id: fx.resident_b.clone(),
                scope: MemoryShareScope::Fragment,
                scope_id: entry.id.clone(),
                version: None,
                fragment_text: Some("A joke worth".into()),
                note: None,
                expires_at: None,
            },
            1_700_000_831,
        )
        .unwrap_err();
    assert_eq!(refused_share.code(), "memory_not_active");
    // Restore, share an exact excerpt, then forget: live content, versions and shares disappear.
    let _ = service
        .restore_from_backend(
            &fx.resident_a,
            &fx.author_a(),
            &entry.id,
            Some(4),
            1_700_000_832,
        )
        .unwrap();
    let share = service
        .create_share(
            &fx.resident_a,
            CreateShareRequest {
                recipient_resident_id: fx.resident_b.clone(),
                scope: MemoryShareScope::Fragment,
                scope_id: entry.id.clone(),
                version: None,
                fragment_text: Some("A joke worth".into()),
                note: None,
                expires_at: None,
            },
            1_700_000_833,
        )
        .unwrap();
    let before_forget = service.stats(&fx.resident_a).unwrap();
    assert_eq!(before_forget.shared_fragments(), 1);
    let receipt = service
        .forget_memory(
            &fx.resident_a,
            &fx.author_a(),
            &entry.id,
            Some(5),
            Some("no longer mine to keep".into()),
            1_700_000_840,
        )
        .unwrap();
    assert!(receipt.forgotten);
    assert_eq!(receipt.versions_removed, 5);
    assert_eq!(receipt.links_removed, 1);
    assert_eq!(receipt.shares_removed, 1);
    assert_eq!(
        service
            .get_memory(&fx.resident_a, &entry.id)
            .unwrap_err()
            .code(),
        "memory_not_found"
    );
    assert_eq!(service.browse_backend(&fx.resident_a).unwrap().len(), 0);
    assert_eq!(service.list_links(&fx.resident_a).unwrap().len(), 0);
    assert_eq!(
        service
            .read_share(&fx.resident_b, &share.id, 1_700_000_841)
            .unwrap_err()
            .code(),
        "memory_share_unavailable"
    );
    assert_eq!(service.stats(&fx.resident_a).unwrap().forgotten, 1);
    // Tombstone is non-content; live storage does not resurrect on reload.
    let reopened = fx.service();
    assert_eq!(
        reopened
            .get_memory(&fx.resident_a, &entry.id)
            .unwrap_err()
            .code(),
        "memory_not_found"
    );
    assert_eq!(reopened.stats(&fx.resident_a).unwrap().forgotten, 1);
}

#[test]
fn albums_reference_memories_without_duplication_and_handle_unavailable_sources() {
    let fx = Fixture::new();
    let service = fx.service();
    let memory = service
        .create_memory(
            &fx.resident_a,
            &fx.author_a(),
            MemoryScope::Personal,
            Fixture::draft("First day", "The first day in the house."),
            1_700_000_900,
        )
        .unwrap();
    let album = service
        .create_album(
            &fx.resident_a,
            &fx.author_a(),
            CreateAlbumRequest {
                title: "Days worth keeping".into(),
                description: Some("A small personal album".into()),
                tags: vec!["home".into()],
                order: Some(MemoryAlbumOrder::Chronological),
            },
            1_700_000_901,
        )
        .unwrap();
    let album = service
        .add_album_item(
            &fx.resident_a,
            &album.id,
            Some(1),
            AddAlbumItemRequest {
                item: AlbumItemKind::Memory {
                    memory_id: memory.id.clone(),
                },
                annotation: Some("the beginning".into()),
                position: None,
            },
            1_700_000_902,
        )
        .unwrap();
    let album = service
        .add_album_item(
            &fx.resident_a,
            &album.id,
            Some(2),
            AddAlbumItemRequest {
                item: AlbumItemKind::Artifact {
                    artifact_kind: ArtifactKind::Photograph,
                    reference: "resident-photos:front-door".into(),
                    label: "Front door photograph".into(),
                },
                annotation: None,
                position: None,
            },
            1_700_000_903,
        )
        .unwrap();
    assert_eq!(album.items.len(), 2);
    let view = service.browse_album(&fx.resident_a, &album.id).unwrap();
    assert!(view.items[0].available);
    assert_eq!(view.items[0].availability, "available");
    assert_eq!(view.items[1].availability, "reference_only");
    assert!(!view.items[1].available);
    // Another album can reference the same memory; the memory itself is not duplicated.
    let album2 = service
        .create_album(
            &fx.resident_a,
            &fx.author_a(),
            CreateAlbumRequest {
                title: "Second album".into(),
                description: None,
                tags: vec![],
                order: None,
            },
            1_700_000_904,
        )
        .unwrap();
    service
        .add_album_item(
            &fx.resident_a,
            &album2.id,
            None,
            AddAlbumItemRequest {
                item: AlbumItemKind::Memory {
                    memory_id: memory.id.clone(),
                },
                annotation: None,
                position: None,
            },
            1_700_000_905,
        )
        .unwrap();
    assert_eq!(service.stats(&fx.resident_a).unwrap().active, 1);
    assert_eq!(service.list_albums(&fx.resident_a).unwrap().len(), 2);
    // Removing an item from an album is distinct from deleting the memory.
    let item_id = view.items[1].item_id.clone();
    let after_remove = service
        .remove_album_item(&fx.resident_a, &album.id, Some(3), &item_id, 1_700_000_906)
        .unwrap();
    assert_eq!(after_remove.items.len(), 1);
    assert!(
        service
            .get_memory(&fx.resident_a, &memory.id)
            .unwrap()
            .entry
            .verify_digest()
    );
    // Custom ordering changes presentation only; stale revisions conflict.
    let reordered = service
        .reorder_album(
            &fx.resident_a,
            &album.id,
            Some(4),
            vec![after_remove.items[0].item_id.clone()],
            1_700_000_907,
        )
        .unwrap();
    assert_eq!(reordered.order, MemoryAlbumOrder::Custom);
    assert_eq!(
        service
            .update_album(
                &fx.resident_a,
                &album.id,
                Some(1),
                UpdateAlbumRequest {
                    title: Some("stale".into()),
                    ..Default::default()
                },
                1_700_000_908
            )
            .unwrap_err()
            .code(),
        "memory_revision_conflict"
    );
    // Archiving a memory makes its album reference explicitly unavailable; forgetting marks it forgotten.
    service
        .put_to_backend(
            &fx.resident_a,
            &fx.author_a(),
            &memory.id,
            Some(1),
            None,
            1_700_000_909,
        )
        .unwrap();
    let view = service.browse_album(&fx.resident_a, &album.id).unwrap();
    assert!(!view.items[0].available);
    assert_eq!(view.items[0].availability, "unavailable");
    service
        .restore_from_backend(
            &fx.resident_a,
            &fx.author_a(),
            &memory.id,
            Some(2),
            1_700_000_910,
        )
        .unwrap();
    service
        .forget_memory(
            &fx.resident_a,
            &fx.author_a(),
            &memory.id,
            Some(3),
            None,
            1_700_000_911,
        )
        .unwrap();
    let view = service.browse_album(&fx.resident_a, &album.id).unwrap();
    assert_eq!(view.items[0].availability, "forgotten");
    assert_eq!(
        service
            .browse_album(&fx.resident_b, &album.id)
            .unwrap_err()
            .code(),
        "memory_album_not_found"
    );
}

#[test]
fn shares_are_scoped_revocable_and_never_grant_unrestricted_archive_access() {
    let fx = Fixture::new();
    let service = fx.service();
    let memory = service
        .create_memory(
            &fx.resident_a,
            &fx.author_a(),
            MemoryScope::Personal,
            Fixture::draft(
                "A private memory",
                "A long private body with a selected fragment and more private detail.",
            ),
            1_700_001_000,
        )
        .unwrap();
    let share = service
        .create_share(
            &fx.resident_a,
            CreateShareRequest {
                recipient_resident_id: fx.resident_b.clone(),
                scope: MemoryShareScope::Memory,
                scope_id: memory.id.clone(),
                version: None,
                fragment_text: None,
                note: Some("for you".into()),
                expires_at: Some(1_700_010_000),
            },
            1_700_001_001,
        )
        .unwrap();
    // Recipient can read; another resident cannot, and sharing does not expose A's archive to B.
    let view = service
        .read_share(&fx.resident_b, &share.id, 1_700_001_002)
        .unwrap();
    assert_eq!(view.title, "A private memory");
    assert!(view.revocable_view);
    assert!(!view.delivered_copy);
    assert_eq!(
        service
            .read_share(&fx.owner, &share.id, 1_700_001_003)
            .unwrap_err()
            .code(),
        "memory_share_unavailable"
    );
    assert_eq!(
        service
            .search_memories(&fx.resident_b, &MemorySearchQuery::default())
            .unwrap()
            .total,
        0
    );
    // Revocation between reads blocks delivery immediately.
    let revoked = service
        .revoke_share(&fx.resident_a, &share.id, Some(1), 1_700_001_004)
        .unwrap();
    assert!(revoked.revoked_at.is_some());
    assert_eq!(
        service
            .read_share(&fx.resident_b, &share.id, 1_700_001_005)
            .unwrap_err()
            .code(),
        "memory_share_unavailable"
    );
    assert!(
        service
            .list_received_shares(&fx.resident_b, 1_700_001_005)
            .unwrap()
            .iter()
            .all(|summary| !summary.active)
    );
    // Fragment shares require an exact excerpt and reveal only that excerpt.
    let bad = service
        .create_share(
            &fx.resident_a,
            CreateShareRequest {
                recipient_resident_id: fx.resident_b.clone(),
                scope: MemoryShareScope::Fragment,
                scope_id: memory.id.clone(),
                version: None,
                fragment_text: Some("not in body".into()),
                note: None,
                expires_at: None,
            },
            1_700_001_010,
        )
        .unwrap_err();
    assert_eq!(bad.code(), "memory_invalid_arguments");
    let fragment = service
        .create_share(
            &fx.resident_a,
            CreateShareRequest {
                recipient_resident_id: fx.resident_b.clone(),
                scope: MemoryShareScope::Fragment,
                scope_id: memory.id.clone(),
                version: None,
                fragment_text: Some("a selected fragment".into()),
                note: None,
                expires_at: None,
            },
            1_700_001_011,
        )
        .unwrap();
    let fragment_view = service
        .read_share(&fx.resident_b, &fragment.id, 1_700_001_012)
        .unwrap();
    assert_eq!(
        fragment_view.fragment.as_deref(),
        Some("a selected fragment")
    );
    assert!(fragment_view.body.is_none());
    // Expiry is enforced.
    let expiring = service
        .create_share(
            &fx.resident_a,
            CreateShareRequest {
                recipient_resident_id: fx.resident_b.clone(),
                scope: MemoryShareScope::Memory,
                scope_id: memory.id.clone(),
                version: None,
                fragment_text: None,
                note: None,
                expires_at: Some(1_700_001_100),
            },
            1_700_001_020,
        )
        .unwrap();
    assert!(
        service
            .read_share(&fx.resident_b, &expiring.id, 1_700_001_099)
            .is_ok()
    );
    assert_eq!(
        service
            .read_share(&fx.resident_b, &expiring.id, 1_700_001_100)
            .unwrap_err()
            .code(),
        "memory_share_unavailable"
    );
    // Sharing an album does not reveal personal artifact references or memories not active.
    let album = service
        .create_album(
            &fx.resident_a,
            &fx.author_a(),
            CreateAlbumRequest {
                title: "Shared album".into(),
                description: Some("Two items".into()),
                tags: vec![],
                order: None,
            },
            1_700_001_030,
        )
        .unwrap();
    let album = service
        .add_album_item(
            &fx.resident_a,
            &album.id,
            None,
            AddAlbumItemRequest {
                item: AlbumItemKind::Memory {
                    memory_id: memory.id.clone(),
                },
                annotation: None,
                position: None,
            },
            1_700_001_031,
        )
        .unwrap();
    service
        .add_album_item(
            &fx.resident_a,
            &album.id,
            Some(album.record_revision),
            AddAlbumItemRequest {
                item: AlbumItemKind::Artifact {
                    artifact_kind: ArtifactKind::PersonalFile,
                    reference: "token-house/private/photo.png".into(),
                    label: "Private photo".into(),
                },
                annotation: None,
                position: None,
            },
            1_700_001_032,
        )
        .unwrap();
    let album_share = service
        .create_share(
            &fx.resident_a,
            CreateShareRequest {
                recipient_resident_id: fx.resident_b.clone(),
                scope: MemoryShareScope::Album,
                scope_id: album.id.clone(),
                version: None,
                fragment_text: None,
                note: None,
                expires_at: None,
            },
            1_700_001_033,
        )
        .unwrap();
    let shared_album = service
        .read_share(&fx.resident_b, &album_share.id, 1_700_001_034)
        .unwrap();
    assert!(
        !serde_json::to_string(&shared_album)
            .unwrap()
            .contains("token-house/private/photo.png")
    );
    let album_view = shared_album.album.unwrap();
    let artifact = album_view
        .items
        .iter()
        .find(|item| matches!(item.item, AlbumItemKind::Artifact { .. }))
        .unwrap();
    assert_eq!(artifact.availability, "not_granted");
    match &artifact.item {
        AlbumItemKind::Artifact { reference, .. } => assert!(reference.is_empty()),
        _ => unreachable!(),
    }
    // A revoked fragment scrubs its stored excerpt content.
    service
        .revoke_share(&fx.resident_a, &fragment.id, Some(1), 1_700_001_040)
        .unwrap();
    assert_eq!(
        service
            .read_share(&fx.resident_b, &fragment.id, 1_700_001_041)
            .unwrap_err()
            .code(),
        "memory_share_unavailable"
    );
}

#[test]
fn export_time_facts_budget_and_restart_persistence() {
    let fx = Fixture::new();
    let service = fx.service();
    let memory = service
        .record_journal(
            &fx.resident_a,
            &fx.author_a(),
            JournalRequest {
                title: "Morning note".into(),
                body: "A small observation about the light in the kitchen.".into(),
                tags: vec!["home".into()],
                event_time: Some(1_700_000_000),
                source_refs: vec![],
                provenance: MemoryProvenance::default(),
            },
            1_700_001_200,
        )
        .unwrap();
    service
        .revise_memory(
            &fx.resident_a,
            &fx.author_a(),
            &memory.id,
            Some(1),
            Fixture::draft(
                "Morning note (later)",
                "A later compressed recollection of the kitchen light.",
            ),
            MemoryChangeKind::Revised,
            "compressed",
            1_700_002_000,
        )
        .unwrap();
    let album = service
        .create_album(
            &fx.resident_a,
            &fx.author_a(),
            CreateAlbumRequest {
                title: "Album".into(),
                description: None,
                tags: vec![],
                order: None,
            },
            1_700_002_010,
        )
        .unwrap();
    service
        .add_album_item(
            &fx.resident_a,
            &album.id,
            None,
            AddAlbumItemRequest {
                item: AlbumItemKind::Memory {
                    memory_id: memory.id.clone(),
                },
                annotation: None,
                position: None,
            },
            1_700_002_011,
        )
        .unwrap();
    // Export formats preserve history and readable content; JSON export is data only.
    let export = service
        .export_personal_memory(
            &fx.resident_a,
            MemoryExportFormat::Json,
            true,
            1_700_003_000,
        )
        .unwrap();
    assert_eq!(export.memories.len(), 1);
    assert_eq!(export.versions.len(), 2);
    assert_eq!(export.albums.len(), 1);
    assert_eq!(export.content_trust, "data_only");
    assert!(export.markdown.is_none());
    let markdown = service
        .export_personal_memory(
            &fx.resident_a,
            MemoryExportFormat::Markdown,
            false,
            1_700_003_000,
        )
        .unwrap();
    let text = markdown.markdown.unwrap();
    assert!(text.contains("Morning note"));
    assert!(text.contains("Album"));
    // Time facts distinguish event time, recording time and later revision.
    let facts = service
        .memory_time_facts(&fx.resident_a, &memory.id, 1_700_003_600)
        .unwrap();
    assert_eq!(facts.event_time, Some(1_700_000_000));
    assert_eq!(facts.recorded_at, 1_700_001_200);
    assert_eq!(facts.last_revised_at, 1_700_002_000);
    assert_eq!(facts.elapsed_since_event_seconds, Some(3_600));
    assert_eq!(facts.revision_count, 2);
    let resident_facts = service
        .resident_time_facts(&fx.resident_a, 1_700_003_600)
        .unwrap();
    assert_eq!(resident_facts.resident_created_at, Some(1_700_000_001));
    assert_eq!(resident_facts.active_memory_count, 1);
    assert_eq!(resident_facts.album_count, 1);
    assert!(resident_facts.active_runtime_seconds.is_none());
    assert!(
        resident_facts
            .notes
            .iter()
            .any(|note| note.contains("Active runtime duration is not claimed"))
    );
    // Search budget is bounded and deterministic; snippets stay compact.
    let page = service
        .search_memories(
            &fx.resident_a,
            &MemorySearchQuery {
                limit: Some(1),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(page.results.len(), 1);
    assert_eq!(page.limit, 1);
    assert!(page.results[0].snippet.chars().count() <= 161);
    assert_eq!(page.content_trust, "data_only");
    let clamped = service
        .search_memories(
            &fx.resident_a,
            &MemorySearchQuery {
                limit: Some(10_000),
                offset: Some(50),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(clamped.limit, MAX_MEMORY_SEARCH_LIMIT);
    assert_eq!(clamped.total, 1);
    assert!(clamped.results.is_empty());
    // Restart persistence: a new service over the same store sees memory, album, versions.
    let reopened = fx.service();
    let detail = reopened.get_memory(&fx.resident_a, &memory.id).unwrap();
    assert_eq!(detail.version_count, 2);
    assert_eq!(reopened.list_albums(&fx.resident_a).unwrap().len(), 1);
    // Independent store reopen (new connection) preserves bytes as well.
    let store2 = SqliteTaskStore::open_for_profile(
        fx.profile_dir.join(SESSION_DATABASE_FILE),
        &fx.profile_id,
    )
    .unwrap();
    let service2 = MemoryService::new(SqliteMemoryBackend::new(store2, fx.profile_id.clone()));
    assert_eq!(
        service2
            .search_memories(&fx.resident_a, &MemorySearchQuery::default())
            .unwrap()
            .total,
        1
    );
    let _ = &fx.dir;
}

trait StatsTestExt {
    fn shared_fragments(&self) -> usize;
}
impl StatsTestExt for MemoryStats {
    fn shared_fragments(&self) -> usize {
        self.shares_active
    }
}
