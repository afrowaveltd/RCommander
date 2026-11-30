//! The headless research service: one authorized retrieval, one record, one cache.
//!
//! Every call here follows the same path, and the order is the point:
//!
//! 1. the request is parsed and its limits validated;
//! 2. the **egress broker** decides whether this caller may reach this destination
//!    (policy, grant, zone, budgets) — a refusal performs no network activity;
//! 3. the response is hashed and recorded as a [`SourceReference`] before its text
//!    is interpreted;
//! 4. the body is decoded as data, never as instructions;
//! 5. the record goes into a bounded cache keyed by URL, and every later reuse
//!    re-checks that the grant that authorized it is still valid.
//!
//! The service is deliberately independent of any model: the same functions answer
//! a human clicking in the interface, a future TUI and an agent tool call.

use crate::contracts::{
    CacheState, DocumentExcerpt, DocumentFormat, FetchedDocument, Link, ResearchError,
    ResearchLimits, SearchProvider, SearchRequest, SearchResponse, SourceReference,
};
use crate::extract::{self, Extracted};
use rc_network::egress::{
    AuthorizedEgress, CallerSession, DenialReason, EgressAccess, EgressBroker, EgressError,
    EgressRequest, WebOperation,
};
use rc_network::http::{ProxySettings, StreamControl};
use rc_network::proxy::Environment;
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

/// How many documents the cache keeps before it evicts the least recently used.
pub const CACHE_CAPACITY: usize = 32;

/// How long a cached document counts as fresh, unless the caller says otherwise.
pub const DEFAULT_FRESH_SECONDS: i64 = 900;

/// Whether a retrieval may be served from the cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Freshness {
    /// Use a cached record when there is one and its grant still applies.
    PreferCache,
    /// Ignore the cache and retrieve again.
    Refresh,
}

/// One cached retrieval.
#[derive(Debug)]
struct CacheEntry {
    document: FetchedDocument,
    links: Vec<Link>,
    stored_at: i64,
    /// The grant that authorized the original retrieval.
    access: EgressAccess,
}

/// A bounded, least-recently-used cache of retrieval records.
#[derive(Debug)]
struct Cache {
    entries: BTreeMap<String, Arc<CacheEntry>>,
    order: VecDeque<String>,
    capacity: usize,
    fresh_for: i64,
}

impl Cache {
    fn new(capacity: usize, fresh_for: i64) -> Cache {
        Cache {
            entries: BTreeMap::new(),
            order: VecDeque::new(),
            capacity: capacity.max(1),
            fresh_for: fresh_for.max(0),
        }
    }

    fn get(&mut self, url: &str, now: i64) -> Option<(Arc<CacheEntry>, CacheState)> {
        let entry = self.entries.get(url)?.clone();
        self.touch(url);
        let age = now.saturating_sub(entry.stored_at).max(0);
        let state = if age <= self.fresh_for {
            CacheState::Fresh {
                retrieved_at: entry.document.source.retrieved_at,
                age_seconds: age,
            }
        } else {
            CacheState::Stale {
                retrieved_at: entry.document.source.retrieved_at,
                age_seconds: age,
            }
        };
        Some((entry, state))
    }

    fn insert(&mut self, url: &str, entry: CacheEntry) {
        self.entries.insert(url.to_string(), Arc::new(entry));
        self.touch(url);
        while self.entries.len() > self.capacity {
            match self.order.pop_front() {
                Some(oldest) => {
                    self.entries.remove(&oldest);
                }
                None => break,
            }
        }
    }

    fn touch(&mut self, url: &str) {
        self.order.retain(|existing| existing != url);
        self.order.push_back(url.to_string());
    }

    fn discard(&mut self, url: &str, entry: &Arc<CacheEntry>) {
        if self
            .entries
            .get(url)
            .is_some_and(|current| Arc::ptr_eq(entry, current))
        {
            self.purge(Some(url));
        }
    }

    fn purge(&mut self, url: Option<&str>) -> usize {
        match url {
            Some(url) => {
                self.order.retain(|existing| existing != url);
                usize::from(self.entries.remove(url).is_some())
            }
            None => {
                let count = self.entries.len();
                self.entries.clear();
                self.order.clear();
                count
            }
        }
    }

    fn len(&self) -> usize {
        self.entries.len()
    }
}

/// A clock the tests can move.
type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

fn system_clock() -> Clock {
    Arc::new(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs() as i64)
            .unwrap_or(0)
    })
}

/// The research service.
pub struct ResearchService {
    broker: Arc<EgressBroker>,
    session: CallerSession,
    proxy: ProxySettings,
    environment: Option<Environment>,
    limits: ResearchLimits,
    clock: Clock,
    cache: Mutex<Cache>,
    provider: Option<Arc<dyn SearchProvider>>,
    github: Option<Arc<crate::github::GitHubResearch>>,
    pub(crate) download_workspace: Option<crate::download::destination::Directory>,
}

impl std::fmt::Debug for ResearchService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResearchService")
            .field("limits", &self.limits)
            .field(
                "cached",
                &self.cache.lock().map(|cache| cache.len()).unwrap_or(0),
            )
            .field(
                "provider",
                &self.provider.as_ref().map(|p| p.name().to_string()),
            )
            .finish_non_exhaustive()
    }
}

impl ResearchService {
    /// Build a service for one admitted caller.
    pub fn new(
        broker: Arc<EgressBroker>,
        session: CallerSession,
        proxy: ProxySettings,
        limits: ResearchLimits,
    ) -> Result<Self, ResearchError> {
        limits.validate()?;
        Ok(ResearchService {
            broker,
            session,
            proxy,
            environment: None,
            limits,
            clock: system_clock(),
            cache: Mutex::new(Cache::new(CACHE_CAPACITY, DEFAULT_FRESH_SECONDS)),
            provider: None,
            github: None,
            download_workspace: None,
        })
    }

    /// Use a fixed proxy environment, for embedders and fixtures.
    pub fn with_environment(mut self, environment: Environment) -> Self {
        self.environment = Some(environment);
        self
    }

    /// Use a fixed clock, so cache freshness is testable.
    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    /// Attach the read-only GitHub adapter.
    ///
    /// The adapter makes its own brokered exchanges through the same broker and
    /// caller session, so `github.*` calls are authorized exactly like `web.*`.
    pub fn with_github(mut self, github: Arc<crate::github::GitHubResearch>) -> Self {
        self.github = Some(github);
        self
    }

    /// True when the read-only GitHub tools are configured.
    pub fn has_github(&self) -> bool {
        self.github.is_some()
    }

    /// Override the cache size and freshness window.
    pub fn with_cache(mut self, capacity: usize, fresh_seconds: i64) -> Self {
        self.cache = Mutex::new(Cache::new(capacity, fresh_seconds));
        self
    }

    /// Attach the search provider. Without one, `web.search` reports unavailability
    /// instead of pretending to have searched.
    pub fn with_provider(mut self, provider: Arc<dyn SearchProvider>) -> Self {
        self.provider = Some(provider);
        self
    }

    pub fn limits(&self) -> &ResearchLimits {
        &self.limits
    }

    pub(crate) fn authorize(
        &self,
        request: EgressRequest,
        control: &StreamControl,
    ) -> Result<AuthorizedEgress, ResearchError> {
        self.broker
            .authorize_controlled(&self.session, request, control)
            .map_err(|denial| {
                if matches!(denial.reason, DenialReason::Cancelled) {
                    ResearchError::Cancelled
                } else {
                    ResearchError::Denied(denial)
                }
            })
    }

    pub(crate) fn with_download_destination<T>(
        &self,
        access: Option<&EgressAccess>,
        path: &std::path::Path,
        effect: rc_network::egress::DownloadEffect,
        apply: impl FnOnce() -> T,
    ) -> Result<T, rc_network::egress::EgressDenial> {
        self.broker
            .with_download_destination(&self.session, access, path, effect, apply)
    }

    /// The configured proxy route.
    pub(crate) fn proxy_settings(&self) -> (ProxySettings, Option<Environment>) {
        (self.proxy.clone(), self.environment.clone())
    }

    /// Current time on the injected clock.
    pub(crate) fn now_public(&self) -> i64 {
        self.now()
    }

    fn now(&self) -> i64 {
        (self.clock)()
    }

    fn cache(&self) -> MutexGuard<'_, Cache> {
        self.cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Retrieve one document, with its evidence.
    pub fn fetch(
        &self,
        url: &str,
        control: &StreamControl,
    ) -> Result<FetchedDocument, ResearchError> {
        self.retrieve(url, Freshness::Refresh, control)
            .map(|(document, _)| document)
    }

    /// Retrieve one document, serving it from the cache when that is allowed.
    fn retrieve(
        &self,
        url: &str,
        freshness: Freshness,
        control: &StreamControl,
    ) -> Result<(FetchedDocument, Vec<Link>), ResearchError> {
        let now = self.now();
        // The guard is released before anything else runs: the cache lock is never
        // held while the broker or the network is used.
        let cached = match freshness {
            Freshness::PreferCache => self.cache().get(url, now),
            Freshness::Refresh => None,
        };
        if let Some((entry, state)) = cached {
            // Access is rechecked against the grant, not assumed from the cache.
            if self
                .broker
                .recheck_access(&self.session, &entry.access)
                .is_ok()
            {
                let mut document = entry.document.clone();
                document.source.cache = state;
                return Ok((document, entry.links.clone()));
            }
            self.cache().discard(url, &entry);
        }

        let request = EgressRequest::parse(WebOperation::Fetch, url)
            .map_err(|error| ResearchError::InvalidRequest(error.to_string()))?
            .with_timeout(self.limits.timeout)
            .with_response_limit(self.limits.max_bytes)
            .with_purpose("retrieve a research source");
        let authorized = self.authorize(request, control)?;
        let grant = authorized.grant_id();
        let access = authorized.access();
        let destination = authorized.destination().normalized();
        let response = authorized
            .get_with_environment(self.proxy.clone(), self.environment.clone(), control)
            .map_err(transport_error)?;

        let format = DocumentFormat::detect(response.headers.get("content-type"), &destination);
        let extracted = extract::extract_bounded(
            format,
            &response.body,
            &destination,
            self.limits.max_text_chars,
        );
        let mut limitations = Vec::new();
        if matches!(format, DocumentFormat::PlainText)
            && response
                .headers
                .get("content-type")
                .is_none_or(|value| !value.to_ascii_lowercase().contains("text/"))
        {
            // A binary or unknown body is kept as text evidence but is not claimed
            // to be a readable document.
            limitations.push(
                "the source did not declare a text content type, so its body was not interpreted as prose"
                    .to_string(),
            );
        }
        if extracted.had_active_content {
            limitations.push(
                "the source contained script or embedded frames, which were discarded".to_string(),
            );
        }
        if response.body.chars().count() >= self.limits.max_text_chars {
            limitations.push(format!(
                "the extracted text was cut at {} characters",
                self.limits.max_text_chars
            ));
        }
        if extracted.published.is_none() {
            limitations.push("the source states no publication date".to_string());
        }
        if extracted.license.is_none() {
            limitations.push("the source declares no license".to_string());
        }
        let source = SourceReference {
            requested_url: url.to_string(),
            final_url: destination,
            title: extracted.title.clone(),
            retrieved_at: self.now(),
            published: extracted.published.clone(),
            revision: revision_of(&response.headers),
            content_hash: rc_core::transaction::hash_bytes(response.body.as_bytes()),
            status: response.status,
            content_type: response.headers.get("content-type").map(str::to_string),
            bytes: response.body.len() as u64,
            cache: CacheState::Retrieved {
                retrieved_at: self.now(),
            },
            grant,
            anchors: extracted.anchors.clone(),
            license: extracted.license.clone(),
            limitations,
        };
        let links = bounded_links(&extracted, self.limits.max_links);
        let document = FetchedDocument {
            source,
            format,
            text: extracted.text,
            body_bytes: response.body.len() as u64,
        };
        self.cache().insert(
            url,
            CacheEntry {
                document: document.clone(),
                links: links.clone(),
                stored_at: self.now(),
                access,
            },
        );
        Ok((document, links))
    }

    /// A bounded excerpt of one document.
    ///
    /// When `terms` are given the excerpt is centred on the first one that appears,
    /// so a reader sees the passage the caller cared about.
    pub fn excerpt(
        &self,
        url: &str,
        terms: &[String],
        control: &StreamControl,
    ) -> Result<DocumentExcerpt, ResearchError> {
        let (document, _) = self.retrieve(url, Freshness::PreferCache, control)?;
        let limit = self.limits.excerpt_chars;
        let total = document.text.chars().count();
        let (text, truncated) = if total <= limit {
            (document.text.clone(), false)
        } else {
            let start = terms
                .iter()
                .filter(|term| !term.trim().is_empty())
                .filter_map(|term| {
                    let needle = term.to_lowercase();
                    let haystack = document.text.to_lowercase();
                    haystack.find(&needle)
                })
                .min()
                .map(|byte_index| {
                    // Convert the byte offset to a character offset safely.
                    document.text[..byte_index].chars().count()
                })
                .map(|char_index| char_index.saturating_sub(limit / 4))
                .unwrap_or(0);
            let text: String = document.text.chars().skip(start).take(limit).collect();
            (text, true)
        };
        let anchors = document
            .source
            .anchors
            .iter()
            .filter(|anchor| text.contains(&anchor.text))
            .map(|anchor| anchor.id.clone())
            .collect();
        Ok(DocumentExcerpt {
            source: document.source,
            text,
            truncated,
            anchors,
        })
    }

    /// The links of one document, bounded and deduplicated.
    pub fn links(
        &self,
        url: &str,
        control: &StreamControl,
    ) -> Result<(SourceReference, Vec<Link>), ResearchError> {
        let (document, links) = self.retrieve(url, Freshness::PreferCache, control)?;
        Ok((document.source, links))
    }

    /// Run one search.
    pub fn search(
        &self,
        request: &SearchRequest,
        control: &StreamControl,
    ) -> Result<SearchResponse, ResearchError> {
        request.validate()?;
        let Some(provider) = &self.provider else {
            return Err(ResearchError::Provider(
                "no search provider is configured".to_string(),
            ));
        };
        let bounded = SearchRequest {
            query: request.query.clone(),
            limit: request.limit.min(self.limits.max_results),
            page: request.page,
        };
        if control.is_cancelled() {
            return Err(ResearchError::Cancelled);
        }
        let exchange = provider.prepare(&bounded)?;
        let mut request =
            EgressRequest::for_destination(WebOperation::Search, exchange.destination)
                .with_timeout(self.limits.timeout)
                .with_response_limit(self.limits.max_bytes);
        if exchange.json_body.is_some() {
            request = request.with_json_post();
        }
        let permit = self.authorize(request, control)?;
        let (proxy, environment) = self.proxy_settings();
        let response = match exchange.json_body {
            Some(body) => {
                permit.post_json_with_environment(proxy, environment, &body.to_string(), control)
            }
            None => permit.get_with_environment(proxy, environment, control),
        }
        .map_err(transport_error)?;
        if !response.is_success() {
            return Err(ResearchError::Provider(format!(
                "the search endpoint answered HTTP {}",
                response.status
            )));
        }
        let mut response = provider.decode(&bounded, &response)?;
        response.provider = provider.name().to_string();
        response.query = bounded.query;
        response.retrieved_at = self.now();
        response.results.truncate(self.limits.max_results);
        for (index, result) in response.results.iter_mut().enumerate() {
            result.rank = index + 1;
            result.snippet_is_retrieved = false;
        }
        if !response
            .limitations
            .iter()
            .any(|note| note.contains("snippet"))
        {
            response
                .limitations
                .push("results are search snippets; no source content was retrieved".to_string());
        }
        Ok(response)
    }

    /// Discard cached records: one URL, or everything.
    pub fn purge_cache(&self, url: Option<&str>) -> usize {
        self.cache().purge(url)
    }

    /// How many records the cache holds.
    pub fn cached(&self) -> usize {
        self.cache().len()
    }

    /// Call one research tool through its JSON interface.
    ///
    /// This is the shape the tool broker and a future TUI use; it validates
    /// arguments before doing anything and returns a JSON object on success.
    pub fn call_tool(&self, tool: &str, arguments: &Value) -> Result<Value, String> {
        let control = StreamControl::default();
        match tool {
            "web.search" => {
                let query = string_arg(arguments, "query")?;
                let limit = arguments
                    .get("limit")
                    .and_then(Value::as_u64)
                    .map(|value| value as usize)
                    .unwrap_or(self.limits.max_results)
                    .clamp(1, self.limits.max_results);
                let mut request = SearchRequest::new(query, limit);
                request.page = arguments
                    .get("page")
                    .and_then(Value::as_u64)
                    .map(|value| value as u32);
                let response = self
                    .search(&request, &control)
                    .map_err(|error| error_json(&error))?;
                serde_json::to_value(response).map_err(|error| error.to_string())
            }
            "web.fetch" => {
                let url = string_arg(arguments, "url")?;
                let document = self
                    .fetch(&url, &control)
                    .map_err(|error| error_json(&error))?;
                Ok(json!({
                    "source": document.source,
                    "format": document.format.key(),
                    "text": document.text,
                }))
            }
            "web.extract" => {
                let url = string_arg(arguments, "url")?;
                let terms: Vec<String> = arguments
                    .get("terms")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let excerpt = self
                    .excerpt(&url, &terms, &control)
                    .map_err(|error| error_json(&error))?;
                serde_json::to_value(excerpt).map_err(|error| error.to_string())
            }
            "web.links" => {
                let url = string_arg(arguments, "url")?;
                let (source, links) = self
                    .links(&url, &control)
                    .map_err(|error| error_json(&error))?;
                Ok(json!({ "source": source, "links": links }))
            }
            name if name.starts_with("github.") => {
                let github = self.github.as_ref().ok_or_else(|| {
                    json!({
                        "code": "github.unavailable",
                        "message": "GitHub research is not configured for this session",
                    })
                    .to_string()
                })?;
                github.call_tool(name, arguments)
            }
            "web.download" => {
                let url = string_arg(arguments, "url")?;
                let workspace = self
                    .download_workspace
                    .as_ref()
                    .ok_or_else(|| "no download workspace is approved".to_string())?;
                let mut spec = crate::DownloadSpec::new(url, workspace.path());
                if arguments.get("sha256").is_some() {
                    spec = spec.with_checksum(string_arg(arguments, "sha256")?);
                }
                let artifact = self.download(&spec, &control).map_err(|error| {
                    json!({
                        "code": error.code(), "message": error.to_string(),
                    })
                    .to_string()
                })?;
                serde_json::to_value(artifact).map_err(|error| error.to_string())
            }
            other => Err(format!("unknown research tool `{other}`")),
        }
    }
}

fn string_arg(arguments: &Value, name: &str) -> Result<String, String> {
    arguments
        .get(name)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| format!("`{name}` must be a non-empty string"))
}

/// A JSON error object for the tool interface.
fn error_json(error: &ResearchError) -> String {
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

pub(crate) fn transport_error(error: EgressError) -> ResearchError {
    match error {
        EgressError::Denied(denial) => ResearchError::Denied(denial),
        EgressError::Transport(error)
            if error.kind == rc_network::http::HttpErrorKind::Cancelled =>
        {
            ResearchError::Cancelled
        }
        EgressError::Transport(error) if error.kind == rc_network::http::HttpErrorKind::Budget => {
            ResearchError::TooLarge
        }
        other => ResearchError::Transport(other),
    }
}

fn revision_of(headers: &rc_network::http::Headers) -> Option<String> {
    headers
        .get("etag")
        .or_else(|| headers.get("last-modified"))
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty() && value.len() <= 256)
}

fn bounded_links(extracted: &Extracted, limit: usize) -> Vec<Link> {
    extracted.links.iter().take(limit).cloned().collect()
}

#[cfg(test)]
mod tests;
