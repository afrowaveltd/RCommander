//! Turn confirmed workspace findings into a reviewed edit of the working copies.
//!
//! The analysis answers questions about ranges of the copies. This module turns those answers into
//! replacement text and stops there: nothing is written until the owner approves the review, and
//! even then only the **copies** change. Sending the result back to the originals stays the separate
//! promotion step with its own review, its own backups and its own stale-source checks, which is
//! what the plan means by "original promotion remains a separate reviewed action".
//!
//! The edit pass always reads the copies as ranges rather than as one prompt, because a proposal is
//! anchored in a confirmed range: without the range there is nothing to check the anchor against.

use super::Model;
use super::workspace_checkpoint::ConfirmedRange;
use crate::model::dialogs::WorkspaceReviewState;
use crate::model::workspacereview::{ReviewKind, ReviewPair, WorkspaceReview};
use crate::model::{CommandOutcome, Dialog, Side};
use rc_core::transaction::hash_bytes;
use std::path::{Component, Path, PathBuf};

impl Model {
    /// Ask the model for scoped edits of the working copies, using the chat input as the goal.
    pub fn chat_send_workspace_edits(&mut self, placement: Option<Side>) -> CommandOutcome {
        if !self.has_workspace() {
            let message = self.t("workspace.none").to_string();
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        let input = self.chat_session.input.trim().to_string();
        if input.is_empty() {
            // An edit needs a goal. Saying nothing at all would look like the command did nothing.
            let message = self.t("workspace.edit.no_task").to_string();
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        // The instruction is composed before the worker starts, so this flag only has to survive
        // this call. It selects both the wording and the range-by-range reading.
        let pin = match self.session_pin() {
            Ok(pin) => pin,
            Err(outcome) => return outcome,
        };
        self.chat_session.workspace_editing = true;
        let outcome = self.chat_send_request(placement, input, None, false, None, pin);
        self.chat_session.workspace_editing = false;
        outcome
    }

    /// Release the analysis snapshot that read the copies.
    ///
    /// Called when an approved edit is about to change those copies: the coverage describes bytes
    /// that are about to be different, and on Windows its open read handles compete with the
    /// replacement. Truthful bookkeeping and a working write are the same action here.
    pub(crate) fn release_workspace_analysis(&mut self) {
        self.chat_session.workspace_checkpoint = None;
        self.chat_session.progressive = None;
        self.chat_session.sources.clear();
    }

    /// True when the confirmed findings could become a reviewed edit.
    ///
    /// The predicate is cheap on purpose: it is asked once per frame by the chat panel, so it must
    /// not stage, validate or diff anything. It answers only "is there evidence to assemble from".
    pub fn workspace_edits_available(&self) -> bool {
        let Some(workspace) = self.workspace() else {
            return false;
        };
        self.chat_session
            .workspace_checkpoint
            .as_ref()
            .is_some_and(|checkpoint| {
                checkpoint.describes(workspace)
                    && checkpoint
                        .findings()
                        .iter()
                        .any(|source| !source.is_empty())
            })
    }

    /// The review of the edits the confirmed findings propose, or a refusal saying why there is
    /// nothing to review.
    ///
    /// Each proposal is assembled in memory and written to a staging file, never over a copy: the
    /// review is the only thing that decides which of them, if any, becomes the copy.
    pub fn workspace_edit_review(&mut self) -> Result<WorkspaceReview, String> {
        let workspace = self
            .workspace()
            .cloned()
            .ok_or_else(|| self.t("workspace.none").to_string())?;
        let findings = {
            let Some(checkpoint) = self.chat_session.workspace_checkpoint.as_ref() else {
                return Err(self.t("workspace.edits.none").to_string());
            };
            // The findings describe the copies they were made from. A record that names other
            // files must not be used to edit these ones, even when the counts happen to match.
            if let Some(mismatch) = checkpoint.mismatch(&workspace) {
                return Err(format!("{}: {mismatch}", self.t("ai.remote.scope_changed")));
            }
            checkpoint.findings()
        };
        if !findings.iter().any(|source| !source.is_empty()) {
            return Err(self.t("workspace.edits.none").to_string());
        }
        // Revalidate the evidence before assembling anything: a copy that changed after the
        // analysis would have its anchors matched against text nobody reviewed.
        let progress = self
            .chat_session
            .progressive
            .as_ref()
            .ok_or_else(|| self.t("workspace.edits.none"))?;
        self.verify_workspace_findings(progress)?;
        let directory = self.config_dir().join("agent-workspaces").join(format!(
            "edits-{}",
            chrono::Local::now().format("%Y%m%d-%H%M%S-%6f")
        ));
        let mut pairs = Vec::new();
        for (file, confirmed) in workspace.files.iter().zip(&findings) {
            if confirmed.is_empty() {
                continue;
            }
            let relative = staged_relative(&file.relative)
                .ok_or_else(|| self.tf("workspace.edits.outside", &[("name", &file.relative)]))?;
            let bytes = std::fs::read(&file.copy)
                .map_err(|error| format!("Cannot read {}: {error}", file.relative))?;
            // A proposal is assembled as text. Converting an unknown encoding to UTF-8 and writing
            // it back would corrupt the file the owner asked to improve.
            let text = std::str::from_utf8(&bytes)
                .map_err(|_| self.tf("workspace.edits.encoding", &[("name", &file.relative)]))?;
            let candidate = rc_runtime::workspace_edits::candidate(
                text,
                confirmed
                    .iter()
                    .map(|finding: &ConfirmedRange| (finding.span, finding.report.as_str())),
            )
            .map_err(|message| format!("{}: {message}", file.relative))?;
            let Some(candidate) = candidate else {
                continue;
            };
            if candidate == text {
                // The model proposed its own input back; that is not a change to review.
                continue;
            }
            let staged = directory.join(&relative);
            if let Some(parent) = staged.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|error| format!("Cannot stage {}: {error}", file.relative))?;
            }
            std::fs::write(&staged, candidate.as_bytes())
                .map_err(|error| format!("Cannot stage {}: {error}", file.relative))?;
            pairs.push(ReviewPair {
                relative: file.relative.clone(),
                // The edit is applied to the working copy, not to the original.
                target: file.copy.clone(),
                proposed: staged,
                // The copy this proposal was assembled from, so a copy that changed afterwards is
                // refused rather than replaced with text aimed at the old version.
                expected: Some(hash_bytes(&bytes)),
            });
        }
        let mut review = self.review_of(&pairs, ReviewKind::Edits);
        // How much of the copies the analysis actually read. A proposal assembled from part of a
        // file is still a proposal about that part, and the reader is told so instead of guessing.
        review.note = self
            .chat_analysis_coverage()
            .map(|coverage| {
                self.tf(
                    "workspace.edits.coverage",
                    &[
                        ("covered", &coverage.covered_bytes.to_string()),
                        ("total", &coverage.total_bytes.to_string()),
                    ],
                )
            })
            .unwrap_or_default();
        Ok(review)
    }

    /// Open the review of the proposed edits.
    ///
    /// Approving it writes the approved proposals into the working copies. The originals are then
    /// offered by the ordinary promotion review, which is where they can be accepted or refused.
    pub fn chat_review_workspace_edits(&mut self) -> CommandOutcome {
        match self.workspace_edit_review() {
            Ok(review) if review.items.is_empty() => {
                let message = self.t("workspace.edits.none").to_string();
                self.report_error(&message);
                CommandOutcome::Failed(message)
            }
            Ok(review) => {
                self.open_dialog(Dialog::WorkspaceReview(WorkspaceReviewState::new(review)));
                CommandOutcome::Ok
            }
            Err(message) => {
                self.report_error(&message);
                CommandOutcome::Failed(message)
            }
        }
    }
}

/// A manifest-relative name that is safe to stage under a directory this code created.
///
/// The manifest is a file the owner can edit, so a name that climbs out of the staging directory or
/// names an absolute path is refused instead of followed.
fn staged_relative(relative: &str) -> Option<PathBuf> {
    let path = Path::new(relative);
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(name) => clean.push(name),
            Component::CurDir => {}
            _ => return None,
        }
    }
    (!clean.as_os_str().is_empty()).then_some(clean)
}

#[cfg(test)]
mod tests {
    use super::staged_relative;
    use crate::model::{CommandOutcome, Model, Panel, Side};
    use rc_core::config::Settings;
    use rc_core::location::Location;

    fn model(dir: &std::path::Path) -> Model {
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(dir),
            Location::local(dir),
        );
        model.config_dir_override = Some(dir.to_path_buf());
        model
    }

    #[test]
    fn an_edit_review_without_a_workspace_or_findings_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model(dir.path());
        // No workspace at all: there is nothing to propose an edit against.
        assert!(model.workspace_edit_review().is_err());
        assert!(matches!(
            model.chat_review_workspace_edits(),
            CommandOutcome::Failed(_)
        ));
        // A workspace whose copies have not been read yet has no confirmed findings, and a review
        // built from nothing would be an empty dialog pretending the model said "no changes".
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        model.left = Panel::new(Location::local(dir.path()), &model.settings);
        model.left.selection.toggle("a.txt");
        model.focus = Side::Left;
        assert_eq!(model.process_with_agent(), CommandOutcome::Ok);
        assert!(model.workspace().is_some());
        assert!(model.workspace_edit_review().is_err());
    }

    #[test]
    fn a_manifest_name_that_climbs_out_of_the_staging_directory_is_refused() {
        assert_eq!(
            staged_relative("nested/report.txt"),
            Some(std::path::PathBuf::from("nested/report.txt"))
        );
        assert_eq!(
            staged_relative("report.txt"),
            Some(std::path::PathBuf::from("report.txt"))
        );
        assert!(staged_relative("../outside.txt").is_none());
        assert!(staged_relative("/etc/passwd").is_none());
        assert!(staged_relative("").is_none());
    }
}
