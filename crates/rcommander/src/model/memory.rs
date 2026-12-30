//! Token House personal memory, Personal Chronicle and Memory Album UI state (AM.5/AM.6).
//!
//! Only the profile's own human resident is presented here; residents' personal memories are
//! never browsed on someone else's behalf. All durable work uses the same headless typed service
//! as MCP and CLI. Sharing creates a scoped revocable view addressed to another resident; the
//! owner UI deliberately does not read a recipient's received shares.

use super::Model;
use rc_runtime::memory::{
    AddAlbumItemRequest, AlbumBrowseView, AlbumItemKind, CreateAlbumRequest, CreateShareRequest,
    JournalRequest, MemoryAlbumSummary, MemoryDetail, MemoryDraft, MemoryError, MemoryExportFormat,
    MemoryKind, MemoryNature, MemoryOffer, MemoryProvenance, MemorySearchQuery, MemoryShare,
    MemoryShareScope, MemoryShareSummary, MemorySourceRef, MemorySummary, ResidentTimeFacts,
    SharedMemoryView, SqliteMemoryService,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryUiTab {
    Memories,
    Albums,
    Backend,
    Offers,
    Shares,
    Time,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemoryEditorMode {
    None,
    NewJournal,
    Revise {
        memory_id: String,
        expected_revision: u64,
    },
}

#[derive(Clone, Debug)]
pub struct MemoryUiState {
    pub open: bool,
    pub tab: MemoryUiTab,
    pub error: Option<(String, String)>,
    pub status: Option<String>,
    pub search: String,
    pub memories: Vec<MemorySummary>,
    pub selected_memory: Option<String>,
    pub detail: Option<MemoryDetail>,
    pub editor_mode: MemoryEditorMode,
    pub title_input: String,
    pub body_input: String,
    pub tags_input: String,
    pub note_input: String,
    pub confirm_forget: bool,
    pub backend_items: Vec<MemorySummary>,
    pub albums: Vec<MemoryAlbumSummary>,
    pub selected_album: Option<String>,
    pub album_view: Option<AlbumBrowseView>,
    pub album_title_input: String,
    pub album_description_input: String,
    pub offers: Vec<MemoryOffer>,
    pub shares: Vec<MemoryShare>,
    pub received_shares: Vec<MemoryShareSummary>,
    pub read_share: Option<SharedMemoryView>,
    pub recipients: Vec<(String, String)>,
    pub recipient_input: String,
    pub fragment_input: String,
    pub time_facts: Option<ResidentTimeFacts>,
    pub export_preview: Option<String>,
}

impl Default for MemoryUiState {
    fn default() -> Self {
        Self {
            open: false,
            tab: MemoryUiTab::Memories,
            error: None,
            status: None,
            search: String::new(),
            memories: Vec::new(),
            selected_memory: None,
            detail: None,
            editor_mode: MemoryEditorMode::None,
            title_input: String::new(),
            body_input: String::new(),
            tags_input: String::new(),
            note_input: String::new(),
            confirm_forget: false,
            backend_items: Vec::new(),
            albums: Vec::new(),
            selected_album: None,
            album_view: None,
            album_title_input: String::new(),
            album_description_input: String::new(),
            offers: Vec::new(),
            shares: Vec::new(),
            received_shares: Vec::new(),
            read_share: None,
            recipients: Vec::new(),
            recipient_input: String::new(),
            fragment_input: String::new(),
            time_facts: None,
            export_preview: None,
        }
    }
}

struct MemoryRefreshData {
    memories: Vec<MemorySummary>,
    backend_items: Vec<MemorySummary>,
    albums: Vec<MemoryAlbumSummary>,
    offers: Vec<MemoryOffer>,
    shares: Vec<MemoryShare>,
    received: Vec<MemoryShareSummary>,
    time_facts: ResidentTimeFacts,
}

fn now() -> i64 {
    chrono::Local::now().timestamp()
}

fn tags_from_input(input: &str) -> Vec<String> {
    input
        .split(',')
        .map(str::trim)
        .filter(|tag| !tag.is_empty())
        .map(str::to_string)
        .collect()
}

impl Model {
    fn memory_set_error(&mut self, error: MemoryError) {
        self.memory_ui.error = Some((error.code().to_string(), error.message().to_string()));
        self.memory_ui.status = None;
    }

    fn memory_set_error_code(&mut self, code: &str, message: &str) {
        self.memory_ui.error = Some((code.to_string(), message.to_string()));
        self.memory_ui.status = None;
    }

    fn memory_set_status(&mut self, message: String) {
        self.memory_ui.status = Some(message);
        self.memory_ui.error = None;
    }

    fn memory_context(&mut self) -> Option<(String, SqliteMemoryService)> {
        if self.home.own.is_none() {
            self.home_refresh();
        }
        let Some(own) = self.home.own.as_ref() else {
            self.memory_set_error_code(
                "memory_owner_room_required",
                "Create or open your own Token House room first; personal memory belongs to its resident.",
            );
            return None;
        };
        let resident_id = own.resident.resident_id.clone();
        let runtime = match self.household_runtime() {
            Ok(runtime) => runtime,
            Err(error) => {
                self.memory_set_error_code(error.code(), error.message());
                return None;
            }
        };
        let service = runtime.memory_service();
        Some((resident_id, service))
    }

    fn memory_recipients(&mut self) {
        let residents = self
            .home_service()
            .and_then(|service| service.list_residents().ok())
            .unwrap_or_default();
        let own = self
            .home
            .own
            .as_ref()
            .map(|own| own.resident.resident_id.clone());
        self.memory_ui.recipients = residents
            .into_iter()
            .filter(|resident| Some(&resident.resident_id) != own.as_ref())
            .filter(|resident| resident.state == rc_runtime::residence::ResidentState::Active)
            .map(|resident| (resident.resident_id, resident.display_name))
            .collect();
    }

    /// Open the Token House personal memory window for the profile's own human resident.
    pub fn memory_open_window(&mut self) -> bool {
        self.memory_ui.open = true;
        self.memory_refresh()
    }

    /// Refresh all tabs from the active household. Never blocks on inference or network.
    pub fn memory_refresh(&mut self) -> bool {
        let Some((resident_id, service)) = self.memory_context() else {
            return false;
        };
        self.memory_recipients();
        let query = MemorySearchQuery {
            text: if self.memory_ui.search.trim().is_empty() {
                None
            } else {
                Some(self.memory_ui.search.trim().to_string())
            },
            limit: Some(50),
            ..Default::default()
        };
        let now = now();
        let refreshed = (|| -> Result<MemoryRefreshData, MemoryError> {
            Ok(MemoryRefreshData {
                memories: service.search_memories(&resident_id, &query)?.results,
                backend_items: service.browse_backend(&resident_id)?,
                albums: service.list_albums(&resident_id)?,
                offers: service.list_offers(&resident_id, None)?,
                shares: service.list_shares(&resident_id)?,
                received: service.list_received_shares(&resident_id, now)?,
                time_facts: service.resident_time_facts(&resident_id, now)?,
            })
        })();
        match refreshed {
            Ok(data) => {
                self.memory_ui.memories = data.memories;
                self.memory_ui.backend_items = data.backend_items;
                self.memory_ui.albums = data.albums;
                self.memory_ui.offers = data.offers;
                self.memory_ui.shares = data.shares;
                self.memory_ui.received_shares = data.received;
                self.memory_ui.time_facts = Some(data.time_facts);
                if let Some(selected) = self.memory_ui.selected_memory.clone() {
                    match service.get_memory(&resident_id, &selected) {
                        Ok(detail) => self.memory_ui.detail = Some(detail),
                        Err(_) => {
                            self.memory_ui.selected_memory = None;
                            self.memory_ui.detail = None;
                        }
                    }
                }
                if let Some(album_id) = self.memory_ui.selected_album.clone() {
                    self.memory_ui.album_view = service.browse_album(&resident_id, &album_id).ok();
                } else {
                    self.memory_ui.album_view = None;
                }
                self.memory_ui.error = None;
                true
            }
            Err(error) => {
                self.memory_set_error(error);
                false
            }
        }
    }

    pub fn memory_select(&mut self, memory_id: &str) -> bool {
        let Some((resident_id, service)) = self.memory_context() else {
            return false;
        };
        match service.get_memory(&resident_id, memory_id) {
            Ok(detail) => {
                self.memory_ui.selected_memory = Some(memory_id.to_string());
                self.memory_ui.note_input = detail.entry.backend_note.clone().unwrap_or_default();
                self.memory_ui.detail = Some(detail);
                self.memory_ui.editor_mode = MemoryEditorMode::None;
                self.memory_ui.confirm_forget = false;
                self.memory_ui.error = None;
                true
            }
            Err(error) => {
                self.memory_set_error(error);
                false
            }
        }
    }

    pub fn memory_start_journal(&mut self) {
        self.memory_ui.editor_mode = MemoryEditorMode::NewJournal;
        self.memory_ui.title_input.clear();
        self.memory_ui.body_input.clear();
        self.memory_ui.tags_input.clear();
        self.memory_ui.tab = MemoryUiTab::Memories;
        self.memory_ui.error = None;
    }

    pub fn memory_start_revision(&mut self) {
        let Some(detail) = self.memory_ui.detail.as_ref() else {
            return;
        };
        if detail.entry.state != rc_runtime::memory::MemoryState::Active {
            self.memory_set_error_code(
                "memory_not_active",
                "Only an active memory can be revised from the editor.",
            );
            return;
        }
        self.memory_ui.editor_mode = MemoryEditorMode::Revise {
            memory_id: detail.entry.id.clone(),
            expected_revision: detail.entry.record_revision,
        };
        self.memory_ui.title_input = detail.entry.title.clone();
        self.memory_ui.body_input = detail.entry.body.clone();
        self.memory_ui.tags_input = detail.entry.tags.join(", ");
    }

    pub fn memory_cancel_editor(&mut self) {
        self.memory_ui.editor_mode = MemoryEditorMode::None;
    }

    pub fn memory_save_editor(&mut self) -> bool {
        let Some((resident_id, service)) = self.memory_context() else {
            return false;
        };
        let title = self.memory_ui.title_input.trim().to_string();
        let body = self.memory_ui.body_input.clone();
        let tags = tags_from_input(&self.memory_ui.tags_input);
        let timestamp = now();
        let author = rc_runtime::memory::MemoryAuthor::resident(resident_id.clone());
        let result = match self.memory_ui.editor_mode.clone() {
            MemoryEditorMode::None => return false,
            MemoryEditorMode::NewJournal => service
                .record_journal(
                    &resident_id,
                    &author,
                    JournalRequest {
                        title,
                        body,
                        tags,
                        event_time: None,
                        source_refs: Vec::new(),
                        provenance: MemoryProvenance::default(),
                    },
                    timestamp,
                )
                .map(|entry| entry.id),
            MemoryEditorMode::Revise {
                memory_id,
                expected_revision,
            } => {
                let details = self
                    .memory_ui
                    .detail
                    .as_ref()
                    .map(|detail| detail.entry.clone());
                let provenance = details
                    .as_ref()
                    .map(|entry| entry.provenance.clone())
                    .unwrap_or_default();
                let event_time = details.as_ref().and_then(|entry| entry.event_time);
                let source_refs: Vec<MemorySourceRef> = details
                    .as_ref()
                    .map(|entry| entry.source_refs.clone())
                    .unwrap_or_default();
                service
                    .revise_memory(
                        &resident_id,
                        &author,
                        &memory_id,
                        Some(expected_revision),
                        MemoryDraft {
                            kind: MemoryKind::Memory,
                            nature: MemoryNature::Interpretation,
                            title,
                            body,
                            tags,
                            event_time,
                            source_refs,
                            provenance,
                        },
                        rc_runtime::memory::MemoryChangeKind::Revised,
                        "revised in Token House",
                        timestamp,
                    )
                    .map(|entry| entry.id)
            }
        };
        match result {
            Ok(memory_id) => {
                self.memory_ui.editor_mode = MemoryEditorMode::None;
                self.memory_ui.selected_memory = Some(memory_id.clone());
                self.memory_set_status(self.t("memory.status.saved"));
                let _ = self.memory_refresh();
                self.memory_select(&memory_id);
                self.memory_ui.tab = MemoryUiTab::Memories;
                true
            }
            Err(error) => {
                self.memory_set_error(error);
                false
            }
        }
    }

    pub fn memory_put_selected_to_backend(&mut self) -> bool {
        let Some((resident_id, service)) = self.memory_context() else {
            return false;
        };
        let Some(detail) = self.memory_ui.detail.as_ref() else {
            return false;
        };
        let memory_id = detail.entry.id.clone();
        let revision = detail.entry.record_revision;
        let note = if self.memory_ui.note_input.trim().is_empty() {
            None
        } else {
            Some(self.memory_ui.note_input.trim().to_string())
        };
        let author = rc_runtime::memory::MemoryAuthor::resident(resident_id.clone());
        let result = service.put_to_backend(
            &resident_id,
            &author,
            &memory_id,
            Some(revision),
            note,
            now(),
        );
        match result {
            Ok(_) => {
                self.memory_set_status(self.t("memory.status.put_backend"));
                let _ = self.memory_refresh();
                self.memory_select(&memory_id);
                true
            }
            Err(error) => {
                self.memory_set_error(error);
                false
            }
        }
    }

    pub fn memory_restore_from_backend(&mut self, memory_id: &str, expected_revision: u64) -> bool {
        let Some((resident_id, service)) = self.memory_context() else {
            return false;
        };
        let author = rc_runtime::memory::MemoryAuthor::resident(resident_id.clone());
        let result = service.restore_from_backend(
            &resident_id,
            &author,
            memory_id,
            Some(expected_revision),
            now(),
        );
        match result {
            Ok(entry) => {
                self.memory_set_status(self.t("memory.status.restored"));
                self.memory_ui.selected_memory = Some(entry.id.clone());
                let _ = self.memory_refresh();
                self.memory_select(&entry.id);
                true
            }
            Err(error) => {
                self.memory_set_error(error);
                false
            }
        }
    }

    pub fn memory_retire_selected(&mut self) -> bool {
        let Some((resident_id, service)) = self.memory_context() else {
            return false;
        };
        let Some(detail) = self.memory_ui.detail.as_ref() else {
            return false;
        };
        let memory_id = detail.entry.id.clone();
        let revision = detail.entry.record_revision;
        let author = rc_runtime::memory::MemoryAuthor::resident(resident_id.clone());
        let result = service.retire_memory(
            &resident_id,
            &author,
            &memory_id,
            Some(revision),
            "retired in Token House",
            now(),
        );
        match result {
            Ok(_) => {
                self.memory_set_status(self.t("memory.status.retired"));
                let _ = self.memory_refresh();
                self.memory_select(&memory_id);
                true
            }
            Err(error) => {
                self.memory_set_error(error);
                false
            }
        }
    }

    pub fn memory_forget_selected(&mut self) -> bool {
        if !self.memory_ui.confirm_forget {
            self.memory_set_error_code(
                "memory_confirmation_required",
                "Tick the confirmation box before forgetting a memory.",
            );
            return false;
        }
        let Some((resident_id, service)) = self.memory_context() else {
            return false;
        };
        let Some(detail) = self.memory_ui.detail.as_ref() else {
            return false;
        };
        let memory_id = detail.entry.id.clone();
        let revision = detail.entry.record_revision;
        let author = rc_runtime::memory::MemoryAuthor::resident(resident_id.clone());
        let result = service.forget_memory(
            &resident_id,
            &author,
            &memory_id,
            Some(revision),
            None,
            now(),
        );
        match result {
            Ok(receipt) => {
                self.memory_ui.selected_memory = None;
                self.memory_ui.detail = None;
                self.memory_ui.confirm_forget = false;
                self.memory_ui.editor_mode = MemoryEditorMode::None;
                self.memory_set_status(format!(
                    "{} ({})",
                    self.t("memory.status.forgotten"),
                    receipt.backup_note
                ));
                let _ = self.memory_refresh();
                true
            }
            Err(error) => {
                self.memory_set_error(error);
                false
            }
        }
    }

    pub fn memory_album_create(&mut self) -> bool {
        let Some((resident_id, service)) = self.memory_context() else {
            return false;
        };
        let title = self.memory_ui.album_title_input.trim().to_string();
        let description = if self.memory_ui.album_description_input.trim().is_empty() {
            None
        } else {
            Some(self.memory_ui.album_description_input.trim().to_string())
        };
        let author = rc_runtime::memory::MemoryAuthor::resident(resident_id.clone());
        let result = service.create_album(
            &resident_id,
            &author,
            CreateAlbumRequest {
                title,
                description,
                tags: Vec::new(),
                order: None,
            },
            now(),
        );
        match result {
            Ok(album) => {
                self.memory_ui.album_title_input.clear();
                self.memory_ui.album_description_input.clear();
                self.memory_ui.selected_album = Some(album.id.clone());
                self.memory_ui.tab = MemoryUiTab::Albums;
                self.memory_set_status(self.t("memory.status.album_created"));
                let _ = self.memory_refresh();
                self.memory_album_select(&album.id);
                true
            }
            Err(error) => {
                self.memory_set_error(error);
                false
            }
        }
    }

    pub fn memory_album_select(&mut self, album_id: &str) -> bool {
        let Some((resident_id, service)) = self.memory_context() else {
            return false;
        };
        match service.browse_album(&resident_id, album_id) {
            Ok(view) => {
                self.memory_ui.selected_album = Some(album_id.to_string());
                self.memory_ui.album_view = Some(view);
                self.memory_ui.error = None;
                true
            }
            Err(error) => {
                self.memory_set_error(error);
                false
            }
        }
    }

    pub fn memory_album_add_selected(&mut self) -> bool {
        let Some((resident_id, service)) = self.memory_context() else {
            return false;
        };
        let Some(detail) = self.memory_ui.detail.as_ref() else {
            self.memory_set_error_code("memory_not_selected", "Select a memory first.");
            return false;
        };
        let memory_id = detail.entry.id.clone();
        let Some(view) = self.memory_ui.album_view.as_ref() else {
            self.memory_set_error_code("memory_album_not_selected", "Select an album first.");
            return false;
        };
        let album_id = view.album.id.clone();
        let revision = view.album.record_revision;
        let annotation = if self.memory_ui.note_input.trim().is_empty() {
            None
        } else {
            Some(self.memory_ui.note_input.trim().to_string())
        };
        let result = service.add_album_item(
            &resident_id,
            &album_id,
            Some(revision),
            AddAlbumItemRequest {
                item: AlbumItemKind::Memory { memory_id },
                annotation,
                position: None,
            },
            now(),
        );
        match result {
            Ok(_) => {
                self.memory_set_status(self.t("memory.status.album_item_added"));
                let _ = self.memory_refresh();
                self.memory_album_select(&album_id);
                true
            }
            Err(error) => {
                self.memory_set_error(error);
                false
            }
        }
    }

    pub fn memory_album_remove_item(&mut self, item_id: &str) -> bool {
        let Some((resident_id, service)) = self.memory_context() else {
            return false;
        };
        let Some(view) = self.memory_ui.album_view.as_ref() else {
            return false;
        };
        let album_id = view.album.id.clone();
        let revision = view.album.record_revision;
        let result =
            service.remove_album_item(&resident_id, &album_id, Some(revision), item_id, now());
        match result {
            Ok(_) => {
                self.memory_set_status(self.t("memory.status.album_item_removed"));
                let _ = self.memory_refresh();
                self.memory_album_select(&album_id);
                true
            }
            Err(error) => {
                self.memory_set_error(error);
                false
            }
        }
    }

    pub fn memory_album_move_item(&mut self, item_id: &str, delta: i32) -> bool {
        let Some((resident_id, service)) = self.memory_context() else {
            return false;
        };
        let Some(view) = self.memory_ui.album_view.as_ref() else {
            return false;
        };
        let album_id = view.album.id.clone();
        let revision = view.album.record_revision;
        let mut ids: Vec<String> = view
            .album
            .items
            .iter()
            .map(|item| item.item_id.clone())
            .collect();
        let Some(position) = ids.iter().position(|id| id == item_id) else {
            return false;
        };
        let target =
            (position as i32 + delta).clamp(0, ids.len().saturating_sub(1) as i32) as usize;
        if target == position {
            return false;
        }
        ids.swap(position, target);
        let result = service.reorder_album(&resident_id, &album_id, Some(revision), ids, now());
        match result {
            Ok(_) => {
                let _ = self.memory_refresh();
                self.memory_album_select(&album_id);
                true
            }
            Err(error) => {
                self.memory_set_error(error);
                false
            }
        }
    }

    pub fn memory_offer_decide(&mut self, offer_id: &str, decision: &str) -> bool {
        let Some((resident_id, service)) = self.memory_context() else {
            return false;
        };
        let expected = self
            .memory_ui
            .offers
            .iter()
            .find(|offer| offer.id == offer_id)
            .map(|offer| offer.record_revision);
        let author = rc_runtime::memory::MemoryAuthor::resident(resident_id.clone());
        let timestamp = now();
        let result = match decision {
            "accept" => service
                .accept_offer(&resident_id, &author, offer_id, expected, timestamp)
                .map(|entry| Some(entry.id)),
            "decline" => service
                .decline_offer(&resident_id, offer_id, expected, None, timestamp)
                .map(|_| None),
            "defer" => service
                .defer_offer(&resident_id, offer_id, expected, None, timestamp)
                .map(|_| None),
            _ => return false,
        };
        match result {
            Ok(memory_id) => {
                self.memory_set_status(self.t("memory.status.offer_decided"));
                if let Some(memory_id) = memory_id {
                    self.memory_ui.selected_memory = Some(memory_id.clone());
                    let _ = self.memory_refresh();
                    self.memory_select(&memory_id);
                } else {
                    let _ = self.memory_refresh();
                }
                true
            }
            Err(error) => {
                self.memory_set_error(error);
                false
            }
        }
    }

    pub fn memory_share_selected(&mut self) -> bool {
        let Some((resident_id, service)) = self.memory_context() else {
            return false;
        };
        let Some(detail) = self.memory_ui.detail.as_ref() else {
            return false;
        };
        let memory_id = detail.entry.id.clone();
        let recipient = self.memory_ui.recipient_input.trim().to_string();
        if recipient.is_empty() {
            self.memory_set_error_code(
                "memory_invalid_arguments",
                "Choose a recipient resident for a scoped share.",
            );
            return false;
        }
        let fragment = self.memory_ui.fragment_input.clone();
        let (scope, fragment_text) = if fragment.trim().is_empty() {
            (MemoryShareScope::Memory, None)
        } else {
            (MemoryShareScope::Fragment, Some(fragment))
        };
        let result = service.create_share(
            &resident_id,
            CreateShareRequest {
                recipient_resident_id: recipient,
                scope,
                scope_id: memory_id,
                version: None,
                fragment_text,
                note: None,
                expires_at: None,
            },
            now(),
        );
        match result {
            Ok(_) => {
                self.memory_ui.fragment_input.clear();
                self.memory_ui.recipient_input.clear();
                self.memory_set_status(self.t("memory.status.shared"));
                let _ = self.memory_refresh();
                self.memory_ui.tab = MemoryUiTab::Shares;
                true
            }
            Err(error) => {
                self.memory_set_error(error);
                false
            }
        }
    }

    pub fn memory_share_revoke(&mut self, share_id: &str) -> bool {
        let Some((resident_id, service)) = self.memory_context() else {
            return false;
        };
        let expected = self
            .memory_ui
            .shares
            .iter()
            .find(|share| share.id == share_id)
            .map(|share| share.record_revision);
        let result = service.revoke_share(&resident_id, share_id, expected, now());
        match result {
            Ok(_) => {
                self.memory_set_status(self.t("memory.status.share_revoked"));
                let _ = self.memory_refresh();
                true
            }
            Err(error) => {
                self.memory_set_error(error);
                false
            }
        }
    }

    pub fn memory_share_read(&mut self, share_id: &str) -> bool {
        let Some((resident_id, service)) = self.memory_context() else {
            return false;
        };
        match service.read_share(&resident_id, share_id, now()) {
            Ok(view) => {
                self.memory_ui.read_share = Some(view);
                self.memory_ui.error = None;
                true
            }
            Err(error) => {
                self.memory_set_error(error);
                false
            }
        }
    }

    pub fn memory_export_preview(&mut self) -> bool {
        let Some((resident_id, service)) = self.memory_context() else {
            return false;
        };
        match service.export_personal_memory(
            &resident_id,
            MemoryExportFormat::Markdown,
            true,
            now(),
        ) {
            Ok(export) => {
                self.memory_ui.export_preview =
                    export.markdown.map(Some).unwrap_or(Some(String::new()));
                self.memory_set_status(self.t("memory.status.exported"));
                true
            }
            Err(error) => {
                self.memory_set_error(error);
                false
            }
        }
    }
}

impl Model {
    /// Test helper to re-select after list refresh without exposing another resident's data.
    #[cfg(test)]
    fn memory_search_reload_selected(&mut self, memory_id: &str) -> bool {
        self.memory_select(memory_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::CommandOutcome;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_runtime::durable_tasks::SqliteTaskStore;
    use rc_runtime::session_store::{SESSION_DATABASE_FILE, profile_identity};
    use tempfile::TempDir;

    struct Fixture {
        dir: TempDir,
        profile_dir: std::path::PathBuf,
        store: SqliteTaskStore,
    }

    impl Fixture {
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
    }

    #[test]
    fn memory_window_journals_revises_albums_archive_restore_and_guards_forget() {
        let fixture = Fixture::new();
        let mut model = fixture.model();
        assert_eq!(model.open_home_window(), CommandOutcome::Ok);
        model.home.owner_name = "Slávek".into();
        assert!(model.home_create_owner());
        assert!(model.memory_open_window());
        assert!(model.memory_ui.open);
        assert_eq!(model.memory_ui.memories.len(), 0);
        // Create a journal entry voluntarily; nothing existed until the button was pressed.
        model.memory_start_journal();
        model.memory_ui.title_input = "Quiet afternoon".into();
        model.memory_ui.body_input = "Rain on the window and an unhurried hour.".into();
        model.memory_ui.tags_input = "home, rain".into();
        assert!(model.memory_save_editor());
        assert_eq!(model.memory_ui.memories.len(), 1);
        let memory_id = model.memory_ui.memories[0].id.clone();
        assert!(model.memory_select(&memory_id));
        assert_eq!(
            model
                .memory_ui
                .detail
                .as_ref()
                .unwrap()
                .entry
                .record_revision,
            1
        );
        // Revise with expected revision; revision history is preserved.
        model.memory_start_revision();
        model.memory_ui.body_input = "Rain, tea and an unhurried hour.".into();
        assert!(model.memory_save_editor());
        assert_eq!(
            model
                .memory_ui
                .detail
                .as_ref()
                .unwrap()
                .entry
                .record_revision,
            2
        );
        // Album-style browsing: create album, add memory, browse, remove item without forgetting.
        model.memory_ui.album_title_input = "Days worth keeping".into();
        assert!(model.memory_album_create());
        let album_id = model.memory_ui.selected_album.clone().unwrap();
        assert!(model.memory_album_select(&album_id));
        model.memory_ui.note_input = "first page".into();
        assert!(model.memory_album_add_selected());
        let view = model.memory_ui.album_view.as_ref().unwrap();
        assert_eq!(view.items.len(), 1);
        assert!(view.items[0].available);
        let item_id = view.items[0].item_id.clone();
        assert!(model.memory_album_remove_item(&item_id));
        assert_eq!(model.memory_ui.album_view.as_ref().unwrap().items.len(), 0);
        assert!(model.memory_search_reload_selected(&memory_id));
        // Put aside hides from ordinary search but stays browsable in the private archive.
        model.memory_ui.note_input = "maybe after winter".into();
        assert!(model.memory_put_selected_to_backend());
        assert_eq!(model.memory_ui.memories.len(), 0);
        assert_eq!(model.memory_ui.backend_items.len(), 1);
        let archived = model.memory_ui.backend_items[0].clone();
        assert_eq!(archived.backend_note.as_deref(), Some("maybe after winter"));
        // Restore explicitly; forgetting without confirmation is refused with no side effect.
        assert!(model.memory_restore_from_backend(&archived.id, archived.record_revision));
        assert_eq!(model.memory_ui.memories.len(), 1);
        model.memory_ui.confirm_forget = false;
        assert!(!model.memory_forget_selected());
        assert_eq!(
            model.memory_ui.error.as_ref().unwrap().0,
            "memory_confirmation_required"
        );
        assert!(model.memory_ui.detail.is_some());
        model.memory_ui.confirm_forget = true;
        assert!(model.memory_forget_selected());
        assert_eq!(model.memory_ui.memories.len(), 0);
        assert!(model.memory_ui.detail.is_none());
        // Time facts and export preview are available without inference.
        assert!(model.memory_ui.time_facts.is_some());
        let _ = model.memory_export_preview();
        assert!(model.memory_ui.export_preview.is_some());
    }
}
