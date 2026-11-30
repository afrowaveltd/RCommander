use super::ProxyError;
use crate::http::Target;
use rc_core::network::ProxyEndpoint;

/// Whether the platform asks for automatic proxy resolution.
///
/// Reported so the settings page can say so honestly. Neither is executed:
/// a PAC script is remote code and WPAD is an unauthenticated discovery
/// protocol, and both would decide destinations outside this application's
/// authorization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoProxy {
    /// No automatic configuration was found.
    None,
    /// A PAC script URL is configured.
    PacConfigured,
    /// Automatic discovery (WPAD/DHCP) is enabled.
    WpadEnabled,
}

/// What the platform's static proxy settings say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemProxyReport {
    /// True when this platform exposes static proxy settings to us.
    pub supported: bool,
    /// Automatic configuration that is reported but never executed.
    pub auto: AutoProxy,
    /// Static HTTP proxy, when one is configured.
    pub http: Option<ProxyEndpoint>,
    /// Static HTTPS proxy, when one is configured.
    pub https: Option<ProxyEndpoint>,
    /// Static bypass list.
    pub bypass: String,
    /// Plain-language notes for the settings page.
    pub notes: Vec<String>,
}

impl SystemProxyReport {
    /// A platform without readable static settings.
    fn unsupported() -> Self {
        SystemProxyReport {
            supported: false,
            auto: AutoProxy::None,
            http: None,
            https: None,
            bypass: String::new(),
            notes: vec![
                "this platform's static proxy settings are not read here; the proxy environment values are used instead"
                    .to_string(),
            ],
        }
    }
}

/// Read the platform's static proxy settings.
#[cfg(not(windows))]
pub fn inspect_system() -> Result<SystemProxyReport, ProxyError> {
    Ok(SystemProxyReport::unsupported())
}

/// Read WinHTTP's machine settings and the current user's static settings.
#[cfg(windows)]
pub fn inspect_system() -> Result<SystemProxyReport, ProxyError> {
    use std::ffi::c_void;
    use std::ptr::null_mut;

    #[repr(C)]
    struct Machine {
        access_type: u32,
        proxy: *mut u16,
        bypass: *mut u16,
    }

    #[repr(C)]
    struct User {
        auto_detect: i32,
        pac: *mut u16,
        proxy: *mut u16,
        bypass: *mut u16,
    }

    #[link(name = "winhttp")]
    unsafe extern "system" {
        fn WinHttpGetDefaultProxyConfiguration(config: *mut Machine) -> i32;
        fn WinHttpGetIEProxyConfigForCurrentUser(config: *mut User) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalFree(value: *mut c_void) -> *mut c_void;
    }

    fn take(value: *mut u16) -> Option<String> {
        if value.is_null() {
            return None;
        }
        // WinHTTP returns an allocated, nul-terminated buffer. Copy just its
        // contents and release the original with the documented allocator.
        unsafe {
            let mut length = 0;
            while *value.add(length) != 0 {
                length += 1;
            }
            let text = String::from_utf16_lossy(std::slice::from_raw_parts(value, length));
            let _ = GlobalFree(value.cast());
            Some(text)
        }
    }

    let mut machine = Machine {
        access_type: 0,
        proxy: null_mut(),
        bypass: null_mut(),
    };
    let read = unsafe { WinHttpGetDefaultProxyConfiguration(&mut machine) };
    let machine_proxy = take(machine.proxy);
    let machine_bypass = take(machine.bypass);
    if read == 0 {
        return Err(ProxyError::SystemUnavailable);
    }
    let mut report = SystemProxyReport {
        supported: true,
        auto: AutoProxy::None,
        http: None,
        https: None,
        bypass: machine_bypass.clone().unwrap_or_default(),
        notes: Vec::new(),
    };
    match machine.access_type {
        1 => {} // WINHTTP_ACCESS_TYPE_NO_PROXY
        3 => {
            // WINHTTP_ACCESS_TYPE_NAMED_PROXY
            let proxy = machine_proxy.ok_or(ProxyError::SystemUnavailable)?;
            let named = super::parse_named_all(&proxy)?;
            report.http = named.0;
            report.https = named.1;
        }
        _ => return Err(ProxyError::SystemUnavailable),
    }

    let mut user = User {
        auto_detect: 0,
        pac: null_mut(),
        proxy: null_mut(),
        bypass: null_mut(),
    };
    let read = unsafe { WinHttpGetIEProxyConfigForCurrentUser(&mut user) };
    let reason = std::io::Error::last_os_error().raw_os_error();
    let pac = take(user.pac);
    let user_proxy = take(user.proxy);
    let user_bypass = take(user.bypass);
    if read == 0 && reason != Some(2) {
        return Err(ProxyError::SystemUnavailable);
    }
    if pac.is_some_and(|url| !url.trim().is_empty()) {
        report.auto = AutoProxy::PacConfigured;
        report.notes.push(
            "an automatic configuration script (PAC) is configured; RCommander does not run scripts, so configure a proxy address here instead"
                .to_string(),
        );
    }
    if read != 0
        && let Some(proxy) = user_proxy.filter(|proxy| !proxy.trim().is_empty())
        && report.http.is_none()
        && report.https.is_none()
    {
        let named = super::parse_named_all(&proxy)?;
        report.http = named.0;
        report.https = named.1;
        if let Some(bypass) = user_bypass.filter(|bypass| !bypass.trim().is_empty()) {
            report.bypass = bypass;
        }
    }
    if read != 0 && user.auto_detect != 0 {
        report.auto = AutoProxy::WpadEnabled;
        report.notes.push(
            "automatic proxy discovery is enabled; RCommander does not perform discovery, so enter the proxy address explicitly"
                .to_string(),
        );
    }
    if !report.supported {
        report
            .notes
            .push("no static proxy setting was found".to_string());
    }
    Ok(report)
}

/// The route the static settings produce for one destination.
pub(super) fn route(target: &Target) -> Result<Option<Option<ProxyEndpoint>>, ProxyError> {
    route_from_report(inspect_system()?, target)
}

pub(super) fn route_from_report(
    report: SystemProxyReport,
    target: &Target,
) -> Result<Option<Option<ProxyEndpoint>>, ProxyError> {
    if !report.supported {
        return Ok(None);
    }
    if super::matches_bypass(target, &report.bypass.replace(';', ","))? {
        return Ok(Some(None));
    }
    let endpoint = if target.is_tls() {
        report.https.or(report.http)
    } else {
        report.http.or(report.https)
    };
    match endpoint {
        Some(endpoint) => Ok(Some(Some(endpoint))),
        None => match report.auto {
            // An automatic configuration decides destinations outside this
            // application; refuse instead of silently going direct.
            AutoProxy::PacConfigured | AutoProxy::WpadEnabled if !target.is_loopback() => {
                Err(ProxyError::SystemAutoProxyUnsupported)
            }
            _ => Ok(None),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::matches_bypass;

    #[test]
    fn a_named_proxy_is_scheme_specific_and_supports_label_bypass() {
        let (http, https) =
            super::super::parse_named_all("http=web-proxy.example:8080;https=tunnel.example:81")
                .unwrap();
        assert_eq!(http.unwrap().host(), "web-proxy.example");
        assert_eq!(https.unwrap().host(), "tunnel.example");

        let (generic, _) = super::super::parse_named_all("only.example:3128").unwrap();
        assert_eq!(generic.unwrap().port(), 3128);

        // Two generic entries and a repeated scheme are ambiguous, not a coin toss.
        assert!(super::super::parse_named_all("a.example:1;b.example:2").is_err());
        assert!(super::super::parse_named_all("http=a.example:1;http=b.example:2").is_err());
        assert!(
            matches_bypass(
                &Target::parse("https://internal.example").unwrap(),
                "*.example"
            )
            .unwrap()
        );
    }

    #[test]
    fn automatic_system_proxy_is_fail_closed_for_remote_destinations() {
        let remote = Target::parse("https://target.invalid").unwrap();
        let local = Target::parse("http://127.0.0.1:11434").unwrap();
        for auto in [AutoProxy::PacConfigured, AutoProxy::WpadEnabled] {
            let report = SystemProxyReport {
                supported: true,
                auto,
                http: None,
                https: None,
                bypass: String::new(),
                notes: Vec::new(),
            };
            assert_eq!(
                route_from_report(report.clone(), &remote),
                Err(ProxyError::SystemAutoProxyUnsupported)
            );
            assert_eq!(route_from_report(report, &local), Ok(None));
        }
    }

    #[test]
    fn this_platform_reports_its_system_settings_honestly() {
        let report = inspect_system().expect("a report, not a failure");
        if cfg!(windows) {
            assert!(report.supported);
        } else {
            assert!(!report.supported);
            assert!(!report.notes.is_empty());
        }
    }
}
