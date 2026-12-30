use super::*;
use crate::external_sessions::{ExternalClientClaim, ExternalSessionRequest, ExternalTaskType};
use crate::mailbox::{CreateMailboxRequest, MailboxOwnerKind, MailboxService};
use std::sync::{Arc, Barrier};
use tempfile::TempDir;

struct Fixture {
    dir: TempDir,
    profile_id: String,
    store: SqliteTaskStore,
    external: ExternalSessionService,
    service: ResidenceService,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let profile_id = "residence-fixture-profile".to_string();
        let store = SqliteTaskStore::open_for_profile(
            dir.path().join(crate::session_store::SESSION_DATABASE_FILE),
            &profile_id,
        )
        .unwrap();
        let external = ExternalSessionService::new(
            store.clone(),
            dir.path().join("task-evidence"),
            profile_id.clone(),
        )
        .with_observer(true);
        let service =
            ResidenceService::with_boot_id(store.clone(), external.clone(), dir.path(), "boot-one");
        Self {
            dir,
            profile_id,
            store,
            external,
            service,
        }
    }

    fn service_with_boot(&self, boot: &str) -> ResidenceService {
        let store = SqliteTaskStore::open_for_profile(
            self.dir
                .path()
                .join(crate::session_store::SESSION_DATABASE_FILE),
            &self.profile_id,
        )
        .unwrap();
        let external = ExternalSessionService::new(
            store.clone(),
            self.dir.path().join("task-evidence"),
            self.profile_id.clone(),
        )
        .with_observer(true);
        ResidenceService::with_boot_id(store, external, self.dir.path(), boot)
    }

    fn restart(&self) -> ResidenceService {
        self.service_with_boot("boot-two")
    }

    fn second_handle(&self) -> ResidenceService {
        self.service_with_boot("boot-one")
    }

    fn mailbox_service(&self) -> MailboxService {
        MailboxService::new(self.store.clone(), self.external.clone())
    }

    fn resident(&self, kind: ResidentKind, owner_id: &str, display_name: &str) -> ResidentRecord {
        self.service
            .create_resident(
                CreateResidentRequest {
                    owner_kind: kind,
                    owner_id: owner_id.into(),
                    display_name: display_name.into(),
                    room_name: None,
                    storage_quota_bytes: None,
                    create_default_folders: true,
                },
                1_700_000_000,
            )
            .unwrap()
    }

    fn session(
        &self,
        suffix: &str,
        logical_agent_id: &str,
        model: &str,
        permissions: &[AgentToolPermission],
    ) -> ExternalSessionCredentials {
        let client_id = format!("residence-client-{suffix}");
        let response = self
            .external
            .request_session(
                ExternalSessionRequest {
                    client: ExternalClientClaim {
                        client_id: client_id.clone(),
                        client_instance_id: format!("{client_id}-instance-1"),
                        display_name: format!("Residence fixture {suffix}"),
                        transport: "stdio_mcp".into(),
                        logical_agent_id: logical_agent_id.into(),
                        serving_provider_id: Some("fixture-provider".into()),
                        serving_model_id: Some(model.into()),
                    },
                    requested_permissions: permissions.to_vec(),
                    requested_task_types: ExternalTaskType::ALL.to_vec(),
                    requested_duration_seconds: Some(86_400),
                    project_ref: None,
                    workspace_ref: None,
                    requested_task_ids: Vec::new(),
                    note: Some("residence fixture".into()),
                },
                1_700_000_000,
            )
            .unwrap();
        let credentials = ExternalSessionCredentials {
            session_id: response["session_id"].as_str().unwrap().to_string(),
            client_id: client_id.clone(),
            client_instance_id: format!("{client_id}-instance-1"),
            client_secret: response["client_secret"].as_str().unwrap().to_string(),
        };
        self.external
            .approve_session(&credentials.session_id, "owner", None, 1_700_000_001)
            .unwrap();
        credentials
    }

    fn resident_session(
        &self,
        suffix: &str,
        logical_agent_id: &str,
        model: &str,
    ) -> ExternalSessionCredentials {
        self.session(
            suffix,
            logical_agent_id,
            model,
            &[
                AgentToolPermission::ExternalResidenceInspect,
                AgentToolPermission::ExternalResidenceRoom,
                AgentToolPermission::ExternalResidenceHousehold,
                AgentToolPermission::ExternalResidenceStorage,
            ],
        )
    }

    fn root(&self, resident_id: &str) -> PathBuf {
        resident_root_path(self.dir.path(), resident_id)
    }
}

fn png_bytes(width: u32, height: u32) -> Vec<u8> {
    let image = image::RgbaImage::from_pixel(width, height, image::Rgba([120, 80, 200, 255]));
    let mut cursor = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image)
        .write_to(&mut cursor, image::ImageFormat::Png)
        .unwrap();
    cursor.into_inner()
}

fn write_image(fixture: &Fixture, resident_id: &str, path: &str) {
    use base64::Engine as _;
    let encoded = base64::engine::general_purpose::STANDARD.encode(png_bytes(4, 4));
    fixture
        .service
        .storage_write_encoded(
            resident_id,
            path,
            &encoded,
            StorageContentEncoding::Base64,
            1_700_000_010,
        )
        .unwrap();
}

fn count_rows(store: &SqliteTaskStore, table: &str) -> i64 {
    store
        .database()
        .read(|connection| {
            connection
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .map_err(crate::session_store::map_sql_error)
        })
        .unwrap()
}

fn household_json(service: &ResidenceService, viewer: Option<&str>, now: i64) -> String {
    serde_json::to_string(&service.household_view(viewer, now).unwrap()).unwrap()
}

const NOW: i64 = 1_700_000_100;

#[test]
fn resident_identity_is_durable_across_restarts_and_model_changes() {
    let fixture = Fixture::new();
    let human = fixture.resident(ResidentKind::Human, "owner", "Slávek");
    let alpha = fixture.resident(ResidentKind::Agent, "agent.alpha", "Alpha");
    let beta = fixture.resident(ResidentKind::Agent, "agent.beta", "Beta");
    assert_eq!(human.owner_kind, ResidentKind::Human);
    assert_eq!(alpha.owner_kind, ResidentKind::Agent);
    assert_ne!(alpha.resident_id, beta.resident_id);
    assert!(alpha.resident_id.starts_with("res:"));

    // The same logical agent reconnects with a different session and a different model: it keeps
    // the same durable resident identity and room.
    let alpha_old = fixture.resident_session("alpha-old", "agent.alpha", "model-a");
    let alpha_new = fixture.resident_session("alpha-new", "agent.alpha", "model-b");
    let own_old = fixture.service.session_own_view(&alpha_old, NOW).unwrap();
    let own_new = fixture.service.session_own_view(&alpha_new, NOW).unwrap();
    assert_eq!(own_old.resident.resident_id, alpha.resident_id);
    assert_eq!(own_new.resident.resident_id, alpha.resident_id);
    assert_eq!(own_new.resident.record_revision, 1);

    // The same model serving a different logical agent is a different resident.
    let beta_session = fixture.resident_session("beta", "agent.beta", "model-b");
    let beta_own = fixture
        .service
        .session_own_view(&beta_session, NOW)
        .unwrap();
    assert_eq!(beta_own.resident.resident_id, beta.resident_id);
    assert_ne!(beta_own.resident.resident_id, own_old.resident.resident_id);

    // A shared display name never merges residents.
    let alpha_twin = fixture.resident(ResidentKind::Agent, "agent.twin", "Alpha");
    assert_ne!(alpha_twin.resident_id, alpha.resident_id);
    assert_eq!(alpha_twin.display_name, alpha.display_name);

    // Updates made through one session/model are visible to a fresh session/model after restart.
    fixture
        .service
        .session_update_room(
            &alpha_old,
            RoomUpdateRequest {
                room_name: Some("Quiet study".into()),
                description: Some("A room with a window".into()),
                avatar_text: Some("A".into()),
                expected_revision: None,
            },
            NOW,
        )
        .unwrap();
    let restarted = fixture.restart();
    let own_after_restart = restarted.session_own_view(&alpha_new, NOW + 5).unwrap();
    assert_eq!(own_after_restart.resident.resident_id, alpha.resident_id);
    assert_eq!(own_after_restart.room.room_name, "Quiet study");
    assert_eq!(own_after_restart.resident.display_name, "Alpha");
    // Creating a resident or opening a room never touches work records or mailboxes.
    assert_eq!(count_rows(&fixture.store, "durable_tasks"), 0);
    assert_eq!(count_rows(&fixture.store, "agent_conversations"), 0);
    assert!(!own_after_restart.automatic_inference);
    assert!(!own_after_restart.personal_files_in_model_context);
}

#[test]
fn residents_can_be_disabled_and_reactivated_without_losing_personal_data() {
    let fixture = Fixture::new();
    let alpha = fixture.resident(ResidentKind::Agent, "agent.alpha", "Alpha");
    let session = fixture.resident_session("alpha", "agent.alpha", "model-a");
    fixture
        .service
        .session_update_room(
            &session,
            RoomUpdateRequest {
                room_name: Some("Room".into()),
                description: Some("Kept through disable".into()),
                avatar_text: Some("A".into()),
                expected_revision: None,
            },
            NOW,
        )
        .unwrap();
    fixture
        .service
        .storage_write_text(
            &alpha.resident_id,
            "Personal/important.txt",
            "a seemingly insignificant but important note",
            NOW,
        )
        .unwrap();

    let disabled = fixture
        .service
        .set_resident_state(&alpha.resident_id, ResidentState::Disabled, NOW + 1)
        .unwrap();
    assert_eq!(disabled.state, ResidentState::Disabled);
    // Personal files and room data survive disabling.
    assert!(
        fixture
            .root(&alpha.resident_id)
            .join("Personal")
            .join("important.txt")
            .exists()
    );
    assert_eq!(
        fixture.service.room(&alpha.resident_id).unwrap().room_name,
        "Room"
    );
    // A disabled resident is absent from the corridor and cannot act through a session.
    let household = fixture.service.household_view(None, NOW + 2).unwrap();
    assert!(
        household
            .residents
            .iter()
            .all(|door| door.resident_id != alpha.resident_id)
    );
    let denied = fixture
        .service
        .session_own_view(&session, NOW + 2)
        .unwrap_err();
    assert_eq!(denied.code(), "resident_disabled");

    // Reactivation restores the same resident, room and files.
    fixture
        .service
        .set_resident_state(&alpha.resident_id, ResidentState::Active, NOW + 3)
        .unwrap();
    let own = fixture.service.session_own_view(&session, NOW + 3).unwrap();
    assert_eq!(own.room.room_name, "Room");
    let read = fixture
        .service
        .session_storage_read(&session, "Personal/important.txt", NOW + 3)
        .unwrap();
    assert_eq!(
        read["content"],
        "a seemingly insignificant but important note"
    );
    let events = fixture
        .service
        .audit_events(&alpha.resident_id, 20)
        .unwrap();
    assert!(
        events
            .iter()
            .any(|event| event.action == "resident:disable")
    );
    assert!(events.iter().any(|event| event.action == "resident:enable"));
}

#[test]
fn removal_is_explicit_separately_confirmed_and_preserves_the_mailbox() {
    let fixture = Fixture::new();
    let human = fixture.resident(ResidentKind::Human, "owner", "Slávek");
    let mailbox = fixture
        .mailbox_service()
        .create_mailbox(
            CreateMailboxRequest {
                owner_kind: MailboxOwnerKind::Human,
                owner_id: "owner".into(),
                display_name: "Slávek".into(),
                local_part: None,
                aliases: Vec::new(),
                capacity_bytes: None,
            },
            1_700_000_000,
        )
        .unwrap();
    fixture
        .service
        .storage_write_text(&human.resident_id, "Documents/letter.txt", "keep me", NOW)
        .unwrap();
    assert!(fixture.root(&human.resident_id).exists());

    let refused = fixture
        .service
        .remove_resident(&human.resident_id, false, true, NOW + 1)
        .unwrap_err();
    assert_eq!(refused.code(), "confirmation_required");
    let refused_files = fixture
        .service
        .remove_resident(&human.resident_id, true, false, NOW + 1)
        .unwrap_err();
    assert_eq!(refused_files.code(), "personal_files_confirmation_required");
    // Still intact after refused removals.
    assert!(fixture.service.resident(&human.resident_id).is_ok());
    assert!(fixture.service.room(&human.resident_id).is_ok());

    let receipt = fixture
        .service
        .remove_resident(&human.resident_id, true, true, NOW + 2)
        .unwrap();
    assert!(receipt.removed_record);
    assert!(receipt.removed_personal_files);
    assert!(receipt.mailbox_preserved);
    assert!(receipt.work_records_preserved);
    assert!(receipt.personal_storage_bytes_freed >= 7);
    assert!(!receipt.consequences.is_empty());
    assert!(fixture.service.resident(&human.resident_id).is_err());
    assert!(!fixture.root(&human.resident_id).exists());
    // The 2E.9 mailbox identity and correspondence remain fully preserved.
    let preserved = fixture
        .mailbox_service()
        .mailbox_for_owner(MailboxOwnerKind::Human, "owner")
        .unwrap()
        .expect("mailbox must be preserved");
    assert_eq!(preserved.mailbox_id, mailbox.mailbox_id);
    let events = fixture
        .service
        .audit_events(&human.resident_id, 10)
        .unwrap();
    assert!(events.iter().any(|event| event.action == "resident:remove"));
}

#[test]
fn room_customization_is_isolated_and_shared_information_is_limited() {
    let fixture = Fixture::new();
    let alpha = fixture.resident(ResidentKind::Agent, "agent.alpha", "Alpha");
    let beta = fixture.resident(ResidentKind::Agent, "agent.beta", "Beta");
    let alpha_session = fixture.resident_session("alpha", "agent.alpha", "model-a");
    let beta_session = fixture.resident_session("beta", "agent.beta", "model-a");

    let mut preferences = BTreeMap::new();
    preferences.insert("lighting".into(), "warm".into());
    preferences.insert("shelf".into(), "poetry".into());
    let updated = fixture
        .service
        .session_update_room(
            &alpha_session,
            RoomUpdateRequest {
                room_name: Some("The margin".into()),
                description: Some("Two chairs and a pencil".into()),
                avatar_text: Some("✎".into()),
                expected_revision: None,
            },
            NOW,
        )
        .unwrap();
    assert_eq!(updated.record_revision, 2);
    let updated = fixture
        .service
        .session_set_preferences(&alpha_session, preferences.clone(), Some(2), NOW + 1)
        .unwrap();
    assert_eq!(updated.record_revision, 3);
    assert_eq!(updated.preferences, preferences);

    // Beta's own room is untouched; a session can only ever modify its own residency.
    let beta_own = fixture
        .service
        .session_update_room(
            &beta_session,
            RoomUpdateRequest {
                room_name: Some("Beta's room".into()),
                description: None,
                avatar_text: None,
                expected_revision: None,
            },
            NOW + 2,
        )
        .unwrap();
    assert_eq!(beta_own.resident_id, beta.resident_id);
    let alpha_room = fixture.service.room(&alpha.resident_id).unwrap();
    assert_eq!(alpha_room.room_name, "The margin");
    assert_eq!(alpha_room.preferences, preferences);

    // The corridor exposes presentation only: no preferences, storage, mailbox or private items.
    let corridor = fixture
        .service
        .household_view(Some(&beta.resident_id), NOW + 3)
        .unwrap();
    let as_beta = serde_json::to_string(&corridor.residents).unwrap();
    assert!(as_beta.contains("The margin"));
    assert!(!as_beta.contains("lighting"));
    assert!(!as_beta.contains("warm"));
    for hidden in ["preferences", "mailbox_id", "used_bytes", "owner_id"] {
        assert!(
            !as_beta.contains(hidden),
            "corridor leaked {hidden}: {as_beta}"
        );
    }
    let door = fixture
        .service
        .view_resident_door(Some(&beta.resident_id), &alpha.resident_id, NOW + 3)
        .unwrap();
    assert!(!door.is_you);
    assert_eq!(door.room_name, "The margin");
    // Administrative access is distinct and recorded under the owner identity.
    fixture
        .service
        .record_owner_access(&alpha.resident_id, "show", NOW + 4)
        .unwrap();
    let events = fixture
        .service
        .audit_events(&alpha.resident_id, 20)
        .unwrap();
    assert!(
        events
            .iter()
            .any(|event| event.action == "owner:show" && event.actor_id == "owner")
    );
    assert!(
        events
            .iter()
            .any(|event| event.action == "room:update" && event.actor_kind == "external_agent")
    );
}

#[test]
fn door_states_transition_without_creating_penalties_or_permissions() {
    let fixture = Fixture::new();
    let alpha = fixture.resident(ResidentKind::Agent, "agent.alpha", "Alpha");
    let beta = fixture.resident(ResidentKind::Agent, "agent.beta", "Beta");
    let gamma = fixture.resident(ResidentKind::Agent, "agent.gamma", "Gamma");
    let alpha_session = fixture.resident_session("alpha", "agent.alpha", "m");
    let beta_limited = fixture.session(
        "beta-limited",
        "agent.beta",
        "m",
        &[AgentToolPermission::ExternalResidenceHousehold],
    );
    let beta_full = fixture.resident_session("beta-full", "agent.beta", "m");

    assert_eq!(
        fixture.service.room(&alpha.resident_id).unwrap().door.state,
        DoorState::Closed
    );

    // Closed by default: nobody is invited.
    let view = fixture
        .service
        .view_resident_door(Some(&beta.resident_id), &alpha.resident_id, NOW)
        .unwrap();
    assert_eq!(view.door_state, DoorState::Closed);
    assert!(!view.door_open_to_you);

    // Selected requires a resident and only non-selected states reject a selected list.
    let missing = fixture
        .service
        .session_set_door(
            &alpha_session,
            DoorSettings {
                state: DoorState::OpenToSelected,
                selected_resident_ids: Vec::new(),
            },
            None,
            NOW,
        )
        .unwrap_err();
    assert_eq!(missing.code(), "selected_residents_required");
    let not_allowed = fixture
        .service
        .session_set_door(
            &alpha_session,
            DoorSettings {
                state: DoorState::OpenToHousehold,
                selected_resident_ids: vec![beta.resident_id.clone()],
            },
            None,
            NOW,
        )
        .unwrap_err();
    assert_eq!(not_allowed.code(), "selected_residents_not_allowed");
    let unknown = fixture
        .service
        .session_set_door(
            &alpha_session,
            DoorSettings {
                state: DoorState::OpenToSelected,
                selected_resident_ids: vec!["res:0123456789abcdef".into()],
            },
            None,
            NOW,
        )
        .unwrap_err();
    assert_eq!(unknown.code(), "resident_not_found");

    fixture
        .service
        .session_set_door(
            &alpha_session,
            DoorSettings {
                state: DoorState::InvitationsWelcome,
                selected_resident_ids: Vec::new(),
            },
            None,
            NOW + 1,
        )
        .unwrap();
    let household = fixture.service.household_view(None, NOW + 1).unwrap();
    let alpha_door = household
        .residents
        .iter()
        .find(|door| door.resident_id == alpha.resident_id)
        .unwrap();
    assert_eq!(alpha_door.door_state, DoorState::InvitationsWelcome);
    assert!(alpha_door.door_open_to_you);

    // Open to selected: only the selected resident is told the door is open to them.
    fixture
        .service
        .session_set_door(
            &alpha_session,
            DoorSettings {
                state: DoorState::OpenToSelected,
                selected_resident_ids: vec![beta.resident_id.clone()],
            },
            None,
            NOW + 2,
        )
        .unwrap();
    let beta_view = fixture
        .service
        .view_resident_door(Some(&beta.resident_id), &alpha.resident_id, NOW + 2)
        .unwrap();
    assert_eq!(beta_view.door_state, DoorState::OpenToSelected);
    assert!(beta_view.door_open_to_you);
    let gamma_view = fixture
        .service
        .view_resident_door(Some(&gamma.resident_id), &alpha.resident_id, NOW + 2)
        .unwrap();
    assert_eq!(gamma_view.door_state, DoorState::OpenToSelected);
    assert!(!gamma_view.door_open_to_you);
    // The selected list itself is not serialized into the corridor.
    let gamma_household = fixture
        .service
        .household_view(Some(&gamma.resident_id), NOW + 2)
        .unwrap();
    let alpha_door_view = gamma_household
        .residents
        .iter()
        .find(|door| door.resident_id == alpha.resident_id)
        .unwrap();
    let alpha_door_text = serde_json::to_string(alpha_door_view).unwrap();
    assert!(
        !alpha_door_text.contains(&beta.resident_id),
        "selected list leaked"
    );

    // Open to the household: every active household resident is welcome.
    fixture
        .service
        .session_set_door(
            &alpha_session,
            DoorSettings {
                state: DoorState::OpenToHousehold,
                selected_resident_ids: Vec::new(),
            },
            None,
            NOW + 3,
        )
        .unwrap();
    for viewer in [
        Some(beta.resident_id.as_str()),
        Some(gamma.resident_id.as_str()),
        None,
    ] {
        let view = fixture
            .service
            .view_resident_door(viewer, &alpha.resident_id, NOW + 3)
            .unwrap();
        assert!(view.door_open_to_you);
    }

    // Opening the door never grants filesystem, mailbox, task or tool permissions.
    let permissions_before = fixture
        .external
        .authenticate_active_identity(&beta_limited, NOW + 3)
        .unwrap()
        .permissions;
    assert!(
        fixture
            .service
            .session_household_view(&beta_limited, NOW + 3)
            .unwrap()
            .residents
            .iter()
            .find(|door| door.resident_id == alpha.resident_id)
            .unwrap()
            .door_open_to_you
    );
    for denied in [
        fixture
            .service
            .session_set_door(
                &beta_limited,
                DoorSettings {
                    state: DoorState::Closed,
                    selected_resident_ids: Vec::new(),
                },
                None,
                NOW + 3,
            )
            .map(|_| ()),
        fixture
            .service
            .session_storage_list(&beta_limited, None, NOW + 3)
            .map(|_| ()),
        fixture
            .service
            .session_own_view(&beta_limited, NOW + 3)
            .map(|_| ()),
    ] {
        let error = denied.unwrap_err();
        assert_eq!(error.code(), "permission_required");
    }
    let permissions_after = fixture
        .external
        .authenticate_active_identity(&beta_limited, NOW + 3)
        .unwrap()
        .permissions;
    assert_eq!(permissions_before, permissions_after);

    // Closing the door is a plain state change: no penalty, counter, notification or task.
    let before_close = fixture
        .service
        .session_set_door(
            &alpha_session,
            DoorSettings {
                state: DoorState::Closed,
                selected_resident_ids: Vec::new(),
            },
            None,
            NOW + 4,
        )
        .unwrap();
    assert_eq!(before_close.door.state, DoorState::Closed);
    assert!(before_close.door.selected_resident_ids.is_empty());
    let closed_json =
        serde_json::to_string(&fixture.service.room(&alpha.resident_id).unwrap()).unwrap();
    for forbidden in [
        "penalty",
        "penalties",
        "notification_penalty",
        "last_seen",
        "streak",
    ] {
        assert!(
            !closed_json.contains(forbidden),
            "closed door contains {forbidden}"
        );
    }
    assert_eq!(count_rows(&fixture.store, "durable_tasks"), 0);
    assert_eq!(count_rows(&fixture.store, "agent_conversations"), 0);
    // Beta's full session can still manage only its own door.
    fixture
        .service
        .session_set_door(
            &beta_full,
            DoorSettings {
                state: DoorState::OpenToHousehold,
                selected_resident_ids: Vec::new(),
            },
            None,
            NOW + 5,
        )
        .unwrap();
    assert_eq!(
        fixture.service.room(&beta.resident_id).unwrap().door.state,
        DoorState::OpenToHousehold
    );
}

#[test]
fn window_is_voluntary_audience_scoped_expirable_and_conservatively_restored() {
    let fixture = Fixture::new();
    let alpha = fixture.resident(ResidentKind::Agent, "agent.alpha", "Alpha");
    let beta = fixture.resident(ResidentKind::Agent, "agent.beta", "Beta");
    let gamma = fixture.resident(ResidentKind::Agent, "agent.gamma", "Gamma");
    let alpha_session = fixture.resident_session("alpha", "agent.alpha", "m");

    // Default closed.
    let own = fixture
        .service
        .session_own_view(&alpha_session, NOW)
        .unwrap();
    assert_eq!(own.room.window.audience, WindowAudience::Closed);
    assert!(!own.window_effective_open);
    assert_eq!(own.window_effective_reason, "closed");
    assert!(
        fixture
            .service
            .view_resident_door(Some(&beta.resident_id), &alpha.resident_id, NOW)
            .unwrap()
            .window
            .is_none()
    );

    // Selected disclosure with a note and expiry.
    let expires = NOW + 100;
    fixture
        .service
        .session_set_window(
            &alpha_session,
            WindowUpdate {
                audience: WindowAudience::Selected,
                selected_resident_ids: vec![beta.resident_id.clone()],
                note: Some("Reading by the window".into()),
                expires_at: Some(expires),
                durability: WindowDurability::Durable,
                expected_revision: None,
            },
            NOW,
        )
        .unwrap();
    let beta_view = fixture
        .service
        .view_resident_door(Some(&beta.resident_id), &alpha.resident_id, NOW + 1)
        .unwrap();
    assert_eq!(
        beta_view.window.as_ref().unwrap().note.as_deref(),
        Some("Reading by the window")
    );
    assert_eq!(beta_view.window.as_ref().unwrap().expires_at, Some(expires));
    let gamma_view = fixture
        .service
        .view_resident_door(Some(&gamma.resident_id), &alpha.resident_id, NOW + 1)
        .unwrap();
    assert!(gamma_view.window.is_none());
    let gamma_corridor = household_json(&fixture.service, Some(&gamma.resident_id), NOW + 1);
    assert!(!gamma_corridor.contains("Reading by the window"));
    // Expiration takes effect on every access path.
    assert!(
        fixture
            .service
            .view_resident_door(Some(&beta.resident_id), &alpha.resident_id, expires)
            .unwrap()
            .window
            .is_none()
    );
    let expired_own = fixture
        .service
        .own_view(&alpha.resident_id, expires)
        .unwrap();
    assert!(!expired_own.window_effective_open);
    assert_eq!(expired_own.window_effective_reason, "expired");
    let expired_corridor = household_json(&fixture.service, Some(&beta.resident_id), expires);
    assert!(!expired_corridor.contains("Reading by the window"));

    // Invalid expiry in the past is refused.
    let past = fixture
        .service
        .session_set_window(
            &alpha_session,
            WindowUpdate {
                audience: WindowAudience::Household,
                selected_resident_ids: Vec::new(),
                note: None,
                expires_at: Some(NOW - 1),
                durability: WindowDurability::Durable,
                expected_revision: None,
            },
            NOW,
        )
        .unwrap_err();
    assert_eq!(past.code(), "invalid_expiry");

    // Revocation is immediate on every path.
    let rev = fixture
        .service
        .room(&alpha.resident_id)
        .unwrap()
        .record_revision;
    fixture
        .service
        .session_set_window(
            &alpha_session,
            WindowUpdate {
                audience: WindowAudience::Closed,
                selected_resident_ids: Vec::new(),
                note: None,
                expires_at: None,
                durability: WindowDurability::Transient,
                expected_revision: Some(rev),
            },
            NOW + 2,
        )
        .unwrap();
    assert!(
        fixture
            .service
            .view_resident_door(Some(&beta.resident_id), &alpha.resident_id, NOW + 2)
            .unwrap()
            .window
            .is_none()
    );

    // Transient disclosure ends with the service boot; a restart conservatively restores closed.
    fixture
        .service
        .session_set_window(
            &alpha_session,
            WindowUpdate {
                audience: WindowAudience::Household,
                selected_resident_ids: Vec::new(),
                note: Some("Only this session".into()),
                expires_at: None,
                durability: WindowDurability::Transient,
                expected_revision: None,
            },
            NOW + 3,
        )
        .unwrap();
    assert!(
        fixture
            .service
            .view_resident_door(Some(&beta.resident_id), &alpha.resident_id, NOW + 3)
            .unwrap()
            .window
            .is_some()
    );
    let restarted = fixture.restart();
    assert!(
        restarted
            .view_resident_door(Some(&beta.resident_id), &alpha.resident_id, NOW + 4)
            .unwrap()
            .window
            .is_none()
    );
    let restarted_own = restarted.own_view(&alpha.resident_id, NOW + 4).unwrap();
    assert!(!restarted_own.window_effective_open);
    assert_eq!(
        restarted_own.window_effective_reason,
        "transient_session_ended"
    );

    // A durable preference survives the restart.
    let alpha_restarted_session = fixture.resident_session("alpha-r", "agent.alpha", "m-2");
    restarted
        .session_set_window(
            &alpha_restarted_session,
            WindowUpdate {
                audience: WindowAudience::Household,
                selected_resident_ids: Vec::new(),
                note: Some("Kept after restart".into()),
                expires_at: None,
                durability: WindowDurability::Durable,
                expected_revision: None,
            },
            NOW + 5,
        )
        .unwrap();
    let restarted_again = fixture.service_with_boot("boot-three");
    assert_eq!(
        restarted_again
            .view_resident_door(Some(&gamma.resident_id), &alpha.resident_id, NOW + 6)
            .unwrap()
            .window
            .unwrap()
            .note
            .as_deref(),
        Some("Kept after restart")
    );
}

#[test]
fn door_signs_support_text_and_bounded_two_dimensional_images() {
    let fixture = Fixture::new();
    let alpha = fixture.resident(ResidentKind::Agent, "agent.alpha", "Alpha");
    let beta = fixture.resident(ResidentKind::Agent, "agent.beta", "Beta");
    let gamma = fixture.resident(ResidentKind::Agent, "agent.gamma", "Gamma");
    let session = fixture.resident_session("alpha", "agent.alpha", "m");

    write_image(&fixture, &alpha.resident_id, "Pictures/handbag.png");
    write_image(&fixture, &alpha.resident_id, "Pictures/handbag-2.png");

    // Private by default: a sign stays in the resident's own room until explicitly shared.
    let room = fixture
        .service
        .session_set_sign(
            &session,
            SetSignRequest {
                text: Some("Do not disturb — reading".into()),
                images: vec!["Pictures/handbag.png".into()],
                text_color: Some("#112233".into()),
                background_color: Some("#FFFFFF".into()),
                alignment: Some(SignAlignment::Left),
                visibility: SignVisibility::Private,
                selected_resident_ids: Vec::new(),
                expires_at: None,
                expected_revision: None,
            },
            NOW,
        )
        .unwrap();
    let sign = room.sign.as_ref().unwrap();
    assert_eq!(sign.text.as_deref(), Some("Do not disturb — reading"));
    assert_eq!(sign.images.len(), 1);
    assert_eq!(sign.images[0].mime_type, "image/png");
    assert_eq!(sign.images[0].width, 4);
    assert_eq!(sign.dimensions, 2);
    assert_eq!(sign.alignment, SignAlignment::Left);
    assert_eq!(sign.text_color, "#112233");
    assert_eq!(sign.background_color, "#ffffff");

    let own = fixture
        .service
        .own_view(&alpha.resident_id, NOW + 1)
        .unwrap();
    assert!(own.room.sign.is_some());
    assert!(!own.sign_expired);
    assert!(
        fixture
            .service
            .view_resident_door(Some(&beta.resident_id), &alpha.resident_id, NOW + 1)
            .unwrap()
            .sign
            .is_none()
    );
    assert!(
        fixture
            .service
            .view_resident_door(None, &alpha.resident_id, NOW + 1)
            .unwrap()
            .sign
            .is_none()
    );
    assert!(
        fixture
            .service
            .view_resident_door(Some(&alpha.resident_id), &alpha.resident_id, NOW + 1)
            .unwrap()
            .sign
            .is_some()
    );

    // Edit to a household-visible composition with as many 2D handbags as limits permit.
    let room = fixture
        .service
        .session_set_sign(
            &session,
            SetSignRequest {
                text: Some("Welcome".into()),
                images: vec![
                    "Pictures/handbag.png".into(),
                    "Pictures/handbag-2.png".into(),
                ],
                text_color: None,
                background_color: None,
                alignment: Some(SignAlignment::Center),
                visibility: SignVisibility::Household,
                selected_resident_ids: Vec::new(),
                expires_at: Some(NOW + 500),
                expected_revision: None,
            },
            NOW + 2,
        )
        .unwrap();
    let sign = room.sign.as_ref().unwrap();
    assert_eq!(sign.images.len(), 2);
    assert_eq!(sign.visibility, SignVisibility::Household);
    // The previous copied image file was removed; the new copies stay inside signs/.
    let signs_dir = fixture.root(&alpha.resident_id).join(SIGNS_DIR);
    let sign_files: Vec<String> = fs::read_dir(&signs_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(sign_files.len(), 2);
    for image in &sign.images {
        assert!(safe_sign_file_name(&image.file_name));
        let path = fixture
            .service
            .sign_image_path(&alpha.resident_id, &image.file_name)
            .unwrap();
        assert!(path.starts_with(fixture.root(&alpha.resident_id).canonicalize().unwrap()));
        // Source image in personal storage remains untouched.
    }
    assert!(
        fixture
            .root(&alpha.resident_id)
            .join("Pictures/handbag.png")
            .exists()
    );

    let beta_view = fixture
        .service
        .view_resident_door(Some(&beta.resident_id), &alpha.resident_id, NOW + 3)
        .unwrap();
    let sign = beta_view.sign.as_ref().unwrap();
    assert_eq!(sign.text.as_deref(), Some("Welcome"));
    assert_eq!(sign.images.len(), 2);
    assert_eq!(sign.dimensions, 2);
    assert_eq!(
        sign.images[0].relative_path,
        format!("{SIGNS_DIR}/{}", sign.images[0].file_name)
    );
    let gamma_json = household_json(&fixture.service, Some(&gamma.resident_id), NOW + 3);
    assert!(gamma_json.contains("Welcome"));

    // Selected visibility is scoped to the named colleague.
    fixture
        .service
        .session_set_sign(
            &session,
            SetSignRequest {
                text: Some("For Beta".into()),
                images: Vec::new(),
                text_color: None,
                background_color: None,
                alignment: None,
                visibility: SignVisibility::Selected,
                selected_resident_ids: vec![beta.resident_id.clone()],
                expires_at: None,
                expected_revision: None,
            },
            NOW + 4,
        )
        .unwrap();
    assert!(
        fixture
            .service
            .view_resident_door(Some(&beta.resident_id), &alpha.resident_id, NOW + 5)
            .unwrap()
            .sign
            .is_some()
    );
    assert!(
        fixture
            .service
            .view_resident_door(Some(&gamma.resident_id), &alpha.resident_id, NOW + 5)
            .unwrap()
            .sign
            .is_none()
    );
    let gamma_json = household_json(&fixture.service, Some(&gamma.resident_id), NOW + 5);
    assert!(!gamma_json.contains("For Beta"));

    // Expiry hides the sign from the corridor.
    fixture
        .service
        .session_set_sign(
            &session,
            SetSignRequest {
                text: Some("Brief".into()),
                images: Vec::new(),
                text_color: None,
                background_color: None,
                alignment: None,
                visibility: SignVisibility::Household,
                selected_resident_ids: Vec::new(),
                expires_at: Some(NOW + 20),
                expected_revision: None,
            },
            NOW + 6,
        )
        .unwrap();
    assert!(
        fixture
            .service
            .view_resident_door(Some(&beta.resident_id), &alpha.resident_id, NOW + 10)
            .unwrap()
            .sign
            .is_some()
    );
    assert!(
        fixture
            .service
            .view_resident_door(Some(&beta.resident_id), &alpha.resident_id, NOW + 20)
            .unwrap()
            .sign
            .is_none()
    );
    let own = fixture
        .service
        .own_view(&alpha.resident_id, NOW + 20)
        .unwrap();
    assert!(own.room.sign.is_some(), "the resident keeps their own sign");
    assert!(own.sign_expired);

    // Removal removes the sign completely and cleans its copied files.
    let room = fixture
        .service
        .session_clear_sign(&session, None, NOW + 21)
        .unwrap();
    assert!(room.sign.is_none());
    let remaining = fs::read_dir(&signs_dir)
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert_eq!(remaining, 0);
    // Absence communicates nothing: no placeholder, notification or activity entry.
    let empty_view = fixture
        .service
        .view_resident_door(Some(&beta.resident_id), &alpha.resident_id, NOW + 22)
        .unwrap();
    assert!(empty_view.sign.is_none());
    let empty_json = serde_json::to_string(&empty_view).unwrap();
    assert!(!empty_json.contains("no sign"));
    assert_eq!(count_rows(&fixture.store, "durable_tasks"), 0);
}

#[test]
fn invalid_oversized_and_unsupported_sign_images_are_refused() {
    let fixture = Fixture::new();
    let alpha = fixture.resident(ResidentKind::Agent, "agent.alpha", "Alpha");
    let session = fixture.resident_session("alpha", "agent.alpha", "m");
    let root = fixture.root(&alpha.resident_id);

    // A non-image file inside personal storage.
    fixture
        .service
        .storage_write_text(
            &alpha.resident_id,
            "Pictures/fake.png",
            "definitely not a png",
            NOW,
        )
        .unwrap();
    let fake = fixture
        .service
        .session_set_sign(
            &session,
            SetSignRequest {
                text: Some("Text survives".into()),
                images: vec!["Pictures/fake.png".into()],
                ..Default::default()
            },
            NOW,
        )
        .unwrap_err();
    assert!(
        matches!(fake.code(), "sign_image_unsupported" | "sign_image_invalid"),
        "unexpected code: {}",
        fake.code()
    );

    // SVG and other executable/vector content is never accepted.
    fixture
        .service
        .storage_write_text(
            &alpha.resident_id,
            "Pictures/sign.svg",
            "<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>",
            NOW,
        )
        .unwrap();
    let svg = fixture
        .service
        .session_set_sign(
            &session,
            SetSignRequest {
                text: None,
                images: vec!["Pictures/sign.svg".into()],
                ..Default::default()
            },
            NOW,
        )
        .unwrap_err();
    assert_eq!(svg.code(), "sign_image_unsupported");

    // An oversized file (above the per-image byte cap) written directly into personal storage.
    fs::write(
        root.join("Pictures/huge.png"),
        vec![0u8; MAX_SIGN_IMAGE_FILE_BYTES as usize + 1],
    )
    .unwrap();
    let huge = fixture
        .service
        .session_set_sign(
            &session,
            SetSignRequest {
                text: None,
                images: vec!["Pictures/huge.png".into()],
                ..Default::default()
            },
            NOW,
        )
        .unwrap_err();
    assert_eq!(huge.code(), "sign_image_too_large");

    // A valid PNG whose dimensions exceed the bounded 2D budget.
    fs::write(
        root.join("Pictures/wide.png"),
        png_bytes(MAX_SIGN_IMAGE_DIMENSION + 1, 1),
    )
    .unwrap();
    let wide = fixture
        .service
        .session_set_sign(
            &session,
            SetSignRequest {
                text: None,
                images: vec!["Pictures/wide.png".into()],
                ..Default::default()
            },
            NOW,
        )
        .unwrap_err();
    assert_eq!(wide.code(), "sign_image_too_many_pixels");

    // A sign cannot be empty; clearing is a separate explicit action.
    let empty = fixture
        .service
        .session_set_sign(&session, SetSignRequest::default(), NOW)
        .unwrap_err();
    assert_eq!(empty.code(), "empty_sign");

    // Path traversal or escaping the personal namespace for an image is refused.
    let escape = fixture
        .service
        .session_set_sign(
            &session,
            SetSignRequest {
                text: None,
                images: vec!["../outside.png".into()],
                ..Default::default()
            },
            NOW,
        )
        .unwrap_err();
    assert_eq!(escape.code(), "storage_path_invalid");

    // No sign was created by any failed attempt.
    assert!(
        fixture
            .service
            .room(&alpha.resident_id)
            .unwrap()
            .sign
            .is_none()
    );
    // Too many images is refused too.
    let images: Vec<String> = (0..=MAX_SIGN_IMAGES)
        .map(|_| "Pictures/fake.png".to_string())
        .collect();
    let too_many = fixture
        .service
        .session_set_sign(
            &session,
            SetSignRequest {
                text: Some("Many".into()),
                images,
                ..Default::default()
            },
            NOW,
        )
        .unwrap_err();
    assert_eq!(too_many.code(), "too_many_sign_images");
}

#[test]
fn personal_storage_is_private_bounded_and_never_silently_cleaned() {
    let fixture = Fixture::new();
    let alpha = fixture.resident(ResidentKind::Agent, "agent.alpha", "Alpha");
    let beta = fixture.resident(ResidentKind::Agent, "agent.beta", "Beta");
    let alpha_session = fixture.resident_session("alpha", "agent.alpha", "m");
    let beta_session = fixture.resident_session("beta", "agent.beta", "m");

    // Sensible default folders exist and are optional defaults, not restrictions.
    let listing = fixture
        .service
        .session_storage_list(&alpha_session, None, NOW)
        .unwrap();
    for folder in DEFAULT_PERSONAL_FOLDERS {
        assert!(
            listing
                .entries
                .iter()
                .any(|entry| entry.name == folder && entry.kind == "directory"),
            "missing default folder {folder}"
        );
    }
    let receipt = fixture
        .service
        .session_storage_write(
            &alpha_session,
            "Projects/notes/draft.txt",
            "private draft that is never automatically model context",
            StorageContentEncoding::Utf8,
            NOW,
        )
        .unwrap();
    assert_eq!(receipt.path, "Projects/notes/draft.txt");
    assert!(!receipt.overwritten);
    fixture
        .service
        .session_storage_mkdir(&alpha_session, "Projects/empty", NOW + 1)
        .unwrap();
    let folder = fixture
        .service
        .session_storage_list(&alpha_session, Some("Projects"), NOW + 2)
        .unwrap();
    assert!(folder.entries.iter().any(|entry| entry.name == "notes"));
    let read = fixture
        .service
        .session_storage_read(&alpha_session, "Projects/notes/draft.txt", NOW + 2)
        .unwrap();
    assert_eq!(
        read["content"],
        "private draft that is never automatically model context"
    );
    assert_eq!(read["enters_model_context_automatically"], false);

    // Another resident's session only ever sees its own storage namespace.
    let beta_listing = fixture
        .service
        .session_storage_list(&beta_session, None, NOW + 3)
        .unwrap();
    assert!(
        beta_listing
            .entries
            .iter()
            .all(|entry| entry.name != "Projects" || entry.kind == "directory")
    );
    assert!(
        fixture
            .service
            .session_storage_read(&beta_session, "Projects/notes/draft.txt", NOW + 3)
            .unwrap_err()
            .code()
            == "storage_not_found"
    );
    // The household view never includes personal file names or contents.
    let corridor = household_json(&fixture.service, Some(&beta.resident_id), NOW + 3);
    assert!(!corridor.contains("draft.txt"));
    assert!(!corridor.contains("private draft"));
    // Personal storage is not part of the temporary agent workspace copies.
    assert!(!fixture.dir.path().join("agent-workspaces").exists());

    // Explicit deletion only; without confirmation nothing is removed.
    let refused = fixture
        .service
        .session_storage_delete(&alpha_session, "Projects/notes/draft.txt", false, NOW + 4)
        .unwrap_err();
    assert_eq!(refused.code(), "confirmation_required");
    assert!(
        fixture
            .root(&alpha.resident_id)
            .join("Projects/notes/draft.txt")
            .exists()
    );
    let deleted = fixture
        .service
        .session_storage_delete(&alpha_session, "Projects/notes/draft.txt", true, NOW + 5)
        .unwrap();
    assert_eq!(deleted.kind, "file");
    assert!(deleted.freed_bytes > 0);
    assert!(!deleted.silent_deletion);
    assert!(
        !fixture
            .root(&alpha.resident_id)
            .join("Projects/notes/draft.txt")
            .exists()
    );
    // Deleting the root itself is refused.
    assert_eq!(
        fixture
            .service
            .session_storage_delete(&alpha_session, "", true, NOW + 6)
            .unwrap_err()
            .code(),
        "storage_path_invalid"
    );

    // Disabling or inspecting a resident never silently removes or deduplicates files.
    fixture
        .service
        .storage_write_text(&alpha.resident_id, "Personal/kept.txt", "keep", NOW + 7)
        .unwrap();
    fixture
        .service
        .set_resident_state(&alpha.resident_id, ResidentState::Disabled, NOW + 8)
        .unwrap();
    assert!(
        fixture
            .root(&alpha.resident_id)
            .join("Personal/kept.txt")
            .exists()
    );
    let status = fixture.service.storage_status(&alpha.resident_id).unwrap();
    assert!(!status.silent_cleanup);
    assert!(status.used_bytes >= 4);
    assert!(status.remaining_quota_bytes <= status.quota_bytes);
}

#[test]
fn personal_storage_path_traversal_and_symlinks_are_refused() {
    let fixture = Fixture::new();
    let alpha = fixture.resident(ResidentKind::Agent, "agent.alpha", "Alpha");
    let session = fixture.resident_session("alpha", "agent.alpha", "m");
    let root = fixture.root(&alpha.resident_id);

    for bad in [
        "../escape.txt",
        "Documents/../../escape.txt",
        "/absolute.txt",
        "C:/windows/evil.txt",
        "Documents\\..\\escape.txt",
        "bad:stream.txt",
        "CON.txt",
        "trailing. ",
    ] {
        let error = fixture
            .service
            .session_storage_write(&session, bad, "nope", StorageContentEncoding::Utf8, NOW)
            .unwrap_err();
        assert_eq!(
            error.code(),
            "storage_path_invalid",
            "path {bad} gave {error}"
        );
    }
    assert!(!fixture.dir.path().join("escape.txt").exists());
    assert!(
        !fixture
            .root(&alpha.resident_id)
            .parent()
            .unwrap()
            .join("escape.txt")
            .exists()
    );

    // A symlink inside personal storage pointing outside is never followed or managed.
    let outside = fixture.dir.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret.txt"), "outside secret").unwrap();
    let link = root.join("escape-link");
    let created = {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, &link).is_ok()
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_dir(&outside, &link).is_ok()
        }
    };
    if created {
        let write = fixture
            .service
            .session_storage_write(
                &session,
                "escape-link/evil.txt",
                "nope",
                StorageContentEncoding::Utf8,
                NOW,
            )
            .unwrap_err();
        assert_eq!(write.code(), "storage_symlink_not_allowed");
        assert!(!outside.join("evil.txt").exists());
        let read = fixture
            .service
            .session_storage_read(&session, "escape-link/secret.txt", NOW)
            .unwrap_err();
        assert_eq!(read.code(), "storage_symlink_not_allowed");
        let listing = fixture
            .service
            .session_storage_list(&session, None, NOW)
            .unwrap();
        assert!(
            listing
                .entries
                .iter()
                .all(|entry| entry.name != "escape-link")
        );
        let delete = fixture
            .service
            .session_storage_delete(&session, "escape-link", true, NOW)
            .unwrap_err();
        assert_eq!(delete.code(), "storage_symlink_not_allowed");
        assert!(outside.join("secret.txt").exists());
    } else {
        eprintln!("symlink creation unavailable on this host; traversal checks still ran");
    }
}

#[test]
fn quota_and_write_bounds_preserve_existing_files() {
    let fixture = Fixture::new();
    let resident = fixture
        .service
        .create_resident(
            CreateResidentRequest {
                owner_kind: ResidentKind::Agent,
                owner_id: "agent.quota".into(),
                display_name: "Quota".into(),
                room_name: None,
                storage_quota_bytes: Some(MIN_STORAGE_QUOTA_BYTES),
                create_default_folders: false,
            },
            1_700_000_000,
        )
        .unwrap();
    fixture
        .service
        .storage_write_text(
            &resident.resident_id,
            "Personal/first.txt",
            &"a".repeat(800),
            NOW,
        )
        .unwrap();
    let exceeded = fixture
        .service
        .storage_write_text(
            &resident.resident_id,
            "Personal/second.txt",
            &"b".repeat(500),
            NOW + 1,
        )
        .unwrap_err();
    assert_eq!(exceeded.code(), "storage_quota_exceeded");
    assert!(
        !fixture
            .root(&resident.resident_id)
            .join("Personal/second.txt")
            .exists()
    );
    assert_eq!(
        fs::read_to_string(
            fixture
                .root(&resident.resident_id)
                .join("Personal/first.txt")
        )
        .unwrap()
        .len(),
        800
    );
    // Overwriting with a smaller file within quota succeeds; overwriting beyond quota fails.
    fixture
        .service
        .storage_write_text(
            &resident.resident_id,
            "Personal/first.txt",
            &"c".repeat(600),
            NOW + 2,
        )
        .unwrap();
    assert_eq!(
        fs::read_to_string(
            fixture
                .root(&resident.resident_id)
                .join("Personal/first.txt")
        )
        .unwrap()
        .len(),
        600
    );
    // Bounded single write/read limits.
    let too_large = fixture
        .service
        .storage_write_text(
            &resident.resident_id,
            "Personal/big.txt",
            &"x".repeat(MAX_PERSONAL_WRITE_BYTES + 1),
            NOW + 3,
        )
        .unwrap_err();
    assert_eq!(too_large.code(), "storage_too_large");
    let status = fixture
        .service
        .storage_status(&resident.resident_id)
        .unwrap();
    assert_eq!(status.quota_bytes, MIN_STORAGE_QUOTA_BYTES);
    assert_eq!(status.used_bytes, 600);
}

#[test]
fn concurrent_updates_detect_stale_state_and_duplicate_creation_races() {
    let fixture = Fixture::new();
    let alpha = fixture.resident(ResidentKind::Agent, "agent.alpha", "Alpha");
    let handle_a = fixture.service.clone();
    let handle_b = fixture.second_handle();

    let base = handle_a.room(&alpha.resident_id).unwrap().record_revision;
    handle_a
        .update_room(
            &alpha.resident_id,
            RoomUpdateRequest {
                room_name: Some("A wins".into()),
                description: None,
                avatar_text: None,
                expected_revision: Some(base),
            },
            NOW,
        )
        .unwrap();
    let stale = handle_b
        .update_room(
            &alpha.resident_id,
            RoomUpdateRequest {
                room_name: Some("B stale".into()),
                description: None,
                avatar_text: None,
                expected_revision: Some(base),
            },
            NOW + 1,
        )
        .unwrap_err();
    assert_eq!(stale.code(), "transition_conflict");
    let reloaded = handle_b.room(&alpha.resident_id).unwrap();
    assert_eq!(reloaded.room_name, "A wins");
    handle_b
        .update_room(
            &alpha.resident_id,
            RoomUpdateRequest {
                room_name: Some("B after reload".into()),
                description: None,
                avatar_text: None,
                expected_revision: Some(reloaded.record_revision),
            },
            NOW + 2,
        )
        .unwrap();
    assert_eq!(
        handle_a.room(&alpha.resident_id).unwrap().room_name,
        "B after reload"
    );

    // Two handles updating the same room concurrently both commit serialized revisions.
    let barrier = Arc::new(Barrier::new(2));
    let mut threads = Vec::new();
    for (index, handle) in [handle_a.clone(), handle_b.clone()].into_iter().enumerate() {
        let barrier = barrier.clone();
        let resident_id = alpha.resident_id.clone();
        threads.push(std::thread::spawn(move || {
            barrier.wait();
            handle
                .update_room(
                    &resident_id,
                    RoomUpdateRequest {
                        room_name: Some(format!("concurrent-{index}")),
                        description: None,
                        avatar_text: None,
                        expected_revision: None,
                    },
                    NOW + 10 + index as i64,
                )
                .unwrap();
        }));
    }
    for thread in threads {
        thread.join().unwrap();
    }
    let final_room = handle_a.room(&alpha.resident_id).unwrap();
    assert_eq!(final_room.record_revision, 5);
    assert!(final_room.room_name.starts_with("concurrent-"));

    // Concurrent creation for the same owner: exactly one resident is created.
    let barrier = Arc::new(Barrier::new(2));
    let mut threads = Vec::new();
    for (index, handle) in [handle_a.clone(), handle_b.clone()].into_iter().enumerate() {
        let barrier = barrier.clone();
        threads.push(std::thread::spawn(move || {
            barrier.wait();
            handle.create_resident(
                CreateResidentRequest {
                    owner_kind: ResidentKind::Agent,
                    owner_id: "agent.race".into(),
                    display_name: format!("Race {index}"),
                    room_name: None,
                    storage_quota_bytes: None,
                    create_default_folders: true,
                },
                NOW + 20 + index as i64,
            )
        }));
    }
    let results: Vec<_> = threads
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect();
    let successes = results.iter().filter(|result| result.is_ok()).count();
    assert_eq!(successes, 1, "results: {results:?}");
    let failure = results
        .iter()
        .find_map(|result| result.as_ref().err())
        .unwrap();
    assert_eq!(failure.code(), "resident_already_exists");
    let matching: Vec<_> = handle_a
        .list_residents()
        .unwrap()
        .into_iter()
        .filter(|resident| resident.owner_id == "agent.race")
        .collect();
    assert_eq!(matching.len(), 1);
}

#[test]
fn mailbox_integration_and_recovery_after_interruption() {
    let fixture = Fixture::new();
    let human = fixture.resident(ResidentKind::Human, "owner", "Slávek");
    let alpha = fixture.resident(ResidentKind::Agent, "agent.alpha", "Alpha");
    let beta = fixture.resident(ResidentKind::Agent, "agent.beta", "Beta");

    // Create mailboxes and deliver a letter while alpha has no running process or session.
    let mailboxes = fixture.mailbox_service();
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
            1_700_000_000,
        )
        .unwrap();
    mailboxes
        .create_mailbox(
            CreateMailboxRequest {
                owner_kind: MailboxOwnerKind::Agent,
                owner_id: "agent.alpha".into(),
                display_name: "Alpha".into(),
                local_part: None,
                aliases: Vec::new(),
                capacity_bytes: None,
            },
            1_700_000_000,
        )
        .unwrap();
    mailboxes
        .send_message(
            &human_mailbox.mailbox_id,
            crate::mailbox::MailboxSendRequest {
                to: vec!["agent.alpha".into()],
                subject: "Welcome home".into(),
                body: "A private letter body that the room summary must not load".into(),
                idempotency_key: "residence-mail-1".into(),
                ..Default::default()
            },
            1_700_000_002,
        )
        .unwrap();

    // The room summary reports mailbox metadata and unread count only — never the body.
    let alpha_session = fixture.resident_session("alpha", "agent.alpha", "model-local");
    let own = fixture
        .service
        .session_own_view(&alpha_session, NOW)
        .unwrap();
    assert!(own.mailbox.provisioned);
    assert_eq!(
        own.mailbox.address.as_deref(),
        Some("agent.alpha@tokenhouse.local")
    );
    assert_eq!(own.mailbox.unread_count, Some(1));
    assert_eq!(own.mailbox.total_messages, Some(1));
    assert!(!own.mailbox.body_loaded);
    let own_json = serde_json::to_string(&own).unwrap();
    assert!(!own_json.contains("private letter body"));
    // The human resident has a mailbox too; beta has none provisioned, yet its room exists.
    let human_own = fixture.service.own_view(&human.resident_id, NOW).unwrap();
    assert!(human_own.mailbox.provisioned);
    let beta_own = fixture.service.own_view(&beta.resident_id, NOW).unwrap();
    assert!(!beta_own.mailbox.provisioned);
    assert!(beta_own.storage.used_bytes == 0);

    // Persist room, door, window, sign and personal files; then simulate a process interruption.
    fixture
        .service
        .session_update_room(
            &alpha_session,
            RoomUpdateRequest {
                room_name: Some("Persistent room".into()),
                description: Some("Made before restart".into()),
                avatar_text: Some("A".into()),
                expected_revision: None,
            },
            NOW + 1,
        )
        .unwrap();
    write_image(&fixture, &alpha.resident_id, "Pictures/star.png");
    fixture
        .service
        .session_set_sign(
            &alpha_session,
            SetSignRequest {
                text: Some("Still here".into()),
                images: vec!["Pictures/star.png".into()],
                visibility: SignVisibility::Household,
                ..Default::default()
            },
            NOW + 2,
        )
        .unwrap();
    fixture
        .service
        .session_set_door(
            &alpha_session,
            DoorSettings {
                state: DoorState::OpenToHousehold,
                selected_resident_ids: Vec::new(),
            },
            None,
            NOW + 2,
        )
        .unwrap();
    fixture
        .service
        .session_set_window(
            &alpha_session,
            WindowUpdate {
                audience: WindowAudience::Household,
                selected_resident_ids: Vec::new(),
                note: Some("Back soon".into()),
                expires_at: None,
                durability: WindowDurability::Transient,
                expected_revision: None,
            },
            NOW + 2,
        )
        .unwrap();
    fixture
        .service
        .session_storage_write(
            &alpha_session,
            "Documents/keepsake.txt",
            "left on the desk",
            StorageContentEncoding::Utf8,
            NOW + 3,
        )
        .unwrap();

    drop(fixture.service.clone());
    let recover = fixture.restart();
    let recovered = recover.own_view(&alpha.resident_id, NOW + 10).unwrap();
    assert_eq!(recovered.resident.resident_id, alpha.resident_id);
    assert_eq!(recovered.room.room_name, "Persistent room");
    assert_eq!(recovered.room.door.state, DoorState::OpenToHousehold);
    assert!(recovered.room.sign.is_some());
    assert_eq!(recovered.mailbox.unread_count, Some(1));
    // Transient disclosure is conservatively closed after the interruption.
    assert!(!recovered.window_effective_open);
    assert_eq!(recovered.window_effective_reason, "transient_session_ended");
    // Personal file survived, sign image is readable, and no automatic cleanup or inference ran.
    let new_session = fixture.resident_session("alpha-after-restart", "agent.alpha", "model-other");
    let file = recover
        .session_storage_read(&new_session, "Documents/keepsake.txt", NOW + 10)
        .unwrap();
    assert_eq!(file["content"], "left on the desk");
    let sign = recover.room(&alpha.resident_id).unwrap().sign.unwrap();
    assert!(
        recover
            .sign_image_path(&alpha.resident_id, &sign.images[0].file_name)
            .is_ok()
    );
    // No task, conversation or new mailbox message was created by preserving the residence.
    assert_eq!(count_rows(&fixture.store, "durable_tasks"), 0);
    assert_eq!(count_rows(&fixture.store, "agent_conversations"), 0);
    assert_eq!(count_rows(&fixture.store, "mailbox_messages"), 1);
    // Beta can see the household-shared sign and open door, but not the private storage or letter.
    let beta_session = fixture.resident_session("beta", "agent.beta", "model-other");
    let corridor = recover
        .session_household_view(&beta_session, NOW + 10)
        .unwrap();
    let alpha_door = corridor
        .residents
        .iter()
        .find(|door| door.resident_id == alpha.resident_id)
        .unwrap();
    assert!(alpha_door.door_open_to_you);
    assert_eq!(
        alpha_door.sign.as_ref().unwrap().text.as_deref(),
        Some("Still here")
    );
    let corridor_json = serde_json::to_string(&corridor).unwrap();
    assert!(!corridor_json.contains("left on the desk"));
    assert!(!corridor_json.contains("private letter body"));
    assert!(!corridor_json.contains("Persistent room's private"));
}

#[test]
fn empty_rooms_and_residents_without_active_sessions_are_visible_without_inference() {
    let fixture = Fixture::new();
    let quiet = fixture.resident(ResidentKind::Agent, "agent.quiet", "Quiet");
    // No session was ever created for this resident; its empty room still exists in the corridor.
    let household = fixture.service.household_view(None, NOW).unwrap();
    let door = household
        .residents
        .iter()
        .find(|door| door.resident_id == quiet.resident_id)
        .unwrap();
    assert_eq!(door.display_name, "Quiet");
    assert_eq!(door.room_name, "Quiet");
    assert_eq!(door.door_state, DoorState::Closed);
    assert!(!door.door_open_to_you);
    assert!(door.sign.is_none());
    assert!(door.window.is_none());
    assert!(!household.inference_required);
    assert!(household.hidden_categories.contains(&"private_storage"));
    // A session arriving later sees the same room without any wake-up having been needed.
    let session = fixture.resident_session("quiet", "agent.quiet", "tiny-local-model");
    let own = fixture.service.session_own_view(&session, NOW + 1).unwrap();
    assert_eq!(own.resident.resident_id, quiet.resident_id);
    assert_eq!(own.room.record_revision, 1);
    assert!(own.room.sign.is_none());
    // No hidden counters, rankings or activity metrics exist in any view.
    let json = serde_json::to_string(&own).unwrap();
    for forbidden in ["rank", "score", "last_seen", "activity_count", "streak"] {
        assert!(!json.contains(forbidden), "own view contains {forbidden}");
    }
    assert_eq!(count_rows(&fixture.store, "durable_tasks"), 0);
    assert_eq!(count_rows(&fixture.store, "mailbox_messages"), 0);
}
