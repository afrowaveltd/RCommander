//! Authorized Hugging Face Hub transport over the application's shared EgressBroker.

use rc_core::network::ProxySettings;
use rc_huggingface::download::{
    DownloadError, DownloadHead, DownloadRequest, DownloadTransport, ReviewReceipt,
};
use rc_huggingface::hub::{HubError, HubRequest, HubResponse, HubTransport, is_trusted_hub_host};
use rc_llm::StreamControl;
use rc_network::egress::{
    CallerScope, CallerSession, DenialReason, EgressBroker, EgressDenial, EgressError, EgressGrant,
    EgressRequest, GrantError, OriginScope, WebOperation, Zone,
};
use rc_network::http::{HttpErrorKind, PhaseTimeouts, RequestOptions};
use std::sync::Arc;
use std::time::Duration;

pub const HUB_GRANT_ID: &str = "app-huggingface-hub";
pub const DOWNLOAD_GRANT_PREFIX: &str = "app-huggingface-download";

/// Origins that Hugging Face uses to resolve and deliver model artifacts:
/// the Hub `resolve` endpoint, the LFS CDNs and the Xet CAS bridge/servers.
pub const TRUSTED_DOWNLOAD_ORIGINS: &[&str] = &[
    "https://huggingface.co",
    "https://cdn-lfs.huggingface.co",
    "https://cdn-lfs-us-1.huggingface.co",
    "https://cas-bridge.xethub.hf.co",
    "https://cas-server.xethub.hf.co",
    "https://transfer.xethub.hf.co",
    "https://us.aws.cdn.hf.co",
];

/// Register the bounded owner grant for Hugging Face Hub public metadata/reads.
/// The grant covers only the Hub origin and only Fetch/Download operations.
pub fn ensure_hub_grant(broker: &EgressBroker) -> Result<(), String> {
    let grant = EgressGrant::new(
        HUB_GRANT_ID,
        "read Hugging Face Hub catalogue and model metadata",
        &[WebOperation::Fetch, WebOperation::Download],
    )
    .origin_url("https://huggingface.co")
    .zones(&[Zone::Public])
    .requests(512)
    .response_bytes(16 * 1024 * 1024)
    .total_bytes(512 * 1024 * 1024)
    .deadline(Duration::from_secs(30));
    match broker.grant(grant) {
        Ok(()) | Err(GrantError::DuplicateId) => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

pub fn hub_session(broker: &EgressBroker) -> CallerSession {
    broker.admit(
        CallerScope::new("app:huggingface:model-library")
            .with_task("hf-model-library")
            .allowing(&[WebOperation::Fetch, WebOperation::Download]),
    )
}

/// Blocking Hub transport used on worker threads only.
pub struct BrokerHubTransport {
    broker: Arc<EgressBroker>,
    session: CallerSession,
    proxy: ProxySettings,
    control: StreamControl,
    fixture_base: Option<String>,
}

impl BrokerHubTransport {
    pub fn new(broker: Arc<EgressBroker>, proxy: ProxySettings) -> Self {
        Self::with_control(broker, proxy, StreamControl::default())
    }

    pub fn with_control(
        broker: Arc<EgressBroker>,
        proxy: ProxySettings,
        control: StreamControl,
    ) -> Self {
        let session = hub_session(&broker);
        Self {
            broker,
            session,
            proxy,
            control,
            fixture_base: None,
        }
    }

    /// Loopback recording endpoint used only by fixture tests. Production always
    /// uses `None`, which enforces the exact Hub host rule.
    pub fn with_fixture_base(
        broker: Arc<EgressBroker>,
        proxy: ProxySettings,
        control: StreamControl,
        fixture_base: String,
    ) -> Self {
        let session = hub_session(&broker);
        Self {
            broker,
            session,
            proxy,
            control,
            fixture_base: Some(fixture_base),
        }
    }
}

impl HubTransport for BrokerHubTransport {
    fn get(&mut self, request: &HubRequest) -> Result<HubResponse, HubError> {
        let allowed = match &self.fixture_base {
            Some(base) => request.url.starts_with(base.as_str()),
            None => is_trusted_hub_host(&request.url),
        };
        if !allowed {
            return Err(HubError::Transport(
                "destination is not the Hugging Face Hub".into(),
            ));
        }
        let egress_request = EgressRequest::parse(WebOperation::Fetch, &request.url)
            .map_err(|error| HubError::Transport(error.to_string()))?
            .with_timeout(Duration::from_secs(25))
            .with_response_limit(16 * 1024 * 1024)
            .with_purpose("read Hugging Face Hub metadata");
        let authorized = self
            .broker
            .authorize(&self.session, egress_request)
            .map_err(|denial| HubError::Transport(denial.to_string()))?;
        let mut options = RequestOptions::new()
            .accept("*/*")
            .map_err(|error| HubError::Transport(error.to_string()))?;
        for (name, value) in &request.headers {
            options = options
                .header(name, value)
                .map_err(|error| HubError::Transport(error.to_string()))?;
        }
        let response = authorized
            .get_request(self.proxy.clone(), None, &self.control, &options)
            .map_err(|error| HubError::Transport(error.to_string()))?
            .complete_limited(16 * 1024 * 1024)
            .map_err(|error| HubError::Transport(error.to_string()))?;
        Ok(HubResponse {
            status: response.status,
            headers: response
                .headers
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
            body: response.body,
        })
    }
}

/// Production streaming download transport: one brokered, bounded GET per
/// request, streamed straight into the caller's staging sink (constant RAM).
///
/// Every redirect hop is authorized explicitly by the EgressBroker; bearer
/// credentials are sent only to the exact `https://huggingface.co` host and never
/// to a CDN or Xet host. An expired signed CDN URL is re-resolved from the
/// approved Hub URL once per attempt budget.
#[derive(Clone, Debug)]
pub struct DownloadTransportConfig {
    /// Total deadline of one exchange (must fit the grant deadline).
    pub request_timeout: Duration,
    /// Wait for response headers.
    pub first_response_timeout: Duration,
    /// Maximum silence between body chunks.
    pub stream_inactivity: Duration,
    /// Attempts at opening a usable response (connection, 5xx, 429, expired URL).
    pub max_attempts: u32,
    /// Base delay for controlled retries.
    pub retry_base_delay: Duration,
    /// Largest server-requested or backoff delay honoured.
    pub max_retry_delay: Duration,
    /// Maximum redirect hops per attempt.
    pub max_redirects: u32,
}

impl Default for DownloadTransportConfig {
    fn default() -> Self {
        Self {
            request_timeout: Duration::from_secs(6 * 3600),
            first_response_timeout: Duration::from_secs(30),
            stream_inactivity: Duration::from_secs(60),
            max_attempts: 3,
            retry_base_delay: Duration::from_millis(500),
            max_retry_delay: Duration::from_secs(60),
            max_redirects: 8,
        }
    }
}

pub fn download_grant_id(receipt_id: &str) -> String {
    format!("{DOWNLOAD_GRANT_PREFIX}-{receipt_id}")
}

fn download_grant(
    id: &str,
    receipt: &ReviewReceipt,
    origins: Vec<OriginScope>,
    zones: &[Zone],
    config: &DownloadTransportConfig,
) -> EgressGrant {
    let max_file = receipt
        .files
        .iter()
        .map(|file| file.size)
        .max()
        .unwrap_or(0);
    let mut grant = EgressGrant::new(
        id,
        "download reviewed Hugging Face model files",
        &[WebOperation::Download],
    )
    .zones(zones)
    .requests((receipt.files.len() as u64).saturating_mul(16).max(16))
    .response_bytes(max_file.saturating_add(1024 * 1024))
    .total_bytes(receipt.network.max_bytes)
    .deadline(config.request_timeout);
    for origin in origins {
        grant = grant.origin(origin);
    }
    grant
}

/// Register a dedicated download grant whose byte budget is exactly the approved
/// manifest scope. The grant stays separate from catalogue metadata reads.
pub fn ensure_download_grant(
    broker: &EgressBroker,
    receipt: &ReviewReceipt,
    config: &DownloadTransportConfig,
) -> Result<String, String> {
    let id = download_grant_id(&receipt.receipt_id);
    let origins: Vec<OriginScope> = TRUSTED_DOWNLOAD_ORIGINS
        .iter()
        .filter_map(|origin| OriginScope::from_url(origin).ok())
        .collect();
    let grant = download_grant(&id, receipt, origins, &[Zone::Public], config);
    match broker.grant(grant) {
        Ok(()) | Err(GrantError::DuplicateId) => Ok(id),
        Err(error) => Err(error.to_string()),
    }
}

/// Register a download grant for explicit origins (used by local acceptance
/// fixtures; production callers use [`ensure_download_grant`]).
pub fn register_download_grant(
    broker: &EgressBroker,
    id: &str,
    receipt: &ReviewReceipt,
    origins: Vec<OriginScope>,
    zones: &[Zone],
    config: &DownloadTransportConfig,
) -> Result<(), String> {
    broker
        .grant(download_grant(id, receipt, origins, zones, config))
        .map_err(|error| error.to_string())
}

pub struct BrokerDownloadTransport {
    broker: Arc<EgressBroker>,
    session: CallerSession,
    grant_id: String,
    proxy: ProxySettings,
    token: Option<String>,
    config: DownloadTransportConfig,
}

impl BrokerDownloadTransport {
    pub fn new(
        broker: Arc<EgressBroker>,
        grant_id: impl Into<String>,
        proxy: ProxySettings,
        token: Option<String>,
        config: DownloadTransportConfig,
    ) -> Self {
        let session = broker.admit(
            CallerScope::new("app:huggingface:model-library")
                .with_task("hf-download")
                .allowing(&[WebOperation::Download]),
        );
        Self {
            broker,
            session,
            grant_id: grant_id.into(),
            proxy,
            token,
            config,
        }
    }

    /// Build the production transport for a reviewed receipt, registering its
    /// dedicated byte-bounded download grant first.
    pub fn for_receipt(
        broker: Arc<EgressBroker>,
        receipt: &ReviewReceipt,
        proxy: ProxySettings,
        token: Option<String>,
        config: DownloadTransportConfig,
    ) -> Result<Self, String> {
        let grant_id = ensure_download_grant(&broker, receipt, &config)?;
        Ok(Self::new(broker, grant_id, proxy, token, config))
    }

    fn grant_is_revoked(&self) -> bool {
        self.broker
            .grants()
            .iter()
            .any(|grant| grant.id == self.grant_id && grant.revoked)
    }

    /// Bytes still inside the dedicated manifest grant (settled consumption is
    /// subtracted by the broker). A resumed request reserves only what is left so
    /// retries do not need a second approval.
    fn remaining_grant_bytes(&self) -> Option<u64> {
        self.broker
            .grants()
            .iter()
            .find(|grant| grant.id == self.grant_id)
            .and_then(|grant| {
                grant
                    .max_total_bytes
                    .map(|max| max.saturating_sub(grant.bytes_used))
            })
    }

    fn map_egress_error(&self, error: &EgressError) -> DownloadError {
        if self.grant_is_revoked() {
            return DownloadError::Unauthorized;
        }
        match error {
            EgressError::Denied(denial) => map_denial(denial),
            EgressError::Redirect { .. } => DownloadError::RedirectRefused,
            EgressError::Unavailable(_) => DownloadError::Network,
            EgressError::Transport(http) => map_http_error(http),
        }
    }
}

#[derive(Default)]
struct ChainError {
    error: Option<DownloadError>,
    retry_after: Option<u64>,
    refresh_url: bool,
}

impl ChainError {
    fn fail(error: DownloadError) -> Self {
        Self {
            error: Some(error),
            ..Self::default()
        }
    }

    fn retry(error: DownloadError, retry_after: Option<u64>) -> Self {
        Self {
            error: Some(error),
            retry_after,
            refresh_url: false,
        }
    }

    fn expired_signed_url() -> Self {
        Self {
            error: Some(DownloadError::Unauthorized),
            retry_after: None,
            refresh_url: true,
        }
    }
}

impl DownloadTransport for BrokerDownloadTransport {
    fn fetch(
        &mut self,
        request: &DownloadRequest,
        control: &StreamControl,
        on_head: &mut dyn FnMut(&DownloadHead) -> Result<(), DownloadError>,
        sink: &mut dyn FnMut(&[u8]) -> Result<(), DownloadError>,
    ) -> Result<(), DownloadError> {
        if request.max_bytes == 0 {
            return Err(DownloadError::InvalidBinding);
        }
        let config = self.config.clone();
        let original_url = request.url.clone();
        let mut current = request.clone();
        let mut restart_used = false;
        let mut attempt: u32 = 0;
        loop {
            if control.is_cancelled() {
                return Err(DownloadError::Cancelled);
            }
            let mut url = original_url.clone();
            let mut hops: u32 = 0;
            let mut via_redirect = false;
            let failure = 'chain: loop {
                let options = match download_request_options(&url, self.token.as_deref(), &current)
                {
                    Ok(options) => options,
                    Err(error) => break ChainError::fail(error),
                };
                let remaining = self.remaining_grant_bytes().unwrap_or(current.max_bytes);
                let limit = current.max_bytes.min(remaining);
                if limit == 0 {
                    break ChainError::fail(DownloadError::BudgetExhausted);
                }
                let egress = match EgressRequest::parse(WebOperation::Download, &url) {
                    Ok(egress) => egress
                        .with_timeout(config.request_timeout)
                        .with_response_limit(limit)
                        .with_phase_timeouts(PhaseTimeouts {
                            first_response: config.first_response_timeout,
                            stream_inactivity: config.stream_inactivity,
                            ..PhaseTimeouts::default()
                        })
                        .with_purpose("download a reviewed Hugging Face model file"),
                    Err(_) => break ChainError::fail(DownloadError::RedirectRefused),
                };
                let authorized =
                    match self
                        .broker
                        .authorize_controlled(&self.session, egress, control)
                    {
                        Ok(authorized) => authorized,
                        Err(denial) => {
                            break ChainError::fail(self.map_denial(&denial, control));
                        }
                    };
                let response =
                    match authorized.get_request(self.proxy.clone(), None, control, &options) {
                        Ok(response) => response,
                        Err(EgressError::Redirect { target, .. }) => {
                            hops += 1;
                            let Some(raw) = target else {
                                break ChainError::fail(DownloadError::RedirectRefused);
                            };
                            if hops > config.max_redirects {
                                break ChainError::fail(DownloadError::RedirectRefused);
                            }
                            let Some(next) = resolve_redirect_url(&url, raw.as_str()) else {
                                break ChainError::fail(DownloadError::RedirectRefused);
                            };
                            if !redirect_is_safe(&url, &next) {
                                break ChainError::fail(DownloadError::RedirectRefused);
                            }
                            url = next;
                            via_redirect = true;
                            continue 'chain;
                        }
                        Err(error) => {
                            break ChainError::fail(self.map_egress_error(&error));
                        }
                    };
                let head = response.head();
                let status = head.status;
                let retry_after = head.retry_after_seconds.or_else(|| {
                    head.headers
                        .get("retry-after")
                        .and_then(|value| value.trim().parse::<u64>().ok())
                });
                let parsed = DownloadHead {
                    status,
                    content_length: head
                        .headers
                        .get("content-length")
                        .and_then(|value| value.trim().parse::<u64>().ok()),
                    content_range: head.headers.get("content-range").map(str::to_string),
                    validator: head
                        .headers
                        .get("etag")
                        .or_else(|| head.headers.get("last-modified"))
                        .map(str::to_string),
                };
                if !(200..300).contains(&status) {
                    let _ = response.complete_limited(64 * 1024);
                    match status {
                        416 => match on_head(&parsed) {
                            Ok(()) => return Ok(()),
                            Err(DownloadError::InvalidRange)
                                if current.range.is_some() && !restart_used =>
                            {
                                restart_used = true;
                                current.range = None;
                                current.validator = None;
                                continue 'chain;
                            }
                            Err(error) => break ChainError::fail(error),
                        },
                        401 | 403 | 410 if via_redirect => {
                            break ChainError::expired_signed_url();
                        }
                        401 => break ChainError::fail(DownloadError::Unauthorized),
                        403 => break ChainError::fail(DownloadError::Forbidden),
                        404 | 410 => break ChainError::fail(DownloadError::NotFound),
                        429 => {
                            break ChainError::retry(DownloadError::RateLimited, retry_after);
                        }
                        408 => break ChainError::retry(DownloadError::Timeout, retry_after),
                        500..=599 => {
                            break ChainError::retry(DownloadError::Server, retry_after);
                        }
                        _ => break ChainError::fail(DownloadError::Network),
                    }
                }
                // A 206 with a changed validator means the remote bytes changed;
                // safely restart once from zero instead of appending to stale data.
                if status == 206
                    && let Some(expected) = current.validator.as_deref()
                    && let Some(actual) = parsed.validator.as_deref()
                    && !validators_match(expected, actual)
                {
                    let _ = response.complete_limited(0);
                    if restart_used {
                        break ChainError::fail(DownloadError::ValidatorChanged);
                    }
                    restart_used = true;
                    current.range = None;
                    current.validator = None;
                    continue 'chain;
                }
                if let Err(error) = on_head(&parsed) {
                    let _ = response.complete_limited(0);
                    break ChainError::fail(error);
                }
                let mut sink_error: Option<DownloadError> = None;
                let outcome = response.for_each_chunk(&mut |chunk| match sink(chunk) {
                    Ok(()) => Ok(()),
                    Err(error) => {
                        sink_error = Some(error);
                        Err(rc_network::http::HttpError::classified(
                            HttpErrorKind::Cancelled,
                            "download sink stopped",
                        ))
                    }
                });
                if let Some(error) = sink_error {
                    return Err(error);
                }
                match outcome {
                    Ok(()) => return Ok(()),
                    Err(error) => return Err(self.map_egress_error(&error)),
                }
            };
            let ChainError {
                error,
                retry_after,
                refresh_url,
            } = failure;
            let error = error.unwrap_or(DownloadError::Network);
            let retryable = matches!(
                error,
                DownloadError::Network
                    | DownloadError::Timeout
                    | DownloadError::Server
                    | DownloadError::RateLimited
            );
            if refresh_url || retryable {
                if attempt + 1 >= config.max_attempts.max(1) {
                    return Err(error);
                }
                attempt += 1;
                let backoff = backoff_delay(&config, attempt - 1);
                let wait = retry_after
                    .map(|seconds| Duration::from_secs(seconds).max(backoff))
                    .unwrap_or(backoff);
                if wait > config.max_retry_delay {
                    return Err(error);
                }
                sleep_interruptible(control, wait)?;
                continue;
            }
            return Err(error);
        }
    }
}

impl BrokerDownloadTransport {
    fn map_denial(&self, denial: &EgressDenial, control: &StreamControl) -> DownloadError {
        let mapped = map_denial(denial);
        if mapped == DownloadError::Cancelled && self.grant_is_revoked() {
            return DownloadError::Unauthorized;
        }
        if control.is_cancelled() && mapped == DownloadError::Cancelled {
            return DownloadError::Cancelled;
        }
        mapped
    }
}

fn map_denial(denial: &EgressDenial) -> DownloadError {
    match &denial.reason {
        DenialReason::Cancelled => DownloadError::Cancelled,
        DenialReason::GrantRevoked { .. }
        | DenialReason::GrantExpired { .. }
        | DenialReason::GrantChanged { .. }
        | DenialReason::CallerNotPermitted { .. }
        | DenialReason::UnknownCaller
        | DenialReason::ApprovalRequired { .. } => DownloadError::Unauthorized,
        DenialReason::GrantExhausted { .. } => DownloadError::BudgetExhausted,
        DenialReason::ResolutionFailed { .. } => DownloadError::Network,
        _ => DownloadError::Forbidden,
    }
}

fn map_http_error(error: &rc_network::http::HttpError) -> DownloadError {
    match error.kind {
        HttpErrorKind::Cancelled => DownloadError::Cancelled,
        HttpErrorKind::TimedOut => DownloadError::Timeout,
        HttpErrorKind::Budget => DownloadError::LengthMismatch,
        _ => DownloadError::Network,
    }
}

fn backoff_delay(config: &DownloadTransportConfig, attempt: u32) -> Duration {
    let factor = 1u32.checked_shl(attempt.min(16)).unwrap_or(u32::MAX);
    config
        .retry_base_delay
        .saturating_mul(factor)
        .min(config.max_retry_delay)
}

fn sleep_interruptible(control: &StreamControl, duration: Duration) -> Result<(), DownloadError> {
    let deadline = std::time::Instant::now() + duration;
    loop {
        if control.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return Ok(());
        }
        let step = (deadline - now).min(Duration::from_millis(25));
        std::thread::sleep(step);
    }
}

fn validators_match(expected: &str, actual: &str) -> bool {
    fn normalize(value: &str) -> &str {
        value.trim().trim_start_matches("W/").trim_matches('"')
    }
    normalize(expected) == normalize(actual)
}

/// Bearer credentials are attached only to the exact Hub host over HTTPS, never
/// to a CDN/Xet redirect target and never over plain HTTP.
pub fn download_authorization(url: &str, token: Option<&str>) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.eq_ignore_ascii_case("huggingface.co") {
        token
            .filter(|value| !value.trim().is_empty())
            .map(|value| format!("Bearer {value}"))
    } else {
        None
    }
}

fn download_request_options(
    url: &str,
    token: Option<&str>,
    request: &DownloadRequest,
) -> Result<RequestOptions, DownloadError> {
    let mut options = RequestOptions::new()
        .accept("*/*")
        .map_err(|_| DownloadError::InvalidBinding)?;
    if let Some((start, end)) = request.range {
        if end < start {
            return Err(DownloadError::InvalidRange);
        }
        options = options
            .header("Range", &format!("bytes={start}-{end}"))
            .map_err(|_| DownloadError::InvalidBinding)?;
    }
    if let Some(validator) = request.validator.as_deref()
        && !validator.trim().is_empty()
        && !validator.chars().any(|c| c.is_control())
    {
        options = options
            .header("If-Range", validator.trim())
            .map_err(|_| DownloadError::InvalidBinding)?;
    }
    if let Some(value) = download_authorization(url, token) {
        options = options
            .header("Authorization", &value)
            .map_err(|_| DownloadError::InvalidBinding)?;
    }
    Ok(options)
}

/// Resolve a redirect `Location` against the URL that was requested. Only
/// absolute `http(s)://` targets and `/path` / relative-path locations are kept;
/// userinfo, fragments and control characters are refused.
pub fn resolve_redirect_url(base: &str, location: &str) -> Option<String> {
    let location = location.trim();
    if location.is_empty()
        || location.len() > 4096
        || location.chars().any(|c| c.is_control())
        || location.contains('#')
    {
        return None;
    }
    if location.starts_with("http://") || location.starts_with("https://") {
        let authority = location
            .split_once("://")?
            .1
            .split(['/', '?'])
            .next()
            .unwrap_or("");
        if authority.is_empty() || authority.contains('@') {
            return None;
        }
        return Some(location.to_string());
    }
    let (scheme, rest) = base.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return None;
    }
    if location.starts_with('/') {
        return Some(format!("{scheme}://{authority}{location}"));
    }
    let path_part = rest.split(['?', '#']).next().unwrap_or(rest);
    let path = path_part
        .strip_prefix(authority)
        .unwrap_or(path_part)
        .rsplit_once('/')
        .map(|(dir, _)| dir)
        .unwrap_or("");
    Some(format!("{scheme}://{authority}{path}/{location}"))
}

/// Refuse any HTTPS→HTTP downgrade outside loopback test fixtures.
fn redirect_is_safe(previous: &str, next: &str) -> bool {
    if next.starts_with("https://") {
        return true;
    }
    if !next.starts_with("http://") {
        return false;
    }
    if previous.starts_with("http://") {
        let host = next
            .strip_prefix("http://")
            .and_then(|rest| rest.split(['/', ':']).next())
            .unwrap_or("");
        return matches!(host, "127.0.0.1" | "localhost" | "[::1]");
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::policy::Policy;
    use rc_huggingface::download::{
        DownloadState, NetworkScope, ReceiptFile, download_file, download_receipt,
    };
    use rc_network::dns::SystemResolver;
    use rc_network::egress::{EgressBroker, Scheme};
    use sha2::{Digest, Sha256};
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::path::Path;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Instant;

    fn broker() -> Arc<EgressBroker> {
        Arc::new(EgressBroker::new(
            Arc::new(Policy::restrictive()),
            Arc::new(SystemResolver),
        ))
    }

    #[test]
    fn hub_grant_is_bounded_to_hub_origin_and_idempotent() {
        let broker = broker();
        ensure_hub_grant(&broker).unwrap();
        ensure_hub_grant(&broker).unwrap();
        let grants = broker.grants();
        assert_eq!(grants.len(), 1);
        assert_eq!(grants[0].id, HUB_GRANT_ID);
        let debug = format!("{grants:?}");
        assert!(debug.contains("huggingface.co"));
    }

    #[test]
    fn broker_transport_refuses_unapproved_destinations_without_any_network_call() {
        let broker = broker();
        ensure_hub_grant(&broker).unwrap();
        let mut transport = BrokerHubTransport::new(broker, ProxySettings::Direct);
        let request = HubRequest {
            method: "GET",
            url: "https://evil.example/model".into(),
            headers: vec![],
        };
        let error = transport.get(&request).unwrap_err();
        assert!(matches!(error, HubError::Transport(_)));
        // A non-granted Hub path (different origin port) is denied by the broker.
        let outside = HubRequest {
            method: "GET",
            url: "https://huggingface.co:8443/api/models".into(),
            headers: vec![],
        };
        assert!(transport.get(&outside).is_err());
    }

    // ---------------------------------------------------- local HTTP fixtures

    struct RecordedRequest {
        path: String,
        headers: Vec<(String, String)>,
    }

    impl RecordedRequest {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.as_str())
        }
    }

    fn read_request(socket: &mut TcpStream) -> Option<RecordedRequest> {
        let mut raw = Vec::new();
        let mut byte = [0u8; 1];
        while !raw.ends_with(b"\r\n\r\n") {
            let read = socket.read(&mut byte).ok()?;
            if read == 0 || raw.len() > 64 * 1024 {
                return None;
            }
            raw.extend_from_slice(&byte[..read]);
        }
        let text = String::from_utf8_lossy(&raw);
        let mut lines = text.split("\r\n");
        let first = lines.next()?;
        let path = first.split_whitespace().nth(1)?.to_string();
        let mut headers = Vec::new();
        let mut length = 0usize;
        for line in lines {
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                let value = value.trim();
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.parse().unwrap_or(0);
                }
                headers.push((name.to_string(), value.to_string()));
            }
        }
        // Drain the request body (if any) before answering, so Windows does not
        // see a forcibly closed connection.
        let mut drained = 0usize;
        let mut buffer = [0u8; 4096];
        while drained < length {
            let want = (length - drained).min(buffer.len());
            let read = socket.read(&mut buffer[..want]).ok()?;
            if read == 0 {
                return None;
            }
            drained += read;
        }
        Some(RecordedRequest { path, headers })
    }

    fn respond(stream: &mut TcpStream, status: &str, headers: &[(&str, String)], body: &[u8]) {
        let mut head = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
        for (name, value) in headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(body);
        let _ = stream.shutdown(std::net::Shutdown::Write);
    }

    type Handler = Box<dyn Fn(usize, RecordedRequest, &mut TcpStream) + Send + Sync>;

    struct TestServer {
        port: u16,
        connections: Arc<AtomicUsize>,
        stop: Arc<AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl TestServer {
        fn spawn(
            handler: impl Fn(usize, RecordedRequest, &mut TcpStream) + Send + Sync + 'static,
        ) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            listener.set_nonblocking(true).unwrap();
            let connections = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&connections);
            let stop = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&stop);
            let handler: Arc<Handler> = Arc::new(Box::new(handler));
            let handle = std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(30);
                while !flag.load(Ordering::Acquire) && Instant::now() < deadline {
                    match listener.accept() {
                        Ok((mut socket, _)) => {
                            socket.set_nonblocking(false).unwrap();
                            socket
                                .set_read_timeout(Some(Duration::from_secs(5)))
                                .unwrap();
                            let _ = socket.set_write_timeout(Some(Duration::from_secs(10)));
                            let index = counter.fetch_add(1, Ordering::AcqRel);
                            if let Some(request) = read_request(&mut socket) {
                                handler(index, request, &mut socket);
                            }
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(2)),
                    }
                }
            });
            Self {
                port,
                connections,
                stop,
                handle: Some(handle),
            }
        }

        fn url(&self, path: &str) -> String {
            format!("http://127.0.0.1:{}{path}", self.port)
        }

        fn requests(&self) -> usize {
            self.connections.load(Ordering::Acquire)
        }

        fn origin(&self) -> OriginScope {
            OriginScope::new(Scheme::Http, "127.0.0.1", self.port, "").unwrap()
        }
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn receipt_with(root: &Path, id: &str, content: &[u8], max_bytes: u64) -> ReviewReceipt {
        let descriptor = rc_huggingface::library::initialize_library(root, "lib").unwrap();
        ReviewReceipt {
            version: 1,
            receipt_id: id.into(),
            owner: "alice".into(),
            operation: "hf.download".into(),
            repo_id: "org/model".into(),
            commit: "0123456789abcdef".into(),
            variant: "Q8_0".into(),
            files: vec![ReceiptFile {
                path: "Q8_0/model.gguf".into(),
                size: content.len() as u64,
                sha256: Some(hex(&Sha256::digest(content))),
            }],
            license: Some("apache-2.0".into()),
            license_acknowledged: true,
            library_id: descriptor.library_id,
            destination_root: root.to_string_lossy().into(),
            required_bytes: content.len() as u64,
            expected_free_after: None,
            network: NetworkScope {
                origins: vec![],
                max_bytes,
                purpose: "download reviewed model files".into(),
            },
            created_at: 1,
            result: None,
        }
    }

    fn fast_config() -> DownloadTransportConfig {
        DownloadTransportConfig {
            request_timeout: Duration::from_secs(10),
            first_response_timeout: Duration::from_secs(3),
            stream_inactivity: Duration::from_secs(3),
            retry_base_delay: Duration::from_millis(5),
            max_retry_delay: Duration::from_secs(3),
            ..DownloadTransportConfig::default()
        }
    }

    fn transport_for(
        servers: &[&TestServer],
        receipt: &ReviewReceipt,
        config: DownloadTransportConfig,
    ) -> (Arc<EgressBroker>, String, BrokerDownloadTransport) {
        let broker = Arc::new(EgressBroker::new(
            Arc::new(Policy::for_user_profile(None)),
            Arc::new(SystemResolver),
        ));
        let id = "test-download";
        let origins = servers.iter().map(|server| server.origin()).collect();
        register_download_grant(&broker, id, receipt, origins, &[Zone::Loopback], &config).unwrap();
        let transport = BrokerDownloadTransport::new(
            Arc::clone(&broker),
            id,
            ProxySettings::Direct,
            None,
            config,
        );
        (broker, id.to_string(), transport)
    }

    fn root_dir(dir: &tempfile::TempDir) -> std::path::PathBuf {
        let root = dir.path().join("lib");
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn download_grant_is_separate_bounded_and_credentials_only_go_to_the_hub_host() {
        let dir = tempfile::tempdir().unwrap();
        let root = root_dir(&dir);
        let content = b"tiny";
        let receipt = receipt_with(&root, "receipt-grant", content, 4096);
        let config = DownloadTransportConfig::default();
        let broker = Arc::new(EgressBroker::new(
            Arc::new(Policy::for_user_profile(None)),
            Arc::new(SystemResolver),
        ));
        ensure_hub_grant(&broker).unwrap();
        let id = ensure_download_grant(&broker, &receipt, &config).unwrap();
        assert_eq!(
            id,
            ensure_download_grant(&broker, &receipt, &config).unwrap()
        );
        assert_eq!(id, "app-huggingface-download-receipt-grant");
        let grants = broker.grants();
        assert_eq!(grants.len(), 2);
        let download = grants.iter().find(|grant| grant.id == id).unwrap();
        assert_eq!(download.max_total_bytes, Some(4096));
        assert_eq!(download.max_requests, Some(16));
        assert!(
            download
                .origins
                .iter()
                .any(|o| o.contains("huggingface.co"))
        );
        assert!(download.origins.iter().any(|o| o.contains("xethub.hf.co")));
        assert!(download.operations.contains(&WebOperation::Download));
        assert!(!download.operations.contains(&WebOperation::Fetch));

        let token = Some("hf_secret_token");
        assert_eq!(
            download_authorization("https://huggingface.co/org/model/resolve/abc/x", token)
                .as_deref(),
            Some("Bearer hf_secret_token")
        );
        for url in [
            "https://cdn-lfs.huggingface.co/repos/abc?signature=x",
            "https://cdn-lfs-us-1.huggingface.co/repos/abc",
            "https://cas-bridge.xethub.hf.co/xet",
            "http://huggingface.co/org/model",
        ] {
            assert_eq!(
                download_authorization(url, token),
                None,
                "token must not go to {url}"
            );
        }
        assert_eq!(
            download_authorization("https://huggingface.co/x", None),
            None
        );

        assert_eq!(
            resolve_redirect_url(
                "https://huggingface.co/org/model/resolve/abc/x",
                "https://cdn-lfs.huggingface.co/repos/x?a=1"
            ),
            Some("https://cdn-lfs.huggingface.co/repos/x?a=1".into())
        );
        assert_eq!(
            resolve_redirect_url(
                "https://huggingface.co/org/model/resolve/abc/x",
                "/new/path?sig=1"
            ),
            Some("https://huggingface.co/new/path?sig=1".into())
        );
        assert_eq!(
            resolve_redirect_url("https://huggingface.co/org/model/resolve/abc/x", "next?b=2"),
            Some("https://huggingface.co/org/model/resolve/abc/next?b=2".into())
        );
        assert_eq!(
            resolve_redirect_url("https://huggingface.co/x", "https://user:pw@cdn/x"),
            None
        );
        assert_eq!(
            resolve_redirect_url("https://huggingface.co/x", "/a#frag"),
            None
        );
    }

    #[test]
    fn streaming_transport_downloads_over_16_mib_with_bounded_chunks() {
        let content: Vec<u8> = (0..17 * 1024 * 1024 + 123)
            .map(|i| (i % 251) as u8)
            .collect();
        let body = content.clone();
        let server = TestServer::spawn(move |_index, _request, socket| {
            let head = format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\nETag: \"etag-big\"\r\n\r\n",
                body.len()
            );
            if socket.write_all(head.as_bytes()).is_err() {
                return;
            }
            for chunk in body.chunks(32 * 1024) {
                if socket.write_all(chunk).is_err() {
                    return;
                }
            }
            let _ = socket.shutdown(std::net::Shutdown::Write);
        });
        let dir = tempfile::tempdir().unwrap();
        let root = root_dir(&dir);
        let max_bytes = content.len() as u64 * 2 + 1024 * 1024;
        let receipt = receipt_with(&root, "receipt-big", &content, max_bytes);
        let config = fast_config();
        let (_broker, _id, mut transport) = transport_for(&[&server], &receipt, config.clone());
        let request = DownloadRequest {
            url: server.url("/resolve/model.gguf"),
            range: None,
            validator: None,
            max_bytes,
            operation: "hf.download",
        };
        let control = StreamControl::default();
        let mut max_chunk = 0usize;
        let mut chunks = 0usize;
        let mut total = 0usize;
        let mut statuses = Vec::new();
        transport
            .fetch(
                &request,
                &control,
                &mut |head| {
                    statuses.push(head.status);
                    Ok(())
                },
                &mut |chunk| {
                    chunks += 1;
                    max_chunk = max_chunk.max(chunk.len());
                    total += chunk.len();
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(total, content.len());
        assert_eq!(statuses, vec![200]);
        assert!(chunks > 100, "streamed in {chunks} chunks");
        assert!(
            max_chunk <= 256 * 1024,
            "chunk {max_chunk} must stay bounded (constant RAM)"
        );

        let staging = root.join(".rc-staging");
        let mut receipt = receipt;
        let outcome = download_receipt(
            &mut transport,
            &mut receipt,
            &root,
            &staging,
            &[(
                server.url("/resolve/model.gguf"),
                Some("\"etag-big\"".into()),
            )],
            &control,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(outcome.state, DownloadState::Completed);
        assert!(outcome.verified && outcome.published);
        assert_eq!(
            std::fs::read(root.join("Q8_0/model.gguf")).unwrap(),
            content
        );
    }

    #[test]
    fn interrupted_connection_keeps_staging_and_resume_sends_range_and_validator() {
        let content: Vec<u8> = (0..300 * 1024).map(|i| (i % 199) as u8).collect();
        let body = content.clone();
        let split = 120 * 1024;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_by_server = Arc::clone(&seen);
        let server = TestServer::spawn(move |index, request, socket| {
            seen_by_server.lock().unwrap().push(request);
            if index == 0 {
                let head = format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\nETag: \"etag-1\"\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(head.as_bytes());
                let _ = socket.write_all(&body[..split]);
                let _ = socket.shutdown(std::net::Shutdown::Both);
                return;
            }
            let rest = &body[split..];
            let head = format!(
                "HTTP/1.1 206 Partial Content\r\nConnection: close\r\nContent-Length: {}\r\nContent-Range: bytes {split}-{}/{}\r\nETag: \"etag-1\"\r\n\r\n",
                rest.len(),
                body.len() - 1,
                body.len()
            );
            let _ = socket.write_all(head.as_bytes());
            let _ = socket.write_all(rest);
            let _ = socket.shutdown(std::net::Shutdown::Write);
        });
        let dir = tempfile::tempdir().unwrap();
        let root = root_dir(&dir);
        let receipt = receipt_with(
            &root,
            "receipt-resume",
            &content,
            content.len() as u64 + 1024 * 1024,
        );
        let config = fast_config();
        let (_broker, _id, mut transport) = transport_for(&[&server], &receipt, config);
        let mut receipt = receipt;
        let urls = vec![(server.url("/resolve/model.gguf"), Some("\"etag-1\"".into()))];
        let staging = root.join(".rc-staging");
        let first = download_receipt(
            &mut transport,
            &mut receipt,
            &root,
            &staging,
            &urls,
            &StreamControl::default(),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(first.state, DownloadState::WaitingForNetwork);
        assert!(!first.verified && !first.published);
        let part = staging.join("Q8_0/model.rc-part");
        assert_eq!(std::fs::metadata(&part).unwrap().len(), split as u64);
        assert!(!root.join("Q8_0/model.gguf").exists());

        let second = download_receipt(
            &mut transport,
            &mut receipt,
            &root,
            &staging,
            &urls,
            &StreamControl::default(),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(second.state, DownloadState::Completed);
        assert!(second.verified && second.published);
        assert_eq!(
            std::fs::read(root.join("Q8_0/model.gguf")).unwrap(),
            content
        );
        let recorded = seen.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        let expected_range = format!("bytes={split}-{}", content.len() - 1);
        assert_eq!(recorded[1].header("range"), Some(expected_range.as_str()));
        assert_eq!(recorded[1].header("if-range"), Some("\"etag-1\""));
        assert_eq!(recorded[0].header("range"), None);
    }

    #[test]
    fn redirect_chain_is_authorized_and_expired_signed_url_is_refreshed() {
        let content = b"redirected-cdn-bytes".to_vec();
        let tokens = Arc::new(Mutex::new(Vec::<String>::new()));
        let tokens_cdn = Arc::clone(&tokens);
        let body = content.clone();
        let cdn = TestServer::spawn(move |_index, request, socket| {
            let token = request
                .path
                .split("token=")
                .nth(1)
                .unwrap_or("")
                .to_string();
            tokens_cdn.lock().unwrap().push(token.clone());
            if token == "old" {
                respond(socket, "403 Forbidden", &[], b"expired");
            } else {
                respond(
                    socket,
                    "200 OK",
                    &[("ETag", "\"cdn-1\"".to_string())],
                    &body,
                );
            }
        });
        let cdn_port = cdn.port;
        let issued = Arc::new(AtomicUsize::new(0));
        let issued_hub = Arc::clone(&issued);
        let hub = TestServer::spawn(move |_index, _request, socket| {
            let n = issued_hub.fetch_add(1, Ordering::AcqRel);
            let token = if n == 0 { "old" } else { "fresh" };
            let location = format!("http://127.0.0.1:{cdn_port}/cdn/blob?token={token}");
            let head = format!(
                "HTTP/1.1 302 Found\r\nConnection: close\r\nLocation: {location}\r\nContent-Length: 0\r\n\r\n"
            );
            let _ = socket.write_all(head.as_bytes());
            let _ = socket.shutdown(std::net::Shutdown::Write);
        });
        let dir = tempfile::tempdir().unwrap();
        let root = root_dir(&dir);
        let receipt = receipt_with(
            &root,
            "receipt-redirect",
            &content,
            content.len() as u64 + 1024 * 1024,
        );
        let (_broker, _id, mut transport) = transport_for(&[&hub, &cdn], &receipt, fast_config());
        let mut receipt = receipt;
        let outcome = download_receipt(
            &mut transport,
            &mut receipt,
            &root,
            &root.join(".rc-staging"),
            &[(
                hub.url("/org/model/resolve/abc/Q8_0/model.gguf"),
                Some("\"cdn-1\"".into()),
            )],
            &StreamControl::default(),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(outcome.state, DownloadState::Completed);
        assert!(outcome.verified && outcome.published);
        assert_eq!(hub.requests(), 2);
        assert_eq!(
            *tokens.lock().unwrap(),
            vec!["old".to_string(), "fresh".to_string()]
        );
        assert_eq!(
            std::fs::read(root.join("Q8_0/model.gguf")).unwrap(),
            content
        );
    }

    #[test]
    fn redirect_to_unapproved_origin_is_refused_before_any_connection_and_hides_query() {
        let unapproved = TestServer::spawn(|_index, _request, socket| {
            respond(socket, "200 OK", &[], b"must-not-be-read");
        });
        let port = unapproved.port;
        let hub = TestServer::spawn(move |_index, _request, socket| {
            let location = format!("http://127.0.0.1:{port}/secret?token=signed-secret");
            let head = format!(
                "HTTP/1.1 302 Found\r\nConnection: close\r\nLocation: {location}\r\nContent-Length: 0\r\n\r\n"
            );
            let _ = socket.write_all(head.as_bytes());
            let _ = socket.shutdown(std::net::Shutdown::Write);
        });
        let dir = tempfile::tempdir().unwrap();
        let root = root_dir(&dir);
        let content = b"body";
        let receipt = receipt_with(&root, "receipt-unapproved", content, 4096);
        let (_broker, _id, mut transport) = transport_for(&[&hub], &receipt, fast_config());
        let mut receipt = receipt;
        let outcome = download_receipt(
            &mut transport,
            &mut receipt,
            &root,
            &root.join(".rc-staging"),
            &[(hub.url("/resolve/x"), Some("\"etag\"".into()))],
            &StreamControl::default(),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(outcome.state, DownloadState::WaitingForAuthorization);
        let debug = format!("{outcome:?}");
        assert!(!debug.contains("signed-secret"));
        assert!(
            outcome
                .detail
                .as_deref()
                .is_some_and(|d| !d.contains("signed-secret"))
        );
        assert_eq!(
            unapproved.requests(),
            0,
            "unapproved hop must never be dialed"
        );
        assert!(!root.join("Q8_0/model.gguf").exists());
    }

    #[test]
    fn rate_limit_honours_retry_after_and_server_failures_are_bounded() {
        let content = b"rate-limited-body".to_vec();
        let body = content.clone();
        let limited = TestServer::spawn(move |index, _request, socket| {
            if index == 0 {
                respond(
                    socket,
                    "429 Too Many Requests",
                    &[("Retry-After", "1".to_string())],
                    b"slow down",
                );
            } else {
                respond(socket, "200 OK", &[("ETag", "\"rl-1\"".to_string())], &body);
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let root = root_dir(&dir);
        let receipt = receipt_with(
            &root,
            "receipt-429",
            &content,
            content.len() as u64 + 1024 * 1024,
        );
        let (_broker, _id, mut transport) = transport_for(&[&limited], &receipt, fast_config());
        let mut receipt = receipt;
        let started = Instant::now();
        let outcome = download_receipt(
            &mut transport,
            &mut receipt,
            &root,
            &root.join(".rc-staging"),
            &[(limited.url("/resolve/x"), Some("\"rl-1\"".into()))],
            &StreamControl::default(),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(outcome.state, DownloadState::Completed);
        assert!(
            started.elapsed() >= Duration::from_millis(900),
            "Retry-After must be honoured, waited {:?}",
            started.elapsed()
        );
        assert_eq!(limited.requests(), 2);

        let failing = TestServer::spawn(|_index, _request, socket| {
            respond(socket, "503 Service Unavailable", &[], b"busy");
        });
        let dir2 = tempfile::tempdir().unwrap();
        let root2 = root_dir(&dir2);
        let receipt2 = receipt_with(&root2, "receipt-503", &content, 4096);
        let (_broker2, _id2, mut transport2) = transport_for(&[&failing], &receipt2, fast_config());
        let mut receipt2 = receipt2;
        let outcome2 = download_receipt(
            &mut transport2,
            &mut receipt2,
            &root2,
            &root2.join(".rc-staging"),
            &[(failing.url("/resolve/x"), None)],
            &StreamControl::default(),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(outcome2.state, DownloadState::WaitingForNetwork);
        assert_eq!(failing.requests(), 3, "retry attempts are bounded");
    }

    #[test]
    fn stalled_response_times_out_with_a_typed_error() {
        let slow = TestServer::spawn(|_index, _request, socket| {
            std::thread::sleep(Duration::from_millis(700));
            respond(socket, "200 OK", &[], b"late");
        });
        let dir = tempfile::tempdir().unwrap();
        let root = root_dir(&dir);
        let content = b"late";
        let receipt = receipt_with(&root, "receipt-timeout", content, 4096);
        let config = DownloadTransportConfig {
            request_timeout: Duration::from_millis(400),
            first_response_timeout: Duration::from_millis(150),
            max_attempts: 1,
            ..fast_config()
        };
        let (_broker, _id, mut transport) = transport_for(&[&slow], &receipt, config);
        let started = Instant::now();
        let error = download_file(
            &mut transport,
            &receipt,
            &root,
            &root.join(".rc-staging"),
            &receipt.files[0],
            &slow.url("/resolve/x"),
            None,
            &StreamControl::default(),
            &mut |_| {},
        )
        .unwrap_err();
        assert_eq!(error, DownloadError::Timeout);
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(!root.join("Q8_0/model.gguf").exists());
    }

    #[test]
    fn revocation_during_transfer_stops_with_authorization_error_and_keeps_partial() {
        let content = vec![7u8; 1024 * 1024];
        let body = content.clone();
        let server = TestServer::spawn(move |_index, _request, socket| {
            let head = format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\nETag: \"rev-1\"\r\n\r\n",
                body.len()
            );
            if socket.write_all(head.as_bytes()).is_err() {
                return;
            }
            for chunk in body.chunks(8 * 1024) {
                if socket.write_all(chunk).is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = socket.shutdown(std::net::Shutdown::Write);
        });
        let dir = tempfile::tempdir().unwrap();
        let root = root_dir(&dir);
        let receipt = receipt_with(
            &root,
            "receipt-revoke",
            &content,
            content.len() as u64 + 1024 * 1024,
        );
        let (broker, grant_id, mut transport) = transport_for(&[&server], &receipt, fast_config());
        let mut receipt = receipt;
        let mut revoked = false;
        let outcome = download_receipt(
            &mut transport,
            &mut receipt,
            &root,
            &root.join(".rc-staging"),
            &[(server.url("/resolve/x"), Some("\"rev-1\"".into()))],
            &StreamControl::default(),
            &mut |_progress| {
                if !revoked {
                    revoked = true;
                    broker.revoke(&grant_id);
                }
            },
        )
        .unwrap();
        assert!(revoked);
        assert_eq!(outcome.state, DownloadState::WaitingForAuthorization);
        let part = root.join(".rc-staging/Q8_0/model.rc-part");
        let length = std::fs::metadata(&part).unwrap().len();
        assert!(
            length > 0 && length < content.len() as u64,
            "partial {length}"
        );
        assert!(!root.join("Q8_0/model.gguf").exists());
    }

    #[test]
    fn changed_validator_on_resume_restarts_from_zero_without_appending_stale_bytes() {
        let content: Vec<u8> = (0..200 * 1024).map(|i| (i % 173) as u8).collect();
        let body = content.clone();
        let split = 90 * 1024;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_by_server = Arc::clone(&seen);
        let server = TestServer::spawn(move |index, request, socket| {
            seen_by_server
                .lock()
                .unwrap()
                .push(request.header("range").is_some());
            match index {
                0 => {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\nETag: \"etag-1\"\r\n\r\n",
                        body.len()
                    );
                    let _ = socket.write_all(head.as_bytes());
                    let _ = socket.write_all(&body[..split]);
                    let _ = socket.shutdown(std::net::Shutdown::Both);
                }
                1 => {
                    let rest = &body[split..];
                    let head = format!(
                        "HTTP/1.1 206 Partial Content\r\nConnection: close\r\nContent-Length: {}\r\nContent-Range: bytes {split}-{}/{}\r\nETag: \"etag-2\"\r\n\r\n",
                        rest.len(),
                        body.len() - 1,
                        body.len()
                    );
                    let _ = socket.write_all(head.as_bytes());
                    let _ = socket.write_all(rest);
                    let _ = socket.shutdown(std::net::Shutdown::Write);
                }
                _ => {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\nETag: \"etag-2\"\r\n\r\n",
                        body.len()
                    );
                    let _ = socket.write_all(head.as_bytes());
                    let _ = socket.write_all(&body);
                    let _ = socket.shutdown(std::net::Shutdown::Write);
                }
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let root = root_dir(&dir);
        let receipt = receipt_with(
            &root,
            "receipt-validator",
            &content,
            content.len() as u64 + 1024 * 1024,
        );
        let (_broker, _id, mut transport) = transport_for(&[&server], &receipt, fast_config());
        let mut receipt = receipt;
        let urls = vec![(server.url("/resolve/x"), Some("\"etag-1\"".into()))];
        let staging = root.join(".rc-staging");
        let first = download_receipt(
            &mut transport,
            &mut receipt,
            &root,
            &staging,
            &urls,
            &StreamControl::default(),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(first.state, DownloadState::WaitingForNetwork);
        let second = download_receipt(
            &mut transport,
            &mut receipt,
            &root,
            &staging,
            &urls,
            &StreamControl::default(),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(second.state, DownloadState::Completed);
        assert!(second.verified && second.published);
        assert_eq!(
            std::fs::read(root.join("Q8_0/model.gguf")).unwrap(),
            content
        );
        assert_eq!(*seen.lock().unwrap(), vec![false, true, false]);
    }

    #[test]
    fn two_concurrent_receipts_share_one_library_without_losing_publication() {
        let dir = tempfile::tempdir().unwrap();
        let root = root_dir(&dir);
        let content: Vec<u8> = (0..96 * 1024).map(|i| (i % 251) as u8).collect();
        let body = content.clone();
        let server = TestServer::spawn(move |_, request, stream| {
            assert!(request.path.starts_with("/resolve/"));
            respond(
                stream,
                "200 OK",
                &[
                    ("ETag", "\"etag-1\"".into()),
                    ("Content-Type", "application/octet-stream".into()),
                ],
                &body,
            );
        });
        let receipt_a = receipt_with(
            &root,
            "receipt-a",
            &content,
            content.len() as u64 + 1024 * 1024,
        );
        let mut receipt_b = receipt_a.clone();
        receipt_b.receipt_id = "receipt-b".into();
        receipt_b.repo_id = "org/model-b".into();
        receipt_b.files[0].path = "Q4_0/model.gguf".into();
        let broker = Arc::new(EgressBroker::new(
            Arc::new(Policy::for_user_profile(None)),
            Arc::new(SystemResolver),
        ));
        let config = fast_config();
        let origins = vec![server.origin()];
        register_download_grant(
            &broker,
            "download-a",
            &receipt_a,
            origins.clone(),
            &[Zone::Loopback],
            &config,
        )
        .unwrap();
        register_download_grant(
            &broker,
            "download-b",
            &receipt_b,
            origins,
            &[Zone::Loopback],
            &config,
        )
        .unwrap();
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let run = |receipt: ReviewReceipt,
                   grant: &'static str,
                   path: &'static str,
                   barrier: Arc<std::sync::Barrier>| {
            let broker = Arc::clone(&broker);
            let root = root.clone();
            let url = server.url(path);
            let config = config.clone();
            std::thread::spawn(move || {
                let mut transport = BrokerDownloadTransport::new(
                    broker,
                    grant,
                    ProxySettings::Direct,
                    None,
                    config,
                );
                let mut receipt = receipt;
                barrier.wait();
                let result = download_receipt(
                    &mut transport,
                    &mut receipt,
                    &root,
                    &root.join(".rc-staging"),
                    &[(url, Some("\"etag-1\"".into()))],
                    &StreamControl::default(),
                    &mut |_| {},
                )
                .unwrap();
                assert_eq!(result.state, DownloadState::Completed);
                assert!(result.verified && result.published);
            })
        };
        let first = run(receipt_a, "download-a", "/resolve/a", Arc::clone(&barrier));
        let second = run(receipt_b, "download-b", "/resolve/b", Arc::clone(&barrier));
        first.join().unwrap();
        second.join().unwrap();
        let descriptor = rc_huggingface::library::read_descriptor(&root).unwrap();
        assert!(
            descriptor
                .find_model("org/model", "0123456789abcdef", "Q8_0")
                .is_some()
        );
        assert!(
            descriptor
                .find_model("org/model-b", "0123456789abcdef", "Q8_0")
                .is_some()
        );
        assert_eq!(
            std::fs::read(root.join("Q8_0/model.gguf")).unwrap(),
            content
        );
        assert_eq!(
            std::fs::read(root.join("Q4_0/model.gguf")).unwrap(),
            content
        );
        fn has_partial(directory: &Path) -> bool {
            let Ok(entries) = std::fs::read_dir(directory) else {
                return false;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if has_partial(&path) {
                        return true;
                    }
                } else if path
                    .extension()
                    .is_some_and(|extension| extension == "rc-part")
                {
                    return true;
                }
            }
            false
        }
        assert!(!has_partial(&root.join(".rc-staging")));
    }
}
