//! Reviewing a workspace and sending changes back (Phase 16.10a + 16.4).
//!
//! The agent works on copies; this is the deliberate second act that writes something back. Three
//! rules, and each of them has a test:
//!
//! 1. **Nothing is written that the user did not approve**, file by file.
//! 2. **A stale original is refused.** If the file the copy was made from changed in the meantime,
//!    the copy is no longer a change to *that* file, and silently overwriting the newer version is
//!    the worst thing this feature could do.
//! 3. **Every write goes through the transaction layer**: a verified backup first, then the write,
//!    then a re-hash — so an approved change is reversible and an interrupted one is restored.
//!
//! The audit log records what was sent back and with whose approval, because the panel owner's rule
//! is that a change with a side effect is never silent.

use super::{CommandOutcome, Model};
use rc_core::diff::{Diff, DiffLine, diff_lines, is_text};
use rc_core::transaction::{Change, Transaction, hash_bytes, hash_file};

/// One file the review shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewItem {
    /// Name inside the workspace.
    pub relative: String,
    /// The original the copy came from.
    pub original: std::path::PathBuf,
    /// The copy the agent worked on.
    pub copy: std::path::PathBuf,
    /// What changed, in lines; empty for a binary file.
    pub diff: Diff,
    /// True when the file is not text, so the review can only say "it differs".
    pub binary: bool,
    /// True when the original changed after the workspace was made.
    pub stale: bool,
    /// True when the user ticked it.
    pub approved: bool,
    /// The hunks the user can take or leave, one tick each.
    pub hunks: Vec<ReviewHunk>,
    /// What a parser said about the copy, when we can parse that kind of file.
    pub syntax: rc_core::validate::Verdict,
    /// Why this file cannot be sent back, when it cannot.
    pub blocked: Option<String>,
    /// Hash of the original exactly as this review read it.
    ///
    /// The review is what the user approved, so a write is only allowed against that version:
    /// a file that moved on between the review and the click is refused instead of replaced.
    /// `None` when the original could not be read, which is also why such a file is blocked.
    pub original_version: Option<String>,
    /// Hash of the copy exactly as this review read it.
    ///
    /// Taking one hunk and leaving another is assembled from the copy and the original the diff
    /// was computed from, so the same rule applies to the copy: a copy that changed since it was
    /// shown is not the file the user looked at.
    pub copy_version: Option<String>,
}

/// One hunk of the review, with the user's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewHunk {
    /// Index in the diff.
    pub index: usize,
    /// Header line (`@@ -12 @@ +1 -1`).
    pub header: String,
    /// The lines, contexts included.
    pub lines: Vec<rc_core::diff::DiffLine>,
    /// True when the user wants this change.
    pub taken: bool,
}

impl ReviewItem {
    /// True when this file is worth showing as a change.
    pub fn changed(&self) -> bool {
        self.binary || !self.diff.is_empty() || self.stale
    }

    /// True when ticking it would actually write something.
    pub fn can_apply(&self) -> bool {
        self.approved && self.blocked.is_none() && self.changed()
    }

    /// The hunks the user wants.
    pub fn taken_hunks(&self) -> Vec<usize> {
        self.hunks
            .iter()
            .filter(|hunk| hunk.taken)
            .map(|hunk| hunk.index)
            .collect()
    }

    /// True when the file will be written as the agent left it.
    pub fn all_hunks_taken(&self) -> bool {
        !self.hunks.is_empty() && self.hunks.iter().all(|hunk| hunk.taken)
    }
}

/// What a review is about to change.
///
/// The same review serves two decisions: sending the working copies back to their originals, and
/// writing the model's proposals into the working copies. They differ in what the user is told and
/// what the audit records, so the review carries which one it is rather than the caller guessing
/// from the paths.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReviewKind {
    /// Copies are sent back over the originals.
    #[default]
    Promotion,
    /// Proposed edits are written into the copies; the originals are untouched.
    Edits,
}

impl ReviewKind {
    /// The operation name recorded in the audit log and the backup manifest.
    pub fn origin(self) -> &'static str {
        match self {
            ReviewKind::Promotion => "process with agent",
            ReviewKind::Edits => "workspace edit",
        }
    }

    /// The message key shown once the review has been applied.
    fn applied_key(self) -> &'static str {
        match self {
            ReviewKind::Promotion => "workspace.applied",
            ReviewKind::Edits => "workspace.edits.applied",
        }
    }
}

/// The review of one workspace.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkspaceReview {
    /// What approving this review changes.
    pub kind: ReviewKind,
    /// What the review rests on, in the owner's language.
    ///
    /// A proposal made from a partly read copy must say so here rather than let the reader assume
    /// the whole file was considered.
    pub note: String,
    pub items: Vec<ReviewItem>,
}

impl WorkspaceReview {
    /// Files the user ticked and that can be sent back.
    pub fn approved(&self) -> Vec<&ReviewItem> {
        self.items.iter().filter(|item| item.can_apply()).collect()
    }

    /// True when nothing changed at all.
    pub fn is_clean(&self) -> bool {
        self.items.iter().all(|item| !item.changed())
    }

    /// One-line summary for the status line.
    pub fn summary(&self) -> String {
        let changed = self.items.iter().filter(|item| item.changed()).count();
        let blocked = self
            .items
            .iter()
            .filter(|item| item.blocked.is_some())
            .count();
        let mut text = format!(
            "{changed} changed, {} unchanged",
            self.items.len() - changed
        );
        if blocked > 0 {
            text.push_str(&format!(", {blocked} blocked"));
        }
        text
    }
}

/// One comparison a review has to make: the file that would be replaced, and the version that
/// would replace it.
///
/// Promotion compares an original with its working copy; applying a proposed edit compares a
/// working copy with the text the model assembled for it. Both are the same question — "replace
/// this file with those bytes?" — so both go through the same review.
pub struct ReviewPair {
    /// Name inside the workspace.
    pub relative: String,
    /// The file the write would replace.
    pub target: std::path::PathBuf,
    /// The bytes that would replace it.
    pub proposed: std::path::PathBuf,
    /// The version of `target` this review is about, when the caller knows which one it means.
    ///
    /// A target that is no longer this version is refused instead of replaced: the review would
    /// otherwise describe a file that does not exist any more.
    pub expected: Option<String>,
}

impl Model {
    /// Build the review of the open workspace: its originals against their working copies.
    ///
    /// Reading every original and every copy is exactly the work a review has to do: a diff that was
    /// computed an hour ago is not a review.
    pub fn review_workspace(&mut self) -> WorkspaceReview {
        let Some(state) = self.agent_workspace.clone() else {
            return WorkspaceReview::default();
        };
        let pairs: Vec<ReviewPair> = state
            .workspace
            .files
            .iter()
            .map(|file| ReviewPair {
                relative: file.relative.clone(),
                target: file.original.clone(),
                proposed: file.copy.clone(),
                // Rule 2: the original the review is about is the one the workspace was made from.
                expected: Some(file.original_hash.clone()),
            })
            .collect();
        self.review_of(&pairs, ReviewKind::Promotion)
    }

    /// Build a review from the comparisons a caller has already decided on.
    pub fn review_of(&self, pairs: &[ReviewPair], kind: ReviewKind) -> WorkspaceReview {
        let mut review = WorkspaceReview {
            kind,
            ..WorkspaceReview::default()
        };
        for pair in pairs {
            // Rule 2: a stale target is refused, not overwritten.
            let current_hash = hash_file(&pair.target);
            let stale = current_hash != pair.expected;
            let proposed_bytes = std::fs::read(&pair.proposed).unwrap_or_default();
            let binary = !is_text(&proposed_bytes);
            let diff = if binary {
                Diff::default()
            } else {
                let target_bytes = std::fs::read(&pair.target).unwrap_or_default();
                let old = String::from_utf8_lossy(&target_bytes).to_string();
                let new = String::from_utf8_lossy(&proposed_bytes).to_string();
                diff_lines(&old, &new)
            };
            let blocked = if stale {
                Some(self.t("workspace.stale").to_string())
            } else if current_hash.is_none() {
                Some(self.t("workspace.original.missing").to_string())
            } else {
                None
            };
            let syntax = rc_core::validate::check(&pair.target, &proposed_bytes);
            // Every hunk starts ticked: the user asked for the change by opening the review, and
            // unticking is the deliberate act. A broken file is never ticked, because writing
            // syntax errors back is not a decision anybody makes on purpose.
            let syntax_blocks = syntax.is_broken();
            let hunks: Vec<ReviewHunk> = diff
                .hunks()
                .into_iter()
                .map(|hunk| ReviewHunk {
                    index: hunk.index,
                    header: hunk.header(),
                    lines: hunk.lines,
                    taken: !syntax_blocks,
                })
                .collect();
            let mut blocked = blocked;
            if syntax_blocks && blocked.is_none() {
                blocked = Some(match &syntax {
                    rc_core::validate::Verdict::Broken(message) => message.clone(),
                    _ => String::new(),
                });
            }
            review.items.push(ReviewItem {
                relative: pair.relative.clone(),
                original: pair.target.clone(),
                copy: pair.proposed.clone(),
                // A file that did not change is not pre-ticked: writing it would be a write with
                // no reason.
                approved: !binary
                    && !diff.is_empty()
                    && blocked.is_none()
                    && hunks.iter().any(|hunk| hunk.taken),
                diff,
                binary,
                stale,
                hunks,
                syntax,
                blocked,
                original_version: current_hash,
                copy_version: Some(hash_bytes(&proposed_bytes)),
            });
        }
        review
    }

    /// Send the approved files back to their originals.
    ///
    /// This is the "review it and then act on it in one go" entry point: it reads the current
    /// state and applies the pre-ticked selection. A dialog that lets the user change the ticks
    /// must call [`Self::apply_workspace_review`] with the review it is showing instead.
    pub fn apply_workspace_approved(&mut self) -> CommandOutcome {
        let review = self.review_workspace();
        self.apply_workspace_review(&review)
    }

    /// Send back exactly what the given review shows.
    ///
    /// The review is the user's answer, not a suggestion: a file left unticked is not written, a
    /// hunk left untaken is not part of the bytes, and the bytes themselves are assembled from the
    /// versions that were displayed. Building a second, fresher review here would quietly disagree
    /// with the selection on screen, so the passed review is the only source of truth.
    pub fn apply_workspace_review(&mut self, review: &WorkspaceReview) -> CommandOutcome {
        let approved: Vec<ReviewItem> = review.approved().into_iter().cloned().collect();
        if approved.is_empty() {
            let message = self.t("workspace.nothing.approved");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        // Assemble and version-check every change before a single backup is taken: a refusal
        // halfway through would leave a transaction directory describing files never sent back.
        let mut changes = Vec::with_capacity(approved.len());
        for item in &approved {
            let bytes = match assembled_bytes(item) {
                Ok(bytes) => bytes,
                Err(message) => {
                    self.report_error(&message);
                    return CommandOutcome::Failed(message);
                }
            };
            let Some(version) = item.original_version.clone() else {
                let message = format!(
                    "{} has no reviewed version and cannot be replaced safely.",
                    item.original.display()
                );
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            };
            // Rule 2, enforced again where the write happens: the transaction refuses a target
            // that is no longer the version this review read.
            changes.push(Change::write(&item.original, bytes).require_version(version));
        }
        if review.kind == ReviewKind::Edits {
            // Writing the copies invalidates the snapshot that read them: its coverage describes
            // bytes that are about to change, and its open read handles would also compete with the
            // replacement. Dropping it is both the honest bookkeeping and what lets Windows replace
            // the file at all (an open handle without delete sharing makes the rename fail).
            self.release_workspace_analysis();
        }
        let backups = self.config_dir().join("agent-workspaces").join(format!(
            "apply-{}",
            chrono::Local::now().format("%Y%m%d-%H%M%S")
        ));
        let mut transaction = Transaction::new(&backups, review.kind.origin());
        for change in changes {
            transaction.add(change);
        }
        // Rule 3: prepare takes and verifies the backups before anything is written.
        if let Err(error) = transaction.prepare() {
            let message = error.to_string();
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        if let Err(error) = transaction.apply() {
            let message = error.to_string();
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        // The audit entry: who did what, to which file, and that a backup exists.
        for item in &approved {
            self.audit().record(
                review.kind.origin(),
                "write",
                &item.original.display().to_string(),
                "",
                rc_core::audit::Verdict::Allowed,
                "approved in the workspace review",
            );
        }
        // The copies are now equal to the originals, so the workspace is coherent again: the
        // manifest is updated rather than left claiming a difference that no longer exists.
        if let Some(state) = self.agent_workspace.clone() {
            let mut workspace = state.workspace;
            for file in workspace.files.iter_mut() {
                if approved.iter().any(|item| item.relative == file.relative)
                    && let Some(hash) = hash_file(&file.original)
                {
                    file.original_hash = hash;
                }
            }
            let _ = workspace.write_manifest();
            self.agent_workspace = Some(super::AgentWorkspaceState {
                workspace,
                skipped: state.skipped.clone(),
                side: state.side,
            });
        }
        self.refresh_all();
        let count = approved.len().to_string();
        let message = self.tf(
            review.kind.applied_key(),
            &[
                ("count", &count),
                ("backups", &backups.display().to_string()),
            ],
        );
        self.report_done(message, Some(super::desktop_sound::Sound::Done));
        CommandOutcome::Ok
    }
}

/// The bytes one review item actually approved.
///
/// Three cases, and the difference matters: a file whose hunks are all taken is sent as the copy
/// itself (no re-assembly, no re-encoding), a file with a partial selection is assembled from the
/// two versions that were displayed, and anything whose displayed version is no longer on disk is
/// refused rather than guessed at.
fn assembled_bytes(item: &ReviewItem) -> Result<Vec<u8>, String> {
    let copy = std::fs::read(&item.copy)
        .map_err(|error| format!("Cannot read {}: {error}", item.copy.display()))?;
    if item.copy_version.as_deref() != Some(hash_bytes(&copy).as_str()) {
        return Err(format!(
            "{} changed after it was reviewed; nothing was written.",
            item.copy.display()
        ));
    }
    if item.hunks.is_empty() || item.all_hunks_taken() {
        return Ok(copy);
    }
    let original = std::fs::read(&item.original)
        .map_err(|error| format!("Cannot read {}: {error}", item.original.display()))?;
    if item.original_version.as_deref() != Some(hash_bytes(&original).as_str()) {
        return Err(format!(
            "{} changed after it was reviewed; nothing was written.",
            item.original.display()
        ));
    }
    // A partially taken selection is assembled from text. Lossy conversion would corrupt the file
    // it is meant to preserve, so a file that is not valid UTF-8 is refused here; such a file has
    // no hunks either, so this can only be reached by a review that disagrees with itself.
    let before = std::str::from_utf8(&original)
        .map_err(|_| format!("{} is not valid UTF-8.", item.original.display()))?;
    let after = std::str::from_utf8(&copy)
        .map_err(|_| format!("{} is not valid UTF-8.", item.copy.display()))?;
    item.diff
        .apply_selected_preserving(before, after, &item.taken_hunks())
        .map(String::into_bytes)
        .ok_or_else(|| {
            format!(
                "The selected changes of {} could not be assembled from the reviewed files.",
                item.relative
            )
        })
}

/// The `+`/`-`/` ` marker of one diff line, for the review UI and the tests.
pub fn diff_marker(line: &DiffLine) -> char {
    match line {
        DiffLine::Same(_) => ' ',
        DiffLine::Added(_) => '+',
        DiffLine::Removed(_) => '-',
        DiffLine::Skipped(_) => '…',
    }
}

#[cfg(test)]
mod tests {
    use super::diff_marker;
    use crate::model::{CommandOutcome, Model, Side};
    use rc_core::config::Settings;
    use rc_core::location::Location;

    fn model(dir: &std::path::Path) -> Model {
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(dir),
            Location::local(dir),
        );
        model.config_dir_override = Some(dir.to_path_buf());
        model.set_audit(rc_core::audit::AuditLog::new(dir.join("audit.log"), true));
        model
    }

    /// A workspace whose copy has been edited, as the agent would leave it.
    fn prepared(files: &std::path::Path, config: &std::path::Path) -> Model {
        let mut model = model(config);
        model
            .open_in(Side::Left, Location::local(files))
            .expect("the fixture directory opens");
        model.focus = Side::Left;
        model.active_mut().set_cursor(0);
        assert_eq!(model.process_with_agent(), CommandOutcome::Ok);
        model
    }

    fn fixture() -> (tempfile::TempDir, tempfile::TempDir) {
        let files = tempfile::tempdir().unwrap();
        std::fs::write(files.path().join("a.txt"), b"one\ntwo\nthree\n").unwrap();
        let config = tempfile::tempdir().unwrap();
        (files, config)
    }

    #[test]
    fn the_review_shows_what_the_agent_changed_and_nothing_else() {
        let (files, config) = fixture();
        let mut model = prepared(files.path(), config.path());
        // The agent edits its copy.
        let copy = model.workspace().unwrap().files[0].copy.clone();
        std::fs::write(&copy, b"one\nTWO\nthree\n").unwrap();
        let review = model.review_workspace();
        assert_eq!(review.items.len(), 1);
        let item = &review.items[0];
        assert!(!item.binary);
        assert_eq!(item.diff.added, 1);
        assert_eq!(item.diff.removed, 1);
        // A changed file is pre-ticked; the original still says what it said.
        assert!(item.approved);
        assert_eq!(
            std::fs::read_to_string(files.path().join("a.txt")).unwrap(),
            "one\ntwo\nthree\n"
        );
    }

    #[test]
    fn an_untouched_copy_writes_nothing() {
        let (files, config) = fixture();
        let mut model = prepared(files.path(), config.path());
        assert!(model.review_workspace().is_clean());
        match model.apply_workspace_approved() {
            CommandOutcome::Failed(message) => assert!(!message.is_empty()),
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert_eq!(
            std::fs::read_to_string(files.path().join("a.txt")).unwrap(),
            "one\ntwo\nthree\n"
        );
    }

    #[test]
    fn applying_writes_the_approved_copy_and_keeps_a_verified_backup() {
        let (files, config) = fixture();
        let mut model = prepared(files.path(), config.path());
        let copy = model.workspace().unwrap().files[0].copy.clone();
        std::fs::write(&copy, b"one\nTWO\nthree\n").unwrap();
        assert_eq!(model.apply_workspace_approved(), CommandOutcome::Ok);
        // The original now holds the change.
        assert_eq!(
            std::fs::read_to_string(files.path().join("a.txt")).unwrap(),
            "one\nTWO\nthree\n"
        );
        // And a backup of the previous version exists, so the change is reversible.
        let backups = config.path().join("agent-workspaces");
        let mut found = Vec::new();
        for entry in std::fs::read_dir(&backups).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                for inner in std::fs::read_dir(&path).unwrap().flatten() {
                    if inner.path().is_file() {
                        found.push(inner.path());
                    }
                }
            }
        }
        assert!(!found.is_empty(), "a backup was written: {found:?}");
        // The manifest lives next to the backups; the backup itself holds the old text.
        let backup = found
            .iter()
            .find(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().starts_with("0-"))
                    .unwrap_or(false)
            })
            .expect("a numbered backup");
        assert_eq!(
            std::fs::read_to_string(backup).unwrap(),
            "one\ntwo\nthree\n",
            "the backup holds the old text"
        );
        // The audit log recorded the write, with the approval as the reason.
        let events = model.audit().read();
        let last = events.last().expect("an audit entry");
        assert_eq!(last.verdict, rc_core::audit::Verdict::Allowed);
        assert_eq!(last.operation, "write");
        assert_eq!(last.origin, "process with agent");
        // The workspace is coherent again: the copy no longer differs.
        assert!(model.review_workspace().is_clean());
    }

    #[test]
    fn a_stale_original_is_refused_rather_than_overwritten() {
        let (files, config) = fixture();
        let mut model = prepared(files.path(), config.path());
        let copy = model.workspace().unwrap().files[0].copy.clone();
        std::fs::write(&copy, b"agent version\n").unwrap();
        // Meanwhile somebody else changes the original.
        std::fs::write(files.path().join("a.txt"), b"human version\n").unwrap();
        let review = model.review_workspace();
        let item = &review.items[0];
        assert!(item.stale, "the review notices the original moved on");
        assert!(item.blocked.is_some());
        assert!(!item.approved, "a stale file is not pre-ticked");
        // Ticking it by hand does not help: the refusal is not advisory.
        let review = model.review_workspace();
        assert!(review.approved().is_empty());
        match model.apply_workspace_approved() {
            CommandOutcome::Failed(_) => {}
            other => panic!("a stale file must not be applied, got {other:?}"),
        }
        assert_eq!(
            std::fs::read_to_string(files.path().join("a.txt")).unwrap(),
            "human version\n",
            "the newer original is untouched"
        );
    }

    #[test]
    fn a_binary_file_is_reported_as_differing_but_never_sent_back_by_accident() {
        let files = tempfile::tempdir().unwrap();
        std::fs::write(files.path().join("blob.bin"), [0u8, 1, 2, 3]).unwrap();
        let config = tempfile::tempdir().unwrap();
        let mut model = prepared(files.path(), config.path());
        let copy = model.workspace().unwrap().files[0].copy.clone();
        std::fs::write(&copy, [0u8, 9, 9, 9]).unwrap();
        let review = model.review_workspace();
        let item = &review.items[0];
        assert!(item.binary, "the review knows it cannot show a diff");
        assert!(item.changed(), "it is still a change");
        assert!(
            !item.approved,
            "a binary file is not sent back by a stray Enter"
        );
    }

    #[test]
    fn the_review_marks_each_diff_line_so_a_reader_can_scan_it() {
        use rc_core::diff::DiffLine;
        assert_eq!(diff_marker(&DiffLine::Added("x".into())), '+');
        assert_eq!(diff_marker(&DiffLine::Removed("x".into())), '-');
        assert_eq!(diff_marker(&DiffLine::Same("x".into())), ' ');
        assert_eq!(diff_marker(&DiffLine::Skipped(3)), '…');
    }
}

#[cfg(test)]
mod hunk_review_tests {
    use crate::model::{CommandOutcome, Model, Side};
    use rc_core::config::Settings;
    use rc_core::location::Location;

    fn prepared(files: &std::path::Path, config: &std::path::Path, entry: &str) -> Model {
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(files),
            Location::local(files),
        );
        model.config_dir_override = Some(config.to_path_buf());
        model
            .open_in(Side::Left, Location::local(files))
            .expect("the fixture opens");
        model.focus = Side::Left;
        let index = model.left.listing.find(entry).expect("the file is listed");
        model.left.set_cursor(index);
        assert_eq!(model.process_with_agent(), CommandOutcome::Ok);
        model
    }

    #[test]
    fn a_partial_selection_writes_the_mix_the_user_chose() {
        let files = tempfile::tempdir().unwrap();
        let config = tempfile::tempdir().unwrap();
        let original = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n";
        std::fs::write(files.path().join("a.txt"), original).unwrap();
        let mut model = prepared(files.path(), config.path(), "a.txt");
        let copy = model.workspace().unwrap().files[0].copy.clone();
        // Two changes far apart, so they are two hunks.
        std::fs::write(
            &copy,
            "one\nTWO\nthree\nfour\nfive\nsix\nseven\neight\nNINE\nten\n",
        )
        .unwrap();
        let mut review = model.review_workspace();
        let item = &mut review.items[0];
        assert_eq!(item.hunks.len(), 2, "{:?}", item.hunks);
        // Take the first change, leave the second.
        item.hunks[0].taken = true;
        item.hunks[1].taken = false;
        item.approved = true;
        // The dialog holds the state, so the model applies the review it is showing.
        assert_eq!(model.apply_workspace_review(&review), CommandOutcome::Ok);
        let written = std::fs::read_to_string(files.path().join("a.txt")).unwrap();
        assert!(written.contains("TWO"), "{written}");
        assert!(
            written.contains("nine"),
            "the untouched half is kept: {written}"
        );
        assert!(!written.contains("NINE"), "{written}");
    }

    #[test]
    fn a_partial_selection_keeps_windows_line_endings() {
        let files = tempfile::tempdir().unwrap();
        let config = tempfile::tempdir().unwrap();
        let original =
            "one\r\ntwo\r\nthree\r\nfour\r\nfive\r\nsix\r\nseven\r\neight\r\nnine\r\nten\r\n";
        std::fs::write(files.path().join("a.txt"), original).unwrap();
        let mut model = prepared(files.path(), config.path(), "a.txt");
        let copy = model.workspace().unwrap().files[0].copy.clone();
        std::fs::write(
            &copy,
            "one\r\nTWO\r\nthree\r\nfour\r\nfive\r\nsix\r\nseven\r\neight\r\nNINE\r\nten\r\n",
        )
        .unwrap();
        let mut review = model.review_workspace();
        let item = &mut review.items[0];
        assert_eq!(item.hunks.len(), 2, "{:?}", item.hunks);
        item.hunks[0].taken = true;
        item.hunks[1].taken = false;
        item.approved = true;
        assert_eq!(model.apply_workspace_review(&review), CommandOutcome::Ok);
        let written = std::fs::read(files.path().join("a.txt")).unwrap();
        assert_eq!(
            String::from_utf8(written).unwrap(),
            "one\r\nTWO\r\nthree\r\nfour\r\nfive\r\nsix\r\nseven\r\neight\r\nnine\r\nten\r\n"
        );
    }

    #[test]
    fn an_unticked_file_is_not_written_even_though_its_copy_differs() {
        let files = tempfile::tempdir().unwrap();
        std::fs::write(files.path().join("a.txt"), "a original\n").unwrap();
        std::fs::write(files.path().join("b.txt"), "b original\n").unwrap();
        let config = tempfile::tempdir().unwrap();
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(files.path()),
            Location::local(files.path()),
        );
        model.config_dir_override = Some(config.path().to_path_buf());
        model.left = crate::model::Panel::new(Location::local(files.path()), &model.settings);
        model.left.selection.toggle("a.txt");
        model.left.selection.toggle("b.txt");
        model.focus = Side::Left;
        assert_eq!(model.process_with_agent(), CommandOutcome::Ok);
        let originals: std::collections::BTreeMap<String, String> = model
            .workspace()
            .unwrap()
            .files
            .iter()
            .map(|file| {
                (
                    file.relative.clone(),
                    std::fs::read_to_string(&file.original).unwrap(),
                )
            })
            .collect();
        for file in &model.workspace().unwrap().files {
            std::fs::write(&file.copy, format!("agent {}\n", file.relative)).unwrap();
        }
        let mut review = model.review_workspace();
        assert_eq!(review.approved().len(), 2);
        // The user keeps one and drops the other: only the kept one may be written.
        let dropped = review.items[1].relative.clone();
        review.items[1].approved = false;
        assert_eq!(model.apply_workspace_review(&review), CommandOutcome::Ok);
        assert_eq!(
            std::fs::read_to_string(files.path().join(&dropped)).unwrap(),
            originals[&dropped],
            "the unticked file keeps its original text"
        );
        for item in review.items.iter().filter(|item| item.approved) {
            assert_eq!(
                std::fs::read_to_string(files.path().join(&item.relative)).unwrap(),
                format!("agent {}\n", item.relative)
            );
        }
    }

    #[test]
    fn an_original_changed_after_the_review_is_refused_not_overwritten() {
        let files = tempfile::tempdir().unwrap();
        let config = tempfile::tempdir().unwrap();
        std::fs::write(files.path().join("a.txt"), "old\n").unwrap();
        let mut model = prepared(files.path(), config.path(), "a.txt");
        let copy = model.workspace().unwrap().files[0].copy.clone();
        std::fs::write(&copy, "agent version\n").unwrap();
        let review = model.review_workspace();
        assert_eq!(review.approved().len(), 1);
        // Somebody else writes the original between the review and the click.
        std::fs::write(files.path().join("a.txt"), "human version\n").unwrap();
        match model.apply_workspace_review(&review) {
            CommandOutcome::Failed(message) => {
                assert!(!message.is_empty());
                assert!(message.contains("a.txt"), "{message}");
            }
            other => panic!("a stale original must be refused, got {other:?}"),
        }
        assert_eq!(
            std::fs::read_to_string(files.path().join("a.txt")).unwrap(),
            "human version\n",
            "the newer original survives the refusal"
        );
    }

    #[test]
    fn a_copy_changed_after_the_review_is_refused_not_written() {
        let files = tempfile::tempdir().unwrap();
        let config = tempfile::tempdir().unwrap();
        std::fs::write(files.path().join("a.txt"), "old\n").unwrap();
        let mut model = prepared(files.path(), config.path(), "a.txt");
        let copy = model.workspace().unwrap().files[0].copy.clone();
        std::fs::write(&copy, "reviewed change\n").unwrap();
        let review = model.review_workspace();
        // The copy is rewritten after the user looked at it: the approved bytes are no longer the
        // ones on screen, so the review no longer describes a file that exists.
        std::fs::write(&copy, "different change\n").unwrap();
        match model.apply_workspace_review(&review) {
            CommandOutcome::Failed(message) => assert!(message.contains("a.txt"), "{message}"),
            other => panic!("a changed copy must be refused, got {other:?}"),
        }
        assert_eq!(
            std::fs::read_to_string(files.path().join("a.txt")).unwrap(),
            "old\n"
        );
    }

    #[test]
    fn a_file_with_a_syntax_error_is_not_pre_ticked() {
        let files = tempfile::tempdir().unwrap();
        let config = tempfile::tempdir().unwrap();
        std::fs::write(files.path().join("data.json"), "{\"a\": 1}\n").unwrap();
        let mut model = prepared(files.path(), config.path(), "data.json");
        let copy = model.workspace().unwrap().files[0].copy.clone();
        // The agent breaks the JSON.
        std::fs::write(&copy, "{\"a\": 1,}\n").unwrap();
        let review = model.review_workspace();
        let item = &review.items[0];
        assert!(item.syntax.is_broken(), "{:?}", item.syntax);
        assert!(item.blocked.is_some(), "the review says why");
        assert!(!item.approved, "a broken file is not pre-ticked");
        assert!(
            item.hunks.iter().all(|hunk| !hunk.taken),
            "and none of its hunks are taken"
        );
        assert!(review.approved().is_empty());
    }

    #[test]
    fn valid_json_is_ticked_and_says_the_syntax_is_fine() {
        let files = tempfile::tempdir().unwrap();
        let config = tempfile::tempdir().unwrap();
        std::fs::write(files.path().join("data.json"), "{\"a\": 1}\n").unwrap();
        let mut model = prepared(files.path(), config.path(), "data.json");
        let copy = model.workspace().unwrap().files[0].copy.clone();
        std::fs::write(&copy, "{\"a\": 2}\n").unwrap();
        let review = model.review_workspace();
        let item = &review.items[0];
        assert_eq!(item.syntax, rc_core::validate::Verdict::Valid);
        assert!(item.approved);
        assert!(item.blocked.is_none());
    }
}
