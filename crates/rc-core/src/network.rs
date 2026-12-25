//! Saved proxy preferences. Endpoint values cannot contain credentials.

use serde::{Deserialize, Serialize};
use std::net::Ipv6Addr;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ProxySettings {
    #[default]
    System,
    Environment,
    Direct,
    Manual {
        endpoint: ProxyEndpoint,
        #[serde(default)]
        bypass: String,
    },
}

impl ProxySettings {
    pub fn is_system(&self) -> bool {
        matches!(self, Self::System)
    }

    pub fn manual(endpoint: &str, bypass: &str) -> Result<Self, InvalidProxyEndpoint> {
        Ok(Self::Manual {
            endpoint: endpoint.to_owned().try_into()?,
            bypass: bypass.into(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ProxyEndpoint {
    host: String,
    port: u16,
}

impl ProxyEndpoint {
    pub fn host(&self) -> &str {
        &self.host
    }
    pub fn port(&self) -> u16 {
        self.port
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidProxyEndpoint;

impl std::fmt::Display for InvalidProxyEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("expected an HTTP proxy host and port without credentials or a path")
    }
}

impl TryFrom<String> for ProxyEndpoint {
    type Error = InvalidProxyEndpoint;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let value = value.trim().trim_end_matches('/');
        let authority = match value.split_once("://") {
            Some((scheme, authority)) if scheme.eq_ignore_ascii_case("http") => authority,
            Some(_) => return Err(InvalidProxyEndpoint),
            None => value,
        };
        let port = |text: &str| {
            text.parse::<u16>()
                .ok()
                .filter(|port| *port > 0)
                .ok_or(InvalidProxyEndpoint)
        };
        let (host, port) = if let Some(ipv6) = authority.strip_prefix('[') {
            let (host, suffix) = ipv6.split_once(']').ok_or(InvalidProxyEndpoint)?;
            host.parse::<Ipv6Addr>().map_err(|_| InvalidProxyEndpoint)?;
            let port = if suffix.is_empty() {
                80
            } else {
                port(suffix.strip_prefix(':').ok_or(InvalidProxyEndpoint)?)?
            };
            (host.to_owned(), port)
        } else {
            let (host, port) = match authority.split_once(':') {
                Some((host, suffix)) => (host, port(suffix)?),
                None => (authority, 80),
            };
            if host.is_empty()
                || !host
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
            {
                return Err(InvalidProxyEndpoint);
            }
            (host.to_ascii_lowercase(), port)
        };
        Ok(Self { host, port })
    }
}

impl std::fmt::Display for ProxyEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&String::from(self.clone()))
    }
}

impl From<ProxyEndpoint> for String {
    fn from(endpoint: ProxyEndpoint) -> Self {
        if endpoint.host.contains(':') {
            format!("http://[{}]:{}", endpoint.host, endpoint.port)
        } else {
            format!("http://{}:{}", endpoint.host, endpoint.port)
        }
    }
}

/// Proxy URL accepted by browser backends (HTTP, HTTPS tunnel or SOCKS5).
/// Normalized to lowercase scheme and host and an explicit port. Credentials,
/// paths, queries and fragments are rejected so secrets never reach argv/logs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyScheme {
    Http,
    Https,
    Socks5,
}

impl ProxyScheme {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
            Self::Socks5 => "socks5",
        }
    }
    pub fn default_port(self) -> u16 {
        match self {
            Self::Http => 80,
            Self::Https => 443,
            Self::Socks5 => 1080,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProxyUrl {
    pub scheme: ProxyScheme,
    pub host: String,
    pub port: u16,
}

impl std::str::FromStr for ProxyUrl {
    type Err = InvalidProxyEndpoint;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let value = value.trim();
        let (scheme, authority) = value.split_once("://").ok_or(InvalidProxyEndpoint)?;
        let scheme = if scheme.eq_ignore_ascii_case("http") {
            ProxyScheme::Http
        } else if scheme.eq_ignore_ascii_case("https") {
            ProxyScheme::Https
        } else if scheme.eq_ignore_ascii_case("socks5") {
            ProxyScheme::Socks5
        } else {
            return Err(InvalidProxyEndpoint);
        };
        if authority.is_empty()
            || authority.contains(['/', '?', '#', '@'])
            || authority
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(InvalidProxyEndpoint);
        }
        let port = |text: &str| {
            text.parse::<u16>()
                .ok()
                .filter(|port| *port > 0)
                .ok_or(InvalidProxyEndpoint)
        };
        let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
            let (ipv6, suffix) = rest.split_once(']').ok_or(InvalidProxyEndpoint)?;
            let address = ipv6.parse::<Ipv6Addr>().map_err(|_| InvalidProxyEndpoint)?;
            let port = if suffix.is_empty() {
                scheme.default_port()
            } else {
                port(suffix.strip_prefix(':').ok_or(InvalidProxyEndpoint)?)?
            };
            (address.to_string(), port)
        } else {
            let (host, port) = match authority.rsplit_once(':') {
                Some((host, suffix)) if !host.contains(':') => (host, port(suffix)?),
                Some(_) => return Err(InvalidProxyEndpoint),
                None => (authority, scheme.default_port()),
            };
            if host.is_empty()
                || host.len() > 253
                || !host
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
            {
                return Err(InvalidProxyEndpoint);
            }
            (host.to_ascii_lowercase(), port)
        };
        Ok(Self { scheme, host, port })
    }
}

impl TryFrom<&str> for ProxyUrl {
    type Error = InvalidProxyEndpoint;
    fn try_from(value: &str) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl ProxyUrl {
    pub fn canonical(&self) -> String {
        if self.host.contains(':') {
            format!("{}://[{}]:{}", self.scheme.as_str(), self.host, self.port)
        } else {
            format!("{}://{}:{}", self.scheme.as_str(), self.host, self.port)
        }
    }
}

/// The HTTP(S) schemes a browser origin can have.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OriginScheme {
    Http,
    Https,
}

impl OriginScheme {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            Self::Http => 80,
            Self::Https => 443,
        }
    }
}

/// A normalized browser origin: lowercase scheme and host, canonical IPv6 and
/// an explicit port. User credentials, paths, queries and fragments are not
/// part of an origin; a URL carrying credentials is refused rather than
/// silently stripped. Used for origin allow-lists and visual fixture checks.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct OriginKey {
    pub scheme: OriginScheme,
    pub host: String,
    pub port: u16,
}

impl OriginKey {
    pub fn parse(url: &str) -> Option<Self> {
        let url = url.trim();
        let (scheme, rest) = url.split_once("://")?;
        let scheme = if scheme.eq_ignore_ascii_case("http") {
            OriginScheme::Http
        } else if scheme.eq_ignore_ascii_case("https") {
            OriginScheme::Https
        } else {
            return None;
        };
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if authority.is_empty()
            || authority.contains('@')
            || authority.contains('\\')
            || authority
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
        {
            return None;
        }
        let port = |text: &str| text.parse::<u16>().ok().filter(|port| *port > 0).ok_or(());
        let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
            let (ipv6, suffix) = rest.split_once(']')?;
            let address = ipv6.parse::<Ipv6Addr>().ok()?;
            let port = if suffix.is_empty() {
                scheme.default_port()
            } else {
                port(suffix.strip_prefix(':')?).ok()?
            };
            (address.to_string(), port)
        } else {
            let (host, port) = match authority.rsplit_once(':') {
                Some((host, suffix)) if !host.contains(':') => (host, port(suffix).ok()?),
                Some(_) => return None,
                None => (authority, scheme.default_port()),
            };
            let host = host.strip_suffix('.').unwrap_or(host);
            if host.is_empty()
                || host.len() > 253
                || !host
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
            {
                return None;
            }
            (host.to_ascii_lowercase(), port)
        };
        Some(Self { scheme, host, port })
    }

    /// Canonical `scheme://host:port` form with brackets around IPv6 hosts.
    pub fn canonical(&self) -> String {
        if self.host.contains(':') {
            format!("{}://[{}]:{}", self.scheme.as_str(), self.host, self.port)
        } else {
            format!("{}://{}:{}", self.scheme.as_str(), self.host, self.port)
        }
    }

    /// True for localhost names and loopback address literals (including
    /// IPv4-mapped IPv6). Callers must still require an explicit test-session
    /// allowance before treating a loopback origin as approved.
    pub fn is_loopback(&self) -> bool {
        if self.host == "localhost" || self.host.ends_with(".localhost") {
            return true;
        }
        self.host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.to_canonical().is_loopback())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_url_normalizes_scheme_host_ipv6_and_default_ports() {
        let http = ProxyUrl::try_from("  HTTP://Proxy.Example:8080  ").unwrap();
        assert_eq!(http.scheme, ProxyScheme::Http);
        assert_eq!(http.host, "proxy.example");
        assert_eq!(http.port, 8080);
        assert_eq!(http.canonical(), "http://proxy.example:8080");

        let default_http = ProxyUrl::try_from("http://proxy.example").unwrap();
        assert_eq!(default_http.port, 80);
        assert_eq!(default_http.canonical(), "http://proxy.example:80");

        let https = ProxyUrl::try_from("HTTPS://Secure.Proxy").unwrap();
        assert_eq!(https.scheme, ProxyScheme::Https);
        assert_eq!(https.port, 443);
        assert_eq!(https.canonical(), "https://secure.proxy:443");

        let socks = ProxyUrl::try_from("socks5://[2001:0DB8:0000::0001]").unwrap();
        assert_eq!(socks.scheme, ProxyScheme::Socks5);
        assert_eq!(socks.port, 1080);
        assert_eq!(socks.canonical(), "socks5://[2001:db8::1]:1080");

        let explicit_v6 = ProxyUrl::try_from("http://[::1]:3128").unwrap();
        assert_eq!(explicit_v6.host, "::1");
        assert_eq!(explicit_v6.port, 3128);
        assert_eq!(explicit_v6.canonical(), "http://[::1]:3128");

        let v4_mapped = ProxyUrl::try_from("http://[::ffff:127.0.0.1]:8080").unwrap();
        assert_eq!(v4_mapped.canonical(), "http://[::ffff:127.0.0.1]:8080");
    }

    #[test]
    fn proxy_url_rejects_invalid_addresses_and_credentials() {
        for bad in [
            "",
            "   ",
            "proxy.example:8080",
            "ftp://proxy.example:21",
            "http://",
            "http://proxy.example:",
            "http://proxy.example:0",
            "http://proxy.example:65536",
            "http://proxy.example:abc",
            "http://proxy.example:8080/path",
            "http://proxy.example:8080?query=1",
            "http://proxy.example:8080#fragment",
            "http://user:secret@proxy.example:8080",
            "http://proxy.example:8080\n--flag",
            "http://proxy example:8080",
            "http://proxy[.example:8080",
            "http://2001:db8::1:8080",
            "http://[2001:db8::1",
            "http://[not-an-ip]:8080",
            "http://[::1]extra",
            "http://:8080",
            "http://proxy.example:8080:9090",
        ] {
            assert!(
                ProxyUrl::try_from(bad).is_err(),
                "proxy URL must be refused: {bad:?}"
            );
        }
        let long_host = format!("http://{}.example", "a".repeat(250));
        assert!(ProxyUrl::try_from(long_host.as_str()).is_err());
    }

    #[test]
    fn origin_key_normalizes_default_ports_ports_and_ipv6() {
        let plain = OriginKey::parse("HTTP://Example.COM/Path?q=1#frag").unwrap();
        assert_eq!(plain.scheme, OriginScheme::Http);
        assert_eq!(plain.host, "example.com");
        assert_eq!(plain.port, 80);
        assert_eq!(plain.canonical(), "http://example.com:80");

        let explicit_default = OriginKey::parse("http://example.com:80/other").unwrap();
        assert_eq!(explicit_default, plain);

        let https_default = OriginKey::parse("https://Example.com.:443").unwrap();
        assert_eq!(https_default.host, "example.com");
        assert_eq!(https_default.port, 443);
        assert_eq!(https_default.canonical(), "https://example.com:443");

        let custom = OriginKey::parse("https://example.com:8443/a").unwrap();
        assert_eq!(custom.port, 8443);
        assert_ne!(custom, https_default);

        let v6 = OriginKey::parse("http://[2001:0DB8:0:0::1]:8080/x").unwrap();
        assert_eq!(v6.host, "2001:db8::1");
        assert_eq!(v6.port, 8080);
        assert_eq!(v6.canonical(), "http://[2001:db8::1]:8080");

        let v6_default = OriginKey::parse("https://[::1]/").unwrap();
        assert_eq!(v6_default.port, 443);
        assert!(v6_default.is_loopback());
        assert_eq!(v6_default.canonical(), "https://[::1]:443");
        assert_ne!(v6_default, OriginKey::parse("http://[::1]/").unwrap());
    }

    #[test]
    fn origin_key_recognises_only_loopback_and_refuses_malformed_origins() {
        for loopback in [
            "http://localhost/",
            "http://sub.localhost/",
            "http://127.0.0.1:9000/",
            "http://[::1]:8080/",
            "http://[::ffff:127.0.0.1]/",
        ] {
            assert!(
                OriginKey::parse(loopback).unwrap().is_loopback(),
                "{loopback}"
            );
        }
        for remote in [
            "https://example.com/",
            "http://192.0.2.1/",
            "http://localhost.example.com/",
            "http://[2001:db8::1]/",
        ] {
            assert!(!OriginKey::parse(remote).unwrap().is_loopback(), "{remote}");
        }
        for bad in [
            "",
            "example.com",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "ftp://example.com/",
            "http://",
            "http:///",
            "http://user:secret@example.com/",
            "http://example.com:/",
            "http://example.com:0/",
            "http://example.com:65536/",
            "http://example.com:abc/",
            "http://exa mple.com/",
            "http://example.com\\path",
            "http://2001:db8::1/",
            "http://[2001:db8::1/",
            "http://[not-an-ip]/",
            "http://[::1]extra/",
            "http://:8080/",
            "http://./",
        ] {
            assert!(
                OriginKey::parse(bad).is_none(),
                "origin must be refused: {bad:?}"
            );
        }
    }
}
