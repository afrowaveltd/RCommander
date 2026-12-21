//! Owner-scoped GitHub connection identity, read permissions and revisioned scope.
//!
//! The token is never stored here: `token_account` refers to an entry in the existing
//! wallet. These types are shared by the headless connection service, the research host
//! and the settings view so all three enforce the same read set and owner boundary.

use serde::{Deserialize, Serialize};

/// One read operation a GitHub connection may perform.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitHubRead {
    Repository,
    Tree,
    File,
    Readme,
    Issues,
    PullRequests,
    Checks,
    Releases,
    Compare,
    License,
}

impl GitHubRead {
    pub const ALL: [GitHubRead; 10] = [
        Self::Repository,
        Self::Tree,
        Self::File,
        Self::Readme,
        Self::Issues,
        Self::PullRequests,
        Self::Checks,
        Self::Releases,
        Self::Compare,
        Self::License,
    ];

    /// Map a `github.*` tool name (or the bare suffix) to its read permission.
    pub fn from_tool(tool: &str) -> Option<Self> {
        let name = tool.strip_prefix("github.").unwrap_or(tool);
        Some(match name {
            "repository" => Self::Repository,
            "tree" => Self::Tree,
            "file" => Self::File,
            "readme" => Self::Readme,
            "issues" => Self::Issues,
            "pull_requests" => Self::PullRequests,
            "pull_request_checks" => Self::Checks,
            "releases" => Self::Releases,
            "compare" => Self::Compare,
            "license" => Self::License,
            _ => return None,
        })
    }

    pub fn tool_name(self) -> &'static str {
        match self {
            Self::Repository => "github.repository",
            Self::Tree => "github.tree",
            Self::File => "github.file",
            Self::Readme => "github.readme",
            Self::Issues => "github.issues",
            Self::PullRequests => "github.pull_requests",
            Self::Checks => "github.pull_request_checks",
            Self::Releases => "github.releases",
            Self::Compare => "github.compare",
            Self::License => "github.license",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Repository => "connections.github.read.repository",
            Self::Tree => "connections.github.read.tree",
            Self::File => "connections.github.read.file",
            Self::Readme => "connections.github.read.readme",
            Self::Issues => "connections.github.read.issues",
            Self::PullRequests => "connections.github.read.pull_requests",
            Self::Checks => "connections.github.read.checks",
            Self::Releases => "connections.github.read.releases",
            Self::Compare => "connections.github.read.compare",
            Self::License => "connections.github.read.license",
        }
    }
}

/// The legacy default: every read the adapter offers. New connections may narrow this set.
pub fn all_github_reads() -> Vec<GitHubRead> {
    GitHubRead::ALL.to_vec()
}

/// Fill defaults on an existing (possibly legacy) GitHub scope without touching its secret
/// reference, repository list or endpoint. Existing `research.github` entries gain an owner,
/// id, label, full read set and revision 1; they are not silently broadened because the legacy
/// connection already had all read tools.
pub fn normalize_github_scope(scope: &mut crate::config::GitHubScope, fallback_owner: &str) {
    if scope.id.trim().is_empty() {
        scope.id = "github".to_string();
    }
    if scope.owner.trim().is_empty() {
        scope.owner = fallback_owner.trim().to_string();
    }
    if scope.label.trim().is_empty() {
        scope.label = "GitHub".to_string();
    }
    match &mut scope.reads {
        None => scope.reads = Some(all_github_reads()),
        Some(reads) if reads.is_empty() => {
            // Explicitly empty is a real (deny-all) permission set, never legacy default.
        }
        Some(reads) => {
            reads.sort();
            reads.dedup();
        }
    }
    if scope.revision == 0 {
        scope.revision = 1;
    }
}

/// Local profile owner label used for legacy migration and the default owner in a
/// single-user desktop profile. Tests and multi-profile hosts pass an explicit owner.
pub fn profile_owner() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .ok()
        .filter(|owner| !owner.trim().is_empty())
        .unwrap_or_else(|| "local".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_read_maps_to_exactly_one_tool_and_every_tool_round_trips() {
        for read in GitHubRead::ALL {
            assert_eq!(GitHubRead::from_tool(read.tool_name()), Some(read));
            assert_eq!(
                GitHubRead::from_tool(read.tool_name().trim_start_matches("github.")),
                Some(read)
            );
        }
        assert_eq!(GitHubRead::from_tool("github.create_issue"), None);
        assert_eq!(GitHubRead::ALL.len(), 10);
    }

    #[test]
    fn normalizing_a_legacy_scope_preserves_its_secret_reference_and_repositories() {
        let mut scope = crate::config::GitHubScope {
            repositories: vec!["owner/repo".into()],
            api_base: Some("https://github.example/api".into()),
            token_account: Some("github/legacy".into()),
            ..Default::default()
        };
        normalize_github_scope(&mut scope, "alice");
        assert_eq!(scope.id, "github");
        assert_eq!(scope.owner, "alice");
        assert_eq!(scope.label, "GitHub");
        assert_eq!(scope.token_account.as_deref(), Some("github/legacy"));
        assert_eq!(scope.repositories, vec!["owner/repo"]);
        assert_eq!(scope.reads.as_deref(), Some(all_github_reads().as_slice()));
        assert!(scope.enabled);
        assert_eq!(scope.revision, 1);
    }
}

#[cfg(test)]
mod explicit_empty_tests {
    use super::*;

    #[test]
    fn an_explicit_empty_read_set_is_preserved_and_not_expanded() {
        let mut scope: crate::config::GitHubScope =
            serde_json::from_str(r#"{"repositories":["owner/repo"],"reads":[],"enabled":true}"#)
                .unwrap();
        normalize_github_scope(&mut scope, "alice");
        assert_eq!(scope.reads, Some(Vec::new()));
        let encoded = serde_json::to_string(&scope).unwrap();
        assert!(encoded.contains("\"reads\":[]"), "{encoded}");
        let reloaded: crate::config::GitHubScope = serde_json::from_str(&encoded).unwrap();
        assert_eq!(reloaded.reads, Some(Vec::new()));

        let mut legacy: crate::config::GitHubScope =
            serde_json::from_str(r#"{"repositories":["owner/repo"]}"#).unwrap();
        assert_eq!(legacy.reads, None);
        normalize_github_scope(&mut legacy, "alice");
        assert_eq!(legacy.reads, Some(all_github_reads()));
    }
}
