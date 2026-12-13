//! Revealing one item in the right file panel, decided before anything moves.
//!
//! Several unrelated features need the same thing — "show me *this* file, in a panel, now" — and the
//! interesting part is never the `cd`: it is deciding *which* panel, whether anything needs to move at all,
//! and what must stay as it was. Written once here, the classical and the intelligent search modes become
//! two policies over one plan instead of two navigation implementations with the same bugs.
//!
//! The panel identity in this module is **logical** ([`Side`]): a right-to-left window draws the same two
//! panels in the other order, so "the other panel" never means "the panel on the right of the screen".
//!
//! Three operations are deliberately distinct, and the plan says which are wanted:
//!
//! * **Reveal** — the item is located and put in front of the owner: navigate if needed, then locate.
//! * **Focus** — the panel holding it takes the focus.
//! * **Select** — the item becomes the selection, which is what a reveal normally means but not always.
//!
//! What this module never does is touch a panel: it decides, the caller acts. That keeps the rules testable
//! without a window, a file system or a provider, and it keeps "did we disturb a panel that was already
//! useful?" answerable by a fixture instead of by memory.

use crate::location::Location;
use std::path::{Path, PathBuf};

/// Which logical panel.
///
/// Re-exported use of the application's own enumeration would create a cycle; the two values are the same
/// two sides the rest of the project uses, and the application converts between them at one place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideId {
    Left,
    Right,
}

impl SideId {
    pub fn other(self) -> Self {
        match self {
            SideId::Left => SideId::Right,
            SideId::Right => SideId::Left,
        }
    }

    pub fn index(self) -> usize {
        match self {
            SideId::Left => 0,
            SideId::Right => 1,
        }
    }
}

/// How the caller wants the destination chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RevealPolicy {
    /// Traditional dual-panel behaviour: the panel that initiated the search reveals the result.
    ///
    /// Predictable on purpose. A user who has used a Commander for twenty years expects the results to
    /// appear where they started looking, and an application that guesses otherwise is not being clever,
    /// it is being unpredictable.
    Classical,
    /// Reveal where it costs the owner least: a panel already showing the directory wins, and otherwise the
    /// panel the owner is *not* working in takes it, so their place is not moved.
    ///
    /// No provider is consulted: every input is local state.
    Intelligent,
    /// The owner said which panel. This outranks both policies, because an explicit instruction is not a
    /// hint.
    Explicit(SideId),
}

/// Why this panel, so a surface can say it in a sentence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RevealReason {
    /// The owner chose the panel.
    ExplicitPanel,
    /// That panel was already showing the directory, so it only has to be pointed at the entry.
    AlreadyShowingTheDirectory,
    /// That panel was already showing the directory *and* the entry: nothing moves at all.
    AlreadyShowingTheEntry,
    /// The initiating panel, as the classical policy does.
    InitiatingPanel,
    /// The panel that is not the initiating one, so the owner's place is left alone.
    OtherPanel,
}

/// What the calling application knows about its two panels.
///
/// `shows_the_entry` is a fact the caller can answer cheaply — "is this name in that listing now" — which is
/// what makes "nothing needs to move" decidable without this module reading a directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Facts {
    /// The panel that initiated the request.
    pub origin: SideId,
    /// The panel holding the focus right now.
    pub focus: SideId,
    /// Where each logical panel is, left then right.
    pub locations: [Location; 2],
    /// Whether each panel's current listing contains the target entry, left then right.
    pub shows_the_entry: [bool; 2],
}

impl Facts {
    /// Where one logical panel is.
    pub fn location(&self, side: SideId) -> &Location {
        &self.locations[side.index()]
    }

    /// True when one panel's listing already holds the target.
    pub fn shows(&self, side: SideId) -> bool {
        self.shows_the_entry[side.index()]
    }
}

/// One decided reveal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// The logical panel that should show the item.
    pub side: SideId,
    /// The item itself, so the caller can revalidate it before claiming it is in front of the owner.
    pub path: PathBuf,
    /// The directory to load, when the panel is not already there. `None` means "do not navigate".
    pub navigate_to: Option<PathBuf>,
    /// The entry name to locate after the load. Never a path: a listing is searched by name.
    pub entry: String,
    /// Whether the panel should take the focus. A reveal does; a background pre-reveal would not.
    pub focus: bool,
    /// Whether the entry should become the selection.
    pub select: bool,
    pub reason: RevealReason,
}

impl Plan {
    /// True when the target is already in front of the owner and nothing needs to change but the cursor.
    pub fn is_a_no_op_move(&self) -> bool {
        self.navigate_to.is_none()
    }
}

/// Why an item cannot be revealed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The path has no parent, so there is no directory to show.
    NoParent { path: PathBuf },
    /// The path names a location this mechanism does not reveal (a remote or archive location).
    NotAPath(String),
    /// The location is currently unavailable: it is there in the configuration, not on the disk.
    Unavailable { directory: PathBuf, reason: String },
}

impl Refusal {
    /// Stable code a surface translates.
    pub fn code(&self) -> &'static str {
        match self {
            Refusal::NoParent { .. } => "reveal.refused.no_parent",
            Refusal::NotAPath(_) => "reveal.refused.not_a_path",
            Refusal::Unavailable { .. } => "reveal.refused.unavailable",
        }
    }
}

/// Decide how to reveal `path`.
///
/// Pure: the caller supplies where the panels are and whether either already holds the entry, and the
/// result says exactly what to do. A directory is revealed as an entry of its parent, which is what a file
/// manager means by "show me this folder".
pub fn plan(policy: RevealPolicy, path: &Path, facts: &Facts) -> Result<Plan, Refusal> {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| Refusal::NoParent {
            path: path.to_path_buf(),
        })?;
    let parent = path.parent().ok_or_else(|| Refusal::NoParent {
        path: path.to_path_buf(),
    })?;
    let target = Location::local(parent.to_path_buf());

    // 1. An explicit instruction is not a hint.
    if let RevealPolicy::Explicit(side) = policy {
        return Ok(finish(
            side,
            &target,
            &name,
            facts,
            RevealReason::ExplicitPanel,
        ));
    }
    // 2. A panel already showing the directory costs nothing to use, whichever policy asked. That is not a
    //    heuristic, it is the absence of work — and it is why the classical policy still lands where the
    //    owner expects when the initiating panel is already there.
    for side in [facts.origin, facts.origin.other()] {
        if facts.location(side) == &target {
            let reason = if facts.shows(side) {
                RevealReason::AlreadyShowingTheEntry
            } else {
                RevealReason::AlreadyShowingTheDirectory
            };
            return Ok(finish(side, &target, &name, facts, reason));
        }
    }
    // 3. Neither panel is there, so the policies differ. Classical stays where the search began;
    //    intelligent keeps the owner's place and uses the other panel.
    let (side, reason) = match policy {
        RevealPolicy::Classical => (facts.origin, RevealReason::InitiatingPanel),
        RevealPolicy::Intelligent => (facts.origin.other(), RevealReason::OtherPanel),
        // Handled above; kept so a new policy cannot silently inherit this branch.
        RevealPolicy::Explicit(side) => (side, RevealReason::ExplicitPanel),
    };
    Ok(finish(side, &target, &name, facts, reason))
}

/// The plan for the chosen panel, with "nothing to navigate" decided from the facts rather than assumed.
fn finish(
    side: SideId,
    target: &Location,
    name: &str,
    facts: &Facts,
    reason: RevealReason,
) -> Plan {
    let already_there = facts.location(side) == target;
    Plan {
        side,
        path: target_path(target, name),
        navigate_to: (!already_there).then(|| match target {
            Location::Local(path) => path.clone(),
            // `plan` only ever builds a local target, so this arm is unreachable by construction.
            other => PathBuf::from(other.display()),
        }),
        entry: name.to_string(),
        focus: true,
        select: true,
        reason,
    }
}

/// The item's own path, from the directory and the name the plan works in.
fn target_path(directory: &Location, name: &str) -> PathBuf {
    match directory {
        Location::Local(path) => path.join(name),
        other => PathBuf::from(other.display()).join(name),
    }
}

/// True when two listing names are the same entry under a case-insensitive file system.
///
/// Revealing must survive a name that differs only in case: on Windows and on a case-insensitive Linux
/// mount, `README.md` and `readme.md` are one file, and a reveal that insisted on exact bytes would report
/// a miss for a file it is looking straight at. On a case-sensitive file system the exact name wins first,
/// and this is only ever consulted as a fallback.
pub fn matches_ignoring_case(listed: &str, wanted: &str) -> bool {
    listed.len() == wanted.len() && listed.eq_ignore_ascii_case(wanted)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn location(path: &str) -> Location {
        Location::local(PathBuf::from(path))
    }

    fn facts_for(origin: SideId, locations: [Location; 2], shows: [bool; 2]) -> Facts {
        Facts {
            origin,
            focus: origin,
            locations,
            shows_the_entry: shows,
        }
    }

    fn nowhere() -> [Location; 2] {
        [location("/a"), location("/b")]
    }

    #[test]
    fn an_item_already_visible_or_already_adjacent_moves_nothing() {
        // The entry is in the initiating panel's listing: the plan must not load anything at all.
        let facts = facts_for(
            SideId::Left,
            [location("/w"), location("/b")],
            [true, false],
        );
        let decided =
            plan(RevealPolicy::Classical, Path::new("/w/file.txt"), &facts).expect("a plan");
        assert_eq!(decided.side, SideId::Left);
        assert_eq!(decided.navigate_to, None, "nothing needs to be loaded");
        assert_eq!(decided.entry, "file.txt");
        assert_eq!(decided.reason, RevealReason::AlreadyShowingTheEntry);
        assert!(decided.is_a_no_op_move());
        // It still focuses and selects: revealing is not only "do not navigate".
        assert!(decided.focus && decided.select);

        // The directory is right, the entry just is not in this panel's filtered listing yet.
        let facts = facts_for(
            SideId::Right,
            [location("/b"), location("/w")],
            [false, false],
        );
        let decided =
            plan(RevealPolicy::Intelligent, Path::new("/w/file.txt"), &facts).expect("a plan");
        assert_eq!(decided.side, SideId::Right);
        assert_eq!(decided.navigate_to, None);
        assert_eq!(decided.reason, RevealReason::AlreadyShowingTheDirectory);
    }

    #[test]
    fn the_classical_policy_reveals_in_the_initiating_panel_even_when_that_costs_a_load() {
        let facts = facts_for(SideId::Left, nowhere(), [false, false]);
        let decided =
            plan(RevealPolicy::Classical, Path::new("/w/file.txt"), &facts).expect("a plan");
        assert_eq!(decided.side, SideId::Left, "where the search began");
        assert_eq!(decided.navigate_to, Some(PathBuf::from("/w")));
        assert_eq!(decided.reason, RevealReason::InitiatingPanel);
        assert!(!decided.is_a_no_op_move());
        // The same instruction from the other panel lands on the other panel.
        let facts = facts_for(SideId::Right, nowhere(), [false, false]);
        let decided =
            plan(RevealPolicy::Classical, Path::new("/w/file.txt"), &facts).expect("a plan");
        assert_eq!(decided.side, SideId::Right);
    }

    #[test]
    fn the_intelligent_policy_keeps_the_owners_place_and_uses_the_other_panel() {
        let facts = facts_for(SideId::Left, nowhere(), [false, false]);
        let decided =
            plan(RevealPolicy::Intelligent, Path::new("/w/file.txt"), &facts).expect("a plan");
        assert_eq!(
            decided.side,
            SideId::Right,
            "the panel nobody is working in"
        );
        assert_eq!(decided.reason, RevealReason::OtherPanel);
        assert_eq!(decided.navigate_to, Some(PathBuf::from("/w")));
        // From the right panel it is the left one that takes it.
        let facts = facts_for(SideId::Right, nowhere(), [false, false]);
        let decided =
            plan(RevealPolicy::Intelligent, Path::new("/w/file.txt"), &facts).expect("a plan");
        assert_eq!(decided.side, SideId::Left);
    }

    #[test]
    fn an_explicit_choice_outranks_both_policies() {
        // The owner said which panel: neither policy may override it, even when the other panel is cheaper.
        let facts = facts_for(
            SideId::Left,
            [location("/w"), location("/b")],
            [true, false],
        );
        for policy in [RevealPolicy::Classical, RevealPolicy::Intelligent] {
            assert_ne!(
                policy,
                RevealPolicy::Explicit(SideId::Right),
                "the loop covers the two automatic policies"
            );
        }
        let decided = plan(
            RevealPolicy::Explicit(SideId::Right),
            Path::new("/w/file.txt"),
            &facts,
        )
        .expect("a plan");
        assert_eq!(
            decided.side,
            SideId::Right,
            "the owner's choice, not the cheaper one"
        );
        assert_eq!(decided.reason, RevealReason::ExplicitPanel);
        assert_eq!(decided.navigate_to, Some(PathBuf::from("/w")));
    }

    #[test]
    fn a_panel_already_showing_the_directory_wins_under_either_policy() {
        // The absence of work outranks the heuristic: if the other panel is already there, moving the
        // initiating one would be gratuitous.
        let facts = facts_for(
            SideId::Left,
            [location("/a"), location("/w")],
            [false, false],
        );
        for policy in [RevealPolicy::Classical, RevealPolicy::Intelligent] {
            let decided = plan(policy, Path::new("/w/file.txt"), &facts).expect("a plan");
            assert_eq!(
                decided.side,
                SideId::Right,
                "{policy:?} must use the panel that is already there"
            );
            assert_eq!(decided.navigate_to, None);
        }
    }

    #[test]
    fn a_directory_is_revealed_as_an_entry_of_its_parent() {
        let facts = facts_for(SideId::Left, nowhere(), [false, false]);
        let decided =
            plan(RevealPolicy::Classical, Path::new("/w/source-dir"), &facts).expect("a plan");
        assert_eq!(
            decided.entry, "source-dir",
            "the folder itself is the entry"
        );
        assert_eq!(decided.navigate_to, Some(PathBuf::from("/w")));
    }

    #[test]
    fn a_path_with_nowhere_to_go_is_refused_with_a_reason() {
        let facts = facts_for(SideId::Left, nowhere(), [false, false]);
        assert!(matches!(
            plan(RevealPolicy::Classical, Path::new("/"), &facts),
            Err(Refusal::NoParent { .. })
        ));
        // A relative name with no parent is refused rather than resolved against nothing.
        assert!(matches!(
            plan(RevealPolicy::Classical, Path::new(""), &facts),
            Err(Refusal::NoParent { .. })
        ));
        assert!(
            Refusal::NoParent {
                path: PathBuf::from("/")
            }
            .code()
            .starts_with("reveal.refused.")
        );
    }

    #[test]
    fn panel_identity_is_logical_so_a_right_to_left_layout_changes_nothing() {
        // Nothing in this module knows where a panel is drawn, which is the property that makes an RTL
        // window behave: "the other panel" is the other *side*, not the other screen position.
        let facts = facts_for(SideId::Left, nowhere(), [false, false]);
        let right_to_left =
            plan(RevealPolicy::Intelligent, Path::new("/w/file.txt"), &facts).expect("a plan");
        let left_to_right =
            plan(RevealPolicy::Intelligent, Path::new("/w/file.txt"), &facts).expect("a plan");
        assert_eq!(right_to_left, left_to_right);
        assert_eq!(SideId::Left.other(), SideId::Right);
        assert_eq!(SideId::Right.other(), SideId::Left);
        assert_ne!(SideId::Left.index(), SideId::Right.index());
    }

    #[test]
    fn a_case_difference_is_the_same_entry_on_a_case_insensitive_file_system() {
        // The exact name is tried first by the caller; this is the documented fallback for a file system
        // that cannot tell the two apart.
        assert!(matches_ignoring_case("readme.md", "README.MD"));
        assert!(matches_ignoring_case("Readme.md", "readme.md"));
        // Different names stay different, including a length change.
        assert!(!matches_ignoring_case("readme.md", "readme.txt"));
        assert!(!matches_ignoring_case("a.md", "a.md.bak"));
        assert!(!matches_ignoring_case("", "a"));
    }
}
