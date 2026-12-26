//! Resolve the physical hop without changing the approved origin.

use crate::http::Target;
use rc_core::network::ProxyEndpoint;
pub use rc_core::network::ProxySettings;
use std::net::IpAddr;

mod system;

pub use system::{AutoProxy, SystemProxyReport, inspect_system};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyError {
    InvalidEndpoint,
    InvalidBypass,
    SystemUnavailable,
    SystemAutoProxyUnsupported,
    DirectDenied,
    LocalProxyDenied,
    OverrideDenied,
}

impl std::fmt::Display for ProxyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidEndpoint => "invalid or unsupported HTTP proxy address",
            Self::InvalidBypass => "invalid or unsupported proxy bypass rule",
            Self::SystemUnavailable => "system proxy configuration could not be read",
            Self::SystemAutoProxyUnsupported => "this system proxy requires PAC or WPAD resolution",
            Self::DirectDenied => "a configured proxy is required for this destination",
            Self::LocalProxyDenied => "local model data cannot be sent through a proxy",
            Self::OverrideDenied => {
                "the environment requires a different HTTP proxy for this destination"
            }
        })
    }
}

/// Raw settings remain private. In particular, a rejected URL may contain credentials.
#[derive(Clone, Default)]
pub struct Environment {
    http: Option<String>,
    https: Option<String>,
    bypass: String,
}

impl Environment {
    pub fn new(http: Option<String>, https: Option<String>, bypass: String) -> Self {
        Self {
            http,
            https,
            bypass,
        }
    }

    pub fn current() -> Result<Self, ProxyError> {
        // Windows environment lookup is case-insensitive. Enumerate the names to
        // enforce the same CGI exclusion and precedence as the Unix implementation.
        let values = std::env::vars_os().collect::<std::collections::HashMap<_, _>>();
        let read = |lower: &str, upper: &str, use_upper: bool| {
            let get = |name: &str| values.get(std::ffi::OsStr::new(name));
            get(lower)
                .or_else(|| use_upper.then(|| get(upper)).flatten())
                .map(|value| {
                    value
                        .to_str()
                        .map(str::to_owned)
                        .ok_or(ProxyError::InvalidEndpoint)
                })
                .transpose()
        };
        Ok(Self {
            http: read(
                "http_proxy",
                "HTTP_PROXY",
                std::env::var_os("REQUEST_METHOD").is_none(),
            )?,
            https: read("https_proxy", "HTTPS_PROXY", true)?,
            bypass: read("no_proxy", "NO_PROXY", true)?.unwrap_or_default(),
        })
    }

    /// A sanitized view of the proxy environment, for the settings page.
    ///
    /// A value that cannot be parsed is reported as present but invalid, never
    /// echoed: it may carry credentials that the user mistyped.
    pub fn report(&self) -> EnvironmentReport {
        let describe = |value: &Option<String>| match value {
            None => None,
            Some(text) if text.trim().is_empty() => None,
            Some(text) => Some(match parse_endpoint(text) {
                Ok(endpoint) => format!("{}:{}", endpoint.host(), endpoint.port()),
                Err(_) => "(invalid; hidden)".to_string(),
            }),
        };
        let valid = self
            .http
            .as_ref()
            .filter(|value| !value.trim().is_empty())
            .map(|value| parse_endpoint(value).is_ok())
            .unwrap_or(true)
            && self
                .https
                .as_ref()
                .filter(|value| !value.trim().is_empty())
                .map(|value| parse_endpoint(value).is_ok())
                .unwrap_or(true);
        EnvironmentReport {
            http: describe(&self.http),
            https: describe(&self.https),
            bypass: self.bypass.clone(),
            valid,
        }
    }

    fn select(&self, target: &Target) -> Result<Option<ProxyEndpoint>, ProxyError> {
        let value = if target.is_tls() {
            &self.https
        } else {
            &self.http
        };
        let Some(value) = value.as_ref().filter(|value| !value.trim().is_empty()) else {
            return Ok(None);
        };
        // Validate even when a bypass was configured. Invalid settings are explicit errors.
        let endpoint = parse_endpoint(value)?;
        Ok((!matches_bypass(target, &self.bypass)?).then_some(endpoint))
    }
}

/// A sanitized view of the proxy environment variables.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EnvironmentReport {
    /// `http_proxy`/`HTTP_PROXY`, as `host:port` when valid.
    pub http: Option<String>,
    /// `https_proxy`/`HTTPS_PROXY`, as `host:port` when valid.
    pub https: Option<String>,
    /// The `no_proxy` bypass rules as configured.
    pub bypass: String,
    /// False when a value is present but cannot be used.
    pub valid: bool,
}

impl EnvironmentReport {
    /// True when no proxy variable is set at all.
    pub fn is_empty(&self) -> bool {
        self.http.is_none() && self.https.is_none() && self.bypass.trim().is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxySource {
    System,
    Environment,
    Manual,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Direct,
    Http {
        endpoint: ProxyEndpoint,
        source: ProxySource,
    },
}

pub fn resolve(
    settings: &ProxySettings,
    environment: &Environment,
    target: &Target,
    protected_loopback: bool,
) -> Result<Route, ProxyError> {
    resolve_with_system_route(settings, environment, target, protected_loopback, || {
        system::route(target)
    })
}

/// Deterministic route resolution against a supplied platform report. Production callers
/// use `resolve`; tests and diagnostics use this to isolate a host's PAC/WPAD settings.
pub fn resolve_with_report(
    settings: &ProxySettings,
    environment: &Environment,
    target: &Target,
    protected_loopback: bool,
    report: &SystemProxyReport,
) -> Result<Route, ProxyError> {
    resolve_with_system_route(settings, environment, target, protected_loopback, || {
        system::route_from_report(report.clone(), target)
    })
}

impl SystemProxyReport {
    /// A report describing a host with no static or automatic proxy configuration.
    pub fn none() -> Self {
        Self {
            supported: true,
            auto: AutoProxy::None,
            http: None,
            https: None,
            bypass: String::new(),
            notes: Vec::new(),
        }
    }
}

#[cfg(test)]
pub(crate) fn fixture_no_system_proxy() -> SystemProxyReport {
    SystemProxyReport {
        supported: true,
        auto: AutoProxy::None,
        http: None,
        https: None,
        bypass: String::new(),
        notes: Vec::new(),
    }
}

#[cfg(test)]
pub(crate) fn resolve_with_test_report(
    settings: &ProxySettings,
    environment: &Environment,
    target: &Target,
    protected_loopback: bool,
    report: SystemProxyReport,
) -> Result<Route, ProxyError> {
    resolve_with_system_route(settings, environment, target, protected_loopback, || {
        system::route_from_report(report, target)
    })
}

fn resolve_with_system_route(
    settings: &ProxySettings,
    environment: &Environment,
    target: &Target,
    protected_loopback: bool,
    system_route: impl FnOnce() -> Result<Option<Option<ProxyEndpoint>>, ProxyError>,
) -> Result<Route, ProxyError> {
    // Local traffic must never be disclosed to a proxy, and even unreadable or
    // malformed system proxy settings must not prevent local-only requests.
    // Classify the actual target before consulting any proxy source.
    if target.is_loopback() {
        return Ok(Route::Direct);
    }
    if protected_loopback {
        return Err(ProxyError::LocalProxyDenied);
    }
    if let Some(route) = system_route()? {
        if let Some(endpoint) = route {
            if matches!(settings, ProxySettings::Direct) {
                return Err(ProxyError::DirectDenied);
            }
            return Ok(Route::Http {
                endpoint,
                source: ProxySource::System,
            });
        }
        // A system bypass permits direct access. An explicit manual profile can still be safer
        // for an off-device destination.
        if matches!(settings, ProxySettings::System) {
            return Ok(Route::Direct);
        }
    }
    match settings {
        ProxySettings::System | ProxySettings::Environment => Ok(environment
            .select(target)?
            .map_or(Route::Direct, |endpoint| Route::Http {
                endpoint,
                source: ProxySource::Environment,
            })),
        ProxySettings::Manual { endpoint, bypass } => {
            let bypass = matches_bypass(target, bypass)?;
            if let Some(required) = environment.select(target)?
                && (bypass || &required != endpoint)
            {
                return Err(ProxyError::OverrideDenied);
            }
            Ok(if bypass {
                Route::Direct
            } else {
                Route::Http {
                    endpoint: endpoint.clone(),
                    source: ProxySource::Manual,
                }
            })
        }
        ProxySettings::Direct => {
            if environment.select(target)?.is_some() {
                Err(ProxyError::DirectDenied)
            } else {
                Ok(Route::Direct)
            }
        }
    }
}

/// Validate a bypass rule list without matching it against a destination.
pub fn validate_bypass(rules: &str) -> Result<(), ProxyError> {
    for rule in rules
        .split(',')
        .map(str::trim)
        .filter(|rule| !rule.is_empty())
    {
        if rule == "*" || rule.eq_ignore_ascii_case("<local>") {
            continue;
        }
        let stripped = rule
            .strip_prefix("*.")
            .or_else(|| rule.strip_prefix('.'))
            .unwrap_or(rule);
        bypass_authority(stripped)?;
    }
    Ok(())
}

/// Split a Windows-style `scheme=host:port;…` list into its HTTP and HTTPS
/// endpoints. A repeated or ambiguous entry is refused rather than guessed.
#[cfg(any(windows, test))]
fn parse_named_all(
    raw: &str,
) -> Result<(Option<ProxyEndpoint>, Option<ProxyEndpoint>), ProxyError> {
    let mut http = None;
    let mut https = None;
    let mut generic = None;
    for entry in raw
        .split(';')
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        match entry.split_once('=') {
            Some((protocol, endpoint)) => {
                let protocol = protocol.trim();
                if !protocol.eq_ignore_ascii_case("http") && !protocol.eq_ignore_ascii_case("https")
                {
                    // A SOCKS or FTP entry cannot be used by this transport.
                    continue;
                }
                let endpoint = parse_endpoint(endpoint.trim())?;
                let slot = if protocol.eq_ignore_ascii_case("http") {
                    &mut http
                } else {
                    &mut https
                };
                if slot.replace(endpoint).is_some() {
                    return Err(ProxyError::InvalidEndpoint);
                }
            }
            None => {
                if generic.replace(parse_endpoint(entry)?).is_some() {
                    return Err(ProxyError::InvalidEndpoint);
                }
            }
        }
    }
    let generic: Option<ProxyEndpoint> = generic;
    Ok((http.or(generic.clone()), https.or(generic)))
}

fn parse_endpoint(value: &str) -> Result<ProxyEndpoint, ProxyError> {
    value
        .to_owned()
        .try_into()
        .map_err(|_| ProxyError::InvalidEndpoint)
}

/// Comma-separated host rules with optional ports. IP literals are exact.
/// Domain suffixes use label boundaries. A single asterisk matches any host.
pub fn matches_bypass(target: &Target, rules: &str) -> Result<bool, ProxyError> {
    let mut matched = false;
    let target_host = target.host.trim_end_matches('.').to_ascii_lowercase();
    for rule in rules
        .split(',')
        .map(str::trim)
        .filter(|rule| !rule.is_empty())
    {
        if rule == "*" {
            matched = true;
            continue;
        }
        if rule.eq_ignore_ascii_case("<local>") {
            matched |= !target_host.contains(['.', ':']);
            continue;
        }
        let rule = rule
            .strip_prefix("*.")
            .or_else(|| rule.strip_prefix('.'))
            .unwrap_or(rule);
        let (host, port) = bypass_authority(rule)?;
        if port.is_some_and(|port| port != target.port) {
            continue;
        }
        if let Ok(address) = host.parse::<IpAddr>() {
            matched |= target_host.parse::<IpAddr>() == Ok(address);
        } else {
            let host = host.trim_end_matches('.').to_ascii_lowercase();
            matched |= target_host == host
                || target_host
                    .strip_suffix(&host)
                    .is_some_and(|label| label.ends_with('.'));
        }
    }
    Ok(matched)
}

fn bypass_authority(rule: &str) -> Result<(&str, Option<u16>), ProxyError> {
    let parse_port = |suffix: &str| {
        suffix
            .parse::<u16>()
            .ok()
            .filter(|port| *port != 0)
            .ok_or(ProxyError::InvalidBypass)
    };
    if rule.parse::<IpAddr>().is_ok() {
        return Ok((rule, None));
    }
    if let Some(ipv6) = rule.strip_prefix('[') {
        let (host, suffix) = ipv6.split_once(']').ok_or(ProxyError::InvalidBypass)?;
        host.parse::<std::net::Ipv6Addr>()
            .map_err(|_| ProxyError::InvalidBypass)?;
        let port = suffix.strip_prefix(':').map(parse_port).transpose()?;
        if !suffix.is_empty() && port.is_none() {
            return Err(ProxyError::InvalidBypass);
        }
        return Ok((host, port));
    }
    let (host, port) = match rule.split_once(':') {
        Some((host, suffix)) => (host, Some(parse_port(suffix)?)),
        None => (rule, None),
    };
    if host.trim_end_matches('.').is_empty()
        || !host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
    {
        return Err(ProxyError::InvalidBypass);
    }
    Ok((host, port))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve(
        settings: &ProxySettings,
        environment: &Environment,
        target: &Target,
        protected_loopback: bool,
    ) -> Result<Route, ProxyError> {
        resolve_with_test_report(
            settings,
            environment,
            target,
            protected_loopback,
            fixture_no_system_proxy(),
        )
    }

    #[test]
    fn loopback_never_reads_system_proxy_configuration() {
        let environment = Environment::new(
            Some("invalid proxy".into()),
            Some("invalid proxy".into()),
            "invalid bypass".into(),
        );
        for url in [
            "http://127.0.0.1:11434",
            "http://127.0.0.2:11434",
            "http://LOCALHOST.:11434",
            "http://[::1]:11434",
            "http://[::ffff:127.0.0.1]:11434",
        ] {
            let target = Target::parse(url).unwrap();
            for settings in [
                ProxySettings::System,
                ProxySettings::Environment,
                ProxySettings::Direct,
                ProxySettings::manual("proxy.invalid:8080", "").unwrap(),
            ] {
                assert_eq!(
                    resolve_with_system_route(&settings, &environment, &target, true, || {
                        panic!("local requests must not inspect system proxy settings")
                    }),
                    Ok(Route::Direct)
                );
            }
        }
    }

    #[test]
    fn a_remote_destination_cannot_claim_loopback_exemption() {
        let target = Target::parse("http://localhost.example.invalid").unwrap();
        assert_eq!(
            resolve_with_system_route(
                &ProxySettings::Direct,
                &Environment::default(),
                &target,
                true,
                || Ok(None)
            ),
            Err(ProxyError::LocalProxyDenied)
        );
        assert_eq!(
            resolve_with_system_route(
                &ProxySettings::System,
                &Environment::default(),
                &target,
                false,
                || Err(ProxyError::SystemUnavailable)
            ),
            Err(ProxyError::SystemUnavailable)
        );
    }

    #[test]
    fn static_system_proxy_remains_mandatory_for_remote_destinations() {
        let mut report = fixture_no_system_proxy();
        report.http = Some(parse_endpoint("proxy.invalid:8080").unwrap());
        let target = Target::parse("http://remote.invalid").unwrap();
        let environment = Environment::default();
        assert_eq!(
            resolve_with_test_report(
                &ProxySettings::Direct,
                &environment,
                &target,
                false,
                report.clone()
            ),
            Err(ProxyError::DirectDenied)
        );
        assert_eq!(
            resolve_with_test_report(
                &ProxySettings::System,
                &environment,
                &target,
                false,
                report.clone()
            ),
            Ok(Route::Http {
                endpoint: report.http.unwrap(),
                source: ProxySource::System,
            })
        );
    }

    #[test]
    fn environment_is_scheme_specific_and_cannot_be_replaced_by_manual_or_direct() {
        let env = Environment::new(
            Some("first.invalid:80".into()),
            Some("second.invalid:81".into()),
            "internal.example,[::1]:82".into(),
        );
        let target = Target::parse("https://external.invalid").unwrap();
        let Route::Http { endpoint, source } =
            resolve(&ProxySettings::Environment, &env, &target, false).unwrap()
        else {
            panic!("expected an environment proxy");
        };
        assert_eq!(endpoint.host(), "second.invalid");
        assert_eq!(source, ProxySource::Environment);
        assert_eq!(
            resolve(&ProxySettings::Direct, &env, &target, false),
            Err(ProxyError::DirectDenied)
        );
        let alternative = ProxySettings::manual("third.invalid:80", "*").unwrap();
        assert_eq!(
            resolve(&alternative, &env, &target, false),
            Err(ProxyError::OverrideDenied)
        );
        let allowed = Target::parse("http://team.internal.example").unwrap();
        assert_eq!(
            resolve(&ProxySettings::System, &env, &allowed, false),
            Ok(Route::Direct)
        );
        assert!(!matches_bypass(&target, "nal.invalid,*.example").unwrap());
        assert!(matches_bypass(&Target::parse("http://[::1]:82").unwrap(), "[::1]:82").unwrap());
        assert!(!matches_bypass(&Target::parse("http://[::1]:81").unwrap(), "[::1]:82").unwrap());
    }

    #[test]
    fn credentials_and_unsupported_bypass_syntax_are_rejected_without_echoing_input() {
        let env = Environment::new(
            Some("http://account:sensitive@proxy.invalid".into()),
            None,
            String::new(),
        );
        let error = resolve(
            &ProxySettings::Environment,
            &env,
            &Target::parse("http://example.invalid").unwrap(),
            false,
        )
        .unwrap_err();
        assert_eq!(error, ProxyError::InvalidEndpoint);
        assert!(!error.to_string().contains("sensitive"));
        assert!(ProxySettings::manual("http://user:pass@proxy.invalid", "").is_err());
        assert_eq!(
            matches_bypass(
                &Target::parse("http://example.invalid").unwrap(),
                "192.0.2.0/24"
            ),
            Err(ProxyError::InvalidBypass)
        );
    }
    #[test]
    fn supplied_report_resolution_keeps_automatic_proxy_fail_closed() {
        let target = Target::parse("https://remote.invalid").unwrap();
        let environment = Environment::default();
        let mut report = SystemProxyReport::none();
        report.auto = AutoProxy::PacConfigured;
        assert_eq!(
            resolve_with_report(
                &ProxySettings::manual("proxy.invalid:8080", "").unwrap(),
                &environment,
                &target,
                false,
                &report,
            ),
            Err(ProxyError::SystemAutoProxyUnsupported)
        );
        assert_eq!(
            resolve_with_report(
                &ProxySettings::Direct,
                &environment,
                &target,
                false,
                &SystemProxyReport::none(),
            ),
            Ok(Route::Direct)
        );
    }
}
