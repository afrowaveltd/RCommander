//! Opt-in read-only GitHub smoke test (Phase 37.3).
//!
//! This is the *only* test in the workspace that talks to a real external
//! service, so it is opt-in twice over: it is compiled as a normal test but it
//! only runs when a human asks for it with
//!
//! ```sh
//! RCOMMANDER_LIVE_GITHUB=1 cargo test --locked -p rcommander --test live_github -- --ignored --nocapture
//! ```
//!
//! It is ignored by default because external service availability must never
//! decide whether the ordinary suite is green. It reads one public repository
//! and nothing else: no writes, no secret, no clone, no execution. It proves the
//! live endpoint shapes the mock fixtures assume, and it prints the observed
//! evidence so a reviewer can compare it with the documentation.

use rc_core::policy::Policy;
use rc_network::dns::SystemResolver;
use rc_network::egress::{
    CallerScope, CallerSession, EgressBroker, EgressGrant, OriginScope, WebOperation, Zone,
};
use rc_network::http::{ProxySettings, StreamControl};
use rc_research::{
    CommitId, GitHubResearch, GitReference, IssueState, RepositoryRef, ResearchLimits,
};
use std::sync::Arc;

/// Read one public repository and assert only what the adapter itself promises.
///
/// The assertions deliberately avoid anything that changes over time (star
/// counts, issue numbers). What must hold is the *shape*: a resolved immutable
/// commit, a hashed body, a path and a line range for a file, and the untrusted
/// marker on every answer.
#[test]
#[ignore = "opt-in: reads a real public repository over the internet"]
fn live_github_reads_a_public_repository_read_only() {
    if std::env::var("RCOMMANDER_LIVE_GITHUB").as_deref() != Ok("1") {
        eprintln!(
            "skipped: set RCOMMANDER_LIVE_GITHUB=1 to run the live read-only GitHub smoke test"
        );
        return;
    }
    let broker = Arc::new(EgressBroker::new(
        Arc::new(Policy::for_user_profile(None)),
        Arc::new(SystemResolver),
    ));
    broker
        .grant(
            EgressGrant::new(
                "live-github",
                "read one public repository once",
                &[WebOperation::Fetch],
            )
            .origin(
                OriginScope::new(rc_network::egress::Scheme::Https, "api.github.com", 443, "")
                    .expect("an exact origin"),
            )
            .zones(&[Zone::Public])
            .requests(32)
            .total_bytes(16 * 1024 * 1024),
        )
        .expect("the grant is valid");
    let caller: CallerSession =
        broker.admit(CallerScope::new("test:live-github").allowing(&[WebOperation::Fetch]));
    let github = GitHubResearch::new(
        Arc::clone(&broker),
        caller,
        ProxySettings::Direct,
        ResearchLimits::default(),
    )
    .expect("the adapter builds")
    .with_repositories(&[RepositoryRef::parse("rust-lang/rustlings").expect("a repository name")]);

    let control = StreamControl::default();
    let repository = RepositoryRef::parse("rust-lang/rustlings").unwrap();
    let metadata = github
        .repository(&repository, &control)
        .expect("the repository is readable");
    assert!(metadata.evidence.untrusted);
    assert_eq!(metadata.evidence.content_hash.len(), 64);
    assert!(!metadata.default_branch.is_empty());
    eprintln!(
        "repository: {} default branch {} ({} stars)",
        metadata.full_name, metadata.default_branch, metadata.stars
    );

    // A branch name is mutable, so the answer must also name the commit it read.
    let tree = github
        .tree(
            &repository,
            &GitReference::branch(&metadata.default_branch),
            &control,
        )
        .expect("the tree is readable");
    assert!(tree.evidence.reference_is_mutable);
    assert_eq!(tree.evidence.resolved_commit.len(), 40);
    assert!(!tree.entries.is_empty());
    eprintln!(
        "tree: {}@{} -> {} entries{}",
        tree.evidence.repository,
        &tree.evidence.resolved_commit[..8],
        tree.entries.len(),
        if tree.truncated { " (truncated)" } else { "" }
    );

    // The same read again, pinned to the commit, must be an immutable answer.
    let commit = CommitId::parse(&tree.evidence.resolved_commit).expect("a commit id");
    let readme = github
        .readme(&repository, &commit, &control)
        .expect("the README is readable");
    assert!(!readme.evidence.reference_is_mutable);
    assert_eq!(
        readme.evidence.resolved_commit,
        tree.evidence.resolved_commit
    );
    assert!(readme.total_lines > 0);
    eprintln!(
        "readme: {} ({} lines, {} bytes)",
        readme.path, readme.total_lines, readme.total_bytes
    );

    let license = github
        .license(&repository, &control)
        .expect("a license answer");
    eprintln!(
        "license: {}",
        license
            .spdx
            .clone()
            .unwrap_or_else(|| "no license detected".to_string())
    );

    // A public pull request and its checks, pinned to the exact head commit.
    let pulls = github
        .pull_requests(&repository, IssueState::Closed, &control)
        .expect("pull requests are readable");
    let mut checked = None;
    for pull in pulls.items.iter().take(5) {
        let Ok(checks) = github.pull_request_checks(&repository, pull.number, &control) else {
            continue;
        };
        if !checks.checks.is_empty() {
            checked = Some(checks);
            break;
        }
    }
    let checks = checked.expect("at least one recent public pull request has check runs");
    assert!(!checks.pull_request_evidence.reference_is_mutable);
    assert_eq!(
        checks.pull_request_evidence.resolved_commit,
        checks.checks_evidence.resolved_commit
    );
    assert_eq!(
        checks.pull_request_evidence.resolved_commit,
        checks.pull_request.head_sha.clone().unwrap()
    );
    assert!(checks.pull_request_evidence.untrusted);
    assert!(checks.checks_evidence.untrusted);
    assert_eq!(checks.pull_request_evidence.content_hash.len(), 64);
    assert_eq!(checks.checks_evidence.content_hash.len(), 64);
    assert!(!checks.checks.is_empty());
    eprintln!(
        "checks: PR #{} @{} -> {} check run(s) ({} total): {}",
        checks.pull_request.number,
        &checks.pull_request_evidence.resolved_commit[..8],
        checks.checks.len(),
        checks.total_count,
        checks
            .checks
            .iter()
            .map(|check| format!(
                "{}={}",
                check.name,
                check.conclusion.as_deref().unwrap_or(&check.status)
            ))
            .collect::<Vec<_>>()
            .join(", ")
    );
}
