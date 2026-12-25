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

impl TryFrom<&str> for ProxyUrl {
    type Error = InvalidProxyEndpoint;
    fn try_from(value: &str) -> Result<Self, Self::Error> {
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
            ipv6.parse::<Ipv6Addr>().map_err(|_| InvalidProxyEndpoint)?;
            let port = if suffix.is_empty() {
                scheme.default_port()
            } else {
                port(suffix.strip_prefix(':').ok_or(InvalidProxyEndpoint)?)?
            };
            (ipv6.to_ascii_lowercase(), port)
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

impl ProxyUrl {
    pub fn canonical(&self) -> String {
        if self.host.contains(':') {
            format!("{}://[{}]:{}", self.scheme.as_str(), self.host, self.port)
        } else {
            format!("{}://{}:{}", self.scheme.as_str(), self.host, self.port)
        }
    }
}
