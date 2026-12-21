//! The decoded resources a read-only GitHub adapter returns.
//!
//! These types are what a caller sees. Two rules shape them:
//!
//! * **Nothing here is authority.** Every answer carries a
//!   [`RepositoryEvidence`] and is bounded; the adapter never executes, installs,
//!   clones or writes anything, and no field can widen a permission.
//! * **A partial answer says it is partial.** Paging, entry limits, line windows
//!   and truncated trees are reported as fields and limitations rather than being
//!   silently smoothed over.

use super::evidence::RepositoryEvidence;
use super::reference::{CommitId, LineRange};
use serde::Serialize;

/// What one tree entry is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum TreeKind {
    File,
    Directory,
    Symlink,
    Submodule,
    /// Anything the API reports that this build does not model.
    Other(String),
}

impl TreeKind {
    pub fn key(&self) -> &str {
        match self {
            TreeKind::File => "file",
            TreeKind::Directory => "directory",
            TreeKind::Symlink => "symlink",
            TreeKind::Submodule => "submodule",
            TreeKind::Other(kind) => kind,
        }
    }

    /// True when reading this entry as text would be a mistake.
    pub fn is_link(&self) -> bool {
        matches!(self, TreeKind::Symlink | TreeKind::Submodule)
    }
}

/// One entry of a tree or directory listing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TreeEntry {
    /// Repository-relative path, exactly as the API reported it.
    pub path: String,
    pub kind: TreeKind,
    /// Declared size in bytes, when the API reports one.
    pub size: Option<u64>,
    /// Git object id of the entry, when the API reports one.
    pub object: Option<String>,
}

/// The complete or partially truncated tree of one repository revision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RepositoryTree {
    pub evidence: RepositoryEvidence,
    pub entries: Vec<TreeEntry>,
    /// True when the server, a page limit or an entry limit cut the answer.
    pub truncated: bool,
}

/// One directory of a repository revision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DirectoryListing {
    pub evidence: RepositoryEvidence,
    pub entries: Vec<TreeEntry>,
    pub truncated: bool,
}

/// Repository metadata, as the API reports it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RepositoryMetadata {
    pub evidence: RepositoryEvidence,
    pub full_name: String,
    /// The repository's own default branch name. It is a mutable reference.
    pub default_branch: String,
    pub description: Option<String>,
    pub private: bool,
    pub archived: bool,
    pub fork: bool,
    pub disabled: bool,
    pub language: Option<String>,
    /// Repository size in kilobytes, as the API reports it.
    pub size_kb: u64,
    pub stars: u64,
    pub open_issues: u64,
    pub pushed_at: Option<String>,
    pub html_url: Option<String>,
    /// SPDX identifier of a license the API detected, when it detected one.
    pub license: Option<String>,
}

/// One resolved reference: the name that was asked for and the commit that answered.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ResolvedReference {
    pub commit: CommitId,
    /// `default`, `branch:main`, `tag:v1.0` or `commit:…`.
    pub requested_reference: String,
    /// True when the requested name can be re-pointed later.
    pub reference_is_mutable: bool,
    /// How many API requests resolving it took.
    pub api_requests: usize,
}

/// One line of a source file, with its real line number.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SourceLine {
    /// One-based line number in the file.
    pub number: usize,
    pub text: String,
}

/// One file read at an exact revision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RepositoryFile {
    pub evidence: RepositoryEvidence,
    /// Repository-relative path.
    pub path: String,
    /// Git blob object id, when the API reported one.
    pub blob: Option<String>,
    /// The whole decoded text of the file, bounded by the adapter limits.
    pub text: String,
    /// The selected window of lines; empty for a binary file.
    pub lines: Vec<SourceLine>,
    /// Lines the whole file has.
    pub total_lines: usize,
    /// Bytes the whole file has.
    pub total_bytes: usize,
    /// First line of the selected window.
    pub start_line: Option<usize>,
    /// Last line of the selected window.
    pub end_line: Option<usize>,
    /// True when anything was cut: the body, the window or the text limit.
    pub truncated: bool,
    /// True when the bytes are not text, so no line reference is claimed.
    pub binary: bool,
}

/// One issue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct IssueItem {
    pub number: u64,
    pub title: String,
    pub state: String,
    pub url: Option<String>,
    pub author: Option<String>,
    pub labels: Vec<String>,
    pub comments: u64,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    /// The body text, bounded and always untrusted.
    pub body: Option<String>,
}

/// One pull request, with the revisions it proposes to compare.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PullRequestItem {
    pub number: u64,
    pub title: String,
    pub state: String,
    pub draft: bool,
    pub merged: bool,
    pub url: Option<String>,
    pub author: Option<String>,
    pub head_ref: Option<String>,
    pub head_sha: Option<String>,
    pub base_ref: Option<String>,
    pub base_sha: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
}

/// One pull request's detail for the checks read, with its bounded untrusted body.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PullRequestDetail {
    pub number: u64,
    pub title: String,
    pub state: String,
    pub draft: bool,
    pub merged: bool,
    pub url: Option<String>,
    pub author: Option<String>,
    pub head_ref: Option<String>,
    pub head_sha: Option<String>,
    pub base_ref: Option<String>,
    pub base_sha: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    /// Pull-request body, bounded and untrusted data.
    pub body: Option<String>,
}

/// One check run reported for a pull request's head commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CheckRunItem {
    pub id: u64,
    pub name: String,
    pub status: String,
    pub conclusion: Option<String>,
    pub app: Option<String>,
    pub url: Option<String>,
    pub details_url: Option<String>,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    /// Check output title, bounded and untrusted data.
    pub output_title: Option<String>,
    /// Check output summary, bounded and untrusted data.
    pub output_summary: Option<String>,
}

/// A pull request and the check runs on the exact head commit that answered.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PullRequestChecks {
    pub pull_request: PullRequestDetail,
    pub pull_request_evidence: RepositoryEvidence,
    pub checks_evidence: RepositoryEvidence,
    pub checks: Vec<CheckRunItem>,
    pub total_count: u64,
    pub pages_fetched: usize,
    pub truncated: bool,
    pub incomplete: Option<String>,
}

/// One release.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ReleaseItem {
    pub tag: String,
    pub name: Option<String>,
    pub draft: bool,
    pub prerelease: bool,
    pub published_at: Option<String>,
    pub url: Option<String>,
    /// The release notes, bounded and always untrusted.
    pub notes: Option<String>,
    /// How many downloadable assets the release lists. Nothing is downloaded.
    pub assets: usize,
}

/// One page of a list resource.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Page<Item> {
    pub evidence: RepositoryEvidence,
    pub items: Vec<Item>,
    /// How many API requests this page took.
    pub pages_fetched: usize,
    /// Why the answer is not complete, when it is not.
    pub incomplete: Option<String>,
}

/// One commit in a comparison.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ComparedCommit {
    pub sha: String,
    pub message: Option<String>,
}

/// One changed file in a comparison.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ComparedFile {
    pub path: String,
    pub status: String,
    pub additions: u64,
    pub deletions: u64,
    pub changes: u64,
}

/// The read-only difference between two pinned commits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Comparison {
    pub evidence: RepositoryEvidence,
    /// `ahead`, `behind`, `diverged` or `identical`, as the API reports it.
    pub status: String,
    pub ahead_by: u64,
    pub behind_by: u64,
    pub total_commits: u64,
    pub commits: Vec<ComparedCommit>,
    pub files: Vec<ComparedFile>,
    /// True when the commit or file list was cut by a limit.
    pub truncated: bool,
}

/// What license detection found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LicenseInfo {
    pub evidence: RepositoryEvidence,
    /// True when the API matched a known license.
    pub detected: bool,
    /// SPDX identifier, when one was matched.
    pub spdx: Option<String>,
    pub name: Option<String>,
    /// The file the license was found in.
    pub path: Option<String>,
}

/// How many items and pages one adapter call may collect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GitHubLimits {
    /// Absolute deadline for one API exchange.
    pub timeout: std::time::Duration,
    /// Largest response body accepted.
    pub max_bytes: u64,
    /// Most pages one listing may follow.
    pub max_pages: usize,
    /// Most tree entries one tree call may return.
    pub max_entries: usize,
    /// Most items one listing or comparison may return.
    pub max_items: usize,
    /// Largest file body accepted before it is refused as too large.
    pub max_file_bytes: u64,
    /// Most characters of file text kept.
    pub max_text_chars: usize,
    /// Most lines one line window may contain.
    pub max_lines: usize,
}

impl Default for GitHubLimits {
    fn default() -> Self {
        GitHubLimits {
            timeout: std::time::Duration::from_secs(20),
            max_bytes: 4 * 1024 * 1024,
            max_pages: 3,
            max_entries: 2000,
            max_items: 100,
            max_file_bytes: 2 * 1024 * 1024,
            max_text_chars: 400_000,
            max_lines: 2000,
        }
    }
}

impl GitHubLimits {
    /// Refuse limits that would turn one call into unbounded work.
    pub fn validate(&self) -> Result<(), String> {
        if self.timeout.is_zero() || self.timeout > std::time::Duration::from_secs(120) {
            return Err("the GitHub timeout must be between 1 and 120 seconds".to_string());
        }
        if self.max_bytes == 0 || self.max_bytes > 32 * 1024 * 1024 {
            return Err("the GitHub response limit must be between 1 byte and 32 MiB".to_string());
        }
        if self.max_pages == 0 || self.max_pages > 10 {
            return Err("the GitHub page limit must be between 1 and 10".to_string());
        }
        if self.max_entries == 0 || self.max_items == 0 || self.max_lines == 0 {
            return Err("the GitHub item limits must be at least 1".to_string());
        }
        if self.max_text_chars == 0 {
            return Err("the GitHub text limit must be at least 1".to_string());
        }
        if self.max_file_bytes == 0 || self.max_file_bytes > self.max_bytes {
            return Err(
                "the GitHub file limit must be positive and within the response limit".to_string(),
            );
        }
        Ok(())
    }
}

/// The inclusive window of lines a file answer covers.
pub(crate) fn line_range(start: usize, end: usize) -> LineRange {
    LineRange { start, end }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_limits_are_usable_and_bounded() {
        assert!(GitHubLimits::default().validate().is_ok());
        assert!(
            GitHubLimits {
                max_pages: 0,
                ..GitHubLimits::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            GitHubLimits {
                max_pages: 50,
                ..GitHubLimits::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            GitHubLimits {
                timeout: std::time::Duration::ZERO,
                ..GitHubLimits::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            GitHubLimits {
                max_file_bytes: GitHubLimits::default().max_bytes + 1,
                ..GitHubLimits::default()
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn a_link_entry_is_not_readable_content() {
        assert!(TreeKind::Symlink.is_link());
        assert!(TreeKind::Submodule.is_link());
        assert!(!TreeKind::File.is_link());
        assert_eq!(TreeKind::Directory.key(), "directory");
        assert_eq!(TreeKind::Other("blob".to_string()).key(), "blob");
    }
}
