//! Repository, reference and path vocabulary for the GitHub adapter.
//!
//! Everything a caller can name is validated here, *before* a URL is composed.
//! That ordering is the point: a reference or path is user input from a model, a
//! prompt or a saved configuration, and it must never be able to add a path
//! segment, a header or a query parameter that the adapter did not intend.

use super::GitHubError;
use serde::Serialize;
use std::fmt;

/// Longest reference name this adapter accepts.
const MAX_REF_CHARS: usize = 255;

/// Longest percent-encoded path this adapter composes.
const MAX_PATH_CHARS: usize = 4096;

/// `owner/name`, the identity of one repository.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RepositoryRef {
    owner: String,
    name: String,
}

impl RepositoryRef {
    /// Parse `owner/name`.
    ///
    /// Both halves are restricted to the characters GitHub itself allows in an
    /// account and repository name. A rejected name never reaches a URL, so
    /// `..`, an empty half or an extra separator cannot change the endpoint.
    pub fn parse(text: &str) -> Result<Self, GitHubError> {
        if text.chars().any(char::is_control) {
            return Err(GitHubError::InvalidRequest(
                "a repository name must not contain control characters".to_string(),
            ));
        }
        let text = text.trim_matches(|character: char| character == ' ' || character == '\t');
        let (owner, name) = text.split_once('/').ok_or_else(|| {
            GitHubError::InvalidRequest(format!("`{text}` is not an `owner/repo` name"))
        })?;
        if name.contains('/') {
            return Err(GitHubError::InvalidRequest(format!(
                "`{text}` has more than one `/`"
            )));
        }
        for part in [owner, name] {
            if !is_repository_part(part) {
                return Err(GitHubError::InvalidRequest(format!(
                    "`{part}` is not a usable repository name"
                )));
            }
        }
        Ok(RepositoryRef {
            owner: owner.to_string(),
            name: name.to_string(),
        })
    }

    pub fn owner(&self) -> &str {
        &self.owner
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// `owner/name`, the form evidence and citations use.
    pub fn as_str(&self) -> String {
        format!("{}/{name}", self.owner, name = self.name)
    }
}

impl fmt::Display for RepositoryRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.as_str())
    }
}

fn is_repository_part(part: &str) -> bool {
    if part.is_empty() || part.chars().count() > 100 || part == "." || part == ".." {
        return false;
    }
    part.chars()
        .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.'))
}

/// A resolved, immutable commit object id.
///
/// The adapter never reports a branch name as the revision it observed: a branch
/// is resolved to one of these first, and the evidence keeps both the name that
/// was asked for and the object id that answered.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct CommitId(String);

impl CommitId {
    /// Accept exactly 40 hexadecimal characters, lower-cased.
    pub fn parse(text: &str) -> Result<Self, GitHubError> {
        let text = text.trim().to_ascii_lowercase();
        if text.chars().count() != 40 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(GitHubError::InvalidRequest(
                "a commit identifier must be 40 hexadecimal characters".to_string(),
            ));
        }
        Ok(CommitId(text))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CommitId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Which revision a caller asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitReference {
    /// The repository's own default branch.
    Default,
    /// A branch name, which is mutable: it can point elsewhere tomorrow.
    Branch(String),
    /// A tag name, which is usually — but not always — fixed.
    Tag(String),
    /// A commit object id, which cannot be re-pointed.
    Commit(CommitId),
}

impl GitReference {
    pub fn branch(name: impl Into<String>) -> GitReference {
        GitReference::Branch(name.into())
    }

    pub fn tag(name: impl Into<String>) -> GitReference {
        GitReference::Tag(name.into())
    }

    pub fn commit(commit: CommitId) -> GitReference {
        GitReference::Commit(commit)
    }

    /// The repository's default branch.
    pub fn default_branch() -> GitReference {
        GitReference::Default
    }

    /// True when the name that was requested can be re-pointed later.
    ///
    /// A commit id is the only reference that is immutable, and the evidence
    /// carries this bit so a reader knows whether the observation is repeatable.
    pub fn is_mutable(&self) -> bool {
        !matches!(self, GitReference::Commit(_))
    }

    /// The stable spelling used in evidence and in audit records.
    pub fn describe(&self) -> String {
        match self {
            GitReference::Default => "default".to_string(),
            GitReference::Branch(name) => format!("branch:{name}"),
            GitReference::Tag(name) => format!("tag:{name}"),
            GitReference::Commit(commit) => format!("commit:{commit}"),
        }
    }

    /// The value to put in the API path, or the commit id it already is.
    fn lookup_value(&self) -> Option<&str> {
        match self {
            GitReference::Default | GitReference::Commit(_) => None,
            GitReference::Branch(name) | GitReference::Tag(name) => Some(name),
        }
    }

    /// Refuse a reference name that cannot safely become an API path.
    pub fn validate(&self) -> Result<(), GitHubError> {
        if let Some(name) = self.lookup_value() {
            validate_reference_name(name)?;
        }
        Ok(())
    }
}

impl fmt::Display for GitReference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.describe())
    }
}

fn validate_reference_name(name: &str) -> Result<(), GitHubError> {
    if name.trim().is_empty() || name.chars().count() > MAX_REF_CHARS {
        return Err(GitHubError::InvalidRequest(
            "a reference name must be between 1 and 255 characters".to_string(),
        ));
    }
    if name
        .chars()
        .any(|character| character.is_control() || character.is_whitespace())
    {
        return Err(GitHubError::InvalidRequest(
            "a reference name must not contain control characters or spaces".to_string(),
        ));
    }
    if name.starts_with('/') || name.ends_with('/') || name.contains("//") {
        return Err(GitHubError::InvalidRequest(
            "a reference name must not start, end or repeat `/`".to_string(),
        ));
    }
    if name
        .split('/')
        .any(|segment| segment == "." || segment == "..")
    {
        return Err(GitHubError::InvalidRequest(
            "a reference name must not contain `.` or `..` segments".to_string(),
        ));
    }
    Ok(())
}

/// A one-based, inclusive window of lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineWindow {
    pub start: usize,
    pub end: Option<usize>,
}

impl LineWindow {
    pub fn new(start: usize, end: Option<usize>) -> LineWindow {
        LineWindow { start, end }
    }

    /// The window after clamping to a document that has `total` lines.
    pub(crate) fn clamp_to(self, total: usize, max_lines: usize) -> ClampedWindow {
        let last = total.max(1);
        let start = self.start.clamp(1, last);
        let requested_end = self.end.unwrap_or(total.max(1)).max(start);
        let end = requested_end.min(last);
        let mut clamped = start != self.start || self.end.is_some_and(|asked| asked != end);
        let mut end = end;
        if end - start + 1 > max_lines {
            end = start + max_lines - 1;
            clamped = true;
        }
        ClampedWindow {
            start,
            end,
            clamped,
        }
    }
}

/// The result of fitting a [`LineWindow`] to a real document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClampedWindow {
    pub start: usize,
    pub end: usize,
    pub clamped: bool,
}

/// An inclusive line range a citation points at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct LineRange {
    pub start: usize,
    pub end: usize,
}

impl fmt::Display for LineRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.start == self.end {
            write!(f, "L{}", self.start)
        } else {
            write!(f, "L{}-L{}", self.start, self.end)
        }
    }
}

/// Percent-encode one path segment of user input.
///
/// Only RFC 3986 unreserved characters survive unchanged, so a name can never
/// introduce a `/`, a query separator or a header terminator.
pub(crate) fn encode_segment(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Validate and percent-encode a repository-relative path.
///
/// `path` is a `/`-separated list of segments. Empty, `.` and `..` segments are
/// refused, so a caller cannot walk out of the repository it named.
pub fn encode_repository_path(path: &str) -> Result<String, GitHubError> {
    let path = path.trim();
    if path.is_empty() {
        return Err(GitHubError::InvalidRequest(
            "a repository path must not be empty".to_string(),
        ));
    }
    if path.starts_with('/') {
        return Err(GitHubError::InvalidRequest(
            "a repository path is relative and must not start with `/`".to_string(),
        ));
    }
    let mut encoded = Vec::new();
    for segment in path.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(GitHubError::InvalidRequest(format!(
                "`{path}` is not a repository-relative path"
            )));
        }
        encoded.push(encode_segment(segment));
    }
    let encoded = encoded.join("/");
    if encoded.len() > MAX_PATH_CHARS {
        return Err(GitHubError::InvalidRequest(
            "a repository path is too long".to_string(),
        ));
    }
    Ok(encoded)
}

/// Percent-encode a reference name for use as an API path suffix.
///
/// `/` stays literal because Git branch names legitimately contain it and the
/// GitHub endpoints accept it, but it is validated above.
pub(crate) fn encode_reference(name: &str) -> String {
    name.split('/')
        .map(encode_segment)
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repository_name_is_two_strict_parts() {
        let parsed = RepositoryRef::parse("afrowaveltd/RCommander").unwrap();
        assert_eq!(parsed.owner(), "afrowaveltd");
        assert_eq!(parsed.name(), "RCommander");
        assert_eq!(parsed.as_str(), "afrowaveltd/RCommander");
        for bad in ["", "a", "a/", "/b", "a/b/c", "a b/c", "a/..", "../b"] {
            assert!(RepositoryRef::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_commit_id_keeps_the_immutability_bit_honest() {
        assert!(
            !GitReference::commit(CommitId::parse("a".repeat(40).as_str()).unwrap()).is_mutable()
        );
        assert!(GitReference::branch("main").is_mutable());
        assert!(GitReference::tag("v1").is_mutable());
        assert!(GitReference::default_branch().is_mutable());
        assert_eq!(GitReference::default_branch().describe(), "default");
    }

    #[test]
    fn reference_names_cannot_smuggle_a_path_or_a_header() {
        assert!(validate_reference_name("feat/github-research").is_ok());
        for bad in [
            "", " ", "a\u{0}b", "a\r\nb", "a b", "/x", "x/", "a//b", "a/../b",
        ] {
            assert!(validate_reference_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn paths_are_relative_and_cannot_walk_away() {
        assert_eq!(encode_repository_path("src/lib.rs").unwrap(), "src/lib.rs");
        assert_eq!(
            encode_repository_path("a b/c#d.md").unwrap(),
            "a%20b/c%23d.md"
        );
        for bad in ["", "/abs", "../x", "a/../b", "a//b", "a/./b"] {
            assert!(encode_repository_path(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_line_window_is_clamped_to_the_document() {
        assert_eq!(
            LineWindow::new(2, Some(3)).clamp_to(4, 100),
            ClampedWindow {
                start: 2,
                end: 3,
                clamped: false
            }
        );
        assert_eq!(
            LineWindow::new(3, Some(99)).clamp_to(4, 100),
            ClampedWindow {
                start: 3,
                end: 4,
                clamped: true
            }
        );
        assert_eq!(
            LineWindow::new(1, None).clamp_to(50, 10),
            ClampedWindow {
                start: 1,
                end: 10,
                clamped: true
            }
        );
        assert_eq!(
            LineWindow::new(9, Some(20)).clamp_to(4, 100),
            ClampedWindow {
                start: 4,
                end: 4,
                clamped: true
            }
        );
    }

    #[test]
    fn a_line_range_reads_the_way_a_citation_does() {
        assert_eq!(LineRange { start: 4, end: 4 }.to_string(), "L4");
        assert_eq!(LineRange { start: 4, end: 9 }.to_string(), "L4-L9");
    }
}
