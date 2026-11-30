//! Headless research contracts: what a search, a source and a retrieval record are.
//!
//! These types are the shared vocabulary of the research workbench (Phase 37). A
//! search adapter produces [`SearchResponse`], a fetch produces a
//! [`FetchedDocument`], and both carry a [`SourceReference`] that is precise
//! enough to reproduce the observation later: the exact URL, when it was read,
//! which revision was seen and a content hash.
//!
//! Two distinctions are built into the types rather than left to convention:
//!
//! * **A snippet is not source content.** [`SearchResult::snippet_is_retrieved`] is
//!   always false: it is the search engine's own text, not something this
//!   application fetched. Only a [`FetchedDocument`] carries retrieved content.
//! * **An excerpt is bounded and says so.** [`DocumentExcerpt::truncated`] records
//!   that the text was cut, so a reader never mistakes a partial quote for the
//!   whole document.

use rc_network::{egress::LogicalDestination, http::Response};
use serde::Serialize;
use std::fmt;
use std::time::Duration;

/// How much work one research action may do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResearchLimits {
    /// Absolute deadline for one network exchange.
    pub timeout: Duration,
    /// Largest response body accepted.
    pub max_bytes: u64,
    /// Most links one discovery call returns.
    pub max_links: usize,
    /// Most characters one excerpt returns.
    pub excerpt_chars: usize,
    /// Most characters of extracted document text kept.
    pub max_text_chars: usize,
    /// Most search results one query returns.
    pub max_results: usize,
}

impl Default for ResearchLimits {
    fn default() -> Self {
        ResearchLimits {
            timeout: Duration::from_secs(20),
            max_bytes: 4 * 1024 * 1024,
            max_links: 200,
            excerpt_chars: 4000,
            max_text_chars: 400_000,
            max_results: 20,
        }
    }
}

impl ResearchLimits {
    /// Reject limits that could turn one call into unbounded work.
    pub fn validate(&self) -> Result<(), ResearchError> {
        if self.timeout.is_zero() || self.timeout > Duration::from_secs(120) {
            return Err(ResearchError::InvalidLimits);
        }
        if self.max_bytes == 0 || self.max_bytes > 32 * 1024 * 1024 {
            return Err(ResearchError::InvalidLimits);
        }
        if self.excerpt_chars == 0 || self.max_text_chars == 0 {
            return Err(ResearchError::InvalidLimits);
        }
        if self.max_links == 0 || self.max_results == 0 {
            return Err(ResearchError::InvalidLimits);
        }
        Ok(())
    }
}

/// The content kind a retrieved document was interpreted as.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum DocumentFormat {
    PlainText,
    Markdown,
    Html,
}

impl DocumentFormat {
    /// Pick a format from a `Content-Type` header, falling back to the URL path.
    pub fn detect(content_type: Option<&str>, url: &str) -> DocumentFormat {
        let content_type = content_type.unwrap_or_default().to_ascii_lowercase();
        if content_type.contains("text/html") || content_type.contains("application/xhtml") {
            return DocumentFormat::Html;
        }
        if content_type.contains("text/markdown") {
            return DocumentFormat::Markdown;
        }
        if content_type.contains("text/plain") {
            return DocumentFormat::PlainText;
        }
        let path = url
            .split(['?', '#'])
            .next()
            .unwrap_or(url)
            .to_ascii_lowercase();
        if path.ends_with(".html") || path.ends_with(".htm") || path.ends_with('/') {
            DocumentFormat::Html
        } else if path.ends_with(".md") || path.ends_with(".markdown") {
            DocumentFormat::Markdown
        } else {
            DocumentFormat::PlainText
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            DocumentFormat::PlainText => "text",
            DocumentFormat::Markdown => "markdown",
            DocumentFormat::Html => "html",
        }
    }
}

/// Where a piece of content stands with respect to the cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum CacheState {
    /// Retrieved now, for this call.
    Retrieved { retrieved_at: i64 },
    /// Served from the cache and still within its freshness window.
    Fresh { retrieved_at: i64, age_seconds: i64 },
    /// Served from the cache although its freshness window has passed.
    Stale { retrieved_at: i64, age_seconds: i64 },
}

impl CacheState {
    pub fn key(&self) -> &'static str {
        match self {
            CacheState::Retrieved { .. } => "cache.retrieved",
            CacheState::Fresh { .. } => "cache.fresh",
            CacheState::Stale { .. } => "cache.stale",
        }
    }

    /// True when the content was not fetched for this call.
    pub fn is_cached(&self) -> bool {
        !matches!(self, CacheState::Retrieved { .. })
    }

    pub fn retrieved_at(&self) -> i64 {
        match self {
            CacheState::Retrieved { retrieved_at }
            | CacheState::Fresh { retrieved_at, .. }
            | CacheState::Stale { retrieved_at, .. } => *retrieved_at,
        }
    }
}

/// A heading or named region inside a document, so a citation can point at it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Anchor {
    /// The fragment identifier, when the document provides one.
    pub id: String,
    /// The heading text.
    pub text: String,
}

/// Everything needed to reproduce and qualify one observation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SourceReference {
    /// The URL the caller asked for.
    pub requested_url: String,
    /// The URL the content actually came from. Identical to the request while
    /// redirects are refused, and recorded separately so an adapter that ever
    /// follows one cannot hide it.
    pub final_url: String,
    /// Document title, when the source provides one.
    pub title: Option<String>,
    /// Unix seconds at which the content was retrieved.
    pub retrieved_at: i64,
    /// Publication date the source itself states, when available.
    pub published: Option<String>,
    /// Revision the server reported (`ETag`, `Last-Modified`), when available.
    pub revision: Option<String>,
    /// SHA-256 of the body exactly as received, as lowercase hex.
    pub content_hash: String,
    /// HTTP status of the retrieval.
    pub status: u16,
    /// `Content-Type` as reported by the server.
    pub content_type: Option<String>,
    /// Body size in bytes.
    pub bytes: u64,
    /// Where the content came from: the network now, or the cache.
    pub cache: CacheState,
    /// The grant that authorized the retrieval.
    pub grant: String,
    /// Anchors found in the document.
    pub anchors: Vec<Anchor>,
    /// License the document declares, when it declares one.
    pub license: Option<String>,
    /// Honest limits of this observation ("the body was cut at 4 MiB", …).
    pub limitations: Vec<String>,
}

impl SourceReference {
    /// The citation text a person can check.
    pub fn citation(&self) -> String {
        let title = self.title.as_deref().unwrap_or("(untitled)");
        match &self.published {
            Some(published) => format!("{title} — {published} — {}", self.final_url),
            None => format!("{title} — {}", self.final_url),
        }
    }
}

impl fmt::Display for SourceReference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.citation())
    }
}

/// One retrieved document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FetchedDocument {
    /// Reproduction record.
    pub source: SourceReference,
    /// How the body was interpreted.
    pub format: DocumentFormat,
    /// Extracted text, bounded by the limits that produced it.
    pub text: String,
    /// Size of the body before extraction, so a truncated document is visible.
    pub body_bytes: u64,
}

impl FetchedDocument {
    /// Anchors in document order.
    pub fn anchors(&self) -> &[Anchor] {
        &self.source.anchors
    }
}

/// A bounded piece of a document, for display or for a model's context.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DocumentExcerpt {
    /// The document the excerpt came from.
    pub source: SourceReference,
    /// The excerpt text.
    pub text: String,
    /// True when the excerpt is shorter than the document.
    pub truncated: bool,
    /// Anchors that the excerpt covers.
    pub anchors: Vec<String>,
}

/// One link discovered in a document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Link {
    /// Absolute URL, resolved against the document's own URL.
    pub url: String,
    /// Link text, if it had any.
    pub label: String,
    /// The `rel` attribute, when present.
    pub rel: Option<String>,
    /// True when the link stays on the same host as the document.
    pub same_origin: bool,
}

/// One search request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchRequest {
    pub query: String,
    /// Most results to return.
    pub limit: usize,
    /// Page of results, when the provider supports paging.
    pub page: Option<u32>,
}

impl SearchRequest {
    pub fn new(query: impl Into<String>, limit: usize) -> SearchRequest {
        SearchRequest {
            query: query.into(),
            limit,
            page: None,
        }
    }

    /// A query must be a bounded, non-empty string without control characters.
    pub fn validate(&self) -> Result<(), ResearchError> {
        let length = self.query.chars().count();
        if length == 0 || length > 400 {
            return Err(ResearchError::InvalidRequest(
                "a query must be between 1 and 400 characters".to_string(),
            ));
        }
        if self
            .query
            .chars()
            .any(|character| character.is_control() && character != ' ')
        {
            return Err(ResearchError::InvalidRequest(
                "a query must not contain control characters".to_string(),
            ));
        }
        Ok(())
    }
}

/// One search hit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    /// The provider's own summary text.
    pub snippet: String,
    /// One-based position in the provider's answer.
    pub rank: usize,
    /// Always false: this text was not retrieved by this application.
    pub snippet_is_retrieved: bool,
}

impl SearchResult {
    pub fn new(
        title: impl Into<String>,
        url: impl Into<String>,
        snippet: impl Into<String>,
        rank: usize,
    ) -> Self {
        SearchResult {
            title: title.into(),
            url: url.into(),
            snippet: snippet.into(),
            rank,
            snippet_is_retrieved: false,
        }
    }
}

/// One answer from a search provider.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SearchResponse {
    /// Which provider answered, so a citation can name it.
    pub provider: String,
    /// The query that produced it.
    pub query: String,
    pub results: Vec<SearchResult>,
    pub retrieved_at: i64,
    /// The provider's own estimate of its result count, when it offers one.
    pub total_estimate: Option<u64>,
    /// Limits of this answer ("snippets only, no content retrieved", "page 1 of 1").
    pub limitations: Vec<String>,
}

/// A provider's proposed request data, dispatched by the research service.
pub struct SearchExchange {
    /// The logical destination for the query including any URL parameters.
    pub destination: LogicalDestination,
    /// A JSON body chooses POST. Without a body the service uses GET.
    pub json_body: Option<serde_json::Value>,
}

/// An encoder and decoder for a search service.
///
/// Implement these methods as data transformations. The research service owns
/// publication approval, transport, limits and settlement of the exchange.
pub trait SearchProvider: Send + Sync {
    /// Stable provider name, used in evidence and citations.
    fn name(&self) -> &str;

    /// Prepare one request with the query fields the provider needs.
    fn prepare(&self, request: &SearchRequest) -> Result<SearchExchange, ResearchError>;

    /// Decode the bounded response fetched by the broker.
    fn decode(
        &self,
        request: &SearchRequest,
        response: &Response,
    ) -> Result<SearchResponse, ResearchError>;
}

/// Why a research action failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResearchError {
    /// The egress broker refused the request. Nothing was sent.
    Denied(rc_network::egress::EgressDenial),
    /// The transport failed after authorization.
    Transport(rc_network::egress::EgressError),
    /// The request arguments are invalid.
    InvalidRequest(String),
    /// The limits themselves are not usable.
    InvalidLimits,
    /// The content type is not supported by this build.
    UnsupportedFormat(String),
    /// The document was larger than the accepted limit.
    TooLarge,
    /// The exchange was cancelled.
    Cancelled,
    /// A search provider failed or is unavailable.
    Provider(String),
    /// The caller must approve this action first.
    NeedsApproval(String),
}

impl ResearchError {
    /// Stable machine-readable code.
    pub fn code(&self) -> &str {
        match self {
            ResearchError::Denied(denial) => denial.code(),
            ResearchError::Transport(error) => error.code(),
            ResearchError::InvalidRequest(_) => "research.invalid_request",
            ResearchError::InvalidLimits => "research.invalid_limits",
            ResearchError::UnsupportedFormat(_) => "research.unsupported_format",
            ResearchError::TooLarge => "research.too_large",
            ResearchError::Cancelled => "research.cancelled",
            ResearchError::Provider(_) => "research.provider",
            ResearchError::NeedsApproval(_) => "research.approval_required",
        }
    }

    /// What the caller can do next, when there is something.
    pub fn remedy(&self) -> Option<rc_network::egress::Remedy> {
        match self {
            ResearchError::Denied(denial) => Some(denial.remedy()),
            ResearchError::NeedsApproval(message) => Some(rc_network::egress::Remedy::AskUser {
                message: message.clone(),
            }),
            _ => None,
        }
    }
}

impl fmt::Display for ResearchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ResearchError::Denied(denial) => write!(f, "{denial}"),
            ResearchError::Transport(error) => write!(f, "{error}"),
            ResearchError::InvalidRequest(message) => f.write_str(message),
            ResearchError::InvalidLimits => f.write_str("the research limits are not usable"),
            ResearchError::UnsupportedFormat(kind) => {
                write!(f, "documents of type {kind} are not supported")
            }
            ResearchError::TooLarge => {
                f.write_str("the document is larger than the accepted limit")
            }
            ResearchError::Cancelled => f.write_str("the research action was cancelled"),
            ResearchError::Provider(message) => write!(f, "the search provider failed: {message}"),
            ResearchError::NeedsApproval(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ResearchError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_snippet_is_never_reported_as_retrieved_content() {
        let result = SearchResult::new("Title", "https://example.test/", "a summary", 1);
        assert!(!result.snippet_is_retrieved);
    }

    #[test]
    fn limits_reject_unbounded_work() {
        assert_eq!(ResearchLimits::default().validate(), Ok(()));
        let limits = ResearchLimits {
            timeout: Duration::ZERO,
            ..ResearchLimits::default()
        };
        assert_eq!(limits.validate(), Err(ResearchError::InvalidLimits));
        let limits = ResearchLimits {
            max_bytes: 64 * 1024 * 1024,
            ..ResearchLimits::default()
        };
        assert_eq!(limits.validate(), Err(ResearchError::InvalidLimits));
        let limits = ResearchLimits {
            max_results: 0,
            ..ResearchLimits::default()
        };
        assert_eq!(limits.validate(), Err(ResearchError::InvalidLimits));
    }

    #[test]
    fn formats_are_detected_from_the_header_then_the_path() {
        assert_eq!(
            DocumentFormat::detect(Some("text/html; charset=utf-8"), "https://x/y"),
            DocumentFormat::Html
        );
        assert_eq!(
            DocumentFormat::detect(Some("text/markdown"), "https://x/y.txt"),
            DocumentFormat::Markdown
        );
        assert_eq!(
            DocumentFormat::detect(Some("text/plain"), "https://x/y.html"),
            DocumentFormat::PlainText
        );
        assert_eq!(
            DocumentFormat::detect(None, "https://x/page.html?q=1"),
            DocumentFormat::Html
        );
        assert_eq!(
            DocumentFormat::detect(None, "https://x/readme.md"),
            DocumentFormat::Markdown
        );
        assert_eq!(
            DocumentFormat::detect(None, "https://x/data.bin"),
            DocumentFormat::PlainText
        );
    }

    #[test]
    fn a_cache_state_is_comparable_and_explains_itself() {
        let fresh = CacheState::Fresh {
            retrieved_at: 100,
            age_seconds: 5,
        };
        assert!(fresh.is_cached());
        assert_eq!(fresh.retrieved_at(), 100);
        assert_eq!(fresh.key(), "cache.fresh");
        assert!(!CacheState::Retrieved { retrieved_at: 1 }.is_cached());
        assert_eq!(
            CacheState::Stale {
                retrieved_at: 1,
                age_seconds: 9
            }
            .key(),
            "cache.stale"
        );
    }

    #[test]
    fn a_citation_names_the_title_and_url_and_never_invents_a_date() {
        let source = reference(None);
        assert_eq!(source.citation(), "(untitled) — https://example.test/page");
        let dated = reference(Some("2024-05-01"));
        assert!(dated.citation().contains("2024-05-01"));
        assert!(dated.citation().contains("https://example.test/page"));
    }

    fn reference(published: Option<&str>) -> SourceReference {
        SourceReference {
            requested_url: "https://example.test/page".to_string(),
            final_url: "https://example.test/page".to_string(),
            title: None,
            retrieved_at: 1_700_000_000,
            published: published.map(str::to_string),
            revision: None,
            content_hash: "0".repeat(64),
            status: 200,
            content_type: Some("text/html".to_string()),
            bytes: 10,
            cache: CacheState::Retrieved {
                retrieved_at: 1_700_000_000,
            },
            grant: "test".to_string(),
            anchors: Vec::new(),
            license: None,
            limitations: Vec::new(),
        }
    }

    #[test]
    fn queries_are_bounded_and_free_of_control_characters() {
        assert!(
            SearchRequest::new("rust borrow checker", 5)
                .validate()
                .is_ok()
        );
        assert!(SearchRequest::new("", 5).validate().is_err());
        assert!(SearchRequest::new("a".repeat(401), 5).validate().is_err());
        assert!(SearchRequest::new("bad\u{0}query", 5).validate().is_err());
    }
}
