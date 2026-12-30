//! Native Token House residence state and actions for the desktop UI (Milestone 2E.10).
//!
//! The GUI is one more adapter over [`rc_runtime::residence::ResidenceService`]: every durable
//! change goes through the same headless API as the owner CLI and the external MCP tool. Nothing
//! here starts inference, wakes a resident, converts a letter into a task, or loads personal
//! files/mailbox bodies unless the person explicitly asks to read one.

use super::Model;
use rc_runtime::durable_tasks::SqliteTaskStore;
use rc_runtime::external_sessions::ExternalSessionService;
use rc_runtime::mailbox::{
    CreateMailboxRequest, MailboxListQuery, MailboxOwnerKind, MailboxSendRequest, MailboxService,
};
use rc_runtime::residence::{
    CreateResidentRequest, DoorSettings, DoorState, HouseholdView, OwnRoomView, PersonalListing,
    ResidenceService, ResidentKind, ResidentState, RoomUpdateRequest, SetSignRequest,
    SignAlignment, SignVisibility, StorageContentEncoding, StorageStatusView, WindowAudience,
    WindowDurability, WindowUpdate,
};
use rc_runtime::session_store::profile_identity;
use std::collections::BTreeMap;

/// UI-local state of the Token House window. View/editing state only; all durable data lives in
/// the shared profile session database and the resident's personal folder.
pub struct HomeUi {
    pub viewer: Option<String>,
    pub selected: Option<String>,
    pub household: Option<HouseholdView>,
    pub own: Option<OwnRoomView>,
    pub status: Option<String>,
    pub error: Option<(String, String)>,
    pub audit: Vec<rc_runtime::residence::ResidenceAuditEvent>,

    pub owner_name: String,
    pub room_name: String,
    pub room_description: String,
    pub avatar_text: String,
    pub preferences_text: String,
    pub door_state: DoorState,
    pub door_selected: String,
    pub window_audience: WindowAudience,
    pub window_note: String,
    pub window_expires: String,
    pub window_durable: bool,
    pub window_selected: String,
    pub sign_text: String,
    pub sign_images: String,
    pub sign_text_color: String,
    pub sign_bg_color: String,
    pub sign_alignment: SignAlignment,
    pub sign_visibility: SignVisibility,
    pub sign_selected: String,
    pub sign_expires: String,
    pub form_for: Option<String>,

    pub storage_path: String,
    pub storage_listing: Option<PersonalListing>,
    pub storage_status: Option<StorageStatusView>,
    pub storage_preview: Option<serde_json::Value>,
    pub storage_content: String,
    pub pending_delete: Option<String>,

    pub mailbox_messages: Vec<serde_json::Value>,
    pub mailbox_detail: Option<serde_json::Value>,
    pub mailbox_reply: String,
    pub mailbox_to: String,
    pub mailbox_subject: String,
    pub mailbox_body: String,
    pub mailbox_send_counter: u64,

    pub admin_kind: ResidentKind,
    pub admin_owner_id: String,
    pub admin_name: String,
    pub remove_armed: Option<String>,
    pub remove_files: bool,
    pub thumbnails: BTreeMap<String, egui::TextureHandle>,

    /// Household preservation, recovery and portability panel state (2E.11).
    pub household_status: Option<rc_runtime::household::HouseholdStatus>,
    pub household_error: Option<(String, String)>,
    pub household_storage_input: String,
    pub household_adopt_profile: bool,
    pub household_confirm: bool,
    pub household_package_input: String,
    pub household_target_storage_input: String,
    pub household_snapshot_input: String,
    pub household_verification: Option<rc_runtime::household::package::PackageVerification>,
    pub household_preview: Option<rc_runtime::household::package::RestorePreview>,
    pub household_snapshot_enabled: bool,
    pub household_snapshot_interval: String,
    pub household_snapshot_hourly: String,
    pub household_snapshot_daily: String,
    pub household_snapshot_weekly: String,
    pub household_snapshot_pre_keep: String,
    pub household_policy_loaded: bool,
    pub household_last_tick_at: Option<i64>,
}

impl Default for HomeUi {
    fn default() -> Self {
        Self {
            viewer: None,
            selected: None,
            household: None,
            own: None,
            status: None,
            error: None,
            audit: Vec::new(),
            owner_name: "Host".into(),
            room_name: String::new(),
            room_description: String::new(),
            avatar_text: String::new(),
            preferences_text: String::new(),
            door_state: DoorState::Closed,
            door_selected: String::new(),
            window_audience: WindowAudience::Closed,
            window_note: String::new(),
            window_expires: String::new(),
            window_durable: false,
            window_selected: String::new(),
            sign_text: String::new(),
            sign_images: String::new(),
            sign_text_color: "#1f2933".into(),
            sign_bg_color: "#f7f3e8".into(),
            sign_alignment: SignAlignment::Center,
            sign_visibility: SignVisibility::Private,
            sign_selected: String::new(),
            sign_expires: String::new(),
            form_for: None,
            storage_path: String::new(),
            storage_listing: None,
            storage_status: None,
            storage_preview: None,
            storage_content: String::new(),
            pending_delete: None,
            mailbox_messages: Vec::new(),
            mailbox_detail: None,
            mailbox_reply: String::new(),
            mailbox_to: String::new(),
            mailbox_subject: String::new(),
            mailbox_body: String::new(),
            mailbox_send_counter: 0,
            admin_kind: ResidentKind::Agent,
            admin_owner_id: String::new(),
            admin_name: String::new(),
            remove_armed: None,
            remove_files: false,
            thumbnails: BTreeMap::new(),
            household_status: None,
            household_error: None,
            household_storage_input: String::new(),
            household_adopt_profile: false,
            household_confirm: false,
            household_package_input: String::new(),
            household_target_storage_input: String::new(),
            household_snapshot_input: String::new(),
            household_verification: None,
            household_preview: None,
            household_snapshot_enabled: true,
            household_snapshot_interval: "3600".into(),
            household_snapshot_hourly: "2".into(),
            household_snapshot_daily: "2".into(),
            household_snapshot_weekly: "1".into(),
            household_snapshot_pre_keep: "1".into(),
            household_policy_loaded: false,
            household_last_tick_at: None,
        }
    }
}

fn split_ids(text: &str) -> Vec<String> {
    text.split(|c: char| c == ',' || c == ';' || c.is_whitespace())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .collect()
}

fn parse_expiry(text: &str) -> Result<Option<i64>, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed
        .parse::<i64>()
        .map(Some)
        .map_err(|_| "expires_at must be a unix timestamp or empty".to_string())
}

impl HomeUi {
    fn set_error(&mut self, code: &str, message: &str) {
        self.error = Some((code.to_string(), message.to_string()));
        self.status = None;
    }

    fn set_status(&mut self, message: impl Into<String>) {
        self.status = Some(message.into());
        self.error = None;
    }
}

impl Model {
    fn home_profile_parts(&self) -> Option<(SqliteTaskStore, std::path::PathBuf)> {
        let store = self.durable_task_store.clone()?;
        Some((store, self.config_dir()))
    }

    fn home_external(
        &self,
        store: &SqliteTaskStore,
        config_dir: &std::path::Path,
    ) -> ExternalSessionService {
        let profile_id = profile_identity(config_dir);
        let evidence_root = self
            .task_evidence_root
            .clone()
            .unwrap_or_else(|| config_dir.join("task-evidence"));
        ExternalSessionService::new(store.clone(), evidence_root, profile_id)
    }

    /// Lazily build the one residence service for this application run. Keeping it on the model
    /// gives transient window disclosures a stable process/boot identity: they expire only when
    /// the window is closed, revoked, expired or the application restarts.
    pub fn home_service(&mut self) -> Option<ResidenceService> {
        if let Some(service) = &self.home_residence_service {
            // A resumed hibernation or crashed peer may have invalidated our participation
            // lease; refuse further household work until explicit verified recovery.
            if let Ok(runtime) = self.household_runtime()
                && runtime.lease_is_current()
            {
                return Some(service.clone());
            }
            self.home.error = Some((
                "household_lease_lost".into(),
                "The household lease was closed or invalidated by another session. Run Verify and recover before continuing; existing data was preserved.".into(),
            ));
            return None;
        }
        #[cfg(test)]
        if let Some(service) = &self.home_residence_override {
            let service = service.clone();
            self.home_residence_service = Some(service.clone());
            return Some(service);
        }
        let (store, config_dir) = self.home_profile_parts()?;
        if let Err(error) = std::fs::create_dir_all(&config_dir) {
            self.home.error = Some((
                "profile_unavailable".into(),
                format!("Profile directory unavailable: {error}"),
            ));
            return None;
        }
        let runtime = match self.household_runtime() {
            Ok(runtime) => runtime,
            Err(error) => {
                self.home.error = Some((error.code().to_string(), error.message().to_string()));
                return None;
            }
        };
        let external = self.home_external(&store, &config_dir);
        let service = runtime.residence_service(&external);
        self.home_residence_service = Some(service.clone());
        Some(service)
    }

    fn home_mailbox_service(&self) -> Option<MailboxService> {
        let runtime = self.household_runtime().ok()?;
        let (store, config_dir) = self.home_profile_parts()?;
        let external = self.home_external(&store, &config_dir);
        Some(runtime.mailbox_service(&external))
    }

    /// Resolve (and cache) the active household runtime for this host profile. A configured
    /// portable household that is unavailable or uncleaned fails closed; it never silently falls
    /// back to profile-local data.
    pub(crate) fn household_runtime(
        &self,
    ) -> Result<rc_runtime::household::HouseholdRuntime, rc_runtime::household::HouseholdError>
    {
        {
            let guard = self
                .household_runtime_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(runtime) = guard.as_ref() {
                if runtime.lease_is_current() {
                    return Ok(runtime.clone());
                }
                return Err(rc_runtime::household::HouseholdError::new(
                    "household_lease_lost",
                    "The household lease was closed or invalidated by another session (for example after hibernation or another boot). Run Verify and recover before continuing; existing data was preserved.",
                ));
            }
        }
        let Some((store, config_dir)) = self.home_profile_parts() else {
            return Err(rc_runtime::household::HouseholdError::new(
                "household_unavailable",
                "The profile session database is unavailable.",
            ));
        };
        let runtime = rc_runtime::household::HouseholdRuntime::resolve(&config_dir, store, false)?;
        {
            let mut guard = self
                .household_runtime_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *guard = Some(runtime.clone());
        }
        Ok(runtime)
    }

    pub(crate) fn invalidate_household_runtime(&self) {
        let mut guard = self
            .household_runtime_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = None;
    }

    /// Open the Token House window. Opening is passive: no model call, no network, no wake-up.
    pub fn open_home_window(&mut self) -> super::CommandOutcome {
        if self.show_home_window {
            return super::CommandOutcome::None;
        }
        self.show_home_window = true;
        self.home_refresh();
        let text = self.t("residence.window.opened");
        self.report(text);
        super::CommandOutcome::Ok
    }

    /// Reload the corridor, own room, storage listing and mailbox metadata from durable state.
    pub fn home_refresh(&mut self) {
        let Some(service) = self.home_service() else {
            if self.home.error.is_none() {
                self.home.set_error(
                    "residence_unavailable",
                    "The profile session database is unavailable.",
                );
            }
            return;
        };
        let now = chrono::Local::now().timestamp();
        let viewer = self.home.viewer.clone();
        match service.household_view(viewer.as_deref(), now) {
            Ok(household) => {
                if self.home.viewer.is_some()
                    && household
                        .residents
                        .iter()
                        .all(|door| Some(&door.resident_id) != self.home.viewer.as_ref())
                {
                    // A viewer that was removed or disabled falls back to the generic corridor.
                    self.home.viewer = None;
                    self.home.household = service.household_view(None, now).ok();
                } else {
                    self.home.household = Some(household);
                }
            }
            Err(error) => {
                self.home.set_error(error.code(), error.message());
                return;
            }
        }
        let residents = service.list_residents().unwrap_or_default();
        let owner = residents.iter().find(|resident| {
            resident.owner_kind == ResidentKind::Human && resident.owner_id == "owner"
        });
        self.home.own =
            owner.and_then(|resident| service.own_view(&resident.resident_id, now).ok());
        if let Some(own) = self.home.own.clone() {
            let resident_id = own.resident.resident_id.clone();
            self.home.storage_status = Some(own.storage.clone());
            if self.home.form_for.as_deref() != Some(&resident_id) {
                self.home_fill_forms(&own);
            }
            self.home_refresh_storage_listing(&service);
            self.home_refresh_mailbox(service);
        } else {
            self.home.storage_listing = None;
            self.home.storage_preview = None;
            self.home.storage_status = None;
            self.home.mailbox_messages.clear();
            self.home.mailbox_detail = None;
        }
        self.household_refresh_ui(now);
    }

    fn home_fill_forms(&mut self, own: &OwnRoomView) {
        let room = &own.room;
        self.home.form_for = Some(own.resident.resident_id.clone());
        self.home.room_name = room.room_name.clone();
        self.home.room_description = room.description.clone().unwrap_or_default();
        self.home.avatar_text = room.avatar_text.clone().unwrap_or_default();
        self.home.preferences_text = room
            .preferences
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect::<Vec<_>>()
            .join("\n");
        self.home.door_state = room.door.state;
        self.home.door_selected = room.door.selected_resident_ids.join(", ");
        self.home.window_audience = room.window.audience;
        self.home.window_note = room.window.note.clone().unwrap_or_default();
        self.home.window_expires = room
            .window
            .expires_at
            .map(|value| value.to_string())
            .unwrap_or_default();
        self.home.window_durable = room.window.durability == WindowDurability::Durable;
        self.home.window_selected = room.window.selected_resident_ids.join(", ");
        if let Some(sign) = &room.sign {
            self.home.sign_text = sign.text.clone().unwrap_or_default();
            self.home.sign_images = sign
                .images
                .iter()
                .map(|image| format!("{}/{}", rc_runtime::residence::SIGNS_DIR, image.file_name))
                .collect::<Vec<_>>()
                .join(", ");
            self.home.sign_text_color = sign.text_color.clone();
            self.home.sign_bg_color = sign.background_color.clone();
            self.home.sign_alignment = sign.alignment;
            self.home.sign_visibility = sign.visibility;
            self.home.sign_selected = sign.selected_resident_ids.join(", ");
            self.home.sign_expires = sign
                .expires_at
                .map(|value| value.to_string())
                .unwrap_or_default();
        } else {
            self.home.sign_text.clear();
            self.home.sign_images.clear();
            self.home.sign_visibility = SignVisibility::Private;
            self.home.sign_selected.clear();
            self.home.sign_expires.clear();
        }
    }

    fn home_refresh_storage_listing(&mut self, service: &ResidenceService) {
        let Some(own) = &self.home.own else {
            return;
        };
        let resident_id = own.resident.resident_id.clone();
        let path = self.home.storage_path.trim().to_string();
        let now = chrono::Local::now().timestamp();
        match service.storage_list(
            &resident_id,
            if path.is_empty() { None } else { Some(&path) },
        ) {
            Ok(listing) => self.home.storage_listing = Some(listing),
            Err(error)
                if error.code() == "storage_not_found"
                    || error.code() == "storage_path_invalid" =>
            {
                self.home.storage_listing = None;
            }
            Err(error) => self.home.set_error(error.code(), error.message()),
        }
        self.home.storage_status = service.storage_status(&resident_id).ok();
        let _ = now;
    }

    fn home_refresh_mailbox(&mut self, service: ResidenceService) {
        let Some(own) = &self.home.own else {
            return;
        };
        if !own.mailbox.provisioned {
            self.home.mailbox_messages.clear();
            return;
        }
        let Some(mailbox_id) = own.mailbox.mailbox_id.clone() else {
            return;
        };
        let Some(mailbox) = self.home_mailbox_service() else {
            return;
        };
        let _ = service;
        match mailbox.list_messages(
            &mailbox_id,
            MailboxListQuery {
                limit: 20,
                ..Default::default()
            },
        ) {
            Ok(page) => self.home.mailbox_messages = page.messages,
            Err(error) => self.home.set_error(error.code(), error.message()),
        }
    }

    /// Create the owner's human resident (the "Host") if it does not exist yet, then select it.
    pub fn home_create_owner(&mut self) -> bool {
        let Some(service) = self.home_service() else {
            return false;
        };
        let display = self.home.owner_name.trim();
        if display.is_empty() {
            self.home
                .set_error("invalid_arguments", "Display name is required.");
            return false;
        }
        let now = chrono::Local::now().timestamp();
        match service.list_residents() {
            Ok(residents) => {
                let exists = residents.iter().any(|resident| {
                    resident.owner_kind == ResidentKind::Human && resident.owner_id == "owner"
                });
                if !exists
                    && let Err(error) = service.create_resident(
                        CreateResidentRequest {
                            owner_kind: ResidentKind::Human,
                            owner_id: "owner".into(),
                            display_name: display.to_string(),
                            room_name: None,
                            storage_quota_bytes: None,
                            create_default_folders: true,
                        },
                        now,
                    )
                {
                    self.home.set_error(error.code(), error.message());
                    return false;
                }
            }
            Err(error) => {
                self.home.set_error(error.code(), error.message());
                return false;
            }
        }
        self.home.set_status(self.t("residence.status.owner_ready"));
        self.home.form_for = None;
        self.home_refresh();
        true
    }

    /// Owner administration: create a resident for any stable owner pair.
    pub fn home_admin_create(&mut self) -> bool {
        let Some(service) = self.home_service() else {
            return false;
        };
        let owner_id = self.home.admin_owner_id.trim().to_string();
        let display = self.home.admin_name.trim().to_string();
        if owner_id.is_empty() || display.is_empty() {
            self.home.set_error(
                "invalid_arguments",
                "Owner id and display name are required.",
            );
            return false;
        }
        let now = chrono::Local::now().timestamp();
        match service.create_resident(
            CreateResidentRequest {
                owner_kind: self.home.admin_kind,
                owner_id,
                display_name: display,
                room_name: None,
                storage_quota_bytes: None,
                create_default_folders: true,
            },
            now,
        ) {
            Ok(record) => {
                self.home.selected = Some(record.resident_id);
                self.home.admin_owner_id.clear();
                self.home.admin_name.clear();
                self.home.set_status(self.t("residence.status.created"));
                self.home_refresh();
                true
            }
            Err(error) => {
                self.home.set_error(error.code(), error.message());
                false
            }
        }
    }

    pub fn home_admin_set_state(&mut self, resident_id: &str, state: ResidentState) -> bool {
        let Some(service) = self.home_service() else {
            return false;
        };
        let now = chrono::Local::now().timestamp();
        match service.set_resident_state(resident_id, state, now) {
            Ok(_) => {
                self.home.form_for = None;
                self.home.set_status(self.t("residence.status.saved"));
                self.home_refresh();
                true
            }
            Err(error) => {
                self.home.set_error(error.code(), error.message());
                false
            }
        }
    }

    pub fn home_admin_remove(
        &mut self,
        resident_id: &str,
        confirm: bool,
        remove_files: bool,
    ) -> bool {
        let Some(service) = self.home_service() else {
            return false;
        };
        let now = chrono::Local::now().timestamp();
        match service.remove_resident(resident_id, confirm, remove_files, now) {
            Ok(receipt) => {
                if self.home.selected.as_deref() == Some(resident_id) {
                    self.home.selected = None;
                }
                if self.home.viewer.as_deref() == Some(resident_id) {
                    self.home.viewer = None;
                }
                self.home.remove_armed = None;
                self.home.set_status(format!(
                    "{}: {}",
                    self.t("residence.status.removed"),
                    receipt.consequences.join("; ")
                ));
                self.home.form_for = None;
                self.home_refresh();
                true
            }
            Err(error) => {
                self.home.set_error(error.code(), error.message());
                false
            }
        }
    }

    pub fn home_save_room(&mut self) -> bool {
        let Some(service) = self.home_service() else {
            return false;
        };
        let Some(own) = &self.home.own else {
            return false;
        };
        let resident_id = own.resident.resident_id.clone();
        let now = chrono::Local::now().timestamp();
        let room_name = self.home.room_name.trim();
        let result = service.update_room(
            &resident_id,
            RoomUpdateRequest {
                room_name: if room_name.is_empty() {
                    None
                } else {
                    Some(room_name.to_string())
                },
                description: Some(self.home.room_description.trim().to_string()),
                avatar_text: Some(self.home.avatar_text.trim().to_string()),
                expected_revision: None,
            },
            now,
        );
        self.home_after_change(result.map(|_| ()), "residence.status.saved")
    }

    pub fn home_save_preferences(&mut self) -> bool {
        let Some(service) = self.home_service() else {
            return false;
        };
        let Some(own) = &self.home.own else {
            return false;
        };
        let resident_id = own.resident.resident_id.clone();
        let mut preferences = BTreeMap::new();
        for line in self.home.preferences_text.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                self.home
                    .set_error("invalid_arguments", "Preferences use key=value lines.");
                return false;
            };
            let key = key.trim();
            if key.is_empty() {
                self.home
                    .set_error("invalid_arguments", "Preference key is empty.");
                return false;
            }
            preferences.insert(key.to_string(), value.trim().to_string());
        }
        let now = chrono::Local::now().timestamp();
        let result = service.set_preferences(&resident_id, preferences, None, now);
        self.home_after_change(result.map(|_| ()), "residence.status.saved")
    }

    pub fn home_save_door(&mut self) -> bool {
        let Some(service) = self.home_service() else {
            return false;
        };
        let Some(own) = &self.home.own else {
            return false;
        };
        let resident_id = own.resident.resident_id.clone();
        let now = chrono::Local::now().timestamp();
        let result = service.set_door(
            &resident_id,
            DoorSettings {
                state: self.home.door_state,
                selected_resident_ids: split_ids(&self.home.door_selected),
            },
            None,
            now,
        );
        self.home_after_change(result.map(|_| ()), "residence.status.saved")
    }

    pub fn home_save_window(&mut self) -> bool {
        let Some(service) = self.home_service() else {
            return false;
        };
        let Some(own) = &self.home.own else {
            return false;
        };
        let resident_id = own.resident.resident_id.clone();
        let expires_at = match parse_expiry(&self.home.window_expires) {
            Ok(value) => value,
            Err(message) => {
                self.home.set_error("invalid_arguments", &message);
                return false;
            }
        };
        let now = chrono::Local::now().timestamp();
        let result = service.set_window(
            &resident_id,
            WindowUpdate {
                audience: self.home.window_audience,
                selected_resident_ids: split_ids(&self.home.window_selected),
                note: Some(self.home.window_note.trim().to_string()),
                expires_at,
                durability: if self.home.window_durable {
                    WindowDurability::Durable
                } else {
                    WindowDurability::Transient
                },
                expected_revision: None,
            },
            now,
        );
        self.home_after_change(result.map(|_| ()), "residence.status.saved")
    }

    pub fn home_save_sign(&mut self) -> bool {
        let Some(service) = self.home_service() else {
            return false;
        };
        let Some(own) = &self.home.own else {
            return false;
        };
        let resident_id = own.resident.resident_id.clone();
        let expires_at = match parse_expiry(&self.home.sign_expires) {
            Ok(value) => value,
            Err(message) => {
                self.home.set_error("invalid_arguments", &message);
                return false;
            }
        };
        let now = chrono::Local::now().timestamp();
        let images = split_ids(&self.home.sign_images);
        let text = self.home.sign_text.trim();
        let result = service.set_sign(
            &resident_id,
            SetSignRequest {
                text: if text.is_empty() {
                    None
                } else {
                    Some(text.to_string())
                },
                images,
                text_color: Some(self.home.sign_text_color.trim().to_string()),
                background_color: Some(self.home.sign_bg_color.trim().to_string()),
                alignment: Some(self.home.sign_alignment),
                visibility: self.home.sign_visibility,
                selected_resident_ids: split_ids(&self.home.sign_selected),
                expires_at,
                expected_revision: None,
            },
            now,
        );
        self.home_after_change(result.map(|_| ()), "residence.status.saved")
    }

    pub fn home_clear_sign(&mut self) -> bool {
        let Some(service) = self.home_service() else {
            return false;
        };
        let Some(own) = &self.home.own else {
            return false;
        };
        let resident_id = own.resident.resident_id.clone();
        let now = chrono::Local::now().timestamp();
        let result = service.clear_sign(&resident_id, None, now);
        self.home_after_change(result.map(|_| ()), "residence.status.sign_cleared")
    }

    fn home_after_change(
        &mut self,
        result: Result<(), rc_runtime::residence::ResidenceError>,
        status_key: &str,
    ) -> bool {
        match result {
            Ok(()) => {
                self.home.set_status(self.t(status_key));
                self.home.form_for = None;
                self.home.pending_delete = None;
                self.home_refresh();
                true
            }
            Err(error) => {
                self.home.set_error(error.code(), error.message());
                false
            }
        }
    }

    pub fn home_storage_list(&mut self, path: &str) {
        self.home.storage_path = path.to_string();
        self.home.storage_preview = None;
        self.home.pending_delete = None;
        if let Some(service) = self.home_service() {
            self.home_refresh_storage_listing(&service);
        }
    }

    pub fn home_storage_read(&mut self, path: &str) -> bool {
        let Some(service) = self.home_service() else {
            return false;
        };
        let Some(own) = &self.home.own else {
            return false;
        };
        let resident_id = own.resident.resident_id.clone();
        match service.storage_read_text(&resident_id, path) {
            Ok(value) => {
                self.home.storage_preview = Some(value);
                self.home
                    .set_status(self.t("residence.storage.read_loaded"));
                true
            }
            Err(error) => {
                self.home.set_error(error.code(), error.message());
                false
            }
        }
    }

    pub fn home_storage_write(&mut self) -> bool {
        let Some(service) = self.home_service() else {
            return false;
        };
        let Some(own) = &self.home.own else {
            return false;
        };
        let resident_id = own.resident.resident_id.clone();
        let path = self.home.storage_path.trim().to_string();
        if path.is_empty() {
            self.home
                .set_error("invalid_arguments", "A file path is required.");
            return false;
        }
        let content = self.home.storage_content.clone();
        let now = chrono::Local::now().timestamp();
        let result = service.storage_write_encoded(
            &resident_id,
            &path,
            &content,
            StorageContentEncoding::Utf8,
            now,
        );
        match result {
            Ok(receipt) => {
                self.home.storage_content.clear();
                self.home.storage_preview = None;
                self.home.set_status(format!(
                    "{}: {} ({} B)",
                    self.t("residence.status.saved"),
                    receipt.path,
                    receipt.size_bytes
                ));
                if let Some(service) = self.home_service() {
                    self.home_refresh_storage_listing(&service);
                }
                true
            }
            Err(error) => {
                self.home.set_error(error.code(), error.message());
                false
            }
        }
    }

    pub fn home_storage_mkdir(&mut self) -> bool {
        let Some(service) = self.home_service() else {
            return false;
        };
        let Some(own) = &self.home.own else {
            return false;
        };
        let resident_id = own.resident.resident_id.clone();
        let path = self.home.storage_path.trim().to_string();
        if path.is_empty() {
            self.home
                .set_error("invalid_arguments", "A folder path is required.");
            return false;
        }
        let now = chrono::Local::now().timestamp();
        let result = service.storage_mkdir(&resident_id, &path, now);
        self.home_after_storage(result.map(|_| ()), "residence.status.saved")
    }

    pub fn home_storage_delete(&mut self, path: &str, confirm: bool) -> bool {
        let Some(service) = self.home_service() else {
            return false;
        };
        let Some(own) = &self.home.own else {
            return false;
        };
        let resident_id = own.resident.resident_id.clone();
        let now = chrono::Local::now().timestamp();
        let result = service.storage_delete(&resident_id, path, confirm, now);
        self.home_after_storage(result.map(|_| ()), "residence.status.deleted")
    }

    fn home_after_storage(
        &mut self,
        result: Result<(), rc_runtime::residence::ResidenceError>,
        status_key: &str,
    ) -> bool {
        match result {
            Ok(()) => {
                self.home.pending_delete = None;
                self.home.storage_preview = None;
                self.home.set_status(self.t(status_key));
                if let Some(service) = self.home_service() {
                    self.home_refresh_storage_listing(&service);
                    if let Some(resident_id) = self
                        .home
                        .own
                        .as_ref()
                        .map(|own| own.resident.resident_id.clone())
                        && let Ok(view) =
                            service.own_view(&resident_id, chrono::Local::now().timestamp())
                    {
                        self.home.storage_status = Some(view.storage);
                    }
                }
                true
            }
            Err(error) => {
                self.home.set_error(error.code(), error.message());
                false
            }
        }
    }

    /// Provision the owner resident's 2E.9 mailbox if it does not exist yet.
    pub fn home_mailbox_provision(&mut self) -> bool {
        let Some(own) = &self.home.own else {
            return false;
        };
        if own.mailbox.provisioned {
            return true;
        }
        let Some(mailboxes) = self.home_mailbox_service() else {
            return false;
        };
        let now = chrono::Local::now().timestamp();
        let request = CreateMailboxRequest {
            owner_kind: match own.resident.owner_kind {
                ResidentKind::Human => MailboxOwnerKind::Human,
                ResidentKind::Agent => MailboxOwnerKind::Agent,
            },
            owner_id: own.resident.owner_id.clone(),
            display_name: own.resident.display_name.clone(),
            local_part: None,
            aliases: Vec::new(),
            capacity_bytes: None,
        };
        match mailboxes.create_mailbox(request, now) {
            Ok(_) => {
                self.home
                    .set_status(self.t("residence.mailbox.provisioned"));
                self.home.form_for = None;
                self.home_refresh();
                true
            }
            Err(error) => {
                self.home.set_error(error.code(), error.message());
                false
            }
        }
    }

    pub fn home_mailbox_read(&mut self, message_id: &str) -> bool {
        let Some(own) = &self.home.own else {
            return false;
        };
        let Some(mailbox_id) = own.mailbox.mailbox_id.clone() else {
            return false;
        };
        let Some(mailboxes) = self.home_mailbox_service() else {
            return false;
        };
        match mailboxes.read_message(&mailbox_id, message_id) {
            Ok(detail) => {
                self.home.mailbox_detail = Some(detail);
                let now = chrono::Local::now().timestamp();
                // Reading a letter is deliberate; mark it read only as part of that explicit act.
                let _ = mailboxes.mark_read(&mailbox_id, message_id, true, now);
                if let Some(service) = self.home_service() {
                    self.home_refresh_mailbox(service);
                }
                true
            }
            Err(error) => {
                self.home.set_error(error.code(), error.message());
                false
            }
        }
    }

    pub fn home_mailbox_reply(&mut self, message_id: &str) -> bool {
        let Some(detail) = self.home.mailbox_detail.clone() else {
            return false;
        };
        let body = self.home.mailbox_reply.trim().to_string();
        if body.is_empty() {
            self.home
                .set_error("invalid_arguments", "Reply body is empty.");
            return false;
        }
        let sender = detail["sender_address"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_default();
        let subject = detail["subject"].as_str().unwrap_or_default().to_string();
        let reply_subject = if subject.starts_with("Re: ") {
            subject
        } else {
            format!("Re: {subject}")
        };
        let thread_id = detail["thread_id"].as_str().map(str::to_string);
        let sent = self.home_mailbox_send(
            vec![sender],
            reply_subject,
            body,
            thread_id,
            Some(message_id.to_string()),
        );
        if sent {
            self.home.mailbox_reply.clear();
        }
        sent
    }

    pub fn home_mailbox_compose(&mut self) -> bool {
        let to = split_ids(&self.home.mailbox_to);
        let subject = self.home.mailbox_subject.trim().to_string();
        let body = self.home.mailbox_body.trim().to_string();
        if to.is_empty() || body.is_empty() {
            self.home
                .set_error("invalid_arguments", "Recipient and body are required.");
            return false;
        }
        let sent = self.home_mailbox_send(to, subject, body, None, None);
        if sent {
            self.home.mailbox_to.clear();
            self.home.mailbox_subject.clear();
            self.home.mailbox_body.clear();
        }
        sent
    }

    fn home_mailbox_send(
        &mut self,
        to: Vec<String>,
        subject: String,
        body: String,
        thread_id: Option<String>,
        reply_to_message_id: Option<String>,
    ) -> bool {
        let Some(own) = &self.home.own else {
            return false;
        };
        let Some(mailbox_id) = own.mailbox.mailbox_id.clone() else {
            return false;
        };
        let Some(mailboxes) = self.home_mailbox_service() else {
            return false;
        };
        let now = chrono::Local::now().timestamp();
        self.home.mailbox_send_counter += 1;
        let request = MailboxSendRequest {
            to,
            subject,
            body,
            thread_id,
            reply_to_message_id,
            idempotency_key: format!("residence-ui-{now}-{}", self.home.mailbox_send_counter),
            ..Default::default()
        };
        match mailboxes.send_message(&mailbox_id, request, now) {
            Ok(_) => {
                self.home.set_status(self.t("residence.mailbox.sent"));
                self.home.form_for = None;
                self.home_refresh();
                true
            }
            Err(error) => {
                self.home.set_error(error.code(), error.message());
                false
            }
        }
    }

    /// Read-only local owner recovery/diagnostics: recorded under the owner identity.
    pub fn home_admin_show(&mut self, resident_id: &str) -> bool {
        let Some(service) = self.home_service() else {
            return false;
        };
        let now = chrono::Local::now().timestamp();
        if let Err(error) = service.record_owner_access(resident_id, "show", now) {
            self.home.set_error(error.code(), error.message());
            return false;
        }
        match service.audit_events(resident_id, 20) {
            Ok(events) => {
                self.home.audit = events;
                true
            }
            Err(error) => {
                self.home.set_error(error.code(), error.message());
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CommandOutcome, Model};
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_runtime::durable_tasks::SqliteTaskStore;
    use rc_runtime::external_sessions::ExternalSessionService;
    use rc_runtime::residence::{ResidenceService, SignVisibility};
    use rc_runtime::session_store::SESSION_DATABASE_FILE;
    use tempfile::TempDir;

    struct HomeFixture {
        dir: TempDir,
        profile_dir: std::path::PathBuf,
        profile_id: String,
        store: SqliteTaskStore,
    }

    impl HomeFixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let profile_dir = dir.path().join("profile");
            std::fs::create_dir_all(&profile_dir).unwrap();
            let profile_id = profile_identity(&profile_dir);
            let store = SqliteTaskStore::open_for_profile(
                profile_dir.join(SESSION_DATABASE_FILE),
                &profile_id,
            )
            .unwrap();
            Self {
                dir,
                profile_dir,
                profile_id,
                store,
            }
        }

        fn model(&self) -> Model {
            let mut model = Model::for_test(
                Settings::default(),
                Location::local(self.dir.path()),
                Location::local(self.dir.path()),
            );
            model.durable_task_store = Some(self.store.clone());
            model.config_dir_override = Some(self.profile_dir.clone());
            model.task_evidence_root = Some(self.profile_dir.join("task-evidence"));
            model
        }

        fn mailbox_service(&self) -> MailboxService {
            let external = ExternalSessionService::new(
                self.store.clone(),
                self.profile_dir.join("task-evidence"),
                self.profile_id.clone(),
            );
            MailboxService::new(self.store.clone(), external)
        }

        fn residence_service(&self) -> ResidenceService {
            let external = ExternalSessionService::new(
                self.store.clone(),
                self.profile_dir.join("task-evidence"),
                self.profile_id.clone(),
            );
            ResidenceService::new(self.store.clone(), external, self.profile_dir.clone())
        }
    }

    #[test]
    fn home_window_creates_owner_room_and_keeps_sign_across_restarts_without_inference() {
        let fixture = HomeFixture::new();
        let mut model = fixture.model();
        assert_eq!(model.open_home_window(), CommandOutcome::Ok);
        assert!(model.show_home_window);
        assert!(model.home.own.is_none());
        model.home.owner_name = "Slávek".into();
        assert!(model.home_create_owner());
        let own = model.home.own.clone().unwrap();
        assert_eq!(own.resident.owner_kind, ResidentKind::Human);
        assert_eq!(own.resident.display_name, "Slávek");
        assert_eq!(own.room.door.state, DoorState::Closed);
        assert_eq!(own.room.window.audience, WindowAudience::Closed);
        assert!(!own.automatic_inference);
        assert!(!own.personal_files_in_model_context);

        model.home.room_name = "The study".into();
        model.home.room_description = "A lamp and a chair".into();
        model.home.avatar_text = "H".into();
        assert!(model.home_save_room());
        model.home.preferences_text = "lamp=warm\nchair=old".into();
        assert!(model.home_save_preferences());
        model.home.door_state = DoorState::InvitationsWelcome;
        assert!(model.home_save_door());
        model.home.window_audience = WindowAudience::Household;
        model.home.window_note = "Reading".into();
        model.home.window_durable = true;
        assert!(model.home_save_window());
        model.home.sign_text = "Come in for tea".into();
        model.home.sign_visibility = SignVisibility::Household;
        assert!(model.home_save_sign());

        // Create a synthetic agent resident through the admin form and switch the corridor viewer.
        model.home.admin_kind = ResidentKind::Agent;
        model.home.admin_owner_id = "agent.alpha".into();
        model.home.admin_name = "Alpha".into();
        assert!(model.home_admin_create());
        let household = model.home.household.clone().unwrap();
        assert_eq!(household.residents.len(), 2);
        let alpha = household
            .residents
            .iter()
            .find(|door| door.display_name == "Alpha")
            .unwrap()
            .clone();
        model.home.viewer = Some(alpha.resident_id.clone());
        model.home_refresh();
        let alpha_household = model.home.household.clone().unwrap();
        let owner_door = alpha_household
            .residents
            .iter()
            .find(|door| door.resident_id == own.resident.resident_id)
            .unwrap();
        assert!(owner_door.door_open_to_you);
        assert_eq!(
            owner_door.sign.as_ref().unwrap().text.as_deref(),
            Some("Come in for tea")
        );
        assert_eq!(
            owner_door.window.as_ref().unwrap().note.as_deref(),
            Some("Reading")
        );

        // A fresh Model (application restart) with the same profile sees the same room and sign.
        let mut restarted = fixture.model();
        restarted.open_home_window();
        let own_again = restarted.home.own.clone().unwrap();
        assert_eq!(own_again.resident.resident_id, own.resident.resident_id);
        assert_eq!(own_again.room.room_name, "The study");
        assert_eq!(own_again.room.preferences["lamp"], "warm");
        assert_eq!(own_again.room.door.state, DoorState::InvitationsWelcome);
        assert_eq!(
            own_again.room.sign.as_ref().unwrap().text.as_deref(),
            Some("Come in for tea")
        );
        // Durable window preference survives; no work, conversation or model call happened.
        assert!(own_again.window_effective_open);

        // Disabling the agent hides it from the corridor and preserves its room/files; enabling restores.
        let alpha_id = alpha.resident_id.clone();
        assert!(model.home_admin_set_state(&alpha_id, ResidentState::Disabled));
        let household = model.home.household.clone().unwrap();
        assert!(
            household
                .residents
                .iter()
                .all(|door| door.resident_id != alpha_id)
        );
        assert!(model.home_admin_set_state(&alpha_id, ResidentState::Active));
        let household = model.home.household.clone().unwrap();
        assert!(
            household
                .residents
                .iter()
                .any(|door| door.resident_id == alpha_id)
        );
    }

    #[test]
    fn home_mailbox_is_deliberate_and_room_files_are_private() {
        let fixture = HomeFixture::new();
        let mut model = fixture.model();
        model.open_home_window();
        model.home.owner_name = "Slávek".into();
        assert!(model.home_create_owner());
        assert!(model.home_mailbox_provision());
        let own = model.home.own.clone().unwrap();
        assert!(own.mailbox.provisioned);
        let owner_mailbox = own.mailbox.mailbox_id.clone().unwrap();
        let human_address = own.mailbox.address.clone().unwrap();

        // Another resident (agent) mailbox sends a letter to the human resident.
        let mailboxes = fixture.mailbox_service();
        let alpha = mailboxes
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
        let sent = mailboxes
            .send_message(
                &alpha.mailbox_id,
                MailboxSendRequest {
                    to: vec![human_address],
                    subject: "A letter".into(),
                    body: "Private body only on explicit read".into(),
                    idempotency_key: "home-mailbox-1".into(),
                    ..Default::default()
                },
                1_700_000_001,
            )
            .unwrap();
        let message_id = sent["message_id"].as_str().unwrap().to_string();
        model.home_refresh();
        let own = model.home.own.clone().unwrap();
        assert_eq!(own.mailbox.unread_count, Some(1));
        assert!(!own.mailbox.body_loaded);
        assert_eq!(model.home.mailbox_messages.len(), 1);
        assert!(
            !serde_json::to_string(&model.home.mailbox_messages)
                .unwrap()
                .contains("Private body only on explicit read")
        );
        assert!(model.home_mailbox_read(&message_id));
        let detail = model.home.mailbox_detail.clone().unwrap();
        assert!(
            detail["body"]
                .as_str()
                .unwrap()
                .contains("Private body only on explicit read")
        );
        // Reply from the room goes through 2E.9 with idempotency and data-only semantics.
        model.home.mailbox_reply = "Thank you".into();
        assert!(model.home_mailbox_reply(&message_id));
        let alpha_page = mailboxes
            .list_messages(&alpha.mailbox_id, MailboxListQuery::default())
            .unwrap();
        assert!(alpha_page.total >= 2);
        assert!(
            alpha_page
                .messages
                .iter()
                .any(|message| message["subject"].as_str() == Some("Re: A letter"))
        );

        // Personal storage written through the room stays out of the corridor and model context.
        model.home_storage_list("");
        model.home.storage_path = "Personal/note.txt".into();
        model.home.storage_content = "a private note".into();
        assert!(model.home_storage_write());
        assert!(model.home.own.is_some());
        model.home.storage_path = "Personal/note.txt".into();
        assert!(model.home_storage_read("Personal/note.txt"));
        let preview = model.home.storage_preview.clone().unwrap();
        assert_eq!(preview["content"], "a private note");
        let corridor_json = serde_json::to_string(&model.home.household).unwrap();
        assert!(!corridor_json.contains("a private note"));
        // Deleting requires arming and confirmation through the same guarded API.
        model.home.storage_path = "Personal/note.txt".into();
        assert!(!model.home_storage_delete("Personal/note.txt", false));
        assert_eq!(
            model.home.error.as_ref().unwrap().0,
            "confirmation_required"
        );
        assert!(model.home_mailbox_provision());
        assert_eq!(mailboxes.list_mailboxes().unwrap().len(), 2);
        assert!(model.home_storage_delete("Personal/note.txt", true));
        // Mailbox identity remains owned by the same human resident pair.
        let preserved = mailboxes
            .mailbox_for_owner(MailboxOwnerKind::Human, "owner")
            .unwrap();
        assert_eq!(
            preserved.map(|record| record.mailbox_id),
            Some(owner_mailbox)
        );
        let _ = fixture.residence_service();
    }
}
