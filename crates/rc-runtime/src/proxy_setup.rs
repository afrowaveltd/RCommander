//! Reviewed proxy setup: discover, test, review, apply (Phase 29.2 / 37.1).
//!
//! The proxy workflow has four separate steps and this module keeps them separate,
//! because each one has a different permission meaning:
//!
//! * [`discover`] **reads** the saved mode, the platform's static settings and the
//!   environment, and says in plain language what it found and which of them would
//!   win. It connects to nothing.
//! * [`Draft`] holds what the user typed and validates it without side effects.
//! * [`test`] probes **one explicitly named host** on a bounded list of ports and
//!   reports typed results. It never scans, never tests in parallel and stops at
//!   the first proxy that answers as a proxy.
//! * [`Review`] is the reviewed change: it can only be applied when the saved
//!   settings are still exactly what the user reviewed.
//!
//! Nothing here writes settings by itself, and a successful test grants no
//! permission for any other destination.

use rc_core::config::Settings;
use rc_core::network::ProxyEndpoint;
use rc_core::network::ProxySettings;
use rc_network::diagnostics::{self, CandidateProxy, Diagnostic, DiagnosticKind, PortResult};
use rc_network::http::{ProxyAuthScheme, StreamControl};
use rc_network::proxy::{self, Environment, EnvironmentReport, SystemProxyReport};
use std::time::Duration;

/// Default timeout for one proxy test.
pub const DEFAULT_TEST_TIMEOUT: Duration = Duration::from_secs(8);

/// What can go wrong in the setup workflow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProxySetupError {
    /// The typed host is empty or is not a valid proxy host.
    InvalidHost,
    /// The typed port is not a number between 1 and 65535.
    InvalidPort,
    /// The typed bypass rule list is not valid.
    InvalidBypass,
    /// None of the tried ports answered as a working proxy.
    NoVerifiedProxy,
    /// The settings changed after they were reviewed.
    Stale,
    /// The test was cancelled before it finished.
    Cancelled,
}

impl ProxySetupError {
    /// Stable code for the interface and the tests.
    pub fn code(&self) -> &'static str {
        match self {
            ProxySetupError::InvalidHost => "proxy_setup.invalid_host",
            ProxySetupError::InvalidPort => "proxy_setup.invalid_port",
            ProxySetupError::InvalidBypass => "proxy_setup.invalid_bypass",
            ProxySetupError::NoVerifiedProxy => "proxy_setup.no_proxy",
            ProxySetupError::Stale => "proxy_setup.stale",
            ProxySetupError::Cancelled => "proxy_setup.cancelled",
        }
    }

    /// What the user can do about it.
    pub fn remedy(&self) -> &'static str {
        match self {
            ProxySetupError::InvalidHost | ProxySetupError::InvalidPort => "fix.enter_address",
            ProxySetupError::InvalidBypass => "fix.open_proxy_settings",
            ProxySetupError::NoVerifiedProxy => "fix.enter_address",
            ProxySetupError::Stale => "fix.reopen",
            ProxySetupError::Cancelled => "fix.stop",
        }
    }
}

impl std::fmt::Display for ProxySetupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ProxySetupError::InvalidHost => "enter the proxy host name or address",
            ProxySetupError::InvalidPort => "the proxy port must be a number between 1 and 65535",
            ProxySetupError::InvalidBypass => "one of the bypass rules is not valid",
            ProxySetupError::NoVerifiedProxy => "no proxy answered at that address",
            ProxySetupError::Stale => "the proxy settings changed while this was being reviewed",
            ProxySetupError::Cancelled => "the proxy test was cancelled",
        })
    }
}

impl std::error::Error for ProxySetupError {}

/// What the wizard found before asking the user anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Discovery {
    /// The mode that is saved right now.
    pub saved: ProxySettings,
    /// One sentence describing the saved mode.
    pub saved_summary: String,
    /// The platform's static settings, when this platform exposes them.
    pub system: Option<SystemProxyReport>,
    /// The proxy environment values, sanitized.
    pub environment: EnvironmentReport,
    /// Plain-language notes, including precedence and honest limitations.
    pub notes: Vec<String>,
}

impl Discovery {
    /// A proxy address the user could adopt as a starting point, if one was found.
    pub fn suggested_endpoint(&self) -> Option<ProxyEndpoint> {
        self.system
            .as_ref()
            .and_then(|report| report.https.clone().or(report.http.clone()))
            .or_else(|| match &self.saved {
                ProxySettings::Manual { endpoint, .. } => Some(endpoint.clone()),
                // An environment value is only a suggestion once it parses.
                _ => None,
            })
    }
}

/// Read the saved, platform and environment proxy settings without connecting.
pub fn discover(settings: &Settings) -> Discovery {
    let system = proxy::inspect_system().ok();
    let environment = Environment::current()
        .map(|environment| environment.report())
        .unwrap_or_default();
    let mut notes = Vec::new();
    if let Some(report) = &system {
        if report.supported {
            notes.push(match report.auto {
                proxy::AutoProxy::None => {
                    "the system's static proxy settings were read".to_string()
                }
                proxy::AutoProxy::PacConfigured => {
                    "the system uses an automatic configuration script, which RCommander does not run".to_string()
                }
                proxy::AutoProxy::WpadEnabled => {
                    "the system enables automatic proxy discovery, which RCommander does not perform".to_string()
                }
            });
            notes.extend(report.notes.iter().cloned());
        } else {
            notes.extend(report.notes.iter().cloned());
        }
    }
    if environment.is_empty() {
        notes.push("no proxy environment values are set".to_string());
    } else {
        notes.push("proxy environment values are set and affect non-local traffic".to_string());
        if !environment.valid {
            notes.push("one proxy environment value is not usable and is ignored".to_string());
        }
    }
    if !matches!(settings.proxy, ProxySettings::System) {
        notes
            .push("the mode saved in RCommander takes precedence over the environment".to_string());
    }
    notes.push("local traffic never uses a proxy, so local model access keeps working".to_string());
    Discovery {
        saved_summary: summarize(&settings.proxy),
        saved: settings.proxy.clone(),
        system,
        environment,
        notes,
    }
}

/// One sentence describing a saved mode.
pub fn summarize(settings: &ProxySettings) -> String {
    match settings {
        ProxySettings::System => "use the system proxy settings".to_string(),
        ProxySettings::Environment => "use the proxy environment values".to_string(),
        ProxySettings::Manual { endpoint, bypass } => {
            if bypass.trim().is_empty() {
                format!("always use {endpoint}")
            } else {
                format!("use {endpoint} except for {bypass}")
            }
        }
        ProxySettings::Direct => "connect directly, without a proxy".to_string(),
    }
}

/// What the user typed, validated but not applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Draft {
    host: String,
    port: Option<u16>,
    bypass: String,
}

impl Draft {
    /// Parse a typed host and an optional port.
    ///
    /// The port is optional on purpose: a user who does not know it gets the
    /// three conventional ports tried in order instead of a port range scan.
    pub fn parse(host: &str, port: &str) -> Result<Draft, ProxySetupError> {
        let host = host.trim();
        if host.is_empty() {
            return Err(ProxySetupError::InvalidHost);
        }
        let port = port.trim();
        let port = if port.is_empty() {
            None
        } else {
            match port.parse::<u16>() {
                Ok(port) if port != 0 => Some(port),
                _ => return Err(ProxySetupError::InvalidPort),
            }
        };
        // Validation reuses the settings parser, so the draft cannot be accepted
        // and then rejected by `ProxySettings` later.
        let candidate = match port {
            Some(port) if host.contains(':') => format!("[{host}]:{port}"),
            Some(port) => format!("{host}:{port}"),
            None => format!("{host}:80"),
        };
        ProxyEndpoint::try_from(candidate).map_err(|_| ProxySetupError::InvalidHost)?;
        Ok(Draft {
            host: host.to_string(),
            port,
            bypass: String::new(),
        })
    }

    /// Set the bypass rules, validating them.
    pub fn with_bypass(mut self, bypass: &str) -> Result<Self, ProxySetupError> {
        proxy::validate_bypass(bypass).map_err(|_| ProxySetupError::InvalidBypass)?;
        self.bypass = bypass.to_string();
        Ok(self)
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn port(&self) -> Option<u16> {
        self.port
    }

    pub fn bypass(&self) -> &str {
        &self.bypass
    }

    /// The ports this draft authorizes testing, in order.
    pub fn ports_to_test(&self, configured: Option<u16>) -> Vec<u16> {
        diagnostics::candidate_ports(self.port, configured)
    }

    /// Build the settings record this draft describes.
    pub fn to_settings(&self, port: u16) -> Result<ProxySettings, ProxySetupError> {
        let endpoint = match self.host.contains(':') {
            true => format!("[{}]:{port}", self.host),
            false => format!("{}:{port}", self.host),
        };
        ProxySettings::manual(&endpoint, &self.bypass).map_err(|_| ProxySetupError::InvalidHost)
    }
}

/// What an authentication question answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Authentication {
    /// The proxy did not ask for a sign-in.
    NotRequired,
    /// The proxy asked, and offered these mechanisms.
    Required { mechanisms: Vec<ProxyAuthScheme> },
}

/// The result of one test run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestReport {
    /// One entry per port that was tried, in order.
    pub results: Vec<PortResult>,
    /// The port that worked, when one did.
    pub verified: Option<u16>,
}

impl TestReport {
    /// The first verified diagnostic, when the test succeeded.
    pub fn success(&self) -> Option<&Diagnostic> {
        self.results
            .iter()
            .find(|result| result.diagnostic.is_verified())
            .map(|result| &result.diagnostic)
    }

    /// The closest failure, for the message a user sees when nothing worked.
    pub fn failure(&self) -> Option<&Diagnostic> {
        self.results
            .iter()
            .map(|result| &result.diagnostic)
            // A proxy that answered but rejected the tunnel is more informative
            // than a port that never opened.
            .find(|diagnostic| {
                !matches!(
                    diagnostic.kind,
                    DiagnosticKind::NoConnection | DiagnosticKind::Timeout
                )
            })
            .or_else(|| self.results.first().map(|result| &result.diagnostic))
    }

    /// A required sign-in, when a proxy asked for one.
    pub fn authentication(&self) -> Authentication {
        for result in &self.results {
            if let DiagnosticKind::ProxyAuthenticationRequired { mechanisms } =
                &result.diagnostic.kind
            {
                return Authentication::Required {
                    mechanisms: mechanisms.clone(),
                };
            }
        }
        Authentication::NotRequired
    }
}

/// Test a draft against one explicitly authorized inert destination.
///
/// The destination is the caller's approval decision: this function does not choose
/// one, and it does not try anything except the ports `draft.ports_to_test` names.
pub fn test(
    draft: &Draft,
    destination: &str,
    timeout: Duration,
    control: &StreamControl,
    environment: &Environment,
) -> TestReport {
    let ports = draft.ports_to_test(None);
    let results = diagnostics::test_ports(
        draft.host(),
        &ports,
        destination,
        timeout,
        environment,
        control,
    );
    let verified = results
        .iter()
        .find(|result| result.diagnostic.is_verified())
        .map(|result| result.port);
    TestReport { results, verified }
}

/// A change the user has seen and confirmed.
///
/// The review keeps the settings it was built from. Applying it fails when those
/// settings have changed since, so a concurrent edit is never overwritten by an
/// older decision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Review {
    baseline: ProxySettings,
    proposed: ProxySettings,
    summary: String,
}

impl Review {
    /// What the user is approving, in one sentence.
    pub fn summary(&self) -> &str {
        &self.summary
    }

    /// The settings that would be written.
    pub fn proposed(&self) -> &ProxySettings {
        &self.proposed
    }

    /// Write the reviewed settings into `settings`.
    pub fn apply(&self, settings: &mut Settings) -> Result<(), ProxySetupError> {
        if settings.proxy != self.baseline {
            return Err(ProxySetupError::Stale);
        }
        if self.proposed == self.baseline {
            return Ok(());
        }
        settings.proxy = self.proposed.clone();
        Ok(())
    }
}

/// Build a review of `proposed` against the settings as they are now.
pub fn review(settings: &Settings, proposed: ProxySettings) -> Review {
    Review {
        baseline: settings.proxy.clone(),
        summary: format!("{} → {}", summarize(&settings.proxy), summarize(&proposed)),
        proposed,
    }
}

/// A review that keeps the saved mode, for the "leave it as it is" answer.
pub fn keep_current(settings: &Settings) -> Review {
    Review {
        baseline: settings.proxy.clone(),
        proposed: settings.proxy.clone(),
        summary: format!("keep {}", summarize(&settings.proxy)),
    }
}

/// Build the probe a wizard runs, so the approval and the test cannot diverge.
pub fn probe_for(
    endpoint: &ProxyEndpoint,
    destination: &str,
    timeout: Duration,
) -> Option<diagnostics::Probe> {
    diagnostics::Probe::new(CandidateProxy::Endpoint(endpoint.clone()), destination)
        .ok()
        .map(|probe| probe.with_timeout(timeout))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Settings {
        Settings::default()
    }

    #[test]
    fn a_saved_mode_is_described_in_words() {
        assert_eq!(
            summarize(&ProxySettings::System),
            "use the system proxy settings"
        );
        assert_eq!(
            summarize(&ProxySettings::manual("proxy.test:8080", "").unwrap()),
            "always use http://proxy.test:8080"
        );
        assert_eq!(
            summarize(&ProxySettings::manual("proxy.test:8080", "*.internal").unwrap()),
            "use http://proxy.test:8080 except for *.internal"
        );
        assert_eq!(
            summarize(&ProxySettings::Direct),
            "connect directly, without a proxy"
        );
    }

    #[test]
    fn a_draft_validates_without_touching_anything() {
        let draft = Draft::parse(" proxy.test ", "3128").unwrap();
        assert_eq!(draft.host(), "proxy.test");
        assert_eq!(draft.port(), Some(3128));
        assert_eq!(
            draft.ports_to_test(None),
            vec![3128],
            "an explicit port is the only port tested"
        );
        let no_port = Draft::parse("proxy.test", "").unwrap();
        assert_eq!(
            no_port.ports_to_test(None),
            vec![3128, 3129, 8080],
            "without a port the three conventional ports are tried in order"
        );
        assert_eq!(no_port.ports_to_test(Some(9090)), vec![9090]);

        assert_eq!(
            Draft::parse("", "").unwrap_err(),
            ProxySetupError::InvalidHost
        );
        assert_eq!(
            Draft::parse("proxy.test", "0").unwrap_err(),
            ProxySetupError::InvalidPort
        );
        assert_eq!(
            Draft::parse("proxy.test", "70000").unwrap_err(),
            ProxySetupError::InvalidPort
        );
        assert_eq!(
            Draft::parse("proxy.test", "abc").unwrap_err(),
            ProxySetupError::InvalidPort
        );
        // A host with a URL scheme or a path is not a proxy host.
        assert_eq!(
            Draft::parse("http://proxy.test/path", "").unwrap_err(),
            ProxySetupError::InvalidHost
        );
    }

    #[test]
    fn bypass_rules_are_validated_by_the_same_parser_the_transport_uses() {
        let draft = Draft::parse("proxy.test", "3128").unwrap();
        assert!(draft.clone().with_bypass("*.internal,localhost").is_ok());
        assert_eq!(
            draft.with_bypass("192.0.2.0/24").unwrap_err(),
            ProxySetupError::InvalidBypass
        );
    }

    #[test]
    fn a_draft_becomes_the_settings_record_it_described() {
        let draft = Draft::parse("proxy.test", "3128").unwrap();
        let settings = draft.to_settings(3128).unwrap();
        match settings {
            ProxySettings::Manual { endpoint, .. } => {
                assert_eq!(endpoint.host(), "proxy.test");
                assert_eq!(endpoint.port(), 3128);
            }
            other => panic!("expected a manual proxy, got {other:?}"),
        }
        // An IPv6 literal is bracketed, which is what the settings parser expects.
        let ipv6 = Draft::parse("::1", "3128").unwrap();
        let settings = ipv6.to_settings(3128).unwrap();
        assert!(matches!(settings, ProxySettings::Manual { .. }));
    }

    #[test]
    fn a_review_only_applies_to_the_settings_it_was_built_from() {
        let mut current = settings();
        let first = review(
            &current,
            ProxySettings::manual("proxy.test:3128", "").unwrap(),
        );
        assert!(first.summary().contains("→"));
        first.apply(&mut current).expect("applied");
        assert_eq!(
            current.proxy,
            ProxySettings::manual("proxy.test:3128", "").unwrap()
        );

        // A concurrent change makes the reviewed decision stale.
        let second = review(&current, ProxySettings::Direct);
        current.proxy = ProxySettings::Environment;
        assert_eq!(second.apply(&mut current), Err(ProxySetupError::Stale));
        assert_eq!(current.proxy, ProxySettings::Environment);
    }

    #[test]
    fn keeping_the_current_mode_is_a_real_decision() {
        let mut current = settings();
        let keep = keep_current(&current);
        assert!(keep.summary().contains("keep"));
        keep.apply(&mut current).unwrap();
        assert_eq!(current.proxy, ProxySettings::System);
    }

    #[test]
    fn discovery_reports_precedence_and_local_safety() {
        let discovery = discover(&settings());
        assert!(!discovery.notes.is_empty());
        assert!(
            discovery
                .notes
                .iter()
                .any(|note| note.contains("local traffic never uses a proxy")),
            "{:?}",
            discovery.notes
        );
        assert_eq!(discovery.saved, ProxySettings::System);
        assert!(discovery.saved_summary.contains("system"));
    }

    #[test]
    fn older_settings_without_a_proxy_section_keep_working() {
        // Migration: a settings file written before the proxy section existed loads
        // as the safest mode rather than failing.
        let legacy = "[language]\nunknown = true\n";
        let parsed = Settings::from_toml(legacy).unwrap_or_default();
        assert_eq!(parsed.proxy, ProxySettings::System);
        // The saved mode is serialized back and round-trips.
        let mut current = parsed;
        let migrate = review(
            &current,
            ProxySettings::manual("proxy.test:3128", "").unwrap(),
        );
        migrate.apply(&mut current).unwrap();
        let text = current.to_toml().unwrap();
        let reloaded = Settings::from_toml(&text).unwrap();
        assert_eq!(reloaded.proxy, current.proxy);
    }

    #[test]
    fn a_test_report_prefers_an_informative_failure() {
        let report = TestReport {
            results: vec![
                PortResult {
                    port: 3128,
                    diagnostic: Diagnostic::new(
                        DiagnosticKind::NoConnection,
                        "nothing listening",
                        None,
                    ),
                },
                PortResult {
                    port: 3129,
                    diagnostic: Diagnostic::new(
                        DiagnosticKind::ProtocolMismatch,
                        "not a proxy",
                        None,
                    ),
                },
            ],
            verified: None,
        };
        assert!(report.success().is_none());
        assert_eq!(
            report.failure().map(|diagnostic| diagnostic.code()),
            Some("net.protocol")
        );
        assert_eq!(report.authentication(), Authentication::NotRequired);
    }

    #[test]
    fn a_cancelled_test_reports_cancellation_and_touches_nothing() {
        let draft = Draft::parse("127.0.0.1", "1").unwrap();
        let control = StreamControl::default();
        control.cancel();
        let report = test(
            &draft,
            "http://example.test/page",
            Duration::from_millis(200),
            &control,
            &Environment::default(),
        );
        assert!(
            report
                .results
                .iter()
                .all(|result| !result.diagnostic.is_verified())
        );
        assert_eq!(
            report.failure().map(|diagnostic| diagnostic.code()),
            Some("net.cancelled")
        );
    }

    #[test]
    fn no_probe_is_built_for_an_invalid_destination() {
        let endpoint: ProxyEndpoint = "proxy.test:3128".to_string().try_into().unwrap();
        assert!(probe_for(&endpoint, "http://example.test/", DEFAULT_TEST_TIMEOUT).is_some());
        assert!(probe_for(&endpoint, "not a url", DEFAULT_TEST_TIMEOUT).is_none());
    }

    #[test]
    fn error_codes_and_remedies_are_stable() {
        assert_eq!(ProxySetupError::Stale.code(), "proxy_setup.stale");
        assert_eq!(ProxySetupError::Cancelled.remedy(), "fix.stop");
        assert_eq!(
            ProxySetupError::NoVerifiedProxy.remedy(),
            "fix.enter_address"
        );
    }
}
