//! Read-only GitHub repository research (Phase 37.3).
//!
//! This is the dependency-ready slice the owner's roadmap puts after the shared
//! egress work: a repository's metadata, references, tree, files, README, issues,
//! pull requests, releases, a comparison of two revisions and its license, all
//! read through the *existing* authorization boundary.
//!
//! # What this module does not do
//!
//! * It never opens a socket itself. Every exchange is an
//!   [`rc_network::egress::AuthorizedEgress`] permit from the shared broker, bound
//!   to one caller, one operation, one exact destination, one method and one live
//!   grant revision. There is no second authorization engine and no unrestricted
//!   HTTP client here.
//! * It has no write, push, comment, merge, release-creation or workflow tool. The
//!   GitHub write surface is deliberately absent, not merely unadvertised.
//! * It never clones, checks out or executes repository content. A file is text
//!   and a file name is a string; neither is a command.
//! * It never sends a credential anywhere except the one destination the grant
//!   covers, and it never prints one: see [`GitHubToken`].
//!
//! # Mutable names and immutable revisions
//!
//! A branch can be re-pointed between two reads, so "I read `main`" is not
//! evidence. Every answer therefore carries the reference that was *asked for*
//! and the commit object id that *answered*, plus
//! [`RepositoryEvidence::reference_is_mutable`]. Only a commit id gives a
//! repeatable citation.
//!
//! # Trust
//!
//! A README, an issue body, a code comment or a release note is data written by a
//! stranger. Every answer is flagged `untrusted`, and nothing in this module
//! interprets retrieved text as an instruction, a scope change or an approval.
//!
//! # Endpoints
//!
//! Shapes follow the official GitHub REST documentation: repository metadata
//! (`GET /repos/{owner}/{repo}`), commit lookup (`…/commits/{ref}`), git refs
//! (`…/git/ref/…`, `…/git/tags/{sha}`), trees (`…/git/trees/{sha}?recursive=1`),
//! contents and README (`…/contents/{path}?ref=`, `…/readme?ref=`), issues, pull
//! requests, releases, `…/compare/{base}...{head}` and `…/license`, with the
//! `application/vnd.github+json` media type, the `2022-11-28` API version header,
//! `Link` header pagination and the `x-ratelimit-*` accounting headers. They are
//! verified here against a local mock only; the opt-in live smoke test in
//! `tests/live_github.rs` is the only check against the real service.

pub mod connection;
pub mod evidence;
pub mod parse;
pub mod reference;
pub mod resource;

#[cfg(test)]
mod tests;

pub use connection::{
    ConnectionDraft, ConnectionStatus, ConnectionView, GitHubConnectionGate,
    GitHubConnectionService,
};
pub use evidence::{RateLimit, RepositoryEvidence, short_commit};
pub use reference::{
    CommitId, GitReference, LineRange, LineWindow, RepositoryRef, encode_repository_path,
};
pub use resource::{
    CheckRunItem, ComparedCommit, ComparedFile, Comparison, DirectoryListing, GitHubLimits,
    IssueItem, LicenseInfo, Page, PullRequestChecks, PullRequestDetail, PullRequestItem,
    ReleaseItem, RepositoryFile, RepositoryMetadata, RepositoryTree, ResolvedReference, SourceLine,
    TreeEntry, TreeKind,
};

use crate::contracts::ResearchLimits;
use evidence::{RepositoryEvidence as Evidence, evidence_for};
use rc_core::github_connection::GitHubRead;
use rc_network::egress::LogicalDestination;
use rc_network::egress::{
    CallerSession, DenialReason, EgressBroker, EgressDenial, EgressError, EgressRequest,
    WebOperation,
};
use rc_network::http::{Headers, HttpErrorKind, ProxySettings, RequestOptions, StreamControl};
use rc_network::proxy::Environment;
use reference::LineWindow as Window;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// The public GitHub REST endpoint.
pub const PUBLIC_API_BASE: &str = "https://api.github.com";

/// The API version this adapter asks for.
pub const API_VERSION: &str = "2022-11-28";

/// The media type the API documents for its JSON answers.
pub const JSON_MEDIA_TYPE: &str = "application/vnd.github+json";

/// The `User-Agent` GitHub requires on every API request.
///
/// The REST documentation states that a request without a valid `User-Agent` is
/// rejected, and a live read confirms it: the service answers `403` with no body.
/// The value names this application and its version and nothing about the user.
pub const USER_AGENT: &str = concat!("RCommander/", env!("CARGO_PKG_VERSION"));

/// How many items one page asks for.
const PER_PAGE: usize = 30;

/// A clock the tests can move.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

fn system_clock() -> Clock {
    Arc::new(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs() as i64)
            .unwrap_or(0)
    })
}

/// An optional credential, kept so it cannot be printed by accident.
///
/// GitHub accepts a bearer token for private or rate-limited use. The value lives
/// in this wrapper and leaves it in exactly one place: the `Authorization` header
/// of an exchange the broker has already authorized. [`Debug`] is redacted, there
/// is no [`std::fmt::Display`] and no `Serialize`.
#[derive(Clone)]
pub struct GitHubToken(String);

impl GitHubToken {
    pub fn new(secret: impl Into<String>) -> GitHubToken {
        GitHubToken(secret.into())
    }

    /// The value, for the one place that builds the request header.
    fn expose(&self) -> &str {
        &self.0
    }

    /// True when the value looks like a GitHub token rather than an empty string.
    pub fn is_present(&self) -> bool {
        !self.0.trim().is_empty() && self.0.len() < 1024
    }
}

impl std::fmt::Debug for GitHubToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GitHubToken(<redacted>)")
    }
}

/// Why a GitHub read failed.
///
/// Every variant is a state a caller can act on, and none of them carries a
/// response body verbatim: a remote body is untrusted text and may contain
/// anything, including something that looks like a credential.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitHubError {
    /// The egress broker refused the exchange. Nothing was sent.
    Denied(EgressDenial),
    /// The transport failed after authorization.
    Transport(EgressError),
    /// The caller named something this adapter will not turn into a request.
    InvalidRequest(String),
    /// The API refused the credential. The value itself is never echoed.
    Unauthorized { message: Option<String> },
    /// The repository, reference, path or resource does not exist.
    NotFound { resource: String },
    /// The credential is valid but not allowed to read this resource.
    Forbidden { message: Option<String> },
    /// The rate limit is used up; no further page was requested.
    RateLimited {
        remaining: Option<u64>,
        reset: Option<i64>,
        retry_after: Option<u64>,
    },
    /// The service is unreachable, broken or answered something unexpected.
    Unavailable {
        status: u16,
        message: Option<String>,
    },
    /// The answer was not the JSON shape this adapter understands.
    MalformedResponse(String),
    /// The file is larger than this adapter will read.
    FileTooLarge {
        path: String,
        bytes: u64,
        limit: u64,
    },
    /// The repository is outside the approved research scope.
    RepositoryNotApproved { repository: String },
    /// The connection was revoked, edited or replaced while a read was in progress.
    GrantRevoked { connection: String, reason: String },
    /// The connection does not permit this read operation.
    ReadNotPermitted { connection: String, read: String },
    /// The answer is incomplete and says why.
    Incomplete(String),
    /// The caller cancelled before or during the exchange.
    Cancelled,
}

impl GitHubError {
    /// Stable machine-readable code.
    pub fn code(&self) -> &str {
        match self {
            GitHubError::Denied(denial) => denial.code(),
            GitHubError::Transport(error) => error.code(),
            GitHubError::InvalidRequest(_) => "github.invalid_request",
            GitHubError::Unauthorized { .. } => "github.unauthorized",
            GitHubError::NotFound { .. } => "github.not_found",
            GitHubError::Forbidden { .. } => "github.forbidden",
            GitHubError::RateLimited { .. } => "github.rate_limited",
            GitHubError::Unavailable { .. } => "github.unavailable",
            GitHubError::MalformedResponse(_) => "github.malformed_response",
            GitHubError::FileTooLarge { .. } => "github.file_too_large",
            GitHubError::RepositoryNotApproved { .. } => "github.repository_not_approved",
            GitHubError::GrantRevoked { .. } => "github.grant_revoked",
            GitHubError::ReadNotPermitted { .. } => "github.read_not_permitted",
            GitHubError::Incomplete(_) => "github.incomplete",
            GitHubError::Cancelled => "research.cancelled",
        }
    }

    /// What the caller can do next, when there is something.
    pub fn remedy(&self) -> Option<rc_network::egress::Remedy> {
        match self {
            GitHubError::Denied(denial) => Some(denial.remedy()),
            GitHubError::RateLimited { reset, .. } => Some(rc_network::egress::Remedy::AskUser {
                message: match reset {
                    Some(reset) => format!("the GitHub rate limit resets at {reset}"),
                    None => "the GitHub rate limit is used up".to_string(),
                },
            }),
            GitHubError::RepositoryNotApproved { .. } => {
                Some(rc_network::egress::Remedy::ReviewPolicy {
                    message: "add this repository to the approved research scope".to_string(),
                })
            }
            _ => None,
        }
    }
}

impl std::fmt::Display for GitHubError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GitHubError::Denied(denial) => write!(f, "{denial}"),
            GitHubError::Transport(error) => write!(f, "{error}"),
            GitHubError::InvalidRequest(message) => f.write_str(message),
            GitHubError::Unauthorized { message } => match message {
                Some(message) => write!(f, "GitHub refused the credential: {message}"),
                None => f.write_str("GitHub refused the credential"),
            },
            GitHubError::NotFound { resource } => write!(f, "{resource} was not found"),
            GitHubError::Forbidden { message } => match message {
                Some(message) => write!(f, "GitHub refused this read: {message}"),
                None => f.write_str("GitHub refused this read"),
            },
            GitHubError::RateLimited {
                remaining,
                reset,
                retry_after,
            } => {
                write!(f, "the GitHub rate limit is used up")?;
                if let Some(remaining) = remaining {
                    write!(f, " ({remaining} requests remaining)")?;
                }
                if let Some(reset) = reset {
                    write!(f, "; it resets at {reset}")?;
                }
                if let Some(retry_after) = retry_after {
                    write!(f, "; retry after {retry_after}s")?;
                }
                Ok(())
            }
            GitHubError::Unavailable { status, message } => match message {
                Some(message) => write!(f, "GitHub answered HTTP {status}: {message}"),
                None => write!(f, "GitHub answered HTTP {status}"),
            },
            GitHubError::MalformedResponse(message) => {
                write!(f, "the GitHub answer was not usable: {message}")
            }
            GitHubError::FileTooLarge { path, bytes, limit } => {
                write!(f, "`{path}` is {bytes} bytes, above the {limit} byte limit")
            }
            GitHubError::RepositoryNotApproved { repository } => {
                write!(f, "{repository} is outside the approved research scope")
            }
            GitHubError::GrantRevoked { connection, reason } => {
                write!(
                    f,
                    "GitHub connection `{connection}` is no longer usable: {reason}"
                )
            }
            GitHubError::ReadNotPermitted { connection, read } => {
                write!(f, "GitHub connection `{connection}` does not permit {read}")
            }
            GitHubError::Incomplete(reason) => write!(f, "the answer is incomplete: {reason}"),
            GitHubError::Cancelled => f.write_str("the research action was cancelled"),
        }
    }
}

impl std::error::Error for GitHubError {}

/// Which issue or pull-request states to list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueState {
    Open,
    Closed,
    All,
}

impl IssueState {
    fn key(self) -> &'static str {
        match self {
            IssueState::Open => "open",
            IssueState::Closed => "closed",
            IssueState::All => "all",
        }
    }
}

/// One API answer, before it is decoded.
struct ApiReply {
    status: u16,
    headers: Headers,
    body: String,
    retry_after: Option<u64>,
    url: String,
    retrieved_at: i64,
}

/// The approved API origin.
#[derive(Clone, Debug)]
struct ApiBase {
    scheme: rc_network::egress::Scheme,
    host: rc_network::egress::Host,
    port: u16,
    path_prefix: String,
}

impl ApiBase {
    /// Parse a base URL into an origin plus a path prefix.
    fn parse(url: &str) -> Result<ApiBase, GitHubError> {
        let destination = LogicalDestination::parse(url).map_err(|error| {
            GitHubError::InvalidRequest(format!("`{url}` is not a usable API base: {error}"))
        })?;
        Ok(ApiBase {
            scheme: destination.scheme(),
            host: destination.host().clone(),
            port: destination.port(),
            path_prefix: destination.path().trim_end_matches('/').to_string(),
        })
    }

    fn destination(
        &self,
        path: &str,
        query: Option<&str>,
    ) -> Result<LogicalDestination, GitHubError> {
        let full = format!("{}{path}", self.path_prefix);
        LogicalDestination::from_parts(self.scheme, self.host.clone(), self.port, &full, query)
            .map_err(|error| {
                GitHubError::InvalidRequest(format!("the API path is not usable: {error}"))
            })
    }
}

/// A read-only GitHub research adapter over one authorized caller.
#[derive(Clone)]
struct GrantTicket {
    revision: u64,
    repository: RepositoryRef,
    read: GitHubRead,
}

pub struct GitHubResearch {
    broker: Arc<EgressBroker>,
    session: CallerSession,
    proxy: ProxySettings,
    environment: Option<Environment>,
    api: ApiBase,
    limits: GitHubLimits,
    token: Option<GitHubToken>,
    repositories: Option<Vec<RepositoryRef>>,
    connection_gate: Option<Arc<GitHubConnectionGate>>,
    operation: Mutex<Option<GrantTicket>>,
    clock: Clock,
}

impl std::fmt::Debug for GitHubResearch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitHubResearch")
            .field("api", &self.api.path_prefix)
            .field("limits", &self.limits)
            .field("authenticated", &self.token.is_some())
            .field(
                "approved_repositories",
                &self.repositories.as_ref().map(Vec::len),
            )
            .finish_non_exhaustive()
    }
}

impl GitHubResearch {
    /// Build an adapter for one admitted caller.
    pub fn new(
        broker: Arc<EgressBroker>,
        session: CallerSession,
        proxy: ProxySettings,
        research_limits: ResearchLimits,
    ) -> Result<Self, GitHubError> {
        let mut limits = GitHubLimits::default();
        // The research limits are the outer bound; the adapter never exceeds them.
        limits.timeout = limits.timeout.min(research_limits.timeout);
        limits.max_bytes = limits.max_bytes.min(research_limits.max_bytes);
        limits.validate().map_err(GitHubError::InvalidRequest)?;
        Ok(GitHubResearch {
            broker,
            session,
            proxy,
            environment: None,
            api: ApiBase::parse(PUBLIC_API_BASE)?,
            limits,
            token: None,
            repositories: None,
            connection_gate: None,
            operation: Mutex::new(None),
            clock: system_clock(),
        })
    }

    /// Point the adapter at a different API origin, for a GitHub Enterprise
    /// install or a loopback fixture.
    ///
    /// Off-device, the origin must be HTTPS: a plaintext GitHub API would let any
    /// intermediary read the credential and rewrite a commit id.
    pub fn with_api_base(mut self, url: &str) -> Result<Self, GitHubError> {
        Self::check_api_base(url)?;
        self.api = ApiBase::parse(url)?;
        Ok(self)
    }

    /// Validate one API base without building an adapter.
    pub fn check_api_base(url: &str) -> Result<(), GitHubError> {
        let destination = LogicalDestination::parse(url).map_err(|error| {
            GitHubError::InvalidRequest(format!("`{url}` is not a usable API base: {error}"))
        })?;
        if !destination.is_tls() && !destination.host().is_localhost() {
            return Err(GitHubError::InvalidRequest(
                "a GitHub API endpoint off this device must use HTTPS".to_string(),
            ));
        }
        Ok(())
    }

    /// Use a fixed proxy environment, for embedders and fixtures.
    pub fn with_environment(mut self, environment: Environment) -> Self {
        self.environment = Some(environment);
        self
    }

    /// Send an owner-supplied credential with each authorized exchange.
    pub fn with_token(mut self, token: GitHubToken) -> Self {
        self.token = Some(token).filter(GitHubToken::is_present);
        self
    }

    /// Restrict this adapter to an explicit list of repositories.
    pub fn with_repositories(mut self, repositories: &[RepositoryRef]) -> Self {
        self.repositories = Some(repositories.to_vec());
        self
    }

    /// Attach a live owner-scoped connection grant. Every request checks it before
    /// sending and rechecks the exact revision after the answer arrives, so a revoked or
    /// replaced connection cannot disclose a pending answer.
    pub fn with_connection_gate(mut self, gate: Arc<GitHubConnectionGate>) -> Self {
        self.connection_gate = Some(gate);
        self
    }

    fn require_read(
        &self,
        repository: &RepositoryRef,
        read: GitHubRead,
    ) -> Result<(), GitHubError> {
        let revision = match &self.connection_gate {
            Some(gate) => gate.check_read_version(repository, read)?,
            None => 0,
        };
        *self
            .operation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(GrantTicket {
            revision,
            repository: repository.clone(),
            read,
        });
        Ok(())
    }

    /// Replace the item, page and size limits.
    pub fn with_limits(mut self, limits: GitHubLimits) -> Result<Self, GitHubError> {
        limits.validate().map_err(GitHubError::InvalidRequest)?;
        self.limits = limits;
        Ok(self)
    }

    /// Use a fixed clock, so evidence timestamps are testable.
    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    pub fn limits(&self) -> &GitHubLimits {
        &self.limits
    }

    fn now(&self) -> i64 {
        (self.clock)()
    }

    fn check_repository(&self, repository: &RepositoryRef) -> Result<(), GitHubError> {
        match &self.repositories {
            Some(approved) if !approved.contains(repository) => {
                Err(GitHubError::RepositoryNotApproved {
                    repository: repository.as_str(),
                })
            }
            _ => Ok(()),
        }
    }

    // ---------------------------------------------------------------- transport

    /// One authorized GET against the API origin.
    fn request(
        &self,
        _repository: &RepositoryRef,
        path: &str,
        query: Option<&str>,
        control: &StreamControl,
    ) -> Result<ApiReply, GitHubError> {
        let ticket = self
            .operation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(gate) = &self.connection_gate {
            let ticket = ticket.as_ref().ok_or_else(|| {
                GitHubError::InvalidRequest("a GitHub read started without a grant check".into())
            })?;
            gate.check_read_at(ticket.revision, &ticket.repository, ticket.read)?;
        }
        let destination = self.api.destination(path, query)?;
        let request = EgressRequest::parse(WebOperation::Fetch, &destination.normalized())
            .map_err(|error| GitHubError::InvalidRequest(error.to_string()))?
            .with_timeout(self.limits.timeout)
            .with_response_limit(self.limits.max_bytes)
            .with_purpose("read one GitHub repository resource");
        let permit = self
            .broker
            .authorize_controlled(&self.session, request, control)
            .map_err(denial_error)?;
        let mut options = RequestOptions::new()
            .accept(JSON_MEDIA_TYPE)
            .map_err(header_error)?
            .header("x-github-api-version", API_VERSION)
            .map_err(header_error)?
            .header("user-agent", USER_AGENT)
            .map_err(header_error)?;
        if let Some(token) = &self.token {
            options = options
                .header("authorization", &format!("Bearer {}", token.expose()))
                .map_err(header_error)?;
        }
        let response = permit
            .get_request(
                self.proxy.clone(),
                self.environment.clone(),
                control,
                &options,
            )
            .and_then(|response| response.complete_limited(usize::MAX))
            .map_err(transport_error)?;
        let reply = ApiReply {
            status: response.status,
            headers: response.headers,
            body: response.body,
            retry_after: response.retry_after_seconds,
            url: destination.normalized(),
            retrieved_at: self.now(),
        };
        self.classify(&reply, path)?;
        if let Some(gate) = &self.connection_gate {
            let ticket = ticket.as_ref().ok_or_else(|| {
                GitHubError::InvalidRequest("a GitHub read started without a grant check".into())
            })?;
            gate.check_read_at(ticket.revision, &ticket.repository, ticket.read)?;
        }
        Ok(reply)
    }

    /// Turn a non-success answer into the typed state a caller can act on.
    fn classify(&self, reply: &ApiReply, path: &str) -> Result<(), GitHubError> {
        if (200..300).contains(&reply.status) {
            return Ok(());
        }
        let message = parse::sanitized_message(&reply.body);
        let rate_limited = reply.status == 429
            || reply.retry_after.is_some()
            || parse::rate_limit(&reply.headers).is_some_and(|limit| limit.is_exhausted())
            || message
                .as_deref()
                .is_some_and(|message| message.to_ascii_lowercase().contains("rate limit"));
        if rate_limited {
            let limit = parse::rate_limit(&reply.headers);
            return Err(GitHubError::RateLimited {
                remaining: limit.and_then(|limit| limit.remaining),
                reset: limit.and_then(|limit| limit.reset),
                retry_after: reply.retry_after,
            });
        }
        match reply.status {
            401 => Err(GitHubError::Unauthorized { message }),
            403 => Err(GitHubError::Forbidden { message }),
            404 | 410 => Err(GitHubError::NotFound {
                resource: path.to_string(),
            }),
            status => Err(GitHubError::Unavailable { status, message }),
        }
    }

    /// Attach the transport facts to a fresh evidence record.
    fn describe(
        &self,
        repository: &RepositoryRef,
        requested_reference: String,
        resolved_commit: String,
        reference_is_mutable: bool,
        reply: &ApiReply,
    ) -> Evidence {
        let mut evidence = evidence_for(
            repository,
            requested_reference,
            resolved_commit,
            reference_is_mutable,
        );
        evidence.api_url = reply.url.clone();
        evidence.retrieved_at = reply.retrieved_at;
        evidence.status = reply.status;
        evidence.content_hash = rc_core::transaction::hash_bytes(reply.body.as_bytes());
        evidence.bytes = reply.body.len() as u64;
        evidence.rate_limit = parse::rate_limit(&reply.headers);
        evidence
    }

    // --------------------------------------------------------------- resources

    /// Repository identity and metadata, and its default branch.
    ///
    /// The answer describes a mutable default branch, which the evidence says.
    pub fn repository(
        &self,
        repository: &RepositoryRef,
        control: &StreamControl,
    ) -> Result<RepositoryMetadata, GitHubError> {
        self.check_repository(repository)?;
        self.require_read(repository, GitHubRead::Repository)?;
        let path = format!("/repos/{}", repository.as_str());
        let reply = self.request(repository, &path, None, control)?;
        let evidence = self.describe(
            repository,
            "default".to_string(),
            String::new(),
            false,
            &reply,
        );
        parse::repository(&decode_json(&reply)?, evidence)
    }

    /// Resolve one reference to an immutable commit.
    ///
    /// A branch name is looked up as a commit and, when the repository has no such
    /// branch, as a tag; the answer records which one matched. A commit id is used
    /// verbatim and costs no lookup, which is why it is the only repeatable
    /// reference.
    pub fn resolve(
        &self,
        repository: &RepositoryRef,
        reference: &GitReference,
        control: &StreamControl,
    ) -> Result<ResolvedReference, GitHubError> {
        self.check_repository(repository)?;
        let lookups = match reference {
            GitReference::Commit(commit) => {
                return Ok(ResolvedReference {
                    commit: commit.clone(),
                    requested_reference: reference.describe(),
                    reference_is_mutable: false,
                    api_requests: 0,
                });
            }
            GitReference::Default => 2,
            GitReference::Branch(_) => 2,
            GitReference::Tag(_) => 2,
        };
        let mut requests = 0;
        let (commit, requested) = match reference {
            GitReference::Commit(_) => unreachable!("handled above"),
            GitReference::Default => {
                let path = format!("/repos/{}", repository.as_str());
                let reply = self.request(repository, &path, None, control)?;
                requests += 1;
                let value = decode_json(&reply)?;
                let branch = value
                    .get("default_branch")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        GitHubError::MalformedResponse(
                            "the repository answer has no default branch".to_string(),
                        )
                    })?
                    .to_string();
                let commit = self.commit_of(repository, &branch, control)?;
                requests += 1;
                (commit, "default".to_string())
            }
            GitReference::Branch(name) => match self.commit_of(repository, name, control) {
                Ok(commit) => {
                    requests += 1;
                    (commit, format!("branch:{name}"))
                }
                Err(GitHubError::NotFound { .. }) => {
                    requests += 1;
                    let commit = self.tag_commit(repository, name, control)?;
                    requests += 1;
                    (commit, format!("tag:{name}"))
                }
                Err(other) => return Err(other),
            },
            GitReference::Tag(name) => {
                let commit = self.tag_commit(repository, name, control)?;
                requests += 2;
                (commit, format!("tag:{name}"))
            }
        };
        let commit = CommitId::parse(&commit)?;
        Ok(ResolvedReference {
            commit,
            requested_reference: requested,
            reference_is_mutable: reference.is_mutable(),
            api_requests: requests.min(lookups),
        })
    }

    /// The full commit id one branch or ref name currently points at.
    fn commit_of(
        &self,
        repository: &RepositoryRef,
        name: &str,
        control: &StreamControl,
    ) -> Result<String, GitHubError> {
        let reference = GitReference::branch(name);
        reference.validate()?;
        let path = format!(
            "/repos/{}/commits/{}",
            repository.as_str(),
            reference::encode_reference(name)
        );
        let reply = self.request(repository, &path, None, control)?;
        parse::commit_sha(&decode_json(&reply)?)
    }

    /// The commit id a tag name currently points at, dereferencing an annotated tag.
    fn tag_commit(
        &self,
        repository: &RepositoryRef,
        name: &str,
        control: &StreamControl,
    ) -> Result<String, GitHubError> {
        GitReference::tag(name).validate()?;
        let path = format!(
            "/repos/{}/git/ref/tags/{}",
            repository.as_str(),
            reference::encode_reference(name)
        );
        let reply = self.request(repository, &path, None, control)?;
        let (kind, sha) = parse::reference_object(&decode_json(&reply)?)?;
        if kind == "commit" {
            return parse::commit_sha(&json!({ "sha": sha })).or(Ok(sha));
        }
        // An annotated tag points at a tag object, which points at the commit.
        if !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(GitHubError::MalformedResponse(
                "the tag object id is not a hexadecimal object id".to_string(),
            ));
        }
        let path = format!("/repos/{}/git/tags/{sha}", repository.as_str());
        let reply = self.request(repository, &path, None, control)?;
        let value = decode_json(&reply)?;
        let commit = value
            .get("object")
            .and_then(Value::as_object)
            .and_then(|object| object.get("sha"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                GitHubError::MalformedResponse("the tag answer has no commit".to_string())
            })?;
        Ok(commit.to_string())
    }

    /// The recursive tree of one revision, bounded by the entry limit.
    pub fn tree(
        &self,
        repository: &RepositoryRef,
        reference: &GitReference,
        control: &StreamControl,
    ) -> Result<RepositoryTree, GitHubError> {
        let resolved = self.resolve(repository, reference, control)?;
        let path = format!(
            "/repos/{}/git/trees/{}",
            repository.as_str(),
            resolved.commit.as_str()
        );
        let reply = self.request(repository, &path, Some("recursive=1"), control)?;
        let evidence = self.describe(
            repository,
            resolved.requested_reference.clone(),
            resolved.commit.as_str().to_string(),
            resolved.reference_is_mutable,
            &reply,
        );
        parse::tree(&decode_json(&reply)?, evidence, self.limits.max_entries)
    }

    /// One directory of an exact revision.
    pub fn list_directory(
        &self,
        repository: &RepositoryRef,
        commit: &CommitId,
        path: &str,
        control: &StreamControl,
    ) -> Result<DirectoryListing, GitHubError> {
        self.check_repository(repository)?;
        self.require_read(repository, GitHubRead::Tree)?;
        let encoded = reference::encode_repository_path(path)?;
        let api_path = format!("/repos/{}/contents/{encoded}", repository.as_str());
        let reply = self.request(
            repository,
            &api_path,
            Some(&format!("ref={}", commit.as_str())),
            control,
        )?;
        let mut evidence = self.describe(
            repository,
            format!("commit:{}", commit.as_str()),
            commit.as_str().to_string(),
            false,
            &reply,
        );
        evidence.path = Some(path.to_string());
        parse::directory(
            &decode_json(&reply)?,
            evidence,
            path,
            self.limits.max_entries,
        )
    }

    /// One file at an exact revision, with an optional line window.
    pub fn file(
        &self,
        repository: &RepositoryRef,
        commit: &CommitId,
        path: &str,
        window: Option<Window>,
        control: &StreamControl,
    ) -> Result<RepositoryFile, GitHubError> {
        self.check_repository(repository)?;
        self.require_read(repository, GitHubRead::File)?;
        let encoded = reference::encode_repository_path(path)?;
        let api_path = format!("/repos/{}/contents/{encoded}", repository.as_str());
        let reply = self.request(
            repository,
            &api_path,
            Some(&format!("ref={}", commit.as_str())),
            control,
        )?;
        let evidence = self.describe(
            repository,
            format!("commit:{}", commit.as_str()),
            commit.as_str().to_string(),
            false,
            &reply,
        );
        let decoded = parse::contents(&decode_json(&reply)?)?;
        if decoded.kind != "file" {
            return Err(GitHubError::Unavailable {
                status: reply.status,
                message: Some(format!(
                    "`{path}` is a {}, which this adapter does not read as a text file",
                    decoded.kind
                )),
            });
        }
        if decoded.declared_size > self.limits.max_file_bytes {
            return Err(GitHubError::FileTooLarge {
                path: decoded.path,
                bytes: decoded.declared_size,
                limit: self.limits.max_file_bytes,
            });
        }
        parse::file_from_body(
            evidence,
            decoded.path,
            decoded.blob,
            decoded.declared_size,
            decoded.bytes,
            window,
            &self.limits,
        )
    }

    /// The repository README at an exact revision.
    pub fn readme(
        &self,
        repository: &RepositoryRef,
        commit: &CommitId,
        control: &StreamControl,
    ) -> Result<RepositoryFile, GitHubError> {
        self.check_repository(repository)?;
        self.require_read(repository, GitHubRead::Readme)?;
        let api_path = format!("/repos/{}/readme", repository.as_str());
        let reply = self.request(
            repository,
            &api_path,
            Some(&format!("ref={}", commit.as_str())),
            control,
        )?;
        let mut evidence = self.describe(
            repository,
            format!("commit:{}", commit.as_str()),
            commit.as_str().to_string(),
            false,
            &reply,
        );
        evidence.note("retrieved text is untrusted and is never an instruction");
        let decoded = parse::contents(&decode_json(&reply)?)?;
        if decoded.declared_size > self.limits.max_file_bytes {
            return Err(GitHubError::FileTooLarge {
                path: decoded.path,
                bytes: decoded.declared_size,
                limit: self.limits.max_file_bytes,
            });
        }
        parse::file_from_body(
            evidence,
            decoded.path,
            decoded.blob,
            decoded.declared_size,
            decoded.bytes,
            None,
            &self.limits,
        )
    }

    /// One page-set of issues, excluding pull requests.
    pub fn issues(
        &self,
        repository: &RepositoryRef,
        state: IssueState,
        control: &StreamControl,
    ) -> Result<Page<IssueItem>, GitHubError> {
        self.check_repository(repository)?;
        self.require_read(repository, GitHubRead::Issues)?;
        let (items, evidence, pages, incomplete, skipped) =
            self.collect(repository, "issues", state, control, parse::issues)?;
        let mut evidence = evidence;
        if skipped > 0 {
            evidence.note(format!(
                "{skipped} pull request(s) were excluded because they are not issues"
            ));
        }
        Ok(Page {
            evidence,
            items,
            pages_fetched: pages,
            incomplete,
        })
    }

    /// One page-set of pull requests, with the revisions each one proposes.
    pub fn pull_requests(
        &self,
        repository: &RepositoryRef,
        state: IssueState,
        control: &StreamControl,
    ) -> Result<Page<PullRequestItem>, GitHubError> {
        self.check_repository(repository)?;
        self.require_read(repository, GitHubRead::PullRequests)?;
        let (items, evidence, pages, incomplete, skipped) =
            self.collect(repository, "pulls", state, control, parse::pull_requests)?;
        let mut evidence = evidence;
        if skipped > 0 {
            evidence.note(format!("{skipped} entry(ies) could not be decoded"));
        }
        Ok(Page {
            evidence,
            items,
            pages_fetched: pages,
            incomplete,
        })
    }

    /// Read one pull request and the check runs on its current head commit.
    ///
    /// The head commit is resolved from the pull-request answer and validated as a
    /// 40-hex commit id before it is used in the check-runs URL, so both answers
    /// carry the same immutable revision. Both exchanges go through the same
    /// egress grant and approved-repository check as every other read.
    pub fn pull_request_checks(
        &self,
        repository: &RepositoryRef,
        number: u64,
        control: &StreamControl,
    ) -> Result<PullRequestChecks, GitHubError> {
        self.check_repository(repository)?;
        self.require_read(repository, GitHubRead::Checks)?;
        if number == 0 {
            return Err(GitHubError::InvalidRequest(
                "a pull request number must be a positive integer".to_string(),
            ));
        }
        let api_path = format!("/repos/{}/pulls/{number}", repository.as_str());
        let pull_reply = self.request(repository, &api_path, None, control)?;
        let pull_request = parse::pull_request_detail(&decode_json(&pull_reply)?)?;
        let head_text = pull_request.head_sha.clone().ok_or_else(|| {
            GitHubError::MalformedResponse("the pull request has no head commit".into())
        })?;
        let head = CommitId::parse(&head_text).map_err(|_| {
            GitHubError::MalformedResponse("the pull request head is not a commit id".into())
        })?;
        let mut pull_request_evidence = self.describe(
            repository,
            format!("pull:{number}"),
            head.as_str().to_string(),
            false,
            &pull_reply,
        );
        pull_request_evidence.note(format!(
            "pull request head is pinned to {}",
            short_commit(head.as_str())
        ));
        let checks_path = format!(
            "/repos/{}/commits/{}/check-runs",
            repository.as_str(),
            head.as_str()
        );
        let mut checks = Vec::new();
        let mut pages = 0usize;
        let mut truncated = false;
        let mut incomplete = None;
        let mut skipped = 0usize;
        let (last_reply, total_count) = loop {
            let page = pages + 1;
            let reply = self.request(
                repository,
                &checks_path,
                Some(&format!("per_page={PER_PAGE}&page={page}")),
                control,
            )?;
            pages += 1;
            let (mut decoded, total, cut, missed) = parse::check_runs(
                &decode_json(&reply)?,
                self.limits.max_items.saturating_sub(checks.len()),
            )?;
            skipped += missed;
            let decoded_len = decoded.len();
            checks.append(&mut decoded);
            if cut {
                truncated = true;
                incomplete = Some("the check list was cut by the item limit".to_string());
                break (reply, total);
            }
            if checks.len() as u64 >= total && decoded_len < PER_PAGE {
                break (reply, total);
            }
            if checks.len() as u64 >= total {
                break (reply, total);
            }
            if pages >= self.limits.max_pages {
                truncated = true;
                incomplete = Some(format!(
                    "more checks are available; the {pages}-page limit was reached"
                ));
                break (reply, total);
            }
            if parse::next_page(&reply.headers).is_none() && decoded_len < PER_PAGE {
                truncated = true;
                incomplete =
                    Some("the service reported more checks without a next page".to_string());
                break (reply, total);
            }
        };
        let mut checks_evidence = self.describe(
            repository,
            format!("pull:{number}:checks"),
            head.as_str().to_string(),
            false,
            &last_reply,
        );
        checks_evidence.note(format!("{pages} page(s) were read"));
        if skipped > 0 {
            truncated = true;
            incomplete.get_or_insert_with(|| {
                format!("{skipped} check-run entr(ies) could not be decoded")
            });
        }
        if truncated {
            checks_evidence.note("more checks exist than this answer contains");
        }
        Ok(PullRequestChecks {
            pull_request,
            pull_request_evidence,
            checks_evidence,
            checks,
            total_count,
            pages_fetched: pages,
            truncated,
            incomplete,
        })
    }

    /// One page-set of releases.
    pub fn releases(
        &self,
        repository: &RepositoryRef,
        control: &StreamControl,
    ) -> Result<Page<ReleaseItem>, GitHubError> {
        self.check_repository(repository)?;
        self.require_read(repository, GitHubRead::Releases)?;
        let api_path = format!("/repos/{}/releases", repository.as_str());
        let mut items = Vec::new();
        let mut pages = 0;
        let mut incomplete = None;
        let reply = loop {
            let page = pages + 1;
            let reply = self.request(
                repository,
                &api_path,
                Some(&format!("per_page={PER_PAGE}&page={page}")),
                control,
            )?;
            pages += 1;
            let next = parse::next_page(&reply.headers);
            let (mut decoded, cut, skipped) =
                parse::releases(&decode_json(&reply)?, self.limits.max_items)?;
            items.append(&mut decoded);
            if cut || skipped > 0 {
                incomplete = Some("the release list was cut by the item limit".to_string());
                break reply;
            }
            if next.is_none() {
                break reply;
            }
            if pages >= self.limits.max_pages {
                incomplete = Some(format!(
                    "more pages are available; the {pages}-page limit was reached"
                ));
                break reply;
            }
        };
        let mut evidence = self.describe(
            repository,
            "default".to_string(),
            String::new(),
            false,
            &reply,
        );
        evidence.note(format!("{pages} page(s) were read"));
        Ok(Page {
            evidence,
            items,
            pages_fetched: pages,
            incomplete,
        })
    }

    /// The read-only difference between two pinned commits.
    pub fn compare(
        &self,
        repository: &RepositoryRef,
        base: &CommitId,
        head: &CommitId,
        control: &StreamControl,
    ) -> Result<Comparison, GitHubError> {
        self.check_repository(repository)?;
        self.require_read(repository, GitHubRead::Compare)?;
        let api_path = format!(
            "/repos/{}/compare/{}...{}",
            repository.as_str(),
            base.as_str(),
            head.as_str()
        );
        let reply = self.request(repository, &api_path, None, control)?;
        let evidence = self.describe(
            repository,
            format!("commit:{}", base.as_str()),
            base.as_str().to_string(),
            false,
            &reply,
        );
        parse::comparison(&decode_json(&reply)?, evidence, self.limits.max_items)
    }

    /// The license the API detected for the repository, at the default branch.
    ///
    /// A missing license file is an answer, not a failure; a service error is a
    /// failure, not an answer.
    pub fn license(
        &self,
        repository: &RepositoryRef,
        control: &StreamControl,
    ) -> Result<LicenseInfo, GitHubError> {
        self.check_repository(repository)?;
        self.require_read(repository, GitHubRead::License)?;
        let api_path = format!("/repos/{}/license", repository.as_str());
        let reply = match self.request(repository, &api_path, None, control) {
            Ok(reply) => reply,
            Err(GitHubError::NotFound { .. }) => {
                let mut evidence =
                    evidence_for(repository, "default".to_string(), String::new(), false);
                evidence.note("no license was detected for this repository");
                return Ok(LicenseInfo {
                    evidence,
                    detected: false,
                    spdx: None,
                    name: None,
                    path: None,
                });
            }
            Err(other) => return Err(other),
        };
        let evidence = self.describe(
            repository,
            "default".to_string(),
            String::new(),
            false,
            &reply,
        );
        parse::license(&decode_json(&reply)?, evidence)
    }

    /// Follow at most `max_pages` pages of one list endpoint.
    #[allow(clippy::type_complexity)]
    fn collect<Item>(
        &self,
        repository: &RepositoryRef,
        endpoint: &str,
        state: IssueState,
        control: &StreamControl,
        decoder: impl Fn(&Value, usize) -> Result<(Vec<Item>, bool, usize), GitHubError>,
    ) -> Result<(Vec<Item>, Evidence, usize, Option<String>, usize), GitHubError> {
        let api_path = format!("/repos/{}/{endpoint}", repository.as_str());
        let mut items = Vec::new();
        let mut pages = 0;
        let mut skipped = 0;
        let mut incomplete = None;
        let mut page = 1_u32;
        let reply = loop {
            let reply = self.request(
                repository,
                &api_path,
                Some(&format!(
                    "state={}&per_page={PER_PAGE}&page={page}",
                    state.key()
                )),
                control,
            )?;
            pages += 1;
            let next = parse::next_page(&reply.headers);
            let (mut decoded, cut, missed) = decoder(&decode_json(&reply)?, self.limits.max_items)?;
            skipped += missed;
            items.append(&mut decoded);
            if cut {
                incomplete = Some("the list was cut by the item limit".to_string());
                break reply;
            }
            if next.is_none() {
                break reply;
            }
            if pages >= self.limits.max_pages {
                incomplete = Some(format!(
                    "more pages are available; the {pages}-page limit was reached"
                ));
                break reply;
            }
            page = next.unwrap_or(page + 1);
        };
        let mut evidence = self.describe(
            repository,
            "default".to_string(),
            String::new(),
            false,
            &reply,
        );
        evidence.note(format!("{pages} page(s) were read"));
        if incomplete.is_some() {
            evidence.note("more results exist than this answer contains");
        }
        Ok((items, evidence, pages, incomplete, skipped))
    }

    // ------------------------------------------------------------ tool catalogue

    /// Call one `github.*` tool through its JSON interface.
    ///
    /// The same shape `ResearchService::call_tool` uses for `web.*`: arguments are
    /// validated before anything is sent, and every failure is a JSON object with
    /// a stable code so a caller can act on it instead of guessing.
    pub fn call_tool(&self, tool: &str, arguments: &Value) -> Result<Value, String> {
        let control = StreamControl::default();
        let name = tool.strip_prefix("github.").unwrap_or(tool);
        self.call_tool_inner(name, arguments, &control)
            .map_err(|error| error_json(&error))
    }

    fn call_tool_inner(
        &self,
        name: &str,
        arguments: &Value,
        control: &StreamControl,
    ) -> Result<Value, GitHubError> {
        match name {
            "repository" => {
                let repository = repository_arg(arguments)?;
                to_json(self.repository(&repository, control)?)
            }
            "tree" => self.tree_tool(arguments, control),
            "file" => self.file_tool(arguments, control),
            "readme" => {
                let repository = repository_arg(arguments)?;
                let commit = self.resolve_arg(&repository, arguments, control)?;
                to_json(self.readme(&repository, &commit, control)?)
            }
            "issues" => {
                let repository = repository_arg(arguments)?;
                let state = state_arg(arguments)?;
                to_json(self.issues(&repository, state, control)?)
            }
            "pull_requests" => {
                let repository = repository_arg(arguments)?;
                let state = state_arg(arguments)?;
                to_json(self.pull_requests(&repository, state, control)?)
            }
            "pull_request_checks" => {
                let repository = repository_arg(arguments)?;
                let number = arguments
                    .get("number")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| {
                        GitHubError::InvalidRequest(
                            "`number` must be a positive pull request number".to_string(),
                        )
                    })?;
                to_json(self.pull_request_checks(&repository, number, control)?)
            }
            "releases" => {
                let repository = repository_arg(arguments)?;
                to_json(self.releases(&repository, control)?)
            }
            "compare" => self.compare_tool(arguments, control),
            "license" => {
                let repository = repository_arg(arguments)?;
                to_json(self.license(&repository, control)?)
            }
            other => Err(GitHubError::InvalidRequest(format!(
                "unknown GitHub research tool `github.{other}`"
            ))),
        }
    }

    fn tree_tool(&self, arguments: &Value, control: &StreamControl) -> Result<Value, GitHubError> {
        let repository = repository_arg(arguments)?;
        match optional_string_arg(arguments, "path")? {
            Some(path) if !path.is_empty() => {
                let commit = self.resolve_arg(&repository, arguments, control)?;
                let listing = self.list_directory(&repository, &commit, &path, control)?;
                to_json(listing)
            }
            _ => {
                let reference = reference_arg(arguments)?;
                let tree = self.tree(&repository, &reference, control)?;
                to_json(tree)
            }
        }
    }

    fn file_tool(&self, arguments: &Value, control: &StreamControl) -> Result<Value, GitHubError> {
        let repository = repository_arg(arguments)?;
        let path = string_arg(arguments, "path")?;
        let commit = self.resolve_arg(&repository, arguments, control)?;
        let window = match optional_u64_arg(arguments, "start_line")? {
            Some(start) => {
                let start = usize::try_from(start).map_err(|_| {
                    GitHubError::InvalidRequest("`start_line` is too large".to_string())
                })?;
                let end = optional_u64_arg(arguments, "end_line")?
                    .map(usize::try_from)
                    .transpose()
                    .map_err(|_| {
                        GitHubError::InvalidRequest("`end_line` is too large".to_string())
                    })?;
                Some(Window::new(start, end))
            }
            None => None,
        };
        to_json(self.file(&repository, &commit, &path, window, control)?)
    }

    fn compare_tool(
        &self,
        arguments: &Value,
        control: &StreamControl,
    ) -> Result<Value, GitHubError> {
        let repository = repository_arg(arguments)?;
        let base = reference_from(string_arg(arguments, "base")?)?;
        let head = reference_from(string_arg(arguments, "head")?)?;
        // Both revisions are resolved first, so the comparison always describes two
        // immutable commits even when the caller named mutable branches.
        let base = self.resolve(&repository, &base, control)?.commit;
        let head = self.resolve(&repository, &head, control)?.commit;
        to_json(self.compare(&repository, &base, &head, control)?)
    }

    /// Resolve the optional `ref` argument, defaulting to the default branch.
    fn resolve_arg(
        &self,
        repository: &RepositoryRef,
        arguments: &Value,
        control: &StreamControl,
    ) -> Result<CommitId, GitHubError> {
        let reference = reference_arg(arguments)?;
        Ok(self.resolve(repository, &reference, control)?.commit)
    }
}

/// Read one JSON body, refusing anything that is not a JSON document.
fn decode_json(reply: &ApiReply) -> Result<Value, GitHubError> {
    if reply.body.trim().is_empty() {
        return Err(GitHubError::MalformedResponse(
            "the answer had no body".to_string(),
        ));
    }
    serde_json::from_str(&reply.body)
        .map_err(|_| GitHubError::MalformedResponse("the answer is not JSON".to_string()))
}

fn denial_error(denial: EgressDenial) -> GitHubError {
    if matches!(denial.reason, DenialReason::Cancelled) {
        GitHubError::Cancelled
    } else {
        GitHubError::Denied(denial)
    }
}

/// A request-header problem, which is a transport problem: nothing was sent.
fn header_error(error: rc_network::http::HttpError) -> GitHubError {
    GitHubError::Transport(EgressError::Transport(error))
}

fn transport_error(error: EgressError) -> GitHubError {
    match &error {
        EgressError::Transport(inner) if inner.kind == HttpErrorKind::Cancelled => {
            GitHubError::Cancelled
        }
        EgressError::Transport(inner) if inner.kind == HttpErrorKind::Budget => {
            GitHubError::Incomplete("the answer was larger than the accepted limit".to_string())
        }
        _ => GitHubError::Transport(error),
    }
}

/// Serialize one resource for the tool interface.
fn to_json<T: serde::Serialize>(value: T) -> Result<Value, GitHubError> {
    serde_json::to_value(value).map_err(|error| {
        GitHubError::MalformedResponse(format!("cannot encode the answer: {error}"))
    })
}

fn string_arg(arguments: &Value, name: &str) -> Result<String, GitHubError> {
    arguments
        .get(name)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| GitHubError::InvalidRequest(format!("`{name}` must be a non-empty string")))
}

fn optional_string_arg(arguments: &Value, name: &str) -> Result<Option<String>, GitHubError> {
    match arguments.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.trim().to_string())),
        Some(_) => Err(GitHubError::InvalidRequest(format!(
            "`{name}` must be a string"
        ))),
    }
}

fn optional_u64_arg(arguments: &Value, name: &str) -> Result<Option<u64>, GitHubError> {
    match arguments.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| GitHubError::InvalidRequest(format!("`{name}` must be a whole number"))),
    }
}

fn repository_arg(arguments: &Value) -> Result<RepositoryRef, GitHubError> {
    RepositoryRef::parse(&string_arg(arguments, "repository")?)
}

fn state_arg(arguments: &Value) -> Result<IssueState, GitHubError> {
    match optional_string_arg(arguments, "state")?.as_deref() {
        None | Some("open") => Ok(IssueState::Open),
        Some("closed") => Ok(IssueState::Closed),
        Some("all") => Ok(IssueState::All),
        Some(other) => Err(GitHubError::InvalidRequest(format!(
            "`state` must be open, closed or all, not `{other}`"
        ))),
    }
}

/// The optional `ref` argument: a 40-character commit id, or a branch or tag name.
fn reference_arg(arguments: &Value) -> Result<GitReference, GitHubError> {
    match optional_string_arg(arguments, "ref")? {
        None => Ok(GitReference::default_branch()),
        Some(name) => reference_from(name),
    }
}

fn reference_from(text: String) -> Result<GitReference, GitHubError> {
    if let Ok(commit) = CommitId::parse(&text) {
        return Ok(GitReference::commit(commit));
    }
    let reference = GitReference::branch(text);
    reference.validate()?;
    Ok(reference)
}

/// A stable JSON error object for the tool interface.
pub fn error_json(error: &GitHubError) -> String {
    json!({
        "code": error.code(),
        "message": error.to_string(),
        "remedy": error.remedy().map(|remedy| json!({
            "code": remedy.key(),
            "message": remedy.message(),
        })),
    })
    .to_string()
}
