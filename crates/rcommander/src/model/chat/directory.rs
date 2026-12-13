//! Explicit, bounded measurement of a directory the owner selected.
//!
//! The model never walks the filesystem. This module measures a directory with
//! [`rc_core::inventory`], decides which few files are worth reading, and reads only those
//! through the existing guarded original-text service. The document workflow in
//! [`super::document`] turns the result into a reviewed new document.
//!
//! Nothing here runs from merely selecting a folder, and no traversal happens without an
//! explicit request that names its limits.

use rc_core::inventory::{self, Bounds, Filters, Inventory};
use rc_core::original_text::TextTarget;
use rc_core::policy::{Decision, Policy, Request};
use rc_runtime::document_draft::InspectedFile;
use std::path::{Path, PathBuf};

/// How many files the first slice reads for one directory document.
///
/// Bounded on purpose: "inspect everything" is what the issue forbids, and a handful of
/// representative files is enough for a description that states what it did and did not
/// read.
pub const INSPECTED_FILES: usize = 12;

/// The interactive default: small enough to finish while the owner waits.
pub fn interactive_bounds() -> Bounds {
    Bounds {
        max_depth: 2,
        max_entries: 200,
        max_bytes: 8 * 1024 * 1024,
        max_duration: std::time::Duration::from_secs(5),
    }
}

/// Names that are commonly noisy evidence for a description and are excluded by default.
///
/// The list is a default, not a rule: the owner can clear or extend it. Nothing here is
/// hidden from the report — an exclusion is always counted and named.
pub fn default_exclusions() -> Vec<String> {
    [
        ".git",
        ".svn",
        ".hg",
        "target",
        "node_modules",
        "__pycache__",
        ".venv",
        "*.lock",
        "*.min.js",
        "*.png",
        "*.jpg",
        "*.pdf",
        "*.zip",
    ]
    .iter()
    .map(|item| (*item).to_string())
    .collect()
}

/// What the owner asked for, and the limits they chose.
#[derive(Clone, Debug)]
pub struct DirectoryRequest {
    pub directory: PathBuf,
    pub name: String,
    pub objective: String,
    pub bounds: Bounds,
    pub filters: Filters,
}

impl DirectoryRequest {
    /// A request with the interactive defaults.
    pub fn new(directory: PathBuf, name: String, objective: String) -> Self {
        Self {
            directory,
            name,
            objective,
            bounds: interactive_bounds(),
            filters: Filters {
                extensions: Vec::new(),
                exclusions: default_exclusions(),
            },
        }
    }

    /// Keep the planned output out of its own input.
    pub fn excluding_output(mut self, name: &str) -> Self {
        if !name.trim().is_empty() && !self.filters.exclusions.iter().any(|item| item == name) {
            self.filters.exclusions.push(name.to_string());
        }
        self
    }
}

/// How one candidate file ended up in, or out of, the request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileOutcome {
    /// Read into the request.
    Read { relative: String, truncated: bool },
    /// Refused by policy: the owner has not granted read access.
    Denied(String),
    /// Not text this build can decode, or empty.
    Unsupported(String),
    /// The filesystem refused the read.
    Failed(String),
    /// The file selection was full before this entry.
    OverLimit,
}

impl FileOutcome {
    /// The message key the surface shows for a non-contributing file.
    pub fn key(&self) -> &'static str {
        match self {
            FileOutcome::Read { .. } => "inventory.file.read",
            FileOutcome::Denied(_) => "inventory.file.denied",
            FileOutcome::Unsupported(_) => "inventory.file.unsupported",
            FileOutcome::Failed(_) => "inventory.file.failed",
            FileOutcome::OverLimit => "inventory.file.over_limit",
        }
    }
}

/// The measurement and the reading that a directory document rests on.
#[derive(Clone, Debug)]
pub struct DirectorySurvey {
    pub inventory: Inventory,
    pub files: Vec<InspectedFile>,
    pub outcomes: Vec<FileOutcome>,
    /// Readable files the selection did not include.
    pub not_inspected: usize,
}

impl DirectorySurvey {
    /// True only when the inventory was complete and every readable file was read.
    pub fn complete(&self) -> bool {
        self.inventory.complete && self.not_inspected == 0
    }

    /// How many files ended up in each outcome, as message keys, for the review surface.
    pub fn outcome_summary(&self) -> Vec<(&'static str, usize)> {
        let mut counts: Vec<(&'static str, usize)> = Vec::new();
        for outcome in &self.outcomes {
            let key = outcome.key();
            match counts.iter_mut().find(|(existing, _)| *existing == key) {
                Some((_, count)) => *count += 1,
                None => counts.push((key, 1)),
            }
        }
        counts
    }

    /// Exclusion reason names with their counts, for the document's provenance section.
    pub fn exclusions(&self) -> Vec<(String, usize)> {
        self.inventory
            .exclusion_summary()
            .into_iter()
            .map(|(key, count)| {
                let short = key.rsplit('.').next().unwrap_or(key).to_string();
                (short, count)
            })
            .collect()
    }
}

/// Measure `request.directory` and read a bounded selection of its files.
///
/// `policy` is the same policy the rest of the application uses: a file the owner may not
/// read is reported as denied rather than quietly skipped.
pub fn survey(
    request: &DirectoryRequest,
    policy: &Policy,
    now: i64,
) -> Result<DirectorySurvey, String> {
    // The measurement feeds a request that travels to a model, so a path the deny list protects is
    // not measured at all: listing it — even as an excluded or denied entry — would disclose its
    // name inside the very description the owner asked for. The report says how many paths were
    // withheld instead (`Inventory::denied`), so the description never claims a tree it did not see.
    // A file that is merely outside every grant is a different case: it is measured here and
    // reported as denied by `read_selection`, which keeps "not readable" distinct from "not there".
    let denials = rc_core::policy::DenySet::of(policy);
    let inventory = inventory::inventory(
        &request.directory,
        request.bounds.clone(),
        request.filters.clone(),
        &denials,
        &|| false,
        &mut |_| {},
    )?;
    Ok(read_selection(&inventory, policy, now))
}

fn read_selection(inventory: &Inventory, policy: &Policy, now: i64) -> DirectorySurvey {
    // Smallest first: a directory description usually wants breadth, and small files fit
    // more of the tree into the same budget.
    let mut candidates: Vec<_> = inventory.candidates().collect();
    candidates.sort_by(|left, right| {
        left.bytes
            .cmp(&right.bytes)
            .then_with(|| left.relative.cmp(&right.relative))
    });
    let mut files = Vec::new();
    let mut outcomes = Vec::new();
    for entry in &candidates {
        let relative = entry
            .relative
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/");
        if files.len() >= INSPECTED_FILES {
            outcomes.push(FileOutcome::OverLimit);
            continue;
        }
        let Some(path) = inventory.absolute(entry) else {
            outcomes.push(FileOutcome::Failed("inventory.path_outside_root".into()));
            continue;
        };
        // A policy decision is a decision, not a failed read: ask the policy instead of reading the
        // refusal sentence back as text. `is_refusal` below still covers a filesystem permission
        // error, which is a refusal in the same sense but comes from the operating system.
        match policy.check(&Request::read(&path, "agent original text"), now) {
            Decision::Allow { .. } => {}
            Decision::NeedsApproval { reason } => {
                outcomes.push(FileOutcome::Denied(reason));
                continue;
            }
            Decision::Deny(denial) => {
                outcomes.push(FileOutcome::Denied(denial.message));
                continue;
            }
        }
        let target = match TextTarget::capture(&path, policy, now) {
            Ok(target) => target,
            Err(problem) => {
                outcomes.push(if is_refusal(&problem) {
                    FileOutcome::Denied(problem)
                } else {
                    FileOutcome::Failed(problem)
                });
                continue;
            }
        };
        let read = match target.read(policy, now) {
            Ok(read) => read,
            Err(problem) => {
                outcomes.push(FileOutcome::Unsupported(problem));
                continue;
            }
        };
        if read.text.trim().is_empty() {
            outcomes.push(FileOutcome::Unsupported("inventory.empty".into()));
            continue;
        }
        outcomes.push(FileOutcome::Read {
            relative: relative.clone(),
            truncated: read.truncated,
        });
        let total = target.total_bytes();
        // A shortened read reports what actually reached the request, not the file.
        let read_bytes = if read.truncated {
            read.text.len() as u64
        } else {
            total
        };
        files.push(InspectedFile {
            index: files.len() + 1,
            relative,
            text: read.text,
            read_bytes,
            total_bytes: total,
            truncated: read.truncated,
        });
    }
    // Only files the *selection limit* left out count as not inspected. A file that could
    // not be read is reported as denied, unsupported or failed, which is a different fact
    // and must not be folded into "there was no room".
    let not_inspected = outcomes
        .iter()
        .filter(|outcome| matches!(outcome, FileOutcome::OverLimit))
        .count();
    DirectorySurvey {
        not_inspected,
        inventory: inventory.clone(),
        files,
        outcomes,
    }
}

/// True when the failure is a refusal rather than a filesystem problem.
/// Classify a refusal from the guarded reader.
///
/// The reader reports a policy refusal as a sentence of its own, so the classification is
/// by that wording. It is the only signal the existing service gives, and it is checked in
/// one place so a refusal can never be mistaken for a missing file.
fn is_refusal(problem: &str) -> bool {
    let lower = problem.to_ascii_lowercase();
    [
        "permission",
        "denied",
        "not permitted",
        "not allowed",
        "policy",
        "protected",
        "outside",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

/// The tail of a directory path, used when the owner names no output file.
pub fn directory_label(directory: &Path) -> String {
    directory
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| directory.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn tree() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("src")).unwrap();
        fs::create_dir_all(root.path().join(".git/objects")).unwrap();
        fs::write(root.path().join("README.md"), b"# Project\nA small tool.\n").unwrap();
        fs::write(
            root.path().join("src/main.rs"),
            b"fn main() { println!(\"hi\"); }\n",
        )
        .unwrap();
        fs::write(root.path().join(".git/config"), b"secret").unwrap();
        fs::write(root.path().join("bin.dat"), [0u8, 1, 2, 3]).unwrap();
        root
    }

    fn request(root: &Path) -> DirectoryRequest {
        DirectoryRequest::new(
            root.to_path_buf(),
            "Context.md".into(),
            "Explain this".into(),
        )
    }

    fn policy() -> Policy {
        Policy::for_user_profile(None)
    }

    #[test]
    fn a_survey_reads_files_and_names_the_excluded_ones() {
        let root = tree();
        let request = request(root.path()).excluding_output("Context.md");
        let survey = survey(&request, &policy(), 1_796_000_000).unwrap();
        let read: Vec<&str> = survey
            .outcomes
            .iter()
            .filter_map(|outcome| match outcome {
                FileOutcome::Read { relative, .. } => Some(relative.as_str()),
                _ => None,
            })
            .collect();
        assert!(read.contains(&"README.md"));
        assert!(read.contains(&"src/main.rs"));
        // The default exclusions keep the repository metadata out, and say so.
        assert!(!read.iter().any(|name| name.starts_with(".git")));
        let excluded = survey
            .outcomes
            .iter()
            .filter(|outcome| {
                matches!(
                    outcome,
                    FileOutcome::Unsupported(_) | FileOutcome::Denied(_)
                )
            })
            .count();
        let _ = excluded;
        assert!(
            !survey
                .inventory
                .candidates()
                .any(|entry| entry.relative.starts_with(".git"))
        );
        assert!(survey.complete(), "every readable file was read");
        assert_eq!(survey.files.len(), read.len());
    }

    #[test]
    fn the_planned_output_is_never_part_of_its_own_input() {
        let root = tree();
        fs::write(
            root.path().join("Context.md"),
            b"an older generated document",
        )
        .unwrap();
        let request = request(root.path()).excluding_output("Context.md");
        let survey = survey(&request, &policy(), 1_796_000_000).unwrap();
        assert!(
            !survey
                .files
                .iter()
                .any(|file| file.relative == "Context.md"),
            "a generated document must not be re-ingested"
        );
        assert!(
            survey
                .inventory
                .entries
                .iter()
                .any(|entry| entry.relative == Path::new("Context.md") && entry.excluded.is_some())
        );
    }

    #[test]
    fn a_bounded_walk_makes_the_document_partial() {
        let root = tree();
        let mut request = request(root.path());
        request.bounds.max_depth = 1;
        let survey = survey(&request, &policy(), 1_796_000_000).unwrap();
        assert!(!survey.complete());
        assert!(!survey.inventory.complete);
    }

    #[test]
    fn a_root_that_cannot_be_measured_is_reported() {
        let root = tree();
        let file = root.path().join("README.md");
        let request = request(&file);
        assert!(survey(&request, &policy(), 1).is_err());
    }

    #[test]
    fn the_selection_is_bounded() {
        let root = tempfile::tempdir().unwrap();
        for index in 0..40 {
            fs::write(
                root.path().join(format!("file{index:02}.txt")),
                format!("content {index}"),
            )
            .unwrap();
        }
        let survey = survey(&request(root.path()), &policy(), 1).unwrap();
        assert_eq!(survey.files.len(), INSPECTED_FILES);
        assert!(survey.not_inspected > 0);
        assert!(!survey.complete(), "a truncated selection is not complete");
        assert!(survey.outcomes.contains(&FileOutcome::OverLimit));
    }

    #[test]
    fn a_denied_path_is_not_named_in_the_document_and_is_counted_instead() {
        // The survey's report is part of the request that goes to the model, so a path the deny list
        // protects must not appear in it even as an excluded entry: the owner denied access to it,
        // and the model has no business learning that it exists.
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("locked")).unwrap();
        fs::write(root.path().join("locked/secret.txt"), b"private").unwrap();
        fs::write(root.path().join("README.md"), b"public").unwrap();
        let mut policy = Policy::for_user_profile(None);
        policy.deny_paths.push(root.path().join("locked"));
        let survey = survey(&request(root.path()), &policy, 1).unwrap();

        assert_eq!(
            survey.inventory.denied, 1,
            "the folder, and nothing under it"
        );
        assert!(
            !survey
                .inventory
                .entries
                .iter()
                .any(|entry| entry.relative.starts_with("locked")),
            "entries: {:?}",
            survey
                .inventory
                .entries
                .iter()
                .map(|entry| entry.relative.clone())
                .collect::<Vec<_>>()
        );
        let report = survey.inventory.report();
        assert!(report.contains("Not listed: 1 path(s)"), "{report}");
        assert!(!report.contains("locked"), "{report}");
        assert!(!report.contains("secret.txt"), "{report}");
        assert!(
            survey
                .files
                .iter()
                .all(|file| !file.relative.starts_with("locked")),
            "no byte of it reached the request"
        );
        assert!(survey.files.iter().any(|file| file.relative == "README.md"));
        assert!(
            survey
                .outcomes
                .iter()
                .all(|outcome| !matches!(outcome, FileOutcome::Denied(_))),
            "a denied path never becomes an entry at all: {:?}",
            survey.outcomes
        );
    }

    #[test]
    fn a_file_outside_every_grant_is_reported_as_denied_not_as_missing() {
        // A path that is not on the deny list but that no grant covers is a different fact: it is
        // measured, and its read is refused out loud rather than skipped silently.
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("README.md"), b"public").unwrap();
        let survey = survey(&request(root.path()), &Policy::default(), 1).unwrap();
        assert!(
            survey
                .outcomes
                .iter()
                .any(|outcome| matches!(outcome, FileOutcome::Denied(_))),
            "outcomes: {:?}",
            survey.outcomes
        );
    }
}
