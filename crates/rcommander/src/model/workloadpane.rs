//! Showing the workload status **inside a panel** or in its own window (Priority A1).
//!
//! The status view answers one question an owner actually asks: "what is my work doing, and if it
//! stopped, why?" — so it has to be reachable without leaving the files it is talking about. A
//! panel can host it and the other panel stays a normal file list, which is the same arrangement
//! the chat already uses, and the same arrangement the detached window offers for a wide screen.
//!
//! The panel keeps its state while the status view is shown: directory, selection, marks, tab
//! history and cursor row are untouched, so switching back is instant and lands where the user was.
//!
//! This module holds only the *model* half — which panel shows what, and which commands toggle it.
//! The rendering lives in `ui/workload_view.rs`, and every fact it draws comes from
//! `rc_runtime::workload_board`, never from a second tally kept here.

use super::{CommandOutcome, Model, Side};
use rc_core::provider_capacity::{PauseKind, Replacement};
use rc_core::providers::ProviderConnection;
use rc_core::workload::{Journal, Workload};
use rc_runtime::workload_board::{self, Action, Route};

impl Model {
    /// True when this panel is showing the workload status instead of a file list.
    pub fn panel_shows_workload(&self, side: Side) -> bool {
        self.panel(side).workload
    }

    /// Show or hide the workload status in a panel; the listing stays loaded either way.
    ///
    /// The chat and the status view are mutually exclusive in one panel: two surfaces cannot share
    /// one pane, and silently stacking them would hide whichever the user looked at last.
    pub fn set_panel_workload(&mut self, side: Side, show: bool) -> CommandOutcome {
        let already = match side {
            Side::Left => self.left.workload,
            Side::Right => self.right.workload,
        };
        if already == show {
            return CommandOutcome::None;
        }
        {
            let panel = match side {
                Side::Left => &mut self.left,
                Side::Right => &mut self.right,
            };
            panel.workload = show;
            if show {
                panel.chat = false;
                panel.providers = false;
                panel.billing = false;
                panel.library = false;
                panel.workplace = false;
                panel.activity = false;
                panel.activity_process = None;
                panel.shared_preview = false;
                panel.shared_preview_id = None;
            }
        }
        if show {
            // The status view is what the user asked to look at, so the pane takes the focus.
            self.focus = side;
        }
        let key = match (show, self.panel_shows_chat(side)) {
            (true, _) => "workload.pane.opened",
            (false, _) => "workload.pane.closed",
        };
        let text = self.t(key);
        self.report(text);
        CommandOutcome::Ok
    }

    /// Toggle the workload status in a panel.
    pub fn toggle_panel_workload(&mut self, side: Side) -> CommandOutcome {
        let show = !self.panel_shows_workload(side);
        self.set_panel_workload(side, show)
    }

    /// Put the workload status in the panel that is *not* focused, so the files stay visible.
    pub fn open_workload_beside_files(&mut self) -> CommandOutcome {
        if self.panel_shows_workload(self.focus) {
            return CommandOutcome::None;
        }
        // The other panel is the passive one: the user asked to keep looking at these files.
        self.set_panel_workload(self.focus.other(), true)
    }

    /// True when either panel is showing the workload status.
    pub fn any_panel_shows_workload(&self) -> bool {
        self.left.workload || self.right.workload
    }

    /// The side currently showing the workload status, if any.
    ///
    /// The focused side wins when both show it, so a command always acts on what the user is
    /// looking at rather than on an arbitrary panel.
    pub fn workload_side(&self) -> Option<Side> {
        if self.panel_shows_workload(self.focus) {
            return Some(self.focus);
        }
        [Side::Left, Side::Right]
            .into_iter()
            .find(|side| self.panel_shows_workload(*side))
    }

    /// Open the status view in a separate window.
    pub fn open_workload_window(&mut self) -> CommandOutcome {
        if self.show_workload_window {
            return CommandOutcome::None;
        }
        self.show_workload_window = true;
        let text = self.t("workload.window.opened");
        self.report(text);
        CommandOutcome::Ok
    }
}

/// What happened when the owner asked the status view to do something.
///
/// Every outcome names the durable change it made, so the message the user reads is the record and
/// not a restatement of the click.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkloadActionResult {
    /// The pause was recorded with this reason.
    Paused(PauseKind),
    /// The workload continues on this provider.
    Resumed(String),
    /// The work moved, or could not.
    Handed(rc_runtime::workload_run::Handover),
    /// The destinations a handover would be allowed to choose, in the router's order.
    Reviewed(Vec<Replacement>),
    /// The workload is executing now on this provider.
    Started { provider: String },
    /// A live run was asked to stop at its next safe point and paused there.
    Pausing,
    /// A live run was asked to stop for good, recording the owner's cancellation.
    Stopping,
    /// The recovery proposal for an interrupted workload, already ruled on by the record.
    Rescued(Box<rc_runtime::workload_rescue::Outcome>),
}

impl Model {
    /// The durable workload journal of this profile.
    ///
    /// One journal for the whole profile, exactly as the executor writes it, so the status view
    /// reads the same records the runtime does rather than a copy.
    pub fn workload_journal(&self) -> Journal {
        Journal::in_profile(&self.config_dir())
    }

    /// Every workload the journal holds, plus the records this build could not read.
    pub fn workload_entries(&self) -> (Vec<workload_board::Entry>, Vec<(String, String)>) {
        workload_board::list(&self.workload_journal())
    }

    /// True when a workload is paused and the owner may continue it.
    pub fn workload_can_resume(&self, id: &str) -> bool {
        self.workload_entry(id)
            .is_some_and(|entry| entry.options.can_resume)
    }

    /// One workload from the journal, when it is readable.
    pub fn workload_entry(&self, id: &str) -> Option<workload_board::Entry> {
        self.workload_journal()
            .load(id)
            .ok()
            .map(|workload| workload_board::entry_of(&workload))
    }

    /// Record that the owner stopped this workload.
    ///
    /// This is *not* a capacity suspension: the reason recorded is the owner's own, so nothing
    /// restarts the work on its own and a later status view says who stopped it.
    pub fn cancel_workload(&mut self, id: &str) -> Result<WorkloadActionResult, String> {
        let (workload, journal) = self.open_workload(id)?;
        let provider = workload
            .provider
            .clone()
            .or_else(|| {
                workload
                    .capacity_pause
                    .as_ref()
                    .map(|pause| pause.provider.clone())
            })
            .ok_or_else(|| self.t("workload.error.no_provider"))?;
        let now = now();
        let mut record = workload;
        workload_board::record_action(&mut record, &journal, Action::Cancel, &provider, now)
            .map_err(|error| error.to_string())?;
        Ok(WorkloadActionResult::Paused(PauseKind::OwnerCancelled))
    }

    /// Continue a paused workload on the provider it already names.
    ///
    /// The owner's explicit decision, so it needs no router choice — but the executor's own
    /// reconciliation still runs first, so an operation whose outcome is unknown is never replayed.
    pub fn resume_workload(&mut self, id: &str) -> Result<WorkloadActionResult, String> {
        let (mut workload, journal) = self.open_workload(id)?;
        let provider = workload_board::resume_here(&mut workload, &journal, now())
            .map_err(|error| error.to_string())?;
        Ok(WorkloadActionResult::Resumed(provider))
    }

    /// Show which replacements a handover would be allowed to choose, changing nothing.
    pub fn review_workload_replacements(
        &mut self,
        id: &str,
    ) -> Result<WorkloadActionResult, String> {
        // A live run holds the record and its lease, so a review would describe a decision nobody
        // could take while it runs. The owner stops or pauses the run first, which is also the only
        // way the move can be performed safely.
        if self.workload_runs.is_running(id) {
            return Err(self.t("workload.run.already_running"));
        }
        let (mut workload, journal) = self.open_workload(id)?;
        let catalogue = self.settings.agent.model_catalog.clone();
        let quota = self.workload_quota()?;
        // The requirement and the per-destination permission must agree: if the router were told
        // remote is not allowed while the closure permits a remote endpoint, every remote
        // candidate would be silently unreachable and the review would show nothing.
        let mut requirement = rc_core::routing::Workload::text("chat", 128, 128);
        requirement.allow_remote = self.remote_inference_allowed();
        let allow_remote = self.remote_inference_allowed();
        let route = Route {
            catalogue: &catalogue,
            quota: &quota,
            requirement: &requirement,
            now: now(),
        };
        let reviewed = workload_board::review_replacements(
            &mut workload,
            &journal,
            &route,
            |connection, _| destination_permitted(connection, allow_remote),
        )
        .map_err(|error| error.to_string())?;
        Ok(WorkloadActionResult::Reviewed(reviewed))
    }

    /// Move a paused workload to the destination the owner reviewed first.
    ///
    /// The allowance is the bounded default (one automatic handover): a status view does not get to
    /// walk through a list of providers, so a workload that has already moved once is left paused
    /// for the owner rather than handed on again.
    pub fn hand_over_workload(&mut self, id: &str) -> Result<WorkloadActionResult, String> {
        // The same rule as the review, for the same reason: one writer per record, and a run is a
        // writer.
        if self.workload_runs.is_running(id) {
            return Err(self.t("workload.run.already_running"));
        }
        let (mut workload, journal) = self.open_workload(id)?;
        let catalogue = self.settings.agent.model_catalog.clone();
        let quota = self.workload_quota()?;
        // The requirement and the per-destination permission must agree: if the router were told
        // remote is not allowed while the closure permits a remote endpoint, every remote
        // candidate would be silently unreachable and the review would show nothing.
        let mut requirement = rc_core::routing::Workload::text("chat", 128, 128);
        requirement.allow_remote = self.remote_inference_allowed();
        let allow_remote = self.remote_inference_allowed();
        let route = Route {
            catalogue: &catalogue,
            quota: &quota,
            requirement: &requirement,
            now: now(),
        };
        // The allowance belongs to the run, not to the click: pressing the button twice must not
        // walk the workload through a list of providers. When this application has not moved this
        // workload yet, the ledger starts from the *durable* history rather than from nothing, so
        // restarting the application cannot hand a workload a fresh list of destinations either.
        let mut ledger = self.workload_handovers.get(id).cloned().unwrap_or_else(|| {
            rc_runtime::workload_run::HandoverLedger::from_history(&workload.handovers, 1)
        });
        let outcome = workload_board::hand_over(
            &mut workload,
            &journal,
            &route,
            |connection, _| destination_permitted(connection, allow_remote),
            &mut ledger,
        )
        .map_err(|error| error.to_string())?;
        self.workload_handovers.insert(id.to_string(), ledger);
        Ok(WorkloadActionResult::Handed(outcome))
    }

    /// True when the owner permits inference to leave this machine.
    pub(crate) fn remote_inference_allowed(&self) -> bool {
        self.settings.agent.allow_remote_models
    }

    /// The application's own durable token ledger, snapshotted for one routing question.
    ///
    /// Routing without a ledger would promise capacity nobody accounted for, so a ledger that
    /// cannot be read is an error the status view shows rather than an empty ledger that looks
    /// like unlimited budget.
    pub(crate) fn workload_quota(&mut self) -> Result<rc_core::quota::QuotaLedger, String> {
        let shared = self.quota_ledger()?;
        match shared {
            Some(ledger) => Ok(ledger
                .lock()
                .map_err(|_| "quota ledger is poisoned")?
                .clone()),
            None => rc_core::quota::QuotaLedger::new(&[]).map_err(|error| error.to_string()),
        }
    }

    /// Read one workload and its journal, returning the errors a status view can show.
    pub(crate) fn open_workload(&self, id: &str) -> Result<(Workload, Journal), String> {
        let journal = self.workload_journal();
        let workload = journal.load(id).map_err(|error| error.to_string())?;
        Ok((workload, journal))
    }
}

/// The existing disclosure rule for one exact inference destination.
///
/// A local endpoint stays local, so a handover to it discloses nothing new. A remote destination is
/// permitted only when the owner has allowed remote inference at all, and the decision is made for
/// this exact connection rather than for "a provider", so a grant for one endpoint cannot authorize
/// another.
fn destination_permitted(connection: &ProviderConnection, allow_remote: bool) -> bool {
    connection.looks_local() || allow_remote
}

/// Wall-clock seconds, the unit the durable journal records.
fn now() -> i64 {
    chrono::Local::now().timestamp()
}

/// The Providers view: which connection offers what, read from the owner's own configuration
/// (priority 7, Phase 39.3).
///
/// The view is a *model* decision before it is a drawing decision: `rc_runtime::provider_view` says
/// what may be shown and in which state, and the view only renders that. Nothing here probes a
/// provider, so opening the view never sends a request anywhere.
impl Model {
    /// True when this panel is showing the provider view instead of a file list.
    pub fn panel_shows_providers(&self, side: Side) -> bool {
        self.panel(side).providers
    }

    /// True when either panel is showing the provider view.
    pub fn any_panel_shows_providers(&self) -> bool {
        self.left.providers || self.right.providers
    }

    /// Show or hide the provider view in a panel; the listing stays loaded either way.
    ///
    /// The three panel surfaces are mutually exclusive: one pane cannot show a file list, a chat and
    /// a management view at once, and silently stacking them would hide whichever the user looked at
    /// last.
    pub fn set_panel_providers(&mut self, side: Side, show: bool) -> CommandOutcome {
        let already = self.panel_shows_providers(side);
        if already == show {
            return CommandOutcome::None;
        }
        {
            let panel = match side {
                Side::Left => &mut self.left,
                Side::Right => &mut self.right,
            };
            panel.providers = show;
            if show {
                panel.chat = false;
                panel.workload = false;
                panel.billing = false;
                panel.library = false;
                panel.workplace = false;
                panel.activity = false;
                panel.activity_process = None;
                panel.shared_preview = false;
                panel.shared_preview_id = None;
            }
        }
        if show {
            self.focus = side;
        }
        let key = if show {
            "providers.pane.opened"
        } else {
            "providers.pane.closed"
        };
        let text = self.t(key);
        self.report(text);
        CommandOutcome::Ok
    }

    /// Put the provider view in the panel that is *not* focused, so the files stay visible.
    pub fn open_providers_beside_files(&mut self) -> CommandOutcome {
        if self.panel_shows_providers(self.focus) {
            return CommandOutcome::None;
        }
        self.set_panel_providers(self.focus.other(), true)
    }

    /// Open the provider view in its own window.
    pub fn open_providers_window(&mut self) -> CommandOutcome {
        if self.show_providers_window {
            return CommandOutcome::None;
        }
        self.show_providers_window = true;
        let text = self.t("providers.window.opened");
        self.report(text);
        CommandOutcome::Ok
    }

    /// Every provider row, built from the catalogue and the *presence* of stored credentials.
    ///
    /// The credential store is asked whether a slot exists, never what it contains: a management view
    /// is not a place a secret appears.
    pub fn provider_rows(&self) -> Vec<rc_runtime::provider_view::ProviderRow> {
        let catalogue = &self.settings.agent.model_catalog;
        // The lifecycle states are what an earlier explicit check found; nothing is probed here, which
        // is why opening this view sends no request anywhere (LIS.1/LIS.4).
        rc_runtime::provider_view::rows_with_services(
            catalogue,
            |slot| self.secrets.get(slot).is_ok_and(|found| found.is_some()),
            &self.service_states,
        )
    }
}

impl Model {
    /// True when this panel is showing the Capacity & Billing view.
    pub fn panel_shows_billing(&self, side: Side) -> bool {
        self.panel(side).billing
    }

    /// True when either panel is showing the Capacity & Billing view.
    pub fn any_panel_shows_billing(&self) -> bool {
        self.left.billing || self.right.billing
    }

    /// Show or hide the Capacity & Billing view in a panel; the listing stays loaded either way.
    pub fn set_panel_billing(&mut self, side: Side, show: bool) -> CommandOutcome {
        if self.panel_shows_billing(side) == show {
            return CommandOutcome::None;
        }
        {
            let panel = match side {
                Side::Left => &mut self.left,
                Side::Right => &mut self.right,
            };
            panel.billing = show;
            if show {
                panel.chat = false;
                panel.workload = false;
                panel.providers = false;
                panel.library = false;
                panel.workplace = false;
                panel.activity = false;
                panel.activity_process = None;
                panel.shared_preview = false;
                panel.shared_preview_id = None;
            }
        }
        if show {
            self.focus = side;
        }
        let key = if show {
            "billing.pane.opened"
        } else {
            "billing.pane.closed"
        };
        let text = self.t(key);
        self.report(text);
        CommandOutcome::Ok
    }

    /// Put the Capacity & Billing view in the panel that is *not* focused.
    pub fn open_billing_beside_files(&mut self) -> CommandOutcome {
        if self.panel_shows_billing(self.focus) {
            return CommandOutcome::None;
        }
        self.set_panel_billing(self.focus.other(), true)
    }

    /// Open the Capacity & Billing view in its own window.
    pub fn open_billing_window(&mut self) -> CommandOutcome {
        if self.show_billing_window {
            return CommandOutcome::None;
        }
        self.show_billing_window = true;
        let text = self.t("billing.window.opened");
        self.report(text);
        CommandOutcome::Ok
    }
}

impl Model {
    /// True when this panel is showing the Model Library.
    pub fn panel_shows_library(&self, side: Side) -> bool {
        self.panel(side).library
    }

    /// True when either panel is showing the Model Library.
    pub fn any_panel_shows_library(&self) -> bool {
        self.left.library || self.right.library
    }

    /// Show or hide the Model Library in a panel; the listing stays loaded either way.
    pub fn set_panel_library(&mut self, side: Side, show: bool) -> CommandOutcome {
        if self.panel_shows_library(side) == show {
            return CommandOutcome::None;
        }
        {
            let panel = match side {
                Side::Left => &mut self.left,
                Side::Right => &mut self.right,
            };
            panel.library = show;
            if show {
                panel.chat = false;
                panel.workload = false;
                panel.providers = false;
                panel.billing = false;
            }
        }
        if show {
            self.focus = side;
        }
        let key = if show {
            "library.pane.opened"
        } else {
            "library.pane.closed"
        };
        let text = self.t(key);
        self.report(text);
        CommandOutcome::Ok
    }

    /// Put the Model Library in the panel that is not focused, so the files stay visible.
    pub fn open_library_beside_files(&mut self) -> CommandOutcome {
        if self.panel_shows_library(self.focus) {
            return CommandOutcome::None;
        }
        self.set_panel_library(self.focus.other(), true)
    }

    /// Open the Model Library in its own window.
    pub fn open_library_window(&mut self) -> CommandOutcome {
        if self.show_library_window {
            return CommandOutcome::None;
        }
        self.show_library_window = true;
        let text = self.t("library.window.opened");
        self.report(text);
        CommandOutcome::Ok
    }

    /// Build the library the view draws.
    ///
    /// Every fact is already held: the catalogue, the service states an earlier explicit check recorded,
    /// and the memory figure this one call reads. Nothing here contacts a provider, starts an engine,
    /// downloads a model or spends anything — which is the rule the whole surface rests on.
    pub fn model_library(&self) -> rc_runtime::model_library::Library {
        rc_runtime::model_library::library(rc_runtime::model_library::Inputs {
            catalogue: &self.settings.agent.model_catalog,
            memory: rc_core::hardware::MemoryFacts::now(),
            services: &self.service_states,
            has_secret: &|slot| self.secrets.get(slot).is_ok_and(|found| found.is_some()),
            now: chrono::Local::now().timestamp(),
        })
    }

    /// Which rows the library shows, and in what order. View state, not configuration.
    pub fn library_rows(
        &self,
        library: &rc_runtime::model_library::Library,
    ) -> Vec<rc_runtime::model_library::Row> {
        rc_runtime::model_library::arrange(&library.rows, self.library_filter, self.library_sort)
    }

    /// Choose the library's filter; the view redraws from data it already has.
    pub fn set_library_filter(&mut self, filter: rc_runtime::model_library::Filter) {
        self.library_filter = filter;
    }

    /// Choose the library's order.
    pub fn set_library_sort(&mut self, sort: rc_runtime::model_library::Sort) {
        self.library_sort = sort;
    }

    /// Show or hide the advanced evidence in the library.
    pub fn set_library_show_advanced(&mut self, show: bool) {
        self.library_show_advanced = show;
    }

    /// Switch one catalogue model on or off, through the validating setter the page already uses.
    pub fn library_set_enabled(&mut self, model_id: &str, enabled: bool) -> CommandOutcome {
        if !self
            .settings
            .agent
            .model_catalog
            .models
            .iter()
            .any(|model| model.id == model_id)
        {
            // The catalogue setter writes what it finds; finding nothing is a refusal to report, not a
            // success to ignore.
            let message = self.tf("ai.model.unknown", &[("model", model_id)]);
            self.report_error(message.clone());
            return CommandOutcome::Failed(message);
        }
        let mut catalogue = std::mem::take(&mut self.settings.agent.model_catalog);
        let outcome = self.set_model_enabled(&mut catalogue, model_id, enabled);
        self.settings.agent.model_catalog = catalogue;
        match outcome {
            Ok(()) => {
                self.mark_settings_dirty();
                let text = self.tf(
                    if enabled {
                        "library.status.enabled"
                    } else {
                        "library.status.disabled"
                    },
                    &[("model", model_id)],
                );
                self.report(text);
                CommandOutcome::Ok
            }
            Err(message) => {
                self.report_error(message.clone());
                CommandOutcome::Failed(message)
            }
        }
    }

    /// Make one catalogue model the model ordinary chat uses.
    ///
    /// This writes the `chat` route — the same store a hand-edited route lives in — so the choice is
    /// persisted, validated and visible on the routing page rather than being a second kind of selection.
    pub fn library_use_for_chat(&mut self, model_id: &str) -> CommandOutcome {
        let mut catalogue = std::mem::take(&mut self.settings.agent.model_catalog);
        if !catalogue.routes.iter().any(|route| route.task == "chat") {
            // An absent route is created rather than assumed: `add_route` refuses a duplicate and
            // validates the catalogue after the change.
            match self.add_route(&mut catalogue, "chat") {
                Ok(()) => {}
                Err(message) => {
                    self.settings.agent.model_catalog = catalogue;
                    self.report_error(message.clone());
                    return CommandOutcome::Failed(message);
                }
            }
        }
        let outcome = match catalogue.routes.iter().find(|route| route.task == "chat") {
            Some(route) => {
                let mut ids: Vec<String> = vec![model_id.to_string()];
                ids.extend(
                    route
                        .model_ids
                        .iter()
                        .filter(|existing| existing.as_str() != model_id)
                        .cloned(),
                );
                self.set_route_models(&mut catalogue, "chat", &ids.join(", "))
            }
            None => Err(self.t("ai.route.task_needed")),
        };
        self.settings.agent.model_catalog = catalogue;
        match outcome {
            Ok(()) => {
                self.mark_settings_dirty();
                let text = self.tf("library.status.chat", &[("model", model_id)]);
                self.report(text);
                CommandOutcome::Ok
            }
            Err(message) => {
                self.report_error(message.clone());
                CommandOutcome::Failed(message)
            }
        }
    }

    /// Run the repair a row offers.
    ///
    /// Every repair is an existing operation: discovery, the reviewed start, the options page where a
    /// credential is stored, a catalogue switch, or the Providers view. Nothing new is invented here, and
    /// nothing that could start a provider or spend money happens without the owner's answer.
    pub fn library_repair(
        &mut self,
        repair: rc_runtime::model_library::Repair,
        connection: &str,
    ) -> CommandOutcome {
        use rc_runtime::model_library::Repair;
        match repair {
            Repair::Discover => self.discover_models_background(connection),
            Repair::StartProvider => self.offer_service_start(connection),
            Repair::AddCredential | Repair::OpenProviders | Repair::EnableProvider => {
                let _ = self.open_options_on(crate::model::dialogs::OptionsTab::Models);
                CommandOutcome::Ok
            }
            Repair::EnableModel => CommandOutcome::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::model::{CommandOutcome, Model, Side};
    use rc_core::config::Settings;
    use rc_core::location::Location;

    fn model(fixture: &std::path::Path) -> Model {
        // A fixture path is absolute, and joining it into a single name would contain `:`
        // and `\` on Windows. Use its file name under the same parent instead.
        let parent = fixture
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."));
        let name = fixture
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_default();
        let other = parent.join(format!("rc-workloadpane-{}-{}", std::process::id(), name));
        std::fs::create_dir_all(&other).unwrap();
        Model::for_test(
            Settings::default(),
            Location::local(fixture),
            Location::local(&other),
        )
    }

    #[test]
    fn the_status_view_can_be_shown_in_either_panel_and_hidden_again() {
        let left = tempfile::tempdir().unwrap();
        let mut model = model(left.path());
        for side in [Side::Left, Side::Right] {
            assert!(!model.panel_shows_workload(side));
            assert_eq!(model.set_panel_workload(side, true), CommandOutcome::Ok);
            assert!(model.panel_shows_workload(side));
            assert_eq!(model.focus, side, "the pane the user asked for takes focus");
            // Setting the same thing twice does nothing rather than reporting a change.
            assert_eq!(model.set_panel_workload(side, true), CommandOutcome::None);
            assert_eq!(model.set_panel_workload(side, false), CommandOutcome::Ok);
            assert!(!model.panel_shows_workload(side));
        }
        assert!(!model.any_panel_shows_workload());
    }

    #[test]
    fn the_status_view_and_the_chat_never_share_one_panel() {
        let left = tempfile::tempdir().unwrap();
        let mut model = model(left.path());
        // Opening the status view where the chat is showing replaces it, rather than hiding it
        // behind an invisible toggle the user cannot get back to.
        model.set_panel_chat(Side::Left, true);
        assert!(model.panel_shows_chat(Side::Left));
        model.set_panel_workload(Side::Left, true);
        assert!(model.panel_shows_workload(Side::Left));
        assert!(!model.panel_shows_chat(Side::Left));
        // And the reverse.
        model.set_panel_chat(Side::Left, true);
        assert!(model.panel_shows_chat(Side::Left));
        assert!(!model.panel_shows_workload(Side::Left));
    }

    #[test]
    fn showing_the_status_view_leaves_the_listing_and_its_location_untouched() {
        let left = tempfile::tempdir().unwrap();
        std::fs::write(left.path().join("kept.txt"), b"kept").unwrap();
        let mut model = model(left.path());
        let before = model.panel(Side::Left).location().clone();
        model.panel_mut(Side::Left).selection.set(["kept.txt"]);
        model.set_panel_workload(Side::Left, true);
        // While the status view is shown the panel still holds the same directory, the same
        // selection and the same entries, so switching back is instant.
        assert_eq!(model.panel(Side::Left).location(), &before);
        assert_eq!(
            model.panel(Side::Left).selection.names(),
            vec!["kept.txt".to_string()],
            "the selection survives"
        );
        assert!(
            model
                .panel(Side::Left)
                .listing
                .entries()
                .iter()
                .any(|entry| entry.name == "kept.txt"),
            "the listing was never reloaded or dropped"
        );
        model.set_panel_workload(Side::Left, false);
        assert!(
            model
                .panel(Side::Left)
                .listing
                .entries()
                .iter()
                .any(|entry| entry.name == "kept.txt")
        );
    }

    #[test]
    fn the_status_view_can_be_put_beside_the_files_and_in_its_own_window() {
        let left = tempfile::tempdir().unwrap();
        let mut model = model(left.path());
        // "Beside the files" always uses the passive panel, so the current files stay visible.
        model.focus = Side::Left;
        assert_eq!(model.open_workload_beside_files(), CommandOutcome::Ok);
        assert!(model.panel_shows_workload(Side::Right));
        assert!(!model.panel_shows_workload(Side::Left));
        // Asking again from the same side does nothing: it cannot open twice.
        model.focus = Side::Left;
        assert_eq!(model.open_workload_beside_files(), CommandOutcome::None);
        // The window is independent of the panels and opens once.
        assert!(!model.show_workload_window);
        assert_eq!(model.open_workload_window(), CommandOutcome::Ok);
        assert!(model.show_workload_window);
        assert_eq!(model.open_workload_window(), CommandOutcome::None);
    }

    #[test]
    fn the_active_status_panel_follows_the_focus_and_falls_back_to_the_other_side() {
        let left = tempfile::tempdir().unwrap();
        let mut model = model(left.path());
        assert_eq!(model.workload_side(), None);
        model.set_panel_workload(Side::Right, true);
        model.focus = Side::Left;
        // Nothing on the focused side, so the visible one is reported rather than None.
        assert_eq!(model.workload_side(), Some(Side::Right));
        model.set_panel_workload(Side::Left, true);
        model.focus = Side::Left;
        // Both show it: the focused side wins, so a command acts on what the user is looking at.
        assert_eq!(model.workload_side(), Some(Side::Left));
        model.focus = Side::Right;
        assert_eq!(model.workload_side(), Some(Side::Right));
    }

    #[test]
    fn the_automatic_handover_allowance_belongs_to_the_run_not_to_the_click() {
        // The plan bounds automatic switching so a workload cannot be walked through a list of
        // providers. If the ledger were created per click, pressing the button twice would defeat
        // that bound; this test is the guard.
        use super::{Journal, ProviderConnection, Workload, WorkloadActionResult};
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::in_profile(dir.path());
        let now = 1_000;
        let mut record = Workload::new("bounded", "publish the report", now);
        {
            let mut session = rc_core::workload::Session::open(&mut record, &journal, now).unwrap();
            session
                .add(rc_core::workload::StepSpec::new("upload", "upload it").accepting("uploaded"))
                .unwrap();
            rc_runtime::workload_run::record_pause(
                &mut session,
                "account-a",
                rc_core::provider_capacity::PauseReason::capacity_exhaustion(),
                None,
                now,
            )
            .unwrap();
        }
        let mut model = model(dir.path());
        // The workload journal lives in this profile, not the process-wide one.
        model.config_dir_override = Some(dir.path().to_path_buf());
        // Two connections, both permitted, so only the allowance can stop the second move.
        let connection = |id: &str, url: &str| ProviderConnection::new(id, url);
        model.settings.agent.model_catalog = rc_core::model_catalog::ModelCatalog {
            models: vec![
                rc_core::model_catalog::ModelProfile {
                    id: "account-a".into(),
                    connection_id: "account-a".into(),
                    model_id: "account-a".into(),
                    enabled: true,
                    // The endpoint is loopback, so the owner classifies these as local.
                    local: true,
                    context_tokens: Some(8_192),
                    capabilities: [rc_core::model_catalog::Capability::Text]
                        .into_iter()
                        .collect(),
                    ..rc_core::model_catalog::ModelProfile::default()
                },
                rc_core::model_catalog::ModelProfile {
                    id: "swap".into(),
                    connection_id: "account-b".into(),
                    model_id: "swap".into(),
                    enabled: true,
                    local: true,
                    context_tokens: Some(8_192),
                    capabilities: [rc_core::model_catalog::Capability::Text]
                        .into_iter()
                        .collect(),
                    ..rc_core::model_catalog::ModelProfile::default()
                },
            ],
            connections: vec![
                connection("account-a", "http://127.0.0.1:11434"),
                connection("account-b", "http://127.0.0.1:11435"),
            ],
            routes: vec![rc_core::model_catalog::RoutingPreference {
                task: "chat".into(),
                model_ids: vec!["account-a".to_owned(), "swap".to_owned()],
                ..rc_core::model_catalog::RoutingPreference::default()
            }],
            ..rc_core::model_catalog::ModelCatalog::default()
        };
        let first = model.hand_over_workload("bounded").unwrap();
        let WorkloadActionResult::Handed(outcome) = &first else {
            panic!("expected a handover outcome, got {first:?}");
        };
        assert!(
            outcome.resumed(),
            "the first move is permitted: {outcome:?}"
        );
        assert_eq!(model.workload_handovers["bounded"].attempts(), 1);
        // The replacement runs out of capacity too; the same run may not move again.
        let mut record = journal.load("bounded").unwrap();
        record.capacity_pause = Some(rc_core::provider_capacity::Pause::on_capacity(
            "swap",
            rc_core::provider_capacity::Snapshot::new(0, None).unwrap(),
        ));
        let pause = record
            .capacity_pause
            .clone()
            .expect("the fixture paused it");
        let mut session = rc_core::workload::Session::open(&mut record, &journal, 2_000).unwrap();
        session.checkpoint_pause(pause, 2_000).unwrap();
        drop(session);
        let second = model.hand_over_workload("bounded").unwrap();
        let WorkloadActionResult::Handed(outcome) = &second else {
            panic!("expected a handover outcome, got {second:?}");
        };
        assert!(
            matches!(
                outcome,
                rc_runtime::workload_run::Handover::AllowanceUsed { .. }
            ),
            "a second automatic move in the same run is refused: {outcome:?}"
        );
    }
}
