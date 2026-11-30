//! Normalized logical destinations and origin scopes (Phase 37.1).
//!
//! Authorization is bound to a *logical destination*: scheme, normalized host,
//! port and request target. Normalizing first means that two spellings of the
//! same destination cannot be treated as two different permissions, and that a
//! spelling which hides the real address (`2130706433`, `127.1`, `0177.0.0.1`,
//! `[::ffff:127.0.0.1]`) is reduced to the address it actually names before any
//! decision is made.
//!
//! Credentials never belong in a URL, and a URL carrying them is refused rather
//! than silently stripped: silently stripping would make a mistyped
//! `https://user:pass@host/` look authorized and would put the secret in a log.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// The protocols the shared transport speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scheme {
    Http,
    Https,
}

impl Scheme {
    pub fn as_str(self) -> &'static str {
        match self {
            Scheme::Http => "http",
            Scheme::Https => "https",
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            Scheme::Http => 80,
            Scheme::Https => 443,
        }
    }

    pub fn is_tls(self) -> bool {
        matches!(self, Scheme::Https)
    }
}

/// Why a destination string was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DestinationError {
    Empty,
    /// The URL has no `http://` or `https://` scheme.
    MissingScheme,
    /// A scheme other than `http` or `https`.
    UnsupportedScheme,
    /// Control characters, spaces, backslashes or similar in the URL.
    InvalidCharacters,
    /// A `user:password@host` authority, or a `#fragment`.
    CredentialsOrFragment,
    /// The host is empty, over-long or has an invalid label.
    InvalidHost,
    /// A numeric host in an alternate notation that is not a valid address.
    AmbiguousNumericHost,
    /// The port is missing, zero or out of range.
    InvalidPort,
    /// A path that does not start with `/`, or a `//` prefix.
    InvalidPath,
    /// A query string with characters that cannot be sent.
    InvalidQuery,
    /// TLS is not available on this platform.
    TlsUnsupported,
}

impl DestinationError {
    pub fn code(self) -> &'static str {
        match self {
            DestinationError::Empty => "destination.empty",
            DestinationError::MissingScheme => "destination.missing_scheme",
            DestinationError::UnsupportedScheme => "destination.unsupported_scheme",
            DestinationError::InvalidCharacters => "destination.invalid_characters",
            DestinationError::CredentialsOrFragment => "destination.credentials",
            DestinationError::InvalidHost => "destination.invalid_host",
            DestinationError::AmbiguousNumericHost => "destination.ambiguous_host",
            DestinationError::InvalidPort => "destination.invalid_port",
            DestinationError::InvalidPath => "destination.invalid_path",
            DestinationError::InvalidQuery => "destination.invalid_query",
            DestinationError::TlsUnsupported => "destination.tls_unsupported",
        }
    }
}

impl std::fmt::Display for DestinationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            DestinationError::Empty => "the destination is empty",
            DestinationError::MissingScheme => {
                "the destination needs an explicit http:// or https:// scheme"
            }
            DestinationError::UnsupportedScheme => {
                "only http:// and https:// destinations are supported"
            }
            DestinationError::InvalidCharacters => {
                "the destination contains characters that cannot be sent"
            }
            DestinationError::CredentialsOrFragment => {
                "a destination must not carry credentials or a fragment"
            }
            DestinationError::InvalidHost => "the destination host is not a valid host name",
            DestinationError::AmbiguousNumericHost => {
                "the destination host looks numeric but is not a valid address"
            }
            DestinationError::InvalidPort => "the destination port is not valid",
            DestinationError::InvalidPath => "the destination path is not valid",
            DestinationError::InvalidQuery => "the destination query is not valid",
            DestinationError::TlsUnsupported => "HTTPS is not supported on this platform",
        })
    }
}

impl std::error::Error for DestinationError {}

/// A normalized host: either a validated DNS name or an address literal.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Host {
    /// Lower-case ASCII DNS name without a trailing dot.
    Name(String),
    Address(IpAddr),
}

impl Host {
    /// The text form used in a URL authority and in `Host:` headers.
    pub fn as_str(&self) -> String {
        match self {
            Host::Name(name) => name.clone(),
            Host::Address(address) => address.to_string(),
        }
    }

    /// True for `localhost` and the RFC 6761 `.localhost` tree, which resolve on
    /// the device without asking a resolver.
    pub fn is_localhost(&self) -> bool {
        match self {
            Host::Name(name) => name == "localhost" || name.ends_with(".localhost"),
            Host::Address(address) => address.to_canonical().is_loopback(),
        }
    }

    pub fn as_ip(&self) -> Option<IpAddr> {
        match self {
            Host::Address(address) => Some(*address),
            Host::Name(_) => None,
        }
    }
}

/// Parse and normalize a host, including alternate numeric notations.
pub fn parse_host(text: &str) -> Result<Host, DestinationError> {
    if text.is_empty() || text.len() > 253 {
        return Err(DestinationError::InvalidHost);
    }
    if let Ok(address) = text.parse::<IpAddr>() {
        return Ok(Host::Address(address));
    }
    if let Some(address) = alternate_ipv4(text) {
        return Ok(Host::Address(address));
    }
    if looks_numeric(text) {
        return Err(DestinationError::AmbiguousNumericHost);
    }
    let trimmed = text.strip_suffix('.').unwrap_or(text);
    if trimmed.is_empty() {
        return Err(DestinationError::InvalidHost);
    }
    let mut normalized = String::with_capacity(trimmed.len());
    for (index, label) in trimmed.split('.').enumerate() {
        if index > 0 {
            normalized.push('.');
        }
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err(DestinationError::InvalidHost);
        }
        normalized.push_str(&label.to_ascii_lowercase());
    }
    Ok(Host::Name(normalized))
}

/// True when the text only contains characters used by numeric host notations.
fn looks_numeric(text: &str) -> bool {
    text.starts_with(|character: char| character.is_ascii_digit())
        && text.bytes().all(|byte| {
            byte.is_ascii_digit() || matches!(byte, b'.' | b'x' | b'X' | b'a'..=b'f' | b'A'..=b'F')
        })
        && text
            .bytes()
            .any(|byte| byte == b'.' || byte.is_ascii_digit())
}

/// Parse the `inet_aton`-style notations that are equivalent to a dotted quad:
/// a single integer, `a.b`, `a.b.c` and `a.b.c.d`, with decimal, octal (`0…`)
/// and hexadecimal (`0x…`) parts.
///
/// These forms must be recognized, because a resolver is not involved when the
/// text is already an address, and treating `2130706433` as a name would hide a
/// loopback destination from the zone check.
fn alternate_ipv4(text: &str) -> Option<IpAddr> {
    let parts: Vec<&str> = text.split('.').collect();
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    let mut values = Vec::with_capacity(parts.len());
    for part in &parts {
        values.push(parse_number(part)?);
    }
    let address = match values.len() {
        1 => {
            let value = values[0];
            if value > u32::MAX as u64 {
                return None;
            }
            Ipv4Addr::from(value as u32)
        }
        2 => {
            let [high, low] = [values[0], values[1]];
            if high > u8::MAX as u64 || low > 0x00ff_ffff {
                return None;
            }
            let value = ((high as u32) << 24) | low as u32;
            Ipv4Addr::from(value)
        }
        3 => {
            let [a, b, c] = [values[0], values[1], values[2]];
            if a > u8::MAX as u64 || b > u8::MAX as u64 || c > 0xffff {
                return None;
            }
            let value = ((a as u32) << 24) | ((b as u32) << 16) | c as u32;
            Ipv4Addr::from(value)
        }
        _ => {
            let mut octets = [0u8; 4];
            for (index, value) in values.iter().enumerate() {
                if *value > u8::MAX as u64 {
                    return None;
                }
                octets[index] = *value as u8;
            }
            Ipv4Addr::from(octets)
        }
    };
    Some(IpAddr::V4(address))
}

fn parse_number(part: &str) -> Option<u64> {
    if part.is_empty() || part.len() > 12 {
        return None;
    }
    let (digits, radix) =
        if let Some(hex) = part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
            (hex, 16)
        } else if part.len() > 1 && part.starts_with('0') {
            (&part[1..], 8)
        } else {
            (part, 10)
        };
    if digits.is_empty() {
        return None;
    }
    u64::from_str_radix(digits, radix).ok()
}

/// One normalized HTTP(S) destination.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogicalDestination {
    scheme: Scheme,
    host: Host,
    port: u16,
    path: String,
    query: Option<String>,
}

impl LogicalDestination {
    /// Parse and normalize a full URL.
    pub fn parse(url: &str) -> Result<Self, DestinationError> {
        let url = url.trim();
        if url.is_empty() {
            return Err(DestinationError::Empty);
        }
        if url.bytes().any(|byte| {
            byte < 0x21
                || byte == 0x7f
                || byte == b'\\'
                || byte == b'"'
                || byte == b'<'
                || byte == b'>'
        }) {
            return Err(DestinationError::InvalidCharacters);
        }
        if url.contains('#') {
            return Err(DestinationError::CredentialsOrFragment);
        }
        let (scheme, rest) = match url.split_once("://") {
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("http") => (Scheme::Http, rest),
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("https") => (Scheme::Https, rest),
            Some(_) => return Err(DestinationError::UnsupportedScheme),
            None => return Err(DestinationError::MissingScheme),
        };
        if scheme.is_tls()
            && !cfg!(any(
                target_os = "linux",
                target_os = "windows",
                target_os = "macos"
            ))
        {
            return Err(DestinationError::TlsUnsupported);
        }
        let (authority, tail) = split_authority(rest);
        if authority.is_empty() {
            return Err(DestinationError::InvalidHost);
        }
        if authority.contains('@') {
            return Err(DestinationError::CredentialsOrFragment);
        }
        let (host_text, port) = split_authority_port(authority, scheme)?;
        let host = parse_host(host_text)?;
        let (path, query) = split_target(tail)?;
        Ok(LogicalDestination {
            scheme,
            host,
            port,
            path,
            query,
        })
    }

    /// Rebuild a destination from its parts, which is what an adapter does after
    /// it composes a request path.
    pub fn from_parts(
        scheme: Scheme,
        host: Host,
        port: u16,
        path: &str,
        query: Option<&str>,
    ) -> Result<Self, DestinationError> {
        if port == 0 {
            return Err(DestinationError::InvalidPort);
        }
        let path = normalize_path(path)?;
        let query = query.map(normalize_query).transpose()?;
        Ok(LogicalDestination {
            scheme,
            host,
            port,
            path,
            query,
        })
    }

    pub fn scheme(&self) -> Scheme {
        self.scheme
    }

    pub fn host(&self) -> &Host {
        &self.host
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn query(&self) -> Option<&str> {
        self.query.as_deref()
    }

    /// The request target sent on the wire: path plus query.
    pub fn request_target(&self) -> String {
        match &self.query {
            Some(query) => format!("{}?{query}", self.path),
            None => self.path.clone(),
        }
    }

    /// `scheme://host[:port]` for the transport's base target.
    pub fn origin(&self) -> String {
        format!("{}://{}", self.scheme.as_str(), self.origin_authority())
    }

    /// `host[:port]` with IPv6 brackets and no default port.
    pub fn origin_authority(&self) -> String {
        let host = self.host.as_str();
        let host = if host.contains(':') {
            format!("[{host}]")
        } else {
            host
        };
        if self.port == self.scheme.default_port() {
            host
        } else {
            format!("{host}:{}", self.port)
        }
    }

    /// The canonical text form used in audit records and diagnostics.
    pub fn normalized(&self) -> String {
        format!("{}{}", self.origin(), self.request_target())
    }

    /// Portable form for calling tools and storing references.
    pub fn is_tls(&self) -> bool {
        self.scheme.is_tls()
    }
}

impl std::fmt::Display for LogicalDestination {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.normalized())
    }
}

fn split_authority(rest: &str) -> (&str, &str) {
    match rest.find(['/', '?']) {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    }
}

fn split_authority_port(authority: &str, scheme: Scheme) -> Result<(&str, u16), DestinationError> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, tail) = rest.split_once(']').ok_or(DestinationError::InvalidHost)?;
        host.parse::<Ipv6Addr>()
            .map_err(|_| DestinationError::InvalidHost)?;
        let port = match tail {
            "" => scheme.default_port(),
            _ => parse_port(
                tail.strip_prefix(':')
                    .ok_or(DestinationError::InvalidPort)?,
            )?,
        };
        // Both `[::1]` and `::1` parse; the literal itself is normalized later.
        return Ok((host, port));
    }
    match authority.split_once(':') {
        Some((host, port)) => Ok((host, parse_port(port)?)),
        None => Ok((authority, scheme.default_port())),
    }
}

fn parse_port(text: &str) -> Result<u16, DestinationError> {
    if text.is_empty() || text.len() > 5 || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(DestinationError::InvalidPort);
    }
    text.parse::<u16>()
        .ok()
        .filter(|port| *port != 0)
        .ok_or(DestinationError::InvalidPort)
}

fn split_target(tail: &str) -> Result<(String, Option<String>), DestinationError> {
    if tail.is_empty() {
        return Ok(("/".to_string(), None));
    }
    match tail.split_once('?') {
        Some((path, query)) => Ok((normalize_path(path)?, Some(normalize_query(query)?))),
        None => Ok((normalize_path(tail)?, None)),
    }
}

fn normalize_path(path: &str) -> Result<String, DestinationError> {
    if !path.starts_with('/') || path.starts_with("//") {
        return Err(DestinationError::InvalidPath);
    }
    if !path
        .bytes()
        .all(|byte| byte.is_ascii_graphic() && byte != b'"' && byte != b'<' && byte != b'>')
    {
        return Err(DestinationError::InvalidPath);
    }
    // A `.` or `..` segment makes a destination ambiguous: this application
    // authorizes the literal path, while the peer's own server normalizes it. A
    // grant scoped to `/docs` would otherwise also permit `/docs/../admin`,
    // which a mainstream server serves as `/admin`. Percent-encoded spellings are
    // refused too, because a server may decode them before it normalizes.
    if path.split('/').skip(1).any(is_dot_segment) {
        return Err(DestinationError::InvalidPath);
    }
    Ok(path.to_string())
}

/// True when this path segment means `.` or `..`, however it is spelled.
fn is_dot_segment(segment: &str) -> bool {
    if segment.len() > 9 {
        return false;
    }
    match decode_percent(segment) {
        Some(decoded) => decoded == "." || decoded == "..",
        None => false,
    }
}

/// Decode the percent escapes of a short segment; `None` when it is not decodable.
///
/// The decoded text is used only to recognise a dot segment. The bytes actually
/// sent are always the original ones.
fn decode_percent(segment: &str) -> Option<String> {
    let bytes = segment.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = segment.get(index + 1..index + 3)?;
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

fn normalize_query(query: &str) -> Result<String, DestinationError> {
    if !query
        .bytes()
        .all(|byte| byte.is_ascii_graphic() && byte != b'"' && byte != b'<' && byte != b'>')
    {
        return Err(DestinationError::InvalidQuery);
    }
    Ok(query.to_string())
}

/// One approved origin and path scope inside a grant.
///
/// A scope matches an exact host and port; a path prefix only matches on segment
/// boundaries, so `/docs` permits `/docs` and `/docs/page` but never `/docsy`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OriginScope {
    scheme: Scheme,
    host: Host,
    port: u16,
    path_prefix: String,
}

impl OriginScope {
    pub fn new(
        scheme: Scheme,
        host: &str,
        port: u16,
        path_prefix: &str,
    ) -> Result<Self, DestinationError> {
        let host = parse_host(host.trim())?;
        let prefix = if path_prefix.trim().is_empty() {
            String::new()
        } else {
            let prefix = normalize_path(path_prefix.trim())?;
            prefix.trim_end_matches('/').to_string()
        };
        Ok(OriginScope {
            scheme,
            host,
            port,
            path_prefix: prefix,
        })
    }

    /// Build a scope from a URL, which is how an adapter states one origin.
    pub fn from_url(url: &str) -> Result<Self, DestinationError> {
        let destination = LogicalDestination::parse(url)?;
        Ok(OriginScope {
            scheme: destination.scheme,
            host: destination.host,
            port: destination.port,
            path_prefix: destination.path.trim_end_matches('/').to_string(),
        })
    }

    pub fn scheme(&self) -> Scheme {
        self.scheme
    }

    pub fn host(&self) -> &Host {
        &self.host
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn path_prefix(&self) -> &str {
        &self.path_prefix
    }

    /// True when this scope permits the destination.
    pub fn permits(&self, destination: &LogicalDestination) -> bool {
        self.scheme == destination.scheme
            && self.host == destination.host
            && self.port == destination.port
            && (self.path_prefix.is_empty()
                || destination.path == self.path_prefix
                || destination
                    .path
                    .strip_prefix(&self.path_prefix)
                    .is_some_and(|rest| rest.starts_with('/')))
    }

    pub fn describe(&self) -> String {
        let origin =
            LogicalDestination::from_parts(self.scheme, self.host.clone(), self.port, "/", None)
                .map(|destination| destination.origin())
                .unwrap_or_else(|_| self.scheme.as_str().to_string());
        if self.path_prefix.is_empty() {
            origin
        } else {
            format!("{origin}{}", self.path_prefix)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_are_normalized_into_one_canonical_form() {
        let destination = LogicalDestination::parse("HTTPS://Example.COM:443/a/b?q=1").unwrap();
        assert_eq!(destination.scheme(), Scheme::Https);
        assert_eq!(destination.host(), &Host::Name("example.com".to_string()));
        assert_eq!(destination.port(), 443);
        assert_eq!(destination.path(), "/a/b");
        assert_eq!(destination.query(), Some("q=1"));
        assert_eq!(destination.request_target(), "/a/b?q=1");
        assert_eq!(destination.origin(), "https://example.com");
        assert_eq!(destination.normalized(), "https://example.com/a/b?q=1");

        let plain = LogicalDestination::parse("http://example.com").unwrap();
        assert_eq!(plain.path(), "/");
        assert_eq!(plain.port(), 80);
        assert_eq!(plain.normalized(), "http://example.com/");

        let dot = LogicalDestination::parse("http://Example.COM.:8080/").unwrap();
        assert_eq!(dot.host(), &Host::Name("example.com".to_string()));
        assert_eq!(dot.origin_authority(), "example.com:8080");
        assert_eq!(dot.origin(), "http://example.com:8080");
    }

    #[test]
    fn ipv6_destinations_are_bracketed_without_double_brackets() {
        let destination = LogicalDestination::parse("http://[::1]:11434/api").unwrap();
        assert_eq!(
            destination.host(),
            &Host::Address(IpAddr::V6(Ipv6Addr::LOCALHOST))
        );
        assert_eq!(destination.origin_authority(), "[::1]:11434");
        assert_eq!(destination.origin(), "http://[::1]:11434");
        assert_eq!(destination.request_target(), "/api");
    }

    #[test]
    fn credentials_fragments_and_bad_schemes_are_refused() {
        for (url, expected) in [
            (
                "http://user:secret@example.com/",
                DestinationError::CredentialsOrFragment,
            ),
            (
                "http://example.com/#frag",
                DestinationError::CredentialsOrFragment,
            ),
            ("ftp://example.com/", DestinationError::UnsupportedScheme),
            ("example.com/path", DestinationError::MissingScheme),
            ("", DestinationError::Empty),
            ("http://exa mple.com", DestinationError::InvalidCharacters),
            (
                "http://example.com/a\\b",
                DestinationError::InvalidCharacters,
            ),
            ("http://example.com:0/", DestinationError::InvalidPort),
            ("http://example.com:99999/", DestinationError::InvalidPort),
            (
                "http://example.com//doubleslash",
                DestinationError::InvalidPath,
            ),
            ("http:///nohost", DestinationError::InvalidHost),
            ("http://exa_mple.com/", DestinationError::InvalidHost),
            ("http://-bad.example.com/", DestinationError::InvalidHost),
        ] {
            assert_eq!(
                LogicalDestination::parse(url).unwrap_err(),
                expected,
                "{url}"
            );
        }
    }

    #[test]
    fn alternate_numeric_hosts_are_reduced_to_the_address_they_name() {
        for text in [
            "2130706433",
            "127.1",
            "0177.0.0.1",
            "0x7f000001",
            "127.0.0.1",
        ] {
            let host = parse_host(text).unwrap_or_else(|error| panic!("{text}: {error}"));
            assert_eq!(
                host,
                Host::Address(IpAddr::V4(Ipv4Addr::LOCALHOST)),
                "{text}"
            );
        }
        let destination = LogicalDestination::parse("http://2130706433/").unwrap();
        assert!(destination.host().is_localhost());
        assert_eq!(destination.normalized(), "http://127.0.0.1/");
        // A numeric spelling that is not a valid address is refused, not guessed.
        assert_eq!(
            parse_host("1.2.3.4.5").unwrap_err(),
            DestinationError::AmbiguousNumericHost
        );
        // A label that starts with a digit but is not an address in any
        // notation is an ordinary name and resolves normally.
        assert_eq!(parse_host("0xzz"), Ok(Host::Name("0xzz".to_string())));
        assert_eq!(
            parse_host("999.1.1.1").unwrap_err(),
            DestinationError::AmbiguousNumericHost
        );
        // Ordinary names that merely contain digits stay names.
        assert_eq!(
            parse_host("1e100.net"),
            Ok(Host::Name("1e100.net".to_string()))
        );
        assert_eq!(
            parse_host("web1.example.com"),
            Ok(Host::Name("web1.example.com".to_string()))
        );
    }

    #[test]
    fn localhost_names_are_recognized() {
        assert!(parse_host("localhost").unwrap().is_localhost());
        assert!(parse_host("LOCALHOST.").unwrap().is_localhost());
        assert!(parse_host("api.localhost").unwrap().is_localhost());
        assert!(!parse_host("localhost.example.com").unwrap().is_localhost());
        assert!(Host::Address(IpAddr::V4(Ipv4Addr::LOCALHOST)).is_localhost());
    }

    #[test]
    fn origin_scopes_match_on_segment_boundaries_only() {
        let scope = OriginScope::new(Scheme::Https, "api.example.com", 443, "/v1").unwrap();
        assert_eq!(scope.describe(), "https://api.example.com/v1");
        for (url, permitted) in [
            ("https://api.example.com/v1", true),
            ("https://api.example.com/v1/", true),
            ("https://api.example.com/v1/repos/x", true),
            ("https://api.example.com/v10", false),
            ("https://api.example.com/", false),
            ("http://api.example.com/v1", false),
            ("https://api.example.com:8443/v1", false),
            ("https://other.example.com/v1", false),
        ] {
            let destination = LogicalDestination::parse(url).unwrap();
            assert_eq!(scope.permits(&destination), permitted, "{url}");
        }
        let any_path = OriginScope::new(Scheme::Https, "docs.example.com", 443, "").unwrap();
        assert_eq!(any_path.describe(), "https://docs.example.com");
        assert!(
            any_path
                .permits(&LogicalDestination::parse("https://docs.example.com/deep/page").unwrap())
        );
    }

    #[test]
    fn origins_parsed_from_a_url_keep_the_path_scope() {
        let scope = OriginScope::from_url("https://api.github.com/repos/").unwrap();
        assert_eq!(scope.path_prefix(), "/repos");
        assert!(
            scope.permits(&LogicalDestination::parse("https://api.github.com/repos/x").unwrap())
        );
        assert!(!scope.permits(&LogicalDestination::parse("https://api.github.com/user").unwrap()));
        assert!(OriginScope::new(Scheme::Http, "127.0.0.1", 11434, "/").is_ok());
    }
}
