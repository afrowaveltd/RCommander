//! Revealing an item in a panel, in the application (Phase 42.2).
//!
//! [`rc_core::reveal`] decides *which* panel and *whether* anything has to move. This file does the moving:
//! it reads the two panels' state into [`Facts`], follows the plan, locates the entry, and reports what
//! happened in the owner's words. Everything it uses already existed — `open_in` navigates and records
//! history, the listing finds a name, the panel holds the cursor, selection and mask — so this is not a
//! second navigation stack but one decision applied to the one that is there.
//!
//! Three rules shape the code:
//!
//! * **Nothing is reported as revealed until it is located.** The plan is a decision; the outcome is what
//!   the listing actually holds afterwards.
//! * **A filtered listing is not a missing file.** A name mask or a quick filter can hide an entry that is
//!   right there. A reveal that meets one clears the filter, says so, and looks again — rather than
//!   claiming the file has gone.
//! * **A pending reveal belongs to one panel and one directory.** If the owner navigates while it is
//!   waiting, the request is invalidated rather than applied to whatever the panel shows next.

use super::{CommandOutcome, Model, Side};
use rc_core::location::Location;
use rc_core::reveal::{self, Facts, Plan, RevealPolicy, RevealReason, SideId};
use std::path::PathBuf;

/// How a reveal ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RevealOutcome {
    /// The entry is in front of the owner: in that panel, under the cursor, selected.
    Revealed {
        side: Side,
        entry: String,
        reason: RevealReason,
        /// True when a name mask or quick filter had to be cleared to show it.
        cleared_filter: bool,
    },
    /// The reveal is waiting for the panel to finish showing the directory.
    Pending { side: Side, entry: String },
    /// The directory is there, the entry is not.
    Missing { side: Side, entry: String },
}

/// One reveal that has not settled yet.
///
/// The identifier exists so a later frame can tell its own request from a newer one: two reveals in a row
/// must not leave the panel jumping between two targets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingReveal {
    pub id: u64,
    pub side: Side,
    /// The directory the panel must still be showing for this request to be meaningful.
    pub parent: PathBuf,
    pub entry: String,
}

/// The logical side of the core contract.
fn side_id(side: Side) -> SideId {
    match side {
        Side::Left => SideId::Left,
        Side::Right => SideId::Right,
    }
}

/// The application side of the core contract.
fn app_side(side: SideId) -> Side {
    match side {
        SideId::Left => Side::Left,
        SideId::Right => Side::Right,
    }
}

impl Model {
    /// Reveal `path` according to `policy`; this is the mechanism every surface uses.
    pub fn reveal_in_panel(
        &mut self,
        policy: RevealPolicy,
        path: &std::path::Path,
    ) -> CommandOutcome {
        let facts = self.reveal_facts(path);
        let plan = match reveal::plan(policy, path, &facts) {
            Ok(plan) => plan,
            Err(refusal) => {
                let text = self.t(refusal.code());
                self.report_error(text.clone());
                return CommandOutcome::Failed(text);
            }
        };
        self.apply_reveal(plan)
    }

    /// Reveal `path` in a named panel: the owner's instruction, which no policy overrides.
    pub fn reveal_in_side(&mut self, side: Side, path: &std::path::Path) -> CommandOutcome {
        self.reveal_in_panel(RevealPolicy::Explicit(side_id(side)), path)
    }

    /// What the two panels hold, for the decision.
    fn reveal_facts(&self, path: &std::path::Path) -> Facts {
        let parent = path
            .parent()
            .map(|parent| Location::local(parent.to_path_buf()))
            .unwrap_or_else(|| self.active().location().clone());
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let shows = |side: Side| self.panel_shows_entry(side, parent.as_path(), &name);
        Facts {
            origin: side_id(self.focus),
            focus: side_id(self.focus),
            locations: [
                self.panel(Side::Left).location().clone(),
                self.panel(Side::Right).location().clone(),
            ],
            shows_the_entry: [shows(Side::Left), shows(Side::Right)],
        }
    }

    /// True when this panel is at `directory` and its listing holds `name`.
    ///
    /// The exact name is asked first; the case-insensitive comparison is the fallback a case-insensitive
    /// file system needs, because there the entry's real name may differ from the one the caller has.
    fn panel_shows_entry(
        &self,
        side: Side,
        directory: Option<&std::path::Path>,
        name: &str,
    ) -> bool {
        let Some(directory) = directory else {
            return false;
        };
        let panel = self.panel(side);
        if !panel
            .location()
            .as_path()
            .is_some_and(|path| path == directory)
        {
            return false;
        }
        self.locate_entry(side, name).is_some()
    }

    /// The index of `name` in this panel's listing, exactly — and ignoring case only where the file system
    /// itself says the two spellings are one file.
    ///
    /// The distinction matters because it is a correctness question, not a style one. On a case-sensitive
    /// file system `README.md` and `Readme.md` are two different files, so a missing `README.md` must be
    /// reported as missing rather than silently revealing its neighbour. The filesystem is asked directly
    /// (`directory/name` exists?), which is the only authority on its own semantics; a filesystem that is
    /// case-insensitive answers yes and the fallback is used. Two candidates are **never** guessed between.
    fn locate_entry(&self, side: Side, name: &str) -> Option<(usize, String)> {
        if name.is_empty() {
            return None;
        }
        let entries = self.panel(side).entries();
        if let Some(index) = entries.iter().position(|entry| entry.name == name) {
            return Some((index, name.to_string()));
        }
        // Candidate spellings that differ only in case.
        let candidates: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| reveal::matches_ignoring_case(&entry.name, name))
            .map(|(index, _)| index)
            .collect();
        // None to fall back to, or more than one to choose between: either way this is not a match.
        if candidates.len() != 1 {
            return None;
        }
        // The requested spelling must name a file. On a case-insensitive file system it does, and it is the
        // candidate; on a case-sensitive one it does not, and the neighbour is a different file.
        let directory = self.panel(side).location().as_path()?;
        if !directory.join(name).exists() {
            return None;
        }
        let index = candidates[0];
        Some((index, entries[index].name.clone()))
    }

    /// Perform a decided reveal.
    fn apply_reveal(&mut self, plan: Plan) -> CommandOutcome {
        let side = app_side(plan.side);
        let mut cleared_filter = false;
        // A listing can be older than the file system. Before navigating anywhere, ask the file system
        // whether the item is still there: a result accepted after its file was deleted must say so rather
        // than reveal a row that no longer describes anything.
        if !plan.path.exists() {
            // The panel may still be showing the stale row. Re-read it so the surface stops offering it.
            if self
                .panel(side)
                .location()
                .as_path()
                .is_some_and(|path| plan.path.parent().is_some_and(|parent| path == parent))
            {
                let location = self.panel(side).location().clone();
                let _ = self.open_in(side, location);
            }
            let text = self.tf(
                "reveal.missing",
                &[
                    ("entry", &plan.entry),
                    ("directory", &self.panel(side).location().display()),
                ],
            );
            self.reveal_pending = None;
            self.report_error(text.clone());
            return CommandOutcome::Failed(text);
        }
        if let Some(directory) = &plan.navigate_to {
            // The one navigation path the application has: it reads the listing, records history and
            // clears the previous selection, which is what moving to another directory means.
            if let Err(error) = self.open_in(side, Location::local(directory.clone())) {
                let text = self.tf(
                    "reveal.refused.unavailable",
                    &[
                        ("directory", &directory.display().to_string()),
                        ("reason", &error.to_string()),
                    ],
                );
                self.report_error(text.clone());
                return CommandOutcome::Failed(text);
            }
        }
        if self.locate_entry(side, &plan.entry).is_none() {
            // The directory is right and the entry is invisible: a name mask or a quick filter is the only
            // thing in this application that hides an existing entry, so it is cleared and said out loud.
            if self.clear_listing_filters(side) {
                cleared_filter = true;
                if let Some(directory) = &plan.navigate_to {
                    let _ = self.open_in(side, Location::local(directory.clone()));
                } else {
                    // The listing has to be re-read for the cleared mask to take effect.
                    let location = self.panel(side).location().clone();
                    let _ = self.open_in(side, location);
                }
            }
        }
        match self.locate_entry(side, &plan.entry) {
            Some((index, located)) => {
                if plan.focus {
                    self.focus = side;
                }
                self.panel_mut(side).set_cursor(index);
                if plan.select {
                    self.panel_mut(side).selection.set([located.clone()]);
                }
                self.reveal_pending = None;
                let reason = self.t(reveal_reason_key(plan.reason));
                let text = if cleared_filter {
                    self.tf(
                        "reveal.revealed_filtered",
                        &[("entry", &located), ("reason", &reason)],
                    )
                } else {
                    self.tf(
                        "reveal.revealed",
                        &[("entry", &located), ("reason", &reason)],
                    )
                };
                self.report(text);
                CommandOutcome::Ok
            }
            None => {
                // The directory loaded and the entry is not in it. That is a miss, not a retry: the caller
                // is told, and no cursor is moved on the strength of a guess.
                self.reveal_pending = None;
                let text = self.tf(
                    "reveal.missing",
                    &[
                        ("entry", &plan.entry),
                        ("directory", &self.panel(side).location().display()),
                    ],
                );
                self.report_error(text.clone());
                CommandOutcome::Failed(text)
            }
        }
    }

    /// Clear a name mask or quick filter that is hiding entries, reporting whether anything changed.
    fn clear_listing_filters(&mut self, side: Side) -> bool {
        let panel = self.panel_mut(side);
        let mut changed = false;
        if panel.mask_spec.trim() != "*.*" && !panel.mask_spec.trim().is_empty() {
            panel.mask_spec = "*.*".to_string();
            changed = true;
        }
        if panel.quick.is_active() {
            panel.quick.reset();
            changed = true;
        }
        changed
    }

    /// The pending reveal, when one is waiting.
    pub fn pending_reveal(&self) -> Option<&PendingReveal> {
        self.reveal_pending.as_ref()
    }

    /// Cancel a pending reveal; the panel keeps whatever it is showing.
    pub fn cancel_reveal(&mut self) {
        self.reveal_pending = None;
    }

    /// Settle a pending reveal, returning true when its state changed.
    ///
    /// Called once a frame by the surface. A request whose panel has moved on is dropped rather than
    /// applied: the owner's newer navigation outranks a reveal they started before it.
    pub fn poll_reveal(&mut self) -> bool {
        let Some(pending) = self.reveal_pending.clone() else {
            return false;
        };
        let still_there = self
            .panel(pending.side)
            .location()
            .as_path()
            .is_some_and(|path| path == pending.parent);
        if !still_there {
            self.reveal_pending = None;
            let text = self.t("reveal.cancelled");
            self.report(text);
            return true;
        }
        match self.locate_entry(pending.side, &pending.entry) {
            Some((index, located)) => {
                self.focus = pending.side;
                self.panel_mut(pending.side).set_cursor(index);
                self.panel_mut(pending.side)
                    .selection
                    .set([located.clone()]);
                self.reveal_pending = None;
                let reason = self.t(reveal_reason_key(RevealReason::AlreadyShowingTheDirectory));
                let text = self.tf(
                    "reveal.revealed",
                    &[("entry", &located), ("reason", &reason)],
                );
                self.report(text);
                true
            }
            None => {
                // The panel is showing the directory and its listing is **settled** — reading one is
                // synchronous in this application, so once `open_in` has returned the listing is complete.
                // A settled listing that does not hold the entry is a miss, not a reason to wait: no
                // counter, no sleep and no polling loop, because there is nothing left to wait for. When a
                // future loader becomes asynchronous it must publish a settled signal, and this is the one
                // place that has to learn about it.
                self.reveal_pending = None;
                let text = self.tf(
                    "reveal.missing",
                    &[
                        ("entry", &pending.entry),
                        ("directory", &self.panel(pending.side).location().display()),
                    ],
                );
                self.report_error(text);
                true
            }
        }
    }
}

/// The translation key for a reason.
fn reveal_reason_key(reason: RevealReason) -> &'static str {
    match reason {
        RevealReason::ExplicitPanel => "reveal.reason.explicit",
        RevealReason::AlreadyShowingTheDirectory => "reveal.reason.directory",
        RevealReason::AlreadyShowingTheEntry => "reveal.reason.entry",
        RevealReason::InitiatingPanel => "reveal.reason.initiating",
        RevealReason::OtherPanel => "reveal.reason.other",
    }
}
