//! `rc-research` — the headless research workbench service (Phase 37).
//!
//! This crate answers "what can be found, what was actually retrieved, and what
//! evidence proves it?" without a window system, a model or a background runtime.
//! The same functions serve the desktop interface, a future TUI and an agent tool
//! call through the existing broker.
//!
//! Layering:
//!
//! ```text
//! rc-network::egress   who may reach what, with which budget  (authorization)
//!        ↓
//! rc-research          search, retrieval, extraction, evidence, cache
//!        ↓
//! rc-runtime broker    a model's proposal, an owner's approval, a receipt
//! ```
//!
//! The pieces:
//!
//! * [`contracts`] — the vocabulary: sources, references, limits, typed failures.
//! * [`extract`] — deterministic HTML/Markdown/text extraction that treats the
//!   body as data and never as instructions.
//! * [`service`] — the authorized retrieval path, the bounded cache and the
//!   `web.*` tool interface.
//! * [`download`] — staged artifact download: safe names, a scoped directory,
//!   streaming to a temporary file, checksum comparison and an explicit
//!   overwrite policy. Nothing is extracted, installed or executed.
//! * [`tools`] — the tool descriptions a registry publishes for those calls.
//! * [`github`] — the read-only GitHub repository adapter (Phase 37.3): metadata,
//!   references, trees, files with line evidence, issues, pull requests,
//!   releases, comparisons and license information, all through the broker.
//!
//! Nothing here fetches a URL that the egress broker has not authorized, nothing
//! here follows a redirect, and nothing here claims a snippet is retrieved content.

pub mod contracts;
pub mod download;
pub mod extract;
pub mod github;
pub mod service;
pub mod tools;

pub use contracts::{
    Anchor, CacheState, DocumentExcerpt, DocumentFormat, FetchedDocument, Link, ResearchError,
    ResearchLimits, SearchExchange, SearchProvider, SearchRequest, SearchResponse, SearchResult,
    SourceReference,
};
pub use download::{
    DownloadError, DownloadSpec, DownloadedArtifact, Overwrite, download_limits, safe_file_name,
    suggested_name,
};
pub use github::{
    CheckRunItem, CommitId, ConnectionDraft, ConnectionStatus, ConnectionView,
    GitHubConnectionGate, GitHubConnectionService, GitHubError, GitHubLimits, GitHubResearch,
    GitHubToken, GitReference, IssueState, LineWindow, PullRequestChecks, PullRequestDetail,
    RepositoryEvidence, RepositoryRef,
};
pub use service::{DEFAULT_FRESH_SECONDS, Freshness, ResearchService};
pub use tools::{
    GITHUB_TOOL_NAMES, TOOL_NAMES, ToolDescription, all_tool_descriptions,
    github_tool_descriptions, tool_descriptions,
};
