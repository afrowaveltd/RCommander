//! Headless application model.
//!
//! Everything the user can do is expressed here as a method that mutates the
//! model and returns a [`CoreResult`] or a [`CommandOutcome`]. The egui layer is
//! a pure view over this state, which is what makes the behaviour testable
//! without a display.

pub mod actions;
pub mod activity;
pub mod agent_provider_tools;
pub mod agent_wait_tools;
pub mod agentworkspace;
pub mod ai;
pub mod ai_diagnostics;
pub mod ai_wizard;
/// Re-export of the sound kinds, so the model can name one without importing the whole desktop
/// module at every call site.
pub mod developer;
pub mod room;
pub mod task_wait_worker;
pub mod desktop_sound {
    pub use rc_core::desktop::Sound;
}
pub mod agentflow;
pub mod agentinbox;
pub mod bootstrap_backend;
pub mod bootstrap_runtime;
pub mod browser_board;
pub mod capabilities;
pub mod capability;
pub mod chat;
pub mod chat_recovery;
pub mod chatpane;
pub mod checkpoint;
pub mod columns;
pub mod commands;
pub mod continuation;
pub mod dialogs;
pub mod dir_picker;
pub mod durable_proposals;
pub mod egress;
pub mod file_transfers;
pub mod fonts;
pub mod git;
pub mod github_connections;
pub mod hf_bootstrap;
pub mod hf_browser;
pub mod hf_download;
pub mod hf_llama;
pub mod hf_register;
#[cfg(test)]
pub mod hf_scenario;
pub mod hf_storage;
pub mod hf_transport;
pub mod home;
pub mod household;
pub mod install;
pub mod local_service;
pub mod mcpservers;
pub mod mcptools;
pub mod memory;
pub mod orders;
pub mod panel_surfaces;
pub mod plugins;
pub mod policy;
pub mod preview_share;
pub mod privacy;
pub mod prompts;
pub mod provider_discovery_job;
pub mod provider_guide;
pub mod provider_inspection;
pub mod provider_verification_job;
pub mod remote;
pub mod remove;
pub mod reset;
pub mod reveal;
pub mod routing;
pub mod search;
pub mod sessions;
pub mod setup_assistant;
pub mod setup_guide;
pub mod souls;
pub mod sources;
pub mod surfaces;
pub mod toolkits;
pub mod workloadpane;
pub mod workloadrun;
pub mod workplace;
pub mod workplacepane;
pub mod workspacereview;
pub use panel_surfaces::PanelSurface;
use sources::{SourceAction, SourceMenuAction};
pub use surfaces::{FnKey, Surface};
pub mod context_indicator;
pub mod themes;
pub mod toolchat;
pub mod transfer;

use crate::i18n::{Direction, Strings};
use crate::ops_runner::OpHandle;
pub use crate::ops_runner::OpResult;
use rc_core::config::Settings;
use rc_core::drive::Space;
use rc_core::entry::{Entry, EntryKind};
use rc_core::error::{CoreError, CoreResult};
use rc_core::history::DirHistory;
use rc_core::keymap::{KeyMap, Shortcut};
use rc_core::listing::{Listing, ReadOptions};
use rc_core::location::Location;
use rc_core::mask::MaskSet;
use rc_core::quicksearch::QuickSearch;
use rc_core::secrets::{MemoryStore, SecretStore};
use rc_core::selection::Selection;
use rc_core::sorting::{SortField, SortSpec};
use rc_core::tabs::TabBar;

pub use dialogs::Dialog;
pub use dialogs::NewWorkloadState;
pub use dialogs::WorkloadApprovalState;
pub use dialogs::WorkloadRescueState;
pub use git::GitConfigGate;
pub use reset::{ResetReport, ResetScope};
pub use routing::ProviderKeyStatus;

/// Which of the two panels is meant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    Left,
    Right,
}

impl Side {
    pub fn other(self) -> Side {
        match self {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Side::Left => "left",
            Side::Right => "right",
        }
    }
}

/// How the file list is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewMode {
    /// Names only, wrapped in columns.
    Brief,
    /// Name, size, date, attributes.
    Full,
    /// Full plus the file comment.
    Comments,
    /// Thumbnails grid.
    Thumbnails,
    /// Flat list of a directory tree (branch view).
    Tree,
    /// Columns configured by the user.
    Custom,
}

impl ViewMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ViewMode::Brief => "brief",
            ViewMode::Full => "full",
            ViewMode::Comments => "comments",
            ViewMode::Thumbnails => "thumbnails",
            ViewMode::Tree => "tree",
            ViewMode::Custom => "custom",
        }
    }

    /// Parse a view-mode identifier (`brief`, `full`, `comments`, …).
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(text: &str) -> ViewMode {
        match text.trim().to_ascii_lowercase().as_str() {
            "brief" | "short" => ViewMode::Brief,
            "comments" => ViewMode::Comments,
            "thumbnails" | "thumbs" => ViewMode::Thumbnails,
            "tree" => ViewMode::Tree,
            "custom" => ViewMode::Custom,
            _ => ViewMode::Full,
        }
    }
}

/// One panel: a tab strip plus the listing, marks and history of the active tab.
#[derive(Clone, Debug)]
pub struct Panel {
    pub tabs: TabBar,
    /// Git status of the entries in the current listing (empty for plain folders).
    pub git_status: std::collections::HashMap<String, rc_git::StatusEntry>,
    /// Branch or revision shown in the header, for a Git panel.
    pub git_label: String,
    pub listing: Listing,
    pub selection: Selection,
    pub history: DirHistory,
    // Chronological navigation is separate from the deduplicated MRU list.
    back_locations: Vec<Location>,
    forward_locations: Vec<Location>,
    pub quick: QuickSearch,
    pub view_mode: ViewMode,
    /// Mask used to filter files (`*.*` = everything).
    pub mask_spec: String,
    /// Last read error, shown in the panel instead of entries.
    pub error: Option<String>,
    /// Path typed into the inline path editor (None = not editing).
    pub path_edit: Option<String>,
    /// Show the agent chat in this panel instead of the file list (Phase 16.1).
    ///
    /// The listing is untouched while the chat is shown, so switching back restores the directory,
    /// the cursor and the selection exactly.
    pub chat: bool,
    /// Show the workload status in this panel instead of the file list (Priority A1).
    ///
    /// The listing is untouched while the status view is shown, exactly as for the chat, and the
    /// two surfaces are mutually exclusive because one pane cannot be two things at once.
    pub workload: bool,
    /// Show the provider management view in this panel instead of the file list (priority 7).
    ///
    /// The listing is untouched while it is shown, exactly as for the chat and the workload status,
    /// and the three surfaces are mutually exclusive because one pane cannot be three things.
    pub providers: bool,
    /// Show the Capacity & Billing view in this panel instead of the file list (priority 1).
    pub billing: bool,
    /// Show the Model Library in this panel instead of the file list (Phase 39.3–39.5).
    ///
    /// The listing stays loaded behind it, exactly as for the other management views, and the five
    /// surfaces are mutually exclusive because one pane cannot be five things.
    pub library: bool,
    /// Show the read-only Workplace (agents, tasks and background operations) in this panel.
    pub workplace: bool,
    /// Show an agent activity terminal view in this panel.
    pub activity: bool,
    /// Which agent process this panel's activity view shows (independent per panel).
    pub activity_process: Option<String>,
    /// Show a delivered shared preview in this panel.
    pub shared_preview: bool,
    pub shared_preview_id: Option<String>,
}

impl Panel {
    /// Create a panel showing `location`.
    pub fn new(location: Location, settings: &Settings) -> Self {
        let mask_spec = settings.display.file_mask.clone();
        let view_mode = ViewMode::from_str(&settings.display.view_mode);
        let sort = SortSpec {
            dirs_first: settings.display.dirs_first,
            natural: settings.display.natural_sort,
            ..SortSpec::default()
        };
        let read_options = default_read_options(settings);
        let listing = Listing::read(&location, &read_options, sort).unwrap_or_else(|_| {
            Listing::from_entries(location.clone(), Vec::new(), &read_options, sort)
        });
        let mut history = DirHistory::new(settings.history_length);
        if let Some(p) = location.as_path() {
            history.record(p.to_path_buf(), None, 0);
        }
        Panel {
            tabs: TabBar::new(location),
            git_status: std::collections::HashMap::new(),
            git_label: String::new(),
            listing,
            selection: Selection::new(),
            history,
            back_locations: Vec::new(),
            forward_locations: Vec::new(),
            quick: QuickSearch::new(),
            view_mode,
            mask_spec,
            error: None,
            path_edit: None,
            chat: false,
            workload: false,
            providers: false,
            billing: false,
            library: false,
            workplace: false,
            activity: false,
            activity_process: None,
            shared_preview: false,
            shared_preview_id: None,
        }
    }

    pub fn location(&self) -> &Location {
        self.listing.location()
    }

    pub fn entries(&self) -> &[Entry] {
        self.listing.entries()
    }

    pub fn cursor(&self) -> usize {
        self.listing.cursor()
    }

    pub fn cursor_entry(&self) -> Option<&Entry> {
        self.listing.cursor_entry()
    }

    /// The entry under the cursor, ignoring the `..` pseudo row.
    pub fn current(&self) -> Option<&Entry> {
        self.cursor_entry().filter(|e| e.name != "..")
    }

    /// Whether the panel has an earlier chronological visit.
    pub fn can_go_back(&self) -> bool {
        !self.back_locations.is_empty()
    }

    /// Whether the panel has a later chronological visit.
    pub fn can_go_forward(&self) -> bool {
        !self.forward_locations.is_empty()
    }

    fn record_navigation(&mut self, target: &Location, capacity: usize) {
        if self.location() == target {
            return;
        }
        // Remote locations are tied to a live session, not merely a path.
        // Do not replay a stale remote identity via the current connection.
        if self.location().is_remote() || target.is_remote() {
            self.clear_navigation_history();
            return;
        }
        let previous = self.location().clone();
        self.back_locations.push(previous);
        if self.back_locations.len() > capacity.max(1) {
            let excess = self.back_locations.len() - capacity.max(1);
            self.back_locations.drain(..excess);
        }
        self.forward_locations.clear();
    }

    pub fn clear_navigation_history(&mut self) {
        self.back_locations.clear();
        self.forward_locations.clear();
    }

    pub fn sort(&self) -> SortSpec {
        self.listing.sort_spec()
    }

    pub fn read_options(&self, settings: &Settings) -> ReadOptions {
        file_list_options(settings, &self.mask_spec)
    }

    /// Open a location whose entries come from somewhere other than the file system.
    ///
    /// A plugin source lists its own items; everything the panel does with them — cursor, sorting,
    /// marks, tabs — is the same code as a directory, which is why this is a small function and not
    /// a second panel implementation.
    pub fn open_with_entries(
        &mut self,
        location: Location,
        entries: Vec<Entry>,
        settings: &Settings,
    ) -> CoreResult<()> {
        let opts = self.read_options(settings);
        let sort = self.sort();
        self.git_status.clear();
        self.git_label.clear();
        self.record_navigation(&location, settings.history_length);
        self.listing = Listing::from_entries(location.clone(), entries, &opts, sort);
        self.error = None;
        self.selection.clear();
        self.quick.reset();
        self.tabs.set_active_location(location);
        Ok(())
    }

    /// Re-read the current directory, keeping the marks that still apply.
    pub fn reread(&mut self, settings: &Settings) -> CoreResult<()> {
        self.listing
            .set_mask(MaskSet::parse_or_all(&self.mask_spec).unwrap_or_default());
        let result = self.listing.reread();
        self.selection.retain_existing(self.listing.entries());
        match &result {
            Ok(()) => self.error = None,
            Err(e) => self.error = Some(e.to_string()),
        }
        self.apply_display_options(settings);
        result
    }

    /// Apply the hidden/parent/format options from settings to the listing.
    pub fn apply_display_options(&mut self, settings: &Settings) {
        let opts = self.read_options(settings);
        self.listing.set_show_hidden(opts.show_hidden);
        self.view_mode = ViewMode::from_str(&settings.display.view_mode);
    }

    /// Change the sort order of the panel.
    pub fn set_sort(&mut self, spec: SortSpec) {
        self.listing.resort(spec);
    }

    /// Sort by a field, toggling the direction when the field is already active.
    pub fn sort_by(&mut self, field: SortField) {
        let current = self.sort();
        let spec = if current.field == field {
            current.reversed()
        } else {
            SortSpec {
                field,
                reversed: false,
                ..current
            }
        };
        self.listing.resort(spec);
    }

    /// Move the cursor by `delta` rows.
    pub fn move_cursor(&mut self, delta: isize, wrap: bool) {
        self.listing.move_cursor(delta, wrap);
    }

    pub fn set_cursor(&mut self, index: usize) {
        self.listing.set_cursor(index);
    }

    /// Jump to the first/last row.
    /// Move to the top of the list's content.
    ///
    /// The `..` row is first in the list but is a navigation action rather than content, so Home
    /// lands on the first real entry; one step up from there reaches the row, which keeps Home and
    /// End symmetric about the files the user is actually working with.
    pub fn cursor_home(&mut self) {
        let row = self
            .listing
            .entries()
            .iter()
            .position(|entry| entry.name != "..")
            .unwrap_or(0);
        self.listing.set_cursor(row);
    }

    pub fn cursor_end(&mut self) {
        let n = self.listing.len();
        self.listing.set_cursor(n.saturating_sub(1));
    }

    /// Page up/down by a number of rows.
    pub fn page(&mut self, rows: usize, down: bool) {
        let delta = rows as isize * if down { 1 } else { -1 };
        self.listing.move_cursor(delta, false);
    }

    /// Mark or unmark the entry under the cursor and advance (the `Space` key).
    pub fn toggle_and_advance(&mut self) {
        if let Some(e) = self.current().cloned() {
            self.selection.toggle(&e.name);
            self.move_cursor(1, false);
        } else {
            self.move_cursor(1, false);
        }
    }

    /// Mark or unmark the entry under the cursor without moving (`Insert`).
    pub fn toggle_current(&mut self) {
        if let Some(e) = self.current() {
            let name = e.name.clone();
            self.selection.toggle(&name);
        }
    }

    /// Entries that an operation should act on: the marks, or the cursor row.
    pub fn operation_targets(&self) -> Vec<Entry> {
        let marked = self.selection.selected_entries(self.entries());
        if !marked.is_empty() {
            return marked.into_iter().cloned().collect();
        }
        self.current().cloned().into_iter().collect()
    }

    /// Marks as name list (for the status line and MCP).
    pub fn selected_names(&self) -> Vec<String> {
        self.selection
            .selected_entries(self.entries())
            .into_iter()
            .map(|e| e.name.clone())
            .collect()
    }

    /// Number of marks and the bytes they add up to.
    pub fn selection_stats(&self) -> (usize, u64) {
        self.listing.selection_statistics(&self.selection)
    }

    /// Status text: `1 234 k in 2 files, 5 dirs` style summary.
    pub fn statistics(&self) -> (usize, usize, u64) {
        self.listing.statistics()
    }

    /// Quick-search keystroke handling; returns the index to jump to.
    pub fn quick_search_push(&mut self, ch: char) -> Option<usize> {
        let names = self.listing.name_list();
        let cursor = self.cursor();
        let hit = self.quick.push(ch, &names, cursor);
        if let Some(i) = hit {
            self.set_cursor(i);
        }
        hit
    }

    /// Switch the tab and re-read.
    pub fn activate_tab(&mut self, index: usize, settings: &Settings) -> CoreResult<()> {
        if !self.tabs.activate(index) {
            return Err(CoreError::Invalid(format!("no tab {index}")));
        }
        let loc = self.tabs.active().location.clone();
        self.open(loc, settings)
    }

    /// Open a location in the active tab. Archive locations are listed through
    /// the archive backend, everything else through the file system.
    pub fn open(&mut self, location: Location, settings: &Settings) -> CoreResult<()> {
        let opts = self.read_options(settings);
        let sort = self.sort();
        // `branches/main` is not a directory inside a tree: it names a revision, so
        // the panel switches to that revision's root instead.
        let location = normalise_git_location(location);
        let listing = if location.is_git() {
            let listing = crate::git_bridge::read_listing(&location).map_err(CoreError::Invalid)?;
            self.git_status = listing.status;
            self.git_label = listing.label;
            Listing::from_entries(location.clone(), listing.entries, &opts, sort)
        } else {
            self.git_status.clear();
            self.git_label.clear();
            match crate::archive_bridge::read_archive_listing(&location) {
                Some(result) => {
                    let entries = result.map_err(CoreError::Invalid)?;
                    Listing::from_entries(location.clone(), entries, &opts, sort)
                }
                None => Listing::read(&location, &opts, sort)?,
            }
        };
        self.record_navigation(&location, settings.history_length);
        self.listing = listing;
        self.error = None;
        self.selection.clear();
        self.quick.reset();
        self.tabs.set_active_location(location.clone());
        if let Some(p) = location.as_path() {
            self.history
                .record(p.to_path_buf(), None, chrono::Local::now().timestamp());
        }
        Ok(())
    }
}

/// Whether the audit log is switched on in the settings.
fn settings_audit_enabled(model: &Model) -> bool {
    model.settings.agent.audit
}

/// Turn `<root>/branches/<name>` into a location for that revision.
fn normalise_git_location(location: Location) -> Location {
    if !location.is_git() {
        return location;
    }
    let Some((root, rev, path)) = location.git_parts() else {
        return location;
    };
    if !rev.is_empty() {
        return location;
    }
    if let Some((folder, name)) = path.split_once('/')
        && crate::git_bridge::is_virtual_folder(folder)
    {
        let base = Location::git(root, "", folder);
        if let Some(inner) = crate::git_bridge::location_for_reference(&base, folder, name) {
            return inner;
        }
    }
    location
}

/// The whole application state.
pub struct Model {
    pub settings: Settings,
    pub strings: Box<dyn Strings>,
    pub keymap: KeyMap,
    pub left: Panel,
    pub right: Panel,
    pub focus: Side,
    /// Modal dialog stack; only the last one is interactive.
    pub dialogs: Vec<Dialog>,
    pub status: String,
    /// Command line content below the panels.
    pub command_line: String,
    pub command_history: Vec<String>,
    pub viewer: Option<ViewerState>,
    pub editor: Option<EditorState>,
    pub help: Option<HelpState>,
    pub quit_requested: bool,
    /// Free space of the active panel's volume, refreshed by the view.
    pub free_space: Option<Space>,
    /// The volume selector's last reading, shared by both panels.
    ///
    /// The selector's rows carry free space, and asking a network mount for it can block until the
    /// mount answers or times out. Measuring once every few seconds instead of once per rendered
    /// frame is what keeps one unreachable share from stalling the window; asking for a fresh
    /// reading on an explicit refresh or after a volume is opened keeps it current.
    pub volumes: rc_core::drive::VolumeCache,
    /// Files marked in the *inactive* panel are the default copy targets.
    pub last_error: Option<String>,
    /// Connected remote panels, indexed by [`Side`].
    pub remote_sessions: [Option<remote::RemoteSession>; 2],
    /// Quick-view panel is shown instead of the inactive panel (`Ctrl+Q`).
    pub quick_view: bool,
    /// Directory tree panel replaces the inactive panel.
    pub tree_view: bool,
    /// Running background delete operations (legacy OpHandle worker).
    pub transfers: Vec<OpHandle>,
    /// Durable file-transfer queue service (schema v20) shared by foreground, background and API.
    pub file_transfer_service: Option<rc_runtime::file_transfers::FileTransferService>,
    /// Latest lightweight file-transfer job summaries for list/manager refresh.
    pub file_transfer_summaries: Vec<rc_runtime::file_transfers::FileTransferJobSummary>,
    /// On-demand full job details (exception panels and user-expanded drill-down only).
    pub file_transfer_jobs: Vec<rc_runtime::file_transfers::FileTransferJob>,
    /// Job ids whose full detail rows the user chose to expand in the manager.
    pub(crate) transfer_detail_expanded: std::collections::BTreeSet<u64>,
    /// Session-started jobs whose detail stays available until dismissed (preserves the old
    /// foreground/background review contract without loading boot history trees).
    pub(crate) transfer_detail_retained: std::collections::BTreeSet<u64>,
    /// Terminal jobs already reported on the status line.
    pub reported_transfer_jobs: std::collections::BTreeSet<u64>,
    /// Terminal jobs dismissed from the manager window (durable evidence is kept in SQLite).
    pub dismissed_transfer_jobs: std::collections::BTreeSet<u64>,
    /// Last time the durable transfer snapshots were refreshed from SQLite.
    pub(crate) last_transfer_poll: Option<std::time::Instant>,
    /// Planning/persistence jobs running off the GUI thread (F5/F6 dialog path).
    pub(crate) pending_transfer_plans: Vec<file_transfers::PendingTransferPlan>,
    /// Test-only: simulate a failed transfer snapshot refresh.
    pub(crate) file_transfers_refresh_fail_for_test: bool,
    /// Counter for operation ids.
    pub next_job_id: u64,
    /// The MCP client panel is open.
    pub show_agent_panel: bool,
    /// The agent chat window is open (Phase 16.1).
    pub show_chat_panel: bool,
    /// Where the conversation will return when its native window closes.
    pub(crate) detached_chat_origin: Option<chatpane::ChatPlacement>,
    /// The workload status window is open (Priority A1).
    ///
    /// Separate from a panel already showing the status view: the panel and the window are two
    /// places for the same durable view, and opening one must not close the other.
    pub show_workload_window: bool,
    /// The provider management window is open (priority 7).
    pub show_providers_window: bool,
    /// The Capacity & Billing window is open (priority 1).
    pub show_billing_window: bool,
    /// The Model Library window is open (Phase 39.3–39.5).
    pub show_library_window: bool,
    pub show_workplace_window: bool,
    /// CORE.UX.1 agent activity area, structured prompts and internal terminal views.
    pub activity: activity::ActivityUiState,
    pub activity_cancellation: rc_runtime::agent_activity::ActivityCancellationRegistry,
    pub show_activity_window: bool,
    pub activity_window_process: Option<String>,
    /// CORE.UX.1 bidirectional shared previews.
    pub preview_share: preview_share::PreviewShareUiState,
    pub show_shared_preview_window: bool,
    pub shared_preview_window_id: Option<String>,
    /// Token House residence window is open (Milestone 2E.10).
    pub show_home_window: bool,
    /// Hugging Face model storage / onboarding window.
    pub show_hf_storage: bool,
    /// Hugging Face Hub search/detail window.
    pub show_hf_browser: bool,
    pub hf_browser: hf_browser::HfBrowserUi,
    pub hf_download: hf_download::HfDownloadUi,
    pub hf_register: hf_register::HfRegisterUi,
    pub hf_llama: hf_llama::HfLlamaUi,
    pub hf_bootstrap: hf_bootstrap::HfBootstrapUi,
    pub hf_storage: hf_storage::HfStorageUi,
    pub hf_storage_mode: Option<hf_storage::HfStorageMode>,
    pub directory_picker: dir_picker::DirectoryPickerUi,
    /// Test-only local Hub/download endpoint override (loopback fixtures).
    #[cfg(test)]
    pub hf_fixture: Option<hf_download::HfFixture>,
    #[cfg(test)]
    pub hf_runtime_evidence: Option<Vec<rc_huggingface::gguf::RuntimeEvidence>>,
    #[cfg(test)]
    pub hf_register_hardware: Option<rc_huggingface::gguf::HardwareEvidence>,
    #[cfg(test)]
    pub hf_register_backend_override: Option<std::sync::Arc<dyn hf_register::HfRegisterBackend>>,
    #[cfg(test)]
    pub hf_llama_program_override: Option<std::path::PathBuf>,
    #[cfg(test)]
    pub hf_bootstrap_inventory_override: Option<rc_runtime::bootstrap::SystemInventory>,
    pub runtime_manager: bootstrap_runtime::RuntimeManagerUi,
    /// Test/packaging seams for deterministic runtime management.
    pub runtime_catalog_override: Option<rc_runtime::runtime_distribution::TrustedRuntimeCatalog>,
    pub runtime_package_source_override: Option<std::path::PathBuf>,
    pub runtime_bundled_root_override: Option<std::path::PathBuf>,
    pub runtime_discovery_override: Option<bool>,
    /// The reviewed installation window is open (Phase 39.4).
    pub show_install_window: bool,
    /// The installation under review, while its window is open.
    pub install_draft: Option<crate::model::install::InstallDraft>,
    /// The removal window is open (Phase 39.4).
    pub show_remove_window: bool,
    /// The removal under review, while its window is open.
    pub removal_draft: Option<crate::model::remove::RemovalDraft>,
    /// A reveal that has not settled yet (Phase 42.2).
    pub reveal_pending: Option<crate::model::reveal::PendingReveal>,
    /// Catalogue models whose removal is in flight.
    ///
    /// The other half of the race with admission: a workload cannot start on a model while its removal is
    /// being submitted, exactly as a removal cannot run while a workload uses it.
    pub removal_in_flight: std::collections::BTreeSet<String>,
    /// The installation in flight, if one is running.
    pub install_job: Option<crate::model::install::InstallJob>,
    /// Which rows the library shows. View state: it belongs to looking, not to the configuration.
    pub library_filter: rc_runtime::model_library::Filter,
    /// How the library orders its rows.
    pub library_sort: rc_runtime::model_library::Sort,
    /// Whether the library shows the technical evidence beside each row.
    ///
    /// Off by default and remembered: progressive disclosure means the ordinary row stays readable and
    /// the evidence is one deliberate action away, not that it is hidden.
    pub library_show_advanced: bool,
    /// The reviewed automatic assignment, while the owner is looking at one (39.10).
    ///
    /// `None` means no review is open. The proposal itself lives here rather than in a settings field,
    /// because a proposal is not configuration until the owner confirms it.
    pub assignment_review: Option<crate::ui::assignment_review::AssignmentReview>,
    /// The automatic-handover allowance each workload has used in this application run.
    ///
    /// Kept here rather than created per click, so the bounded allowance means what it says: one
    /// workload can move once in a session, and a second press cannot walk it through a list of
    /// providers. The ledger is memory-only by design — the *durable* protection against returning
    /// to a failed destination is `Workload.handovers`, which survives a restart.
    pub workload_handovers:
        std::collections::BTreeMap<String, rc_runtime::workload_run::HandoverLedger>,
    /// The workload runs this application owns, one per workload (Priority 1).
    ///
    /// The registry is the one place that answers "may this workload run now", so a double press, a
    /// second panel or a detached window cannot start the same work twice. Closing a view does not
    /// touch it: the worker owns the durable record and its lease, and only an explicit stop does.
    pub workload_runs: rc_runtime::workload_exec::RunRegistry,
    /// Approval questions a running workload is waiting for (priority 1).
    pub workload_approvals: workloadrun::WorkloadApprovals,
    /// Cached desktop Agent Task Board and live workflow draft/selection state.
    pub agent_ui: agentflow::AgentUiState,
    /// Desktop Task Board Agent Browser activity, permission and session state.
    pub browser_board: browser_board::BrowserBoardState,
    /// Set once the application begins an orderly shutdown; no new agent rounds start.
    pub agent_shutting_down: bool,
    /// Background scheduler worker; UI actions never block on provider transport.
    pub agent_job: Option<agentflow::AgentJob>,
    /// A proposal request running on a worker thread (priority 2).
    pub proposal_job: Option<workloadrun::ProposalJob>,
    /// Balances the application has read, with when each was taken (priority 1 of the next
    /// assignment). Kept on the model so the view can show a reading's age instead of pretending it
    /// is current.
    pub balance_readings: Vec<workloadrun::BalanceReadingRow>,
    /// A balance read running on a worker thread.
    pub balance_job: Option<workloadrun::BalanceJob>,
    /// What this session observed about each local engine's lifecycle, by connection id.
    ///
    /// Only an explicit check or a start writes here, which is why opening the Providers view sends no
    /// request anywhere and a state the owner has not asked about stays absent rather than guessed.
    pub service_states: std::collections::BTreeMap<String, rc_runtime::local_service::ServiceState>,
    /// The lifecycle job in flight: an identification, a reviewed plan, or a supervised start.
    pub service_job: Option<local_service::ServiceJob>,
    /// The local service this application started and supervises (LIS.3).
    ///
    /// Dropping it stops the service, so an engine RCommander started is an engine RCommander stops;
    /// an engine the owner started is not reachable from here at all.
    pub service_running: Option<rc_runtime::local_service::Supervised>,
    /// The connection owning [`Self::service_running`], so "started here" is answerable.
    pub service_owned: Option<String>,
    /// The connection whose reviewed start is running right now.
    pub service_starting_connection: Option<String>,
    /// True when the owner also asked this review to authorize automatic startup.
    pub service_review_automatic: bool,
    /// Test seam for the lifecycle's identity reads (see `local_service::service_probe`).
    ///
    /// Production leaves this empty and every read goes over the scoped HTTP transport.
    pub service_probe_override:
        Option<std::sync::Arc<dyn crate::model::local_service::ProbeFactory + Send + Sync>>,
    /// A provider recovery in progress, with the turn it is recovering (Phase 43.1).
    ///
    /// The request inside it is frozen at the moment of failure, so a service that takes two minutes
    /// to load cannot deliver a different message than the one that was asked. Only one recovery runs
    /// at a time: a second failed turn is reported rather than queued behind an unknown wait.
    pub chat_recovery: Option<chat_recovery::ChatRecovery>,
    /// Connections this session already offered a start for, so a repeated failure is not nagged.
    ///
    /// An offer is made once per connection: the owner who dismissed it has answered, and a dialog on
    /// every failed message would be a window that keeps asking the same question.
    pub service_offer_done: std::collections::BTreeSet<String>,
    /// Running search, if any.
    pub search_job: Option<search::SearchJob>,
    /// The background transfer manager window is open.
    pub show_transfer_manager: bool,
    /// Selection captured by "save selection" (in-memory restore).
    pub saved_selection: Option<Selection>,
    /// Text the view layer should put on the clipboard (drained every frame).
    pub clipboard: Vec<String>,
    /// Settings changed since they were last written to disk.
    pub settings_dirty: bool,
    /// Where connection credentials are kept. Defaults to an in-memory store, so
    /// nothing is written to disk until the user unlocks the encrypted file.
    pub secrets: Box<dyn SecretStore>,
    /// Cached provider-key storage status per connection id, refreshed explicitly by the UI
    /// on open/rebind/wallet change. It never holds key material.
    pub provider_key_statuses: std::collections::BTreeMap<String, ProviderKeyStatus>,
    /// Monotonic generation used to ignore stale wallet status results.
    pub provider_key_generation: u64,
    /// Owner-scoped GitHub connection state shared with the research host.
    pub github_connections: github_connections::GitHubConnections,
    /// Master passphrase of the encrypted store, kept in memory for this session
    /// only so newly remembered passwords can be written out immediately.
    pub secret_passphrase: Option<String>,
    /// Secrets waiting for the store to be unlocked: `(account, secret)`.
    pub pending_secrets: Vec<(String, String)>,
    /// Override of the encrypted store location (tests, portable installs).
    pub secrets_path_override: Option<std::path::PathBuf>,
    /// Override of the per-user config directory (tests, portable installs).
    pub config_dir_override: Option<std::path::PathBuf>,
    /// Saved connection profiles (`sessions.toml`), loaded lazily.
    pub sessions_store: rc_core::sessions::SessionStore,
    /// The session store changed on disk since it was loaded.
    pub sessions_dirty: bool,
    /// A connection attempt running on a worker thread.
    pub connect_job: Option<sessions::ConnectJob>,
    /// Where to send the answer to the host-identity question a connection worker is
    /// blocked on. `None` when no worker is waiting.
    pub(crate) pending_trust: Option<std::sync::mpsc::SyncSender<rc_remote::HostTrustDecision>>,
    /// The user's Git configuration, loaded only after approval.
    pub git_config: Option<rc_git::GitConfig>,
    /// Cached model list of the configured provider, for the model picker.
    pub ai_models: ai::AiModelCache,
    /// Provider override (tests, future provider selection).
    pub ai_provider: Option<std::sync::Arc<dyn rc_llm::Provider>>,
    /// Transport override for routed chat (tests); the real one is `LlmBackend`.
    pub ai_backend: Option<std::sync::Arc<dyn rc_runtime::Backend>>,
    /// The durable token ledger, loaded from this profile's catalogue on first use.
    ///
    /// Shared with the worker thread that dispatches a chat request, so the reservation is taken
    /// and reconciled exactly where the request runs.
    pub quota_ledger: Option<std::sync::Arc<std::sync::Mutex<rc_core::quota::QuotaLedger>>>,
    /// Why the ledger could not be loaded, so a broken profile is reported instead of ignored.
    pub quota_ledger_error: Option<String>,
    /// Connector override for MCP discovery (tests); the real one is the MCP client.
    pub mcp_connector_override: Option<std::sync::Arc<dyn crate::model::mcpservers::McpConnector>>,
    /// Transport override for tool calls (tests); the real one multiplexes built-in tools and
    /// the MCP client.
    pub chat_tool_transport: Option<std::sync::Arc<dyn rc_runtime::ToolTransport>>,
    /// The MCP sessions this working context keeps open.
    ///
    /// Held here, not in the per-answer transport: a document opened for one message has to still
    /// be open for the next one. Cleared when the conversation is cleared, and ended explicitly
    /// from the MCP page.
    pub(crate) mcp_sessions: toolchat::McpSessions,
    craft_acquisition: toolchat::CraftAcquisition,
    /// Built-in tool registry override (tests); the real one reads this host.
    pub(crate) native_tools: Option<rc_runtime::native::NativeTools>,
    /// Invalidated whenever a restrictive authorization change makes a worker snapshot stale.
    pub(crate) chat_authorization_invalidated: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Tool questions waiting for the owner's answer, by id.
    tool_questions: std::collections::BTreeMap<u64, toolchat::ToolApprovalReply>,
    /// Audit lines from a chat worker thread, drained into the real log by the UI thread.
    pub chat_audit: (
        std::sync::mpsc::Sender<crate::model::toolchat::AuditLine>,
        Option<std::sync::mpsc::Receiver<crate::model::toolchat::AuditLine>>,
    ),
    /// The last answer of a model test, so the dialog can show it.
    pub last_ai_reply: Option<ai::AiTestResult>,
    /// Terminal error from the last model probe, retained in the picker.
    pub last_ai_test_error: Option<String>,
    /// A model test running on a worker thread.
    pub ai_test_job: Option<ai::AiTestJob>,
    pub(crate) verification_gate: rc_runtime::model_verification::VerificationGate,
    /// Scoped permissions for the agent-facing provider/setup/resource inspection tools (2C).
    /// Shared live with chat workers so revocation is immediate for follow-up calls and pending
    /// results.
    pub agent_tool_permissions: rc_core::agent_tools::AgentToolPermissions,
    /// Runtime-owned typed repair proposals prepared by authorized agents (2C.1), with their
    /// owner-review state. Shared live with chat worker contexts; never persisted.
    pub agent_proposal_registry: rc_runtime::agent_provider_tools::AgentProposalRegistry,
    /// Authoritative durable proposal store when the profile session database opened cleanly.
    pub durable_proposal_store:
        Option<std::sync::Arc<rc_runtime::durable_proposals::SqliteProposalStore>>,
    /// Secret-free categorization when the durable database could not be opened.
    pub durable_storage_failure: Option<rc_runtime::session_store::StorageFailure>,
    /// Proposal ids loaded from disk during this startup (prepared in an earlier session).
    pub durable_recovered_ids: std::collections::BTreeSet<String>,
    /// Durable task store sharing the profile session database (Milestone 2E.2).
    pub durable_task_store: Option<rc_runtime::durable_tasks::SqliteTaskStore>,
    /// Result of the one startup task/attempt reconciliation pass.
    pub durable_task_reconcile_report: Option<rc_runtime::durable_tasks::ReconciliationReport>,
    /// Shared deterministic waiting service over the profile task store (Milestone 2E.3). It
    /// observes supported conditions without model inference; the GUI only schedules ticks.
    pub task_wait_service: Option<rc_runtime::task_wait_service::TaskWaitService>,
    /// Single bounded background worker for waiting-service ticks (Milestone 2E.4). Keeps slow
    /// filesystem/process observations off the render thread; no thread per waiting record.
    pub task_wait_worker: Option<task_wait_worker::TaskWaitWorker>,
    /// Last wall-clock second when the GUI polled the waiting service.
    pub task_wait_last_poll_at: Option<i64>,
    /// Next persisted scheduler due slot, used only to schedule the GUI wake-up timer.
    pub task_wait_next_due_at: Option<i64>,
    /// Profile directory holding large evidence files referenced by task evidence records.
    pub task_evidence_root: Option<std::path::PathBuf>,
    /// Read-only selection and filter state of the native Workplace view.
    pub workplace: workplace::WorkplaceState,
    /// KIT.1 native activity-toolkit panel state.
    pub toolkit: toolkits::ToolkitUiState,
    pub capability: capability::CapabilityUiState,
    /// Token House corridor/room view state (Milestone 2E.10); view state only.
    pub home: home::HomeUi,
    pub memory_ui: crate::model::memory::MemoryUiState,
    pub orders_ui: crate::model::orders::OrderUiState,
    pub(crate) home_residence_service: Option<rc_runtime::residence::ResidenceService>,
    /// Cached active household runtime (holds the portable-storage lease while the app runs).
    pub(crate) household_runtime_cache:
        std::sync::Mutex<Option<rc_runtime::household::HouseholdRuntime>>,
    /// Test seam for isolated residence fixtures; never set in production.
    #[cfg(test)]
    pub home_residence_override: Option<rc_runtime::residence::ResidenceService>,
    /// Read-only progress of the complete paginated startup proposal recovery run.
    pub durable_recovery_status: Option<durable_proposals::ProposalRecoveryStatus>,
    /// Keyset cursor inside the current recovery phase (session state; the durable copy lives in
    /// `proposal_recovery_runs` and is written after every bounded page).
    pub durable_recovery_cursor: Option<String>,
    /// Recovery transition failures retained for diagnostics without blocking manual recovery.
    pub durable_recovery_errors:
        std::collections::BTreeMap<String, rc_runtime::session_store::StorageFailure>,
    /// Per-process nonce mixed into in-memory credential evidence so a restart cannot mistake a
    /// reset generation counter for unchanged credentials.
    pub durable_boot_nonce: String,
    /// Test-only interruption boundary for the apply/revert protocol.
    pub durable_apply_test_interrupt: Option<String>,
    /// Optional contextual Setup Guide assistant session state (2D.1). Runtime-only; opening
    /// the Guide is passive and no inference starts until the owner explicitly sends a question.
    pub setup_assistant: setup_assistant::SetupAssistantState,
    /// Capability policy for everything with side effects (Phase 16.0).
    pub policy: rc_core::policy::Policy,
    /// Append-only trail of what was allowed, refused and approved.
    ///
    /// Shared with the egress broker so a local decision and the exchange it
    /// permitted land in one verified hash chain.
    pub audit: rc_core::audit::SharedAudit,
    /// The application's one egress authority for outbound exchanges.
    pub egress: std::sync::Arc<crate::model::egress::AppEgress>,
    /// A push started by "commit on save", running on a worker thread.
    pub git_push_job: Option<git::GitNetJob>,
    /// Colour themes found on disk plus the built-ins.
    pub theme_set: rc_core::theme::ThemeSet,
    /// Where themes are read from (tests and portable installs point elsewhere).
    pub themes_dir_override: Option<std::path::PathBuf>,
    /// The agent chat (Phase 16.1).
    pub chat_session: chat::ChatSession,
    /// A live project transfer preview awaiting owner consent (CHAT.3a.1).
    pub pending_transfer: Option<transfer::PendingTransfer>,
    /// Inventory and destination of the latest live transfer for permission-checked lookup.
    pub transfer_lookup: Option<transfer::TransferLookupState>,
    /// Cached compact context-occupancy indicator for the live chat (CHAT.3b).
    pub(crate) context_indicator_cache: Option<context_indicator::ContextIndicatorCache>,
    /// Lease-held transfer currently being processed by a chat/room provider turn.
    pub(crate) active_transfer: Option<transfer::ActiveTransfer>,
    /// True from transfer approval until its provider turn terminates; blocks automatic retries.
    pub(crate) transfer_turn_fenced: bool,
    /// The rolling chat recovery store, attached by the window at boot.
    ///
    /// `None` in headless models and tests: only the desktop composition root turns persistence on,
    /// so a test that builds a model never writes to the owner's profile.
    pub chat_recovery_store: Option<rc_core::chat_recovery::ChatRecoveryStore>,
    /// When the last automatic recovery save happened, and what it contained.
    pub(crate) chat_recovery_saved: Option<std::time::Instant>,
    pub(crate) chat_recovery_hash: u64,
    /// The last recovery error already reported, so a failing disk does not fill the status line.
    pub(crate) chat_recovery_error: Option<String>,
    /// Requests from a running `rcommander mcp` client waiting for this window's answer.
    pub bridge_requests: std::collections::HashMap<u64, rc_agent::bridge::IncomingRequest>,
    /// Requests that arrived while another dialog was open.
    pub bridge_backlog: std::collections::VecDeque<(
        policy::PendingApproval,
        rc_core::policy::Request,
        String,
        u64,
    )>,
    /// Id for the next bridge request.
    pub next_bridge_id: u64,
    /// Fonts found on this machine, scanned on first use.
    pub fonts: Vec<rc_core::font::FontFile>,
    /// Whether the font scan has happened.
    pub fonts_scanned: bool,
    /// Font choices that could not be loaded, so the options page can say which one failed.
    pub font_problems: Vec<String>,
    /// Custom font roles installed on the egui context in the last theme pass.
    pub installed_font_roles: Vec<String>,
    /// The two-panel Setup Guide state (POL.0c.2), inactive until opened.
    pub setup_guide: setup_guide::SetupGuideState,
    /// Background active provider verification shared by the Guide and Providers view.
    pub provider_verification_job: Option<provider_verification_job::ProviderVerificationJob>,
    /// Per-connection interactive discovery jobs (worker listing + validated owner merge).
    pub provider_discovery_jobs:
        std::collections::BTreeMap<String, provider_discovery_job::ProviderDiscoveryJob>,
    /// Monotonic attempt id shared by provider jobs (never reused within a process).
    pub provider_job_attempt_seq: u64,
    /// One process-local resource coordinator shared by verification and the Guide overview.
    pub resource_coordinator:
        std::sync::Arc<std::sync::Mutex<rc_runtime::resource_coordination::ResourceCoordinator>>,
    /// Test seam for deterministic resource measurements; production reads the machine.
    pub resource_snapshot_override: Option<rc_runtime::resource_coordination::ResourceSnapshot>,
    /// Test seam for deterministic queue clocks; production uses wall-clock seconds.
    pub resource_clock_override: Option<u64>,
    /// Last observed provider surface mode per connection (for diagnostics, never guessed).
    pub provider_surfaces:
        std::cell::RefCell<std::collections::BTreeMap<String, rc_llm::ProviderSurface>>,
    /// The prompt catalogue: built-in prompts plus the user's own (Phase 16.16).
    pub prompts: rc_core::prompt::Catalogue,
    /// Whether the catalogue has been read yet.
    pub prompts_loaded: bool,
    /// State of the prompt picker in the chat.
    pub prompt_picker: prompts::PromptPicker,
    /// The prompt editor on the Prompts page (Phase 16.17b).
    pub prompt_editor: prompts::PromptEditor,
    /// A message the user should not miss (error, finished work).
    pub alert: Option<Alert>,
    /// The open "process with agent" workspace (Phase 16.10a).
    pub agent_workspace: Option<AgentWorkspaceState>,
    /// The CHAT.2a room, when one is open. No provider turn is dispatched from this field yet.
    pub room_session: Option<room::RoomSession>,
    pub show_room_window: bool,
    /// The project a task may work in, when the owner granted one (TR.2).
    pub developer_scope: Option<developer::DeveloperScopeState>,
    /// A reviewed command list for a test, instead of the one the project's manifests declare.
    #[cfg(test)]
    pub developer_commands: Option<Vec<rc_core::developer::ProjectCommand>>,
    /// Plugin-provided panel sources (Phase 18.2a). One location variant, many sources.
    pub sources: sources::SourceRegistry,
    /// Every installed plugin, switched on or off, from the last scan.
    pub plugins_loaded: Vec<plugins::PluginSummary>,
    /// Plugin-owned dictionaries, separate from the host translator.
    plugin_strings: std::collections::BTreeMap<String, Vec<rc_i18n::Locale>>,
    /// Manifests the last scan refused, with the reason, for the status line and diagnostics.
    pub plugin_problems: Vec<rc_core::plugin::PluginProblem>,
    /// Owns the isolated temporary profile created by test constructors, so every store
    /// resolves inside it for the whole lifetime of the model and the directory is removed
    /// when the model is dropped. `None` for a real user profile. Declared last so all stores
    /// (including the SQLite connection) drop before cleanup removes the directory on Windows.
    pub profile_guard: Option<std::sync::Arc<rc_core::profile_dir::TemporaryProfile>>,
}

/// Placement of a document surface within the main workspace.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DocumentPlacement {
    #[default]
    Workspace,
    Panel(Side),
    Floating,
}

impl DocumentPlacement {
    pub fn owns_focus(self, side: Side) -> bool {
        match self {
            Self::Panel(panel) => panel == side,
            _ => true,
        }
    }
}

/// An open F3 viewer.
#[derive(Clone, Debug, Default)]
pub struct ViewerState {
    pub placement: DocumentPlacement,
    pub path: String,
    pub mode: ViewerMode,
    pub scroll: f32,
    pub zoom: f32,
    pub wraps: bool,
    /// Bytes per hex line.
    pub hex_bytes: usize,
    /// Row the user picked in the hexdump, for the detail panel.
    pub hex_selected: usize,
    /// Where "go to offset" points, as typed.
    pub hex_goto: String,
    pub find: Option<String>,
    pub encoding: String,
    pub title: String,
}

/// Viewer display modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ViewerMode {
    #[default]
    Auto,
    Text,
    Hex,
    Image,
}

/// An open F4 editor.
#[derive(Clone, Debug, Default)]
pub struct EditorState {
    pub placement: DocumentPlacement,
    pub path: String,
    pub text: String,
    pub modified: bool,
    pub dirty_since_open: bool,
    pub line_ending: String,
    pub cursor_line: usize,
    /// The file is not text (NUL bytes or invalid UTF-8), so the editor shows it as such instead of
    /// pretending the bytes are characters.
    pub binary: bool,
    /// Where the window sits: collapsed, maximized, pinned (Phase 14.9).
    pub chrome: crate::ui::workspace_window::Chrome,
}

/// A running "process with agent" workspace.
#[derive(Clone, Debug)]
pub struct AgentWorkspaceState {
    /// The copies, their hashes and the directory they live in.
    pub workspace: rc_core::workspace::Workspace,
    /// What could not be copied, said in the transcript.
    pub skipped: Vec<rc_core::workspace::Skipped>,
    /// Panel hosting the chat of this workspace.
    pub side: Side,
}

/// A message the user should not miss.
#[derive(Clone, Debug)]
pub struct Alert {
    pub text: String,
    pub kind: AlertKind,
    /// When it happened, so the view can fade it or keep it until the next action.
    pub at: std::time::Instant,
    /// Sound to play with it, when the settings allow it.
    pub sound: Option<crate::model::desktop_sound::Sound>,
}

/// How serious an alert is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertKind {
    /// Something finished.
    Done,
    /// Something went wrong.
    Error,
}

/// The in-app help window.
#[derive(Clone, Debug, Default)]
pub struct HelpState {
    pub topic: Option<String>,
    pub language: String,
    pub search: String,
}

impl Model {
    /// Cold start with a settings record, a translator and two directories.
    ///
    /// Production uses the ambient user profile (`cfg(not(test))`). Unit tests compiled into
    /// this crate automatically receive an isolated temporary profile before any store is
    /// resolved, so no individual test has to remember the redirection; integration-test and
    /// explicit fixtures use [`Model::boot_isolated`] or [`Model::boot_in_profile`].
    pub fn boot(
        settings: Settings,
        strings: Box<dyn Strings>,
        left: Location,
        right: Location,
    ) -> Self {
        #[cfg(test)]
        {
            Model::boot_isolated(settings, strings, left, right)
        }
        #[cfg(not(test))]
        {
            Model::boot_in(None, settings, strings, left, right)
        }
    }

    /// Cold start with an owned, automatically removed temporary profile.
    ///
    /// Intended for tests and isolated fixtures: the production profile is never read or
    /// written. The guard stays owned by the model and is removed on drop.
    pub fn boot_isolated(
        settings: Settings,
        strings: Box<dyn Strings>,
        left: Location,
        right: Location,
    ) -> Self {
        let profile = std::sync::Arc::new(rc_core::profile_dir::TemporaryProfile::new());
        let mut model = Model::boot_in(
            Some(profile.path().to_path_buf()),
            settings,
            strings,
            left,
            right,
        );
        model.profile_guard = Some(profile);
        model
    }

    /// Cold start with an explicit profile directory supplied by the caller (portable
    /// installs, isolated acceptance runs, tests).
    pub fn boot_in_profile(
        config_dir: impl Into<std::path::PathBuf>,
        settings: Settings,
        strings: Box<dyn Strings>,
        left: Location,
        right: Location,
    ) -> Self {
        Model::boot_in(Some(config_dir.into()), settings, strings, left, right)
    }

    fn boot_in(
        config_dir: Option<std::path::PathBuf>,
        settings: Settings,
        strings: Box<dyn Strings>,
        left: Location,
        right: Location,
    ) -> Self {
        let effective_config_dir = config_dir
            .clone()
            .unwrap_or_else(rc_core::config::config_dir);
        let audit_file = effective_config_dir.join("audit.log");
        let keymap = {
            let mut km = KeyMap::defaults();
            km.apply_overrides(&settings.shortcuts);
            km
        };
        let mut model = Model {
            left: Panel::new(left, &settings),
            right: Panel::new(right, &settings),
            focus: Side::Left,
            dialogs: Vec::new(),
            status: String::new(),
            command_line: String::new(),
            command_history: Vec::new(),
            viewer: None,
            editor: None,
            help: None,
            quit_requested: false,
            free_space: None,
            volumes: rc_core::drive::VolumeCache::default(),
            last_error: None,
            remote_sessions: [None, None],
            quick_view: false,
            tree_view: false,
            transfers: Vec::new(),
            file_transfer_service: None,
            file_transfer_summaries: Vec::new(),
            file_transfer_jobs: Vec::new(),
            transfer_detail_expanded: std::collections::BTreeSet::new(),
            transfer_detail_retained: std::collections::BTreeSet::new(),
            reported_transfer_jobs: std::collections::BTreeSet::new(),
            dismissed_transfer_jobs: std::collections::BTreeSet::new(),
            last_transfer_poll: None,
            pending_transfer_plans: Vec::new(),
            file_transfers_refresh_fail_for_test: false,
            next_job_id: 1,
            show_agent_panel: false,
            show_chat_panel: false,
            detached_chat_origin: None,
            show_workload_window: false,
            show_providers_window: false,
            show_billing_window: false,
            show_library_window: false,
            show_workplace_window: false,
            activity: activity::ActivityUiState::default(),
            activity_cancellation: rc_runtime::agent_activity::ActivityCancellationRegistry::new(),
            show_activity_window: false,
            activity_window_process: None,
            preview_share: preview_share::PreviewShareUiState::default(),
            show_shared_preview_window: false,
            shared_preview_window_id: None,
            show_home_window: false,
            show_hf_storage: false,
            show_hf_browser: false,
            hf_browser: hf_browser::HfBrowserUi::default(),
            hf_download: hf_download::HfDownloadUi::default(),
            hf_register: hf_register::HfRegisterUi::default(),
            hf_llama: hf_llama::HfLlamaUi::default(),
            hf_bootstrap: hf_bootstrap::HfBootstrapUi::default(),
            hf_storage: hf_storage::HfStorageUi::default(),
            hf_storage_mode: None,
            directory_picker: dir_picker::DirectoryPickerUi::default(),
            #[cfg(test)]
            hf_fixture: None,
            #[cfg(test)]
            hf_runtime_evidence: None,
            #[cfg(test)]
            hf_register_hardware: None,
            #[cfg(test)]
            hf_register_backend_override: None,
            #[cfg(test)]
            hf_llama_program_override: None,
            #[cfg(test)]
            hf_bootstrap_inventory_override: None,
            runtime_manager: bootstrap_runtime::RuntimeManagerUi::default(),
            runtime_catalog_override: None,
            runtime_package_source_override: None,
            runtime_bundled_root_override: None,
            runtime_discovery_override: None,
            show_install_window: false,
            install_draft: None,
            install_job: None,
            show_remove_window: false,
            reveal_pending: None,
            removal_draft: None,
            removal_in_flight: std::collections::BTreeSet::new(),
            library_filter: rc_runtime::model_library::Filter::default(),
            library_sort: rc_runtime::model_library::Sort::default(),
            library_show_advanced: false,
            assignment_review: None,
            workload_handovers: std::collections::BTreeMap::new(),
            workload_runs: rc_runtime::workload_exec::RunRegistry::new(),
            workload_approvals: workloadrun::WorkloadApprovals::default(),
            agent_ui: agentflow::AgentUiState::default(),
            browser_board: browser_board::BrowserBoardState::default(),
            agent_shutting_down: false,
            agent_job: None,
            proposal_job: None,
            balance_readings: Vec::new(),
            balance_job: None,
            service_states: std::collections::BTreeMap::new(),
            service_job: None,
            service_running: None,
            service_owned: None,
            service_starting_connection: None,
            service_review_automatic: false,
            service_probe_override: None,
            chat_recovery: None,
            service_offer_done: std::collections::BTreeSet::new(),
            search_job: None,
            show_transfer_manager: false,
            saved_selection: None,
            clipboard: Vec::new(),
            settings_dirty: false,
            secrets: Box::new(MemoryStore::new()),
            provider_key_statuses: std::collections::BTreeMap::new(),
            provider_key_generation: 0,
            github_connections: github_connections::GitHubConnections::new(
                github_connections::profile_owner(),
            ),
            secret_passphrase: None,
            pending_secrets: Vec::new(),
            secrets_path_override: None,
            config_dir_override: config_dir,
            profile_guard: None,
            sessions_store: rc_core::sessions::SessionStore::new(),
            sessions_dirty: false,
            connect_job: None,
            pending_trust: None,
            ai_backend: None,
            quota_ledger: None,
            quota_ledger_error: None,
            mcp_connector_override: None,
            chat_tool_transport: None,
            mcp_sessions: toolchat::McpSessions::default(),
            native_tools: None,
            craft_acquisition: Default::default(),
            chat_authorization_invalidated: std::sync::Arc::new(
                std::sync::atomic::AtomicBool::new(false),
            ),
            tool_questions: std::collections::BTreeMap::new(),
            chat_audit: {
                let (sender, receiver) = std::sync::mpsc::channel();
                (sender, Some(receiver))
            },
            git_config: None,
            ai_models: ai::AiModelCache::default(),
            ai_provider: None,
            last_ai_reply: None,
            last_ai_test_error: None,
            ai_test_job: None,
            verification_gate: Default::default(),
            agent_tool_permissions: rc_core::agent_tools::AgentToolPermissions::from_grants(
                settings.agent.agent_tool_grants.clone(),
            ),
            agent_proposal_registry: rc_runtime::agent_provider_tools::AgentProposalRegistry::new(),
            durable_proposal_store: None,
            durable_storage_failure: None,
            durable_recovered_ids: std::collections::BTreeSet::new(),
            durable_task_store: None,
            durable_task_reconcile_report: None,
            task_wait_service: None,
            task_wait_worker: None,
            task_wait_last_poll_at: None,
            task_wait_next_due_at: None,
            task_evidence_root: None,
            workplace: workplace::WorkplaceState::default(),
            toolkit: toolkits::ToolkitUiState::default(),
            capability: capability::CapabilityUiState {
                allow_fallback: true,
                distribution: "personal".into(),
                transform: "reverse_words".into(),
                ..Default::default()
            },
            home: home::HomeUi::default(),
            memory_ui: crate::model::memory::MemoryUiState::default(),
            orders_ui: crate::model::orders::OrderUiState::default(),
            home_residence_service: None,
            household_runtime_cache: std::sync::Mutex::new(None),
            #[cfg(test)]
            home_residence_override: None,
            durable_recovery_status: None,
            durable_recovery_cursor: None,
            durable_recovery_errors: std::collections::BTreeMap::new(),
            durable_boot_nonce: format!(
                "{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|duration| duration.as_nanos())
                    .unwrap_or(0)
            ),
            durable_apply_test_interrupt: None,
            setup_assistant: setup_assistant::SetupAssistantState::default(),
            policy: rc_core::policy::Policy::restrictive(),
            audit: rc_core::audit::shared(rc_core::audit::AuditLog::new(&audit_file, false)),
            egress: std::sync::Arc::new(crate::model::egress::AppEgress::new(
                rc_core::audit::shared(rc_core::audit::AuditLog::new(&audit_file, false)),
            )),
            git_push_job: None,
            theme_set: rc_core::theme::ThemeSet::with_builtins(),
            themes_dir_override: None,
            chat_session: chat::ChatSession::default(),
            pending_transfer: None,
            transfer_lookup: None,
            context_indicator_cache: None,
            active_transfer: None,
            transfer_turn_fenced: false,
            chat_recovery_store: None,
            chat_recovery_saved: None,
            chat_recovery_hash: 0,
            chat_recovery_error: None,
            bridge_requests: std::collections::HashMap::new(),
            bridge_backlog: std::collections::VecDeque::new(),
            next_bridge_id: 1,
            fonts: Vec::new(),
            fonts_scanned: false,
            font_problems: Vec::new(),
            installed_font_roles: Vec::new(),
            setup_guide: setup_guide::SetupGuideState::default(),
            provider_verification_job: None,
            provider_discovery_jobs: std::collections::BTreeMap::new(),
            provider_job_attempt_seq: 0,
            resource_coordinator: std::sync::Arc::new(std::sync::Mutex::new(
                rc_runtime::resource_coordination::ResourceCoordinator::new(
                    rc_runtime::resource_coordination::ResourcePolicy::Wait,
                ),
            )),
            resource_snapshot_override: None,
            resource_clock_override: None,
            provider_surfaces: std::cell::RefCell::new(std::collections::BTreeMap::new()),
            prompts: rc_core::prompt::Catalogue::default(),
            prompts_loaded: false,
            prompt_picker: prompts::PromptPicker::default(),
            prompt_editor: prompts::PromptEditor::default(),
            alert: None,
            agent_workspace: None,
            room_session: None,
            show_room_window: false,
            developer_scope: None,
            #[cfg(test)]
            developer_commands: None,
            sources: sources::SourceRegistry::new(),
            plugins_loaded: Vec::new(),
            plugin_strings: std::collections::BTreeMap::new(),
            plugin_problems: Vec::new(),
            keymap,
            settings,
            strings,
        };
        model.load_sessions();
        model.load_themes();
        model.set_audit(rc_core::audit::AuditLog::new(
            model.config_file("audit.log"),
            settings_audit_enabled(&model),
        ));
        model.refresh_policy();
        model.initialize_durable_proposals();
        model.initialize_file_transfers();
        model
            .github_connections
            .refresh_from_settings(&model.settings);
        model.status = model.strings.get("status.ready");
        model
    }

    /// Convenience constructor used by tests: two panels in temp directories and an
    /// isolated temporary profile.
    pub fn for_test(settings: Settings, left: Location, right: Location) -> Self {
        Model::boot_isolated(
            settings,
            Box::new(crate::i18n::KeyEchoStrings::default()),
            left,
            right,
        )
    }

    pub fn panel(&self, side: Side) -> &Panel {
        match side {
            Side::Left => &self.left,
            Side::Right => &self.right,
        }
    }

    pub fn panel_mut(&mut self, side: Side) -> &mut Panel {
        match side {
            Side::Left => &mut self.left,
            Side::Right => &mut self.right,
        }
    }

    pub fn active(&self) -> &Panel {
        self.panel(self.focus)
    }

    pub fn active_mut(&mut self) -> &mut Panel {
        let side = self.focus;
        self.panel_mut(side)
    }

    pub fn inactive(&self) -> &Panel {
        self.panel(self.focus.other())
    }

    pub fn inactive_mut(&mut self) -> &mut Panel {
        let side = self.focus.other();
        self.panel_mut(side)
    }

    /// Switch the active panel (the `Tab` key).
    pub fn switch_focus(&mut self) {
        self.focus = self.focus.other();
    }

    /// The directory of the inactive panel — the default copy target.
    pub fn target_location(&self) -> Location {
        self.inactive().location().clone()
    }

    pub fn direction(&self) -> Direction {
        self.strings.direction()
    }

    /// Text with the current language, ready to display (menu mnemonic markers
    /// removed).
    pub fn t(&self, key: &str) -> String {
        crate::i18n::strip_mnemonics(&self.strings.get(key))
    }

    /// Text with placeholders, ready to display.
    pub fn tf(&self, key: &str, args: &[(&str, &str)]) -> String {
        crate::i18n::strip_mnemonics(&self.strings.format(key, args))
    }

    /// Open `location` in `side`, keeping the cursor on the previous name when
    /// it still exists.
    pub fn open_in(&mut self, side: Side, location: Location) -> CoreResult<()> {
        if location.is_plugin() {
            // A plugin location is not a file system: the registry on the model is the only thing
            // that knows what is inside, and an unknown source is an error rather than an empty
            // panel. `Panel` itself stays unaware of plugins, which is the point of one variant.
            let settings = self.settings.clone();
            let entries = self.sources.list(&location)?;
            let panel = self.panel_mut(side);
            panel.open_with_entries(location, entries, &settings)?;
            return Ok(());
        }
        if location.is_remote() {
            let keep = self.panel(side).cursor_entry().map(|e| e.name.clone());
            self.open_remote(side, location)?;
            if let Some(name) = keep
                && let Some(index) = self.panel(side).listing.find(&name)
            {
                self.panel_mut(side).set_cursor(index);
            }
            return Ok(());
        }
        let settings = self.settings.clone();
        let panel = self.panel_mut(side);
        let keep = panel.cursor_entry().map(|e| e.name.clone());
        panel.open(location, &settings)?;
        if let Some(name) = keep
            && let Some(i) = panel.listing.find(&name)
        {
            panel.set_cursor(i);
        }
        Ok(())
    }

    /// Open `location` in the active panel.
    pub fn navigate(&mut self, location: Location) -> CoreResult<()> {
        let side = self.focus;
        self.open_in(side, location)
    }

    /// Open `location` in the inactive panel.
    pub fn navigate_other(&mut self, location: Location) -> CoreResult<()> {
        let side = self.focus.other();
        self.open_in(side, location)
    }

    /// Traverse chronological visits in the specified panel, preserving the
    /// forward branch and leaving both stacks unchanged on an unsuccessful open.
    pub fn go_history(&mut self, side: Side, forward: bool) -> CommandOutcome {
        let panel = self.panel(side);
        let current = panel.location().clone();
        let mut back = panel.back_locations.clone();
        let mut next = panel.forward_locations.clone();
        let target = if forward { next.pop() } else { back.pop() };
        let Some(target) = target else {
            return CommandOutcome::None;
        };
        if let Err(error) = self.open_in(side, target) {
            return CommandOutcome::Failed(error.to_string());
        }
        if forward {
            back.push(current);
        } else {
            next.push(current);
        }
        let panel = self.panel_mut(side);
        panel.back_locations = back;
        panel.forward_locations = next;
        self.focus = side;
        CommandOutcome::Ok
    }

    /// Go to the parent directory. The cursor is placed on the directory we
    /// came from, which is what makes `Backspace` navigation pleasant.
    pub fn go_parent(&mut self) -> CoreResult<()> {
        let came_from = self.active().location().file_name();
        let parent = self
            .active()
            .location()
            .parent()
            .ok_or_else(|| CoreError::Invalid("already at root".to_string()))?;
        self.navigate(parent)?;
        if let Some(name) = came_from
            && let Some(index) = self.active().listing.find(&name)
        {
            self.active_mut().set_cursor(index);
        }
        Ok(())
    }

    /// Open the entry under the cursor: directories and (optionally) archives
    /// are entered, files open in the viewer.
    pub fn enter(&mut self) -> CommandOutcome {
        // Parent is navigable, but must stay excluded from ordinary file operations.
        if self
            .active()
            .cursor_entry()
            .is_some_and(|entry| entry.name == "..")
        {
            return match self.go_parent() {
                Ok(()) => CommandOutcome::Ok,
                Err(error) => CommandOutcome::Failed(error.to_string()),
            };
        }
        let Some(entry) = self.active().current().cloned() else {
            return CommandOutcome::None;
        };
        // A plugin source answers this question itself: its rows are not always paths, and
        // "open" may mean "go deeper", "show that in the other panel" or "send it".
        if self.active().location().is_plugin() {
            let side = self.focus;
            return self.open_source_entry(side, &entry);
        }
        if entry.is_dir() {
            let location = match self.active().location().child(&entry.name) {
                Some(l) => l,
                None => return CommandOutcome::Failed("invalid name".to_string()),
            };
            return match self.navigate(location) {
                Ok(()) => CommandOutcome::Ok,
                Err(e) => CommandOutcome::Failed(e.to_string()),
            };
        }
        if self.settings.behavior.enter_archives && self.settings.is_archive_name(&entry.name) {
            let location = Location::archive(entry.path.clone(), "");
            return match self.navigate(location) {
                Ok(()) => CommandOutcome::Ok,
                Err(e) => CommandOutcome::Failed(e.to_string()),
            };
        }
        // A plain file: Enter and a double-click mean "do what the system would do", which is what
        // the user expects from a file manager. The built-in viewer stays behind F3.
        CommandOutcome::OpenExternally(entry.path)
    }

    /// Ask the source what opening one of its rows means, and do it.
    ///
    /// The three answers are all the panel can express: go deeper in this panel, show it in the
    /// *other* panel (the preview pairing — a photo, a message body), or run a verb the source
    /// owns. Nothing here is a permission; a source verb that changes something still has to get
    /// through whatever the source itself requires.
    pub fn open_source_entry(&mut self, side: Side, entry: &Entry) -> CommandOutcome {
        let location = self.panel(side).location().clone();
        let Some(source) = self.sources.source_of(&location) else {
            return CommandOutcome::Failed(format!("no plugin provides “{}”", location.display()));
        };
        // Resolve the answer before touching the model: the source borrow ends here.
        let answer = source.open(entry);
        match answer {
            Ok(SourceAction::Into(target)) => match self.open_in(side, target) {
                Ok(()) => CommandOutcome::Ok,
                Err(error) => CommandOutcome::Failed(error.to_string()),
            },
            Ok(SourceAction::Preview(target)) => {
                let other = side.other();
                match self.open_in(other, target) {
                    Ok(()) => {
                        self.focus = other;
                        CommandOutcome::Ok
                    }
                    Err(error) => CommandOutcome::Failed(error.to_string()),
                }
            }
            Ok(SourceAction::Command(command)) => self.run_source_command(side, &command),
            Ok(SourceAction::Done) => CommandOutcome::Ok,
            Err(error) => CommandOutcome::Failed(error.to_string()),
        }
    }

    /// Run a verb the source offered in its row menu.
    ///
    /// The listing is re-read afterwards, because a verb like "mark as read" or "file this
    /// elsewhere" changes what the source shows — and a panel that keeps showing the old rows
    /// would be lying about the result.
    pub fn run_source_command(&mut self, side: Side, command: &str) -> CommandOutcome {
        let location = self.panel(side).location().clone();
        match self.sources.run(&location, command) {
            Ok(()) => {
                if let Err(error) = self.open_in(side, location) {
                    return CommandOutcome::Failed(error.to_string());
                }
                CommandOutcome::Ok
            }
            Err(error) => CommandOutcome::Failed(error.to_string()),
        }
    }

    /// The source verbs the row under the cursor offers, if the panel is a plugin source.
    pub fn source_actions(&self, side: Side) -> Vec<SourceMenuAction> {
        let Some(entry) = self.panel(side).current() else {
            return Vec::new();
        };
        let location = self.panel(side).location();
        self.sources.actions(location, entry)
    }

    /// Re-read both panels.
    pub fn refresh_all(&mut self) {
        let settings = self.settings.clone();
        let _ = self.left.reread(&settings);
        let _ = self.right.reread(&settings);
    }

    /// Re-read the active panel.
    /// Volumes the panel selector offers (system and virtual ones excluded).
    pub fn selectable_volumes(&self) -> Vec<rc_core::drive::Volume> {
        rc_core::drive::pickable_volumes()
    }

    /// The selector rows for a rendering pass, measuring again only when the reading is stale.
    ///
    /// A rendering pass must never block on a filesystem: one unreachable network share would stop
    /// the window repainting. This measures at most once per interval and otherwise shows the
    /// previous reading, which is the difference the user cannot see.
    pub fn volume_selector_entries(&mut self) -> Vec<(rc_core::drive::Volume, String)> {
        self.volumes.get(std::time::Instant::now()).to_vec()
    }

    /// The rows already measured, for a pass that must not measure at all.
    pub fn volume_selector_rows(&self) -> &[(rc_core::drive::Volume, String)] {
        self.volumes.peek()
    }

    /// Forget the volume reading, so the next selector opens on fresh facts.
    ///
    /// Called when a volume is opened and on an explicit refresh: those are the moments a user has
    /// just changed something and would notice a stale list.
    pub fn refresh_volumes(&mut self) {
        self.volumes.invalidate();
        self.volumes.get(std::time::Instant::now());
    }

    /// The volume the panel's directory sits on, for the selector's current value.
    pub fn current_volume(&self, side: Side) -> Option<rc_core::drive::Volume> {
        let path = self.panel(side).location().as_path()?;
        rc_core::drive::volume_of(path)
    }

    /// Move a panel to a volume root.
    pub fn open_volume(&mut self, side: Side, root: &std::path::Path) -> CommandOutcome {
        match self.open_in(side, Location::local(root)) {
            Ok(()) => CommandOutcome::Ok,
            Err(error) => {
                let message = error.to_string();
                self.report_error(&message);
                CommandOutcome::Failed(message)
            }
        }
    }

    pub fn refresh_active(&mut self) {
        let settings = self.settings.clone();
        let side = self.focus;
        let _ = self.panel_mut(side).reread(&settings);
    }

    /// Single-file details from the already displayed listing; never open a file.
    pub fn status_file_details(&self) -> Option<String> {
        if self.panel_shows_chat(self.focus) {
            return None;
        }
        let panel = self.active();
        let marked = panel.selection.selected_entries(panel.entries());
        let entry = match marked.as_slice() {
            [] => panel.current()?,
            [entry] => *entry,
            _ => return None,
        };
        if !entry.is_file() {
            return None;
        }
        let size = format!("{} B", rc_core::format::format_thousands(entry.size));
        let date = rc_core::format::format_datetime(entry.mtime);
        let mut details = format!("{} · {size}", entry.name);
        if !date.is_empty() {
            details.push_str(&format!(" · {date}"));
        }
        Some(details)
    }

    /// Status line text for the active panel.
    pub fn status_text(&self) -> String {
        let panel = self.active();
        let (files, dirs, bytes) = panel.statistics();
        let (count, sel_bytes) = panel.selection_stats();
        let files_text = self.tf("panel.files", &[("count", &files.to_string())]);
        let dirs_text = self.tf("panel.dirs", &[("count", &dirs.to_string())]);
        let size_text = rc_core::format::format_size_bytes(bytes);
        if count == 0 {
            format!("{files_text} {dirs_text} {size_text}")
        } else {
            let sel = rc_core::format::format_size_bytes(sel_bytes);
            self.tf(
                "panel.selection_of",
                &[
                    ("count", &count.to_string()),
                    ("total", &files.to_string()),
                    ("bytes", &sel),
                ],
            )
        }
    }

    /// Window title: application name plus both paths.
    pub fn window_title(&self) -> String {
        format!(
            "RCommander — {} | {}",
            self.left.location().display(),
            self.right.location().display()
        )
    }

    // ----- dialogs -------------------------------------------------------

    /// Open the rescue picker above any current dialog without discarding it.
    pub fn open_language_picker(&mut self) {
        if !matches!(self.top_dialog(), Some(Dialog::LanguagePicker)) {
            self.open_dialog(Dialog::LanguagePicker);
        }
    }

    pub fn open_dialog(&mut self, dialog: Dialog) {
        self.dialogs.push(dialog);
    }

    pub fn close_top_dialog(&mut self) -> Option<Dialog> {
        self.dialogs.pop()
    }

    pub fn close_dialogs(&mut self) {
        self.dialogs.clear();
    }

    pub fn top_dialog(&self) -> Option<&Dialog> {
        self.dialogs.last()
    }

    pub fn top_dialog_mut(&mut self) -> Option<&mut Dialog> {
        self.dialogs.last_mut()
    }

    pub fn has_dialog(&self) -> bool {
        !self.dialogs.is_empty()
    }

    /// The modal blocker: when a dialog is open the panels ignore keys.
    pub fn modal(&self) -> bool {
        self.has_dialog()
    }

    // ----- errors --------------------------------------------------------

    pub fn report_error(&mut self, error: impl std::fmt::Display) {
        let text = error.to_string();
        self.last_error = Some(text.clone());
        self.status = text.clone();
        // An error is also an *alert*: it stays visible until something else happens, and it is
        // the one kind of message the user may also want to hear.
        self.alert = Some(Alert {
            text,
            kind: AlertKind::Error,
            at: std::time::Instant::now(),
            sound: Some(crate::model::desktop_sound::Sound::Problem),
        });
    }

    /// Announce a finished operation that the user was waiting for.
    pub fn report_done(
        &mut self,
        text: impl Into<String>,
        sound: Option<crate::model::desktop_sound::Sound>,
    ) {
        let text = text.into();
        self.status = text.clone();
        self.alert = Some(Alert {
            text,
            kind: AlertKind::Done,
            at: std::time::Instant::now(),
            sound,
        });
    }

    /// Take the pending alert, if one is worth showing or playing.
    pub fn take_alert(&mut self) -> Option<Alert> {
        self.alert.take()
    }

    /// Directory holding per-user files: settings, hotlist, known hosts.
    ///
    /// Tests and portable installs point this somewhere else, so a factory
    /// reset never touches the real profile of the person running the suite.
    pub fn config_dir(&self) -> std::path::PathBuf {
        self.config_dir_override
            .clone()
            .unwrap_or_else(rc_core::config::config_dir)
    }

    /// True when the Chat workload uses metered catalogue routing.
    pub fn routing_enabled(&self) -> bool {
        rc_core::ai_configuration::uses_routed_chat(&self.settings.agent)
    }

    /// The catalogue chat actually routes over, after the legacy migration and the local-model
    /// completion step, without altering what the owner saved.
    pub(crate) fn effective_catalogue(&self) -> rc_core::model_catalog::ModelCatalog {
        let agent = &self.settings.agent;
        rc_core::ai_configuration::effective_chat_catalogue(agent, &agent.model_catalog)
    }

    /// The durable token ledger for this profile, loaded once and shared with workers.
    ///
    /// `Ok(None)` means routing is not enabled. `Err` means the owner enabled routing but the
    /// ledger cannot be read: the chat then refuses to send rather than spending unaccounted
    /// tokens, because an unusable ledger is not the same as no budget.
    pub fn quota_ledger(
        &mut self,
    ) -> Result<Option<std::sync::Arc<std::sync::Mutex<rc_core::quota::QuotaLedger>>>, String> {
        if !self.routing_enabled() {
            return Ok(None);
        }
        self.load_quota_ledger().map(Some)
    }

    /// Re-read the durable allowance under the current catalogue, keeping the one shared instance.
    ///
    /// Saving settings changes the limits, and the ledger was loaded with the old ones — but dropping the
    /// `Arc` would let a worker that is still settling keep the old instance alive while the window loads
    /// a second one over the same file. Two writable ledgers for one file is how accounting records are
    /// lost, so the contents are replaced in place and the identity everyone holds stays the same.
    ///
    /// A reload between a worker's reservation and its settlement is safe by construction: the intent was
    /// persisted when it was taken, so the freshly read ledger still knows about the outstanding hold.
    pub fn reload_quota_ledger(&mut self) -> Result<(), String> {
        let Some(shared) = self.quota_ledger.clone() else {
            // Nothing is loaded yet, so the next request reads the new catalogue itself.
            self.quota_ledger_error = None;
            return Ok(());
        };
        let directory = self.config_dir();
        let quotas = self.settings.agent.model_catalog.quotas.clone();
        // Update the limits *inside* the lock and touch nothing else.
        //
        // Reading the file first and assigning the result was a real race: the read happens outside
        // the lock, so a request settling in between would have its charge replaced by the older
        // snapshot that was read a moment earlier — losing accounting for work that really happened.
        // `set_quotas` changes only the limits, keeps every charge and reservation, marks the ledger
        // dirty, and is serialized against settlement like any other ledger mutation. The charges
        // themselves live in the ledger, not in the catalogue, so nothing else needs re-reading.
        {
            let mut guard = shared
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Err(error) = guard.set_quotas(&quotas) {
                let message = format!("{}: {error}", directory.display());
                self.quota_ledger_error = Some(message.clone());
                return Err(message);
            }
        }
        self.quota_ledger_error = None;
        Ok(())
    }

    pub(crate) fn load_quota_ledger(
        &mut self,
    ) -> Result<std::sync::Arc<std::sync::Mutex<rc_core::quota::QuotaLedger>>, String> {
        if let Some(ledger) = &self.quota_ledger {
            return Ok(ledger.clone());
        }
        if let Some(error) = &self.quota_ledger_error {
            return Err(error.clone());
        }
        let directory = self.config_dir();
        match rc_core::quota::QuotaLedger::load_in(&directory, &self.settings.agent.model_catalog) {
            Ok(ledger) => {
                let shared = std::sync::Arc::new(std::sync::Mutex::new(ledger));
                self.quota_ledger = Some(shared.clone());
                Ok(shared)
            }
            Err(error) => {
                let message = format!("{}: {error}", directory.display());
                self.quota_ledger_error = Some(message.clone());
                Err(message)
            }
        }
    }

    /// Remember that the settings changed; the view layer persists them.
    pub fn mark_settings_dirty(&mut self) {
        self.settings_dirty = true;
    }

    /// True while a search is running, so the status line can say so.
    pub fn is_searching(&self) -> bool {
        self.search_job.is_some()
    }

    pub fn report(&mut self, text: impl Into<String>) {
        self.status = text.into();
        // A plain message replaces an older alert: the newest thing said is the one that matters.
        self.alert = None;
    }
}

/// Result of executing one internal command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandOutcome {
    /// Nothing happened (unknown command, no-op).
    None,
    /// The command ran successfully.
    Ok,
    /// The command failed with a message.
    Failed(String),
    /// A file should be opened in the viewer by the view layer.
    OpenFile(std::path::PathBuf),
    /// Hand the file to the platform's default action: run it if it is a program, otherwise open
    /// it in whatever the system associates with it.
    ///
    /// This is what Enter and a double-click mean; `OpenFile` is the built-in viewer behind F3.
    OpenExternally(std::path::PathBuf),
    /// The application should exit.
    Quit,
    /// The window should be minimized.
    Minimize,
}

impl CommandOutcome {
    pub fn is_ok(&self) -> bool {
        matches!(self, CommandOutcome::Ok)
    }
}

/// Build the read options for a location without a panel (used by helpers).
pub fn default_read_options(settings: &Settings) -> ReadOptions {
    file_list_options(settings, &settings.display.file_mask)
}

fn file_list_options(settings: &Settings, mask: &str) -> ReadOptions {
    ReadOptions {
        show_hidden: settings.display.show_hidden,
        show_parent: true,
        mask: MaskSet::parse_or_all(mask).unwrap_or_default(),
    }
}

/// Keyboard support: translate a shortcut into a command name using the model's
/// key map. Returns `None` when the key is not bound.
pub fn command_for_key(model: &Model, shortcut: &Shortcut) -> Option<String> {
    model.keymap.lookup(shortcut).map(|s| s.to_string())
}

/// Map an entry to the kind of operation the UI should offer.
pub fn entry_kind_of(entry: &Entry) -> EntryKind {
    entry.kind
}

#[cfg(test)]
mod tests;
