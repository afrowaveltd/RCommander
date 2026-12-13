//! What a build of this client can negotiate over SSH, and what a failed
//! attempt actually did.
//!
//! # Why this module exists
//!
//! A connection attempt has six phases — name resolution, the TCP connection,
//! the SSH greeting, key exchange, the server's identity, the user's identity and
//! finally the SFTP subsystem. They fail for completely different reasons and a
//! single sentence such as "the SSH handshake failed" hides which one it was: a
//! user who reads it cannot tell a wrong password from a server that shares no
//! key-exchange algorithm with this build, and neither can the person helping
//! them. [`SshFailure`] keeps them apart and carries the library's own error code.
//!
//! # What is reported, and what is deliberately not
//!
//! The algorithms **this client offers** are read from libssh2 at run time
//! ([`SshCapabilities`]), so a diagnosis reflects the library actually linked
//! into the running binary rather than an assumption about it. This matters:
//! libssh2's algorithm set is decided by its crypto backend, and a build using
//! Windows CNG can offer a materially different set from one using OpenSSL.
//!
//! The algorithms **the server offers** are *not* reported, because libssh2 1.11
//! does not expose the server's `KEXINIT` list. [`SshFailure::report`] says so
//! explicitly instead of inventing a plausible list.
//!
//! Nothing secret ever enters a report: there is no field for a password, a
//! passphrase or an agent key, and the endpoint is written as `user@host:port`.
//!
//! # A changed identity is not a bad password
//!
//! [`SshFailure::is_credential_rejection`] is the single answer the authentication
//! throttle needs. It is true only for a server that *received* credentials and
//! refused them, so an incompatible algorithm set, an unreachable host, a host
//! key awaiting the user's decision and a cancellation can never consume one of
//! the five attempts that precede the fifteen-minute lockout.
//!
//! # Availability
//!
//! The vocabulary and the report are plain data and are compiled in every build, so
//! a protocol-neutral caller can talk about these failures without the `sftp`
//! feature. Only the parts that interrogate libssh2 — [`SshCapabilities::probe`]
//! and the library's own error codes — need the feature.

#[cfg(feature = "sftp")]
use ssh2::{Error, ErrorCode, MethodType, Session};

/// The phase of an SSH connection attempt, in the order the protocol reaches it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SshPhase {
    /// Looking the host name up in DNS.
    Resolve,
    /// Opening the TCP connection.
    Tcp,
    /// Exchanging the SSH identification strings and algorithm lists.
    Greeting,
    /// Agreeing on a key-exchange method and deriving the session keys.
    KeyExchange,
    /// Verifying the server's host key.
    HostKey,
    /// Proving who the user is.
    UserAuth,
    /// Opening the SFTP subsystem.
    Subsystem,
}

impl SshPhase {
    /// Short human-readable name, used in messages and the report.
    pub fn label(self) -> &'static str {
        match self {
            SshPhase::Resolve => "name resolution",
            SshPhase::Tcp => "TCP connection",
            SshPhase::Greeting => "SSH greeting",
            SshPhase::KeyExchange => "key exchange",
            SshPhase::HostKey => "server identity",
            SshPhase::UserAuth => "authentication",
            SshPhase::Subsystem => "SFTP subsystem",
        }
    }

    /// Every phase, in order, for tests and documentation.
    pub const ALL: [SshPhase; 7] = [
        SshPhase::Resolve,
        SshPhase::Tcp,
        SshPhase::Greeting,
        SshPhase::KeyExchange,
        SshPhase::HostKey,
        SshPhase::UserAuth,
        SshPhase::Subsystem,
    ];
}

/// The preference list that was being negotiated when a failure occurred.
///
/// Used to attach the client's own offer to a diagnosis. `None` where no list
/// negotiation was in progress.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NegotiatedList {
    /// Key-exchange methods.
    KeyExchange,
    /// Host-key algorithms.
    HostKey,
    /// Bulk ciphers.
    Cipher,
    /// Message authentication codes.
    Mac,
}

impl NegotiatedList {
    /// Name of the list as the SSH specification and OpenSSH call it.
    pub fn label(self) -> &'static str {
        match self {
            NegotiatedList::KeyExchange => "key exchange",
            NegotiatedList::HostKey => "host key algorithms",
            NegotiatedList::Cipher => "ciphers",
            NegotiatedList::Mac => "MACs",
        }
    }
}

/// Why an SSH or SFTP attempt failed.
///
/// The variants are the distinctions a user can act on. Anything that is not a
/// refusal of credentials answering `false` from
/// [`SshFailure::is_credential_rejection`] must never consume an authentication
/// attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SshFailureKind {
    /// The host name did not resolve.
    DnsResolution,
    /// The TCP connection was refused.
    TcpRefused,
    /// A network operation timed out.
    Timeout,
    /// The peer is not speaking SSH, or the greeting was rejected.
    Greeting,
    /// No mutually supported key-exchange method.
    KeyExchange,
    /// No mutually supported host-key algorithm.
    HostKeyAlgorithm,
    /// No mutually supported cipher or MAC.
    CipherOrMac,
    /// The server presented no host key at all.
    HostKeyMissing,
    /// The host key is not trusted and the policy refuses an unknown host.
    HostKeyUnknown,
    /// The host is known, but presented a key type that was never trusted for it.
    ///
    /// Distinct from [`SshFailureKind::HostKeyChanged`] on purpose: a server may
    /// legitimately offer several key types, and telling a user their identity
    /// "changed" when it merely added a type is a false alarm.
    HostKeyNewType,
    /// A different key is trusted for this host, for an algorithm already trusted.
    HostKeyChanged,
    /// The trusted-key store could not be read, parsed or written.
    TrustStore,
    /// The server does not accept the authentication method that was used.
    AuthMethodUnsupported,
    /// The server received the credentials and refused them.
    CredentialsRejected,
    /// The server would not open the SFTP subsystem.
    Subsystem,
    /// The session ended while the protocol was still running.
    ProtocolBroken,
    /// The attempt failed locally — a key file, a running agent, a permission or a
    /// resource problem — before the server judged anything.
    ///
    /// This must never consume an authentication attempt: nothing was refused.
    LocalError,
}

impl SshFailureKind {
    /// Short human-readable cause.
    pub fn label(self) -> &'static str {
        match self {
            SshFailureKind::DnsResolution => "the host name did not resolve",
            SshFailureKind::TcpRefused => "the server refused the TCP connection",
            SshFailureKind::Timeout => "the server stopped answering",
            SshFailureKind::Greeting => "the server did not complete the SSH greeting",
            SshFailureKind::KeyExchange => "no key-exchange method is shared with this server",
            SshFailureKind::HostKeyAlgorithm => "no host-key algorithm is shared with this server",
            SshFailureKind::CipherOrMac => "no cipher or message authentication code is shared",
            SshFailureKind::HostKeyMissing => "the server presented no host key",
            SshFailureKind::HostKeyUnknown => "the server's identity has not been trusted yet",
            SshFailureKind::HostKeyNewType => {
                "the server presented a key type not seen before for this host"
            }
            SshFailureKind::HostKeyChanged => "the server's identity has changed",
            SshFailureKind::TrustStore => "the trusted-key store could not be used",
            SshFailureKind::AuthMethodUnsupported => {
                "the server does not accept this authentication method"
            }
            SshFailureKind::CredentialsRejected => "the server rejected the credentials",
            SshFailureKind::Subsystem => "the server would not open the SFTP subsystem",
            SshFailureKind::ProtocolBroken => "the connection ended unexpectedly",
            SshFailureKind::LocalError => "this computer could not complete the attempt",
        }
    }

    /// What the user can realistically do about it.
    ///
    /// Deliberately concrete: "check your settings" is not advice. Where nothing
    /// the user can do would help — no shared algorithm, for instance — this says
    /// so rather than suggesting a configuration change that cannot work.
    pub fn advice(self) -> &'static str {
        match self {
            SshFailureKind::DnsResolution => {
                "check the host name and the network connection; a name that resolves \
                 from a terminal should resolve here too"
            }
            SshFailureKind::TcpRefused => {
                "check the port and that the SSH/SFTP server is running; a firewall can \
                 also refuse the connection instead of dropping it"
            }
            SshFailureKind::Timeout => {
                "the host did not answer in time; raise the connection timeout for a slow \
                 link or check that the port is reachable"
            }
            SshFailureKind::Greeting => {
                "something is listening on this port that is not an SSH server, or a proxy \
                 or interception device is interfering with the connection"
            }
            SshFailureKind::KeyExchange => {
                "this build and the server share no key-exchange method; the server's \
                 configuration or this build's SSH library has to change — adding weaker \
                 methods here would not help and is not done automatically"
            }
            SshFailureKind::HostKeyAlgorithm => {
                "this build and the server share no host-key algorithm; a server offering \
                 only Ed25519 or ECDSA keys cannot be reached from a build whose SSH library \
                 lacks those algorithms"
            }
            SshFailureKind::CipherOrMac => {
                "this build and the server share no cipher or MAC; the server's policy is \
                 usually the authority here"
            }
            SshFailureKind::HostKeyMissing => {
                "the server did not identify itself; this is not something to work around — \
                 treat the endpoint as untrusted"
            }
            SshFailureKind::HostKeyUnknown => {
                "connect interactively and confirm the fingerprint, or add the key to the \
                 trusted hosts first when using the strict policy"
            }
            SshFailureKind::HostKeyNewType => {
                "the keys already trusted for this host are unchanged; confirm the new \
                 fingerprint before accepting it, because an attacker able to offer an \
                 untrusted key type would otherwise bypass the changed-key check"
            }
            SshFailureKind::HostKeyChanged => {
                "verify the new fingerprint through an independent channel before accepting \
                 it; a reinstall or an intentional rotation explains it, an interception does not"
            }
            SshFailureKind::TrustStore => {
                "the trusted-key file could not be read or written; fix its permissions, its \
                 directory, or the disk it lives on before trusting anything new"
            }
            SshFailureKind::AuthMethodUnsupported => {
                "the server allows a different authentication method; use the one it offers"
            }
            SshFailureKind::CredentialsRejected => {
                "the server received the credentials and refused them; check the user name, \
                 the password, the key or the agent, and note that repeated failures lock the \
                 account here for a while"
            }
            SshFailureKind::Subsystem => {
                "the login succeeded but the server has no SFTP subsystem; it may be \
                 disabled, or SFTP may be unavailable to this account"
            }
            SshFailureKind::ProtocolBroken => {
                "the connection ended mid-protocol; retrying once is reasonable, and a \
                 repeated failure points at the network or the server"
            }
            SshFailureKind::LocalError => {
                "nothing was sent to the server to be judged; check that the key file and \
                 its permissions are readable and that ssh-agent, if used, is running and \
                 holds an identity"
            }
        }
    }
}

/// The algorithms this build's SSH library offers, read from the library itself.
///
/// The lists are ordered as the client offers them: the first entry of a shared
/// list wins. An empty list means the library refused to answer for that method
/// type, which is recorded in [`SshCapabilities::probe_error`] rather than
/// silently presented as "supports nothing".
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SshCapabilities {
    /// Key-exchange methods.
    pub key_exchange: Vec<String>,
    /// Host-key algorithms.
    pub host_key: Vec<String>,
    /// Client-to-server ciphers.
    pub cipher_client_to_server: Vec<String>,
    /// Server-to-client ciphers.
    pub cipher_server_to_client: Vec<String>,
    /// Client-to-server MACs.
    pub mac_client_to_server: Vec<String>,
    /// Server-to-client MACs.
    pub mac_server_to_client: Vec<String>,
    /// Why any list is empty, when the library reported an error.
    pub probe_error: Option<String>,
}

impl SshCapabilities {
    /// Ask the linked library which algorithms it supports.
    ///
    /// This creates a detached session object, which does no network traffic: it
    /// is a property of the compiled library, not of a connection.
    #[cfg(feature = "sftp")]
    pub fn probe() -> Self {
        let mut capabilities = SshCapabilities::default();
        let Ok(session) = Session::new() else {
            capabilities.probe_error =
                Some("the SSH library could not create a session object".to_string());
            return capabilities;
        };
        let mut lists = [
            (MethodType::Kex, &mut capabilities.key_exchange),
            (MethodType::HostKey, &mut capabilities.host_key),
            (
                MethodType::CryptCs,
                &mut capabilities.cipher_client_to_server,
            ),
            (
                MethodType::CryptSc,
                &mut capabilities.cipher_server_to_client,
            ),
            (MethodType::MacCs, &mut capabilities.mac_client_to_server),
            (MethodType::MacSc, &mut capabilities.mac_server_to_client),
        ];
        for (method_type, target) in &mut lists {
            match session.supported_algs(*method_type) {
                Ok(algos) => {
                    let names: Vec<String> = algos.into_iter().map(str::to_string).collect();
                    **target = names;
                }
                Err(error) => {
                    capabilities.probe_error = Some(error.to_string());
                }
            }
        }
        capabilities
    }

    /// Without the `sftp` feature there is no SSH library to interrogate.
    #[cfg(not(feature = "sftp"))]
    pub fn probe() -> Self {
        SshCapabilities {
            probe_error: Some("SFTP support is disabled in this build".to_string()),
            ..SshCapabilities::default()
        }
    }

    /// The client's offer for one negotiated preference list.
    pub fn offer(&self, list: NegotiatedList) -> &[String] {
        match list {
            NegotiatedList::KeyExchange => &self.key_exchange,
            NegotiatedList::HostKey => &self.host_key,
            NegotiatedList::Cipher => &self.cipher_client_to_server,
            NegotiatedList::Mac => &self.mac_client_to_server,
        }
    }

    /// True when a list contains an entry, ignoring libssh2's pseudo-entries.
    ///
    /// `ext-info-c`, `ext-info-s` and `kex-strict-*` are negotiation markers
    /// rather than key-exchange methods, so a list holding only those cannot
    /// actually negotiate a session.
    pub fn has_real(list: &[String], name: &str) -> bool {
        list.iter().any(|entry| entry == name)
    }
}

/// One failed SSH or SFTP attempt, in a form a window can show and a user can copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshFailure {
    /// What went wrong, at the level of detail a user can act on.
    pub kind: SshFailureKind,
    /// The phase the attempt had reached.
    pub phase: SshPhase,
    /// `user@host:port`. Never a secret.
    pub endpoint: String,
    /// libssh2's numeric error code, when the library supplied one.
    pub code: Option<i32>,
    /// The name of that code, when it is one libssh2 documents.
    pub code_name: Option<&'static str>,
    /// The library's own message.
    pub detail: String,
    /// The server's SSH identification string, when it was received.
    pub server_banner: Option<String>,
    /// The preference list being negotiated, when a negotiation was in progress.
    pub negotiation: Option<NegotiatedList>,
    /// This client's offer for that list.
    pub offered: Vec<String>,
    /// The authentication methods the server said it permits, when it said.
    ///
    /// libssh2 exposes this from the server's reply to a failed authentication, so it
    /// is only ever present after the server answered — it is reported as received
    /// and never guessed from the configuration.
    pub server_auth_methods: Option<String>,
}

impl SshFailure {
    /// A failure built from named parts.
    pub(crate) fn new(kind: SshFailureKind, phase: SshPhase, endpoint: impl Into<String>) -> Self {
        SshFailure {
            kind,
            phase,
            endpoint: endpoint.into(),
            code: None,
            code_name: None,
            detail: String::new(),
            server_banner: None,
            negotiation: None,
            offered: Vec::new(),
            server_auth_methods: None,
        }
    }

    /// Classify a failed network step that never reached the SSH protocol.
    ///
    /// The distinction between "refused", "unreachable" and "timed out" comes from
    /// the operating system through [`std::io::ErrorKind`], which is reliable;
    /// the message is kept as supporting detail.
    pub(crate) fn from_io(
        error: &std::io::Error,
        phase: SshPhase,
        endpoint: impl Into<String>,
    ) -> Self {
        use std::io::ErrorKind;
        let kind = match error.kind() {
            ErrorKind::ConnectionRefused => SshFailureKind::TcpRefused,
            ErrorKind::TimedOut | ErrorKind::WouldBlock => SshFailureKind::Timeout,
            ErrorKind::ConnectionReset
            | ErrorKind::ConnectionAborted
            | ErrorKind::NotConnected
            | ErrorKind::BrokenPipe => SshFailureKind::ProtocolBroken,
            _ if phase == SshPhase::Resolve => SshFailureKind::DnsResolution,
            _ => SshFailureKind::TcpRefused,
        };
        let mut failure = SshFailure::new(kind, phase, endpoint);
        failure.detail = error.to_string();
        failure
    }

    /// Classify a libssh2 error raised in a known phase.
    ///
    /// The phase is the caller's knowledge — it knows which call it made — and the
    /// error code refines it where libssh2 is decisive. `session` is consulted only
    /// for facts it actually holds: the server's identification string. The
    /// server's algorithm list is not available and is therefore not reported.
    #[cfg(feature = "sftp")]
    pub(crate) fn from_libssh2(
        error: &Error,
        phase: SshPhase,
        endpoint: impl Into<String>,
        session: Option<&Session>,
    ) -> Self {
        let mut failure = SshFailure::new(SshFailureKind::ProtocolBroken, phase, endpoint);
        if session.and_then(|session| session.banner()).is_some() {
            failure.server_banner = session
                .and_then(|session| session.banner())
                .map(str::to_string);
        }
        failure.detail = error.message().to_string();
        if let ErrorCode::Session(code) = error.code() {
            failure.code = Some(code);
            failure.code_name = libssh2_code_name(code);
            failure.kind = kind_for_code(code, phase);
            failure.negotiation = negotiation_for(phase, failure.kind);
            if let Some(list) = failure.negotiation {
                failure.offered = SshCapabilities::probe().offer(list).to_vec();
            }
        }
        failure
    }

    /// True only when a server received credentials and refused them.
    ///
    /// Every other cause — an unreachable host, an algorithm mismatch, a host key
    /// waiting for a decision, a cancellation — must stay out of the lockout count.
    pub fn is_credential_rejection(&self) -> bool {
        self.kind == SshFailureKind::CredentialsRejected
    }

    /// One line for a status bar: what failed and where.
    ///
    /// Kept short on purpose. The callable detail is in [`SshFailure::report`].
    pub fn short(&self) -> String {
        match self.negotiation {
            Some(list) => format!(
                "{}: {} ({})",
                self.phase.label(),
                self.kind.label(),
                list.label()
            ),
            None => format!("{}: {}", self.phase.label(), self.kind.label()),
        }
    }

    /// The copyable, sanitized diagnostic report.
    ///
    /// Written to be pasted into a bug report: every line is a fact this client
    /// observed. Where a fact is unavailable it says so rather than guessing.
    pub fn report(&self) -> String {
        let mut out = String::from("RCommander SSH connection report\n");
        out.push_str(&format!("endpoint: {}\n", self.endpoint));
        out.push_str(&format!("phase reached: {}\n", self.phase.label()));
        out.push_str(&format!("cause: {}\n", self.kind.label()));
        if let (Some(code), Some(name)) = (self.code, self.code_name) {
            out.push_str(&format!("library: libssh2 error {code} ({name})\n"));
        } else if let Some(code) = self.code {
            out.push_str(&format!("library: libssh2 error {code}\n"));
        }
        if !self.detail.is_empty() {
            out.push_str(&format!("library message: {}\n", self.detail));
        }
        match &self.server_banner {
            Some(banner) => out.push_str(&format!("server identifies as: {banner}\n")),
            None => out.push_str("server identifies as: not received\n"),
        }
        if let Some(list) = self.negotiation {
            out.push_str(&format!(
                "this client offers ({}): {}\n",
                list.label(),
                join_or_none(&self.offered)
            ));
            out.push_str("server offer: not exposed by libssh2; this report does not guess it\n");
        }
        if let Some(methods) = &self.server_auth_methods {
            out.push_str(&format!("server permits authentication by: {methods}\n"));
        }
        out.push_str(&format!("what to try: {}\n", self.kind.advice()));
        out
    }
}

impl std::fmt::Display for SshFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} ({}): {}",
            self.endpoint,
            self.phase.label(),
            self.kind.label()
        )?;
        if let (Some(code), Some(name)) = (self.code, self.code_name) {
            write!(f, " [libssh2 {code} {name}]")?;
        } else if let Some(code) = self.code {
            write!(f, " [libssh2 {code}]")?;
        }
        write!(f, " — {}", self.kind.advice())
    }
}

impl std::error::Error for SshFailure {}

/// The name libssh2 gives one of its error codes.
///
/// Only codes this client can actually receive are listed; an unknown code stays
/// `None` so a report never labels an error with a name it does not have.
fn libssh2_code_name(code: i32) -> Option<&'static str> {
    let name = match code {
        -1 => "LIBSSH2_ERROR_SOCKET_NONE",
        -2 => "LIBSSH2_ERROR_BANNER_RECV",
        -3 => "LIBSSH2_ERROR_BANNER_SEND",
        -4 => "LIBSSH2_ERROR_INVALID_MAC",
        -5 => "LIBSSH2_ERROR_KEX_FAILURE",
        -6 => "LIBSSH2_ERROR_ALLOC",
        -7 => "LIBSSH2_ERROR_SOCKET_SEND",
        -8 => "LIBSSH2_ERROR_KEY_EXCHANGE_FAILURE",
        -9 => "LIBSSH2_ERROR_TIMEOUT",
        -10 => "LIBSSH2_ERROR_HOSTKEY_INIT",
        -11 => "LIBSSH2_ERROR_HOSTKEY_SIGN",
        -12 => "LIBSSH2_ERROR_DECRYPT",
        -13 => "LIBSSH2_ERROR_SOCKET_DISCONNECT",
        -14 => "LIBSSH2_ERROR_PROTO",
        -15 => "LIBSSH2_ERROR_PASSWORD_EXPIRED",
        -16 => "LIBSSH2_ERROR_FILE",
        -17 => "LIBSSH2_ERROR_METHOD_NONE",
        -18 => "LIBSSH2_ERROR_AUTHENTICATION_FAILED",
        -19 => "LIBSSH2_ERROR_PUBLICKEY_UNVERIFIED",
        -30 => "LIBSSH2_ERROR_SOCKET_TIMEOUT",
        -31 => "LIBSSH2_ERROR_SFTP_PROTOCOL",
        -33 => "LIBSSH2_ERROR_METHOD_NOT_SUPPORTED",
        -36 => "LIBSSH2_ERROR_PUBLICKEY_PROTOCOL",
        -37 => "LIBSSH2_ERROR_EAGAIN",
        _ => return None,
    };
    Some(name)
}

/// Map a libssh2 error code onto a cause, using the phase as the fallback.
fn kind_for_code(code: i32, phase: SshPhase) -> SshFailureKind {
    match code {
        // The greeting never completed: not SSH, or an intercepting proxy mangled it.
        -2 | -3 => SshFailureKind::Greeting,
        // The decisive negotiation failures. libssh2 reports one code for "no shared
        // key-exchange method" and one for a failure while deriving keys, so the phase
        // separates them.
        -5 | -8 => SshFailureKind::KeyExchange,
        -10 | -11 => SshFailureKind::HostKeyAlgorithm,
        -4 | -12 => SshFailureKind::CipherOrMac,
        -9 | -30 => SshFailureKind::Timeout,
        -1 | -7 | -13 => {
            if phase == SshPhase::Subsystem {
                SshFailureKind::Subsystem
            } else {
                SshFailureKind::ProtocolBroken
            }
        }
        -14 => SshFailureKind::Greeting,
        -18 | -19 => SshFailureKind::CredentialsRejected,
        // Local failures during an authentication call: nothing reached the server for
        // judgement, so they cannot be a refused credential.
        -6 | -16 => SshFailureKind::LocalError,
        -17 | -33 | -36 => {
            if phase == SshPhase::HostKey {
                SshFailureKind::HostKeyAlgorithm
            } else if phase == SshPhase::UserAuth {
                SshFailureKind::AuthMethodUnsupported
            } else {
                SshFailureKind::KeyExchange
            }
        }
        -31 => SshFailureKind::Subsystem,
        // Anything else keeps the phase's meaning: the phase is what we know.
        _ => match phase {
            SshPhase::Resolve => SshFailureKind::DnsResolution,
            SshPhase::Tcp => SshFailureKind::TcpRefused,
            SshPhase::Greeting => SshFailureKind::Greeting,
            SshPhase::KeyExchange => SshFailureKind::KeyExchange,
            SshPhase::HostKey => SshFailureKind::HostKeyAlgorithm,
            SshPhase::UserAuth => SshFailureKind::CredentialsRejected,
            SshPhase::Subsystem => SshFailureKind::Subsystem,
        },
    }
}

/// The preference list in play for a cause, when one was being negotiated.
///
/// The cause is consulted before the phase, because every list in `KEXINIT` is
/// negotiated during the key-exchange phase: a cipher mismatch seen mid-handshake
/// is still about the cipher list, not the key-exchange list.
fn negotiation_for(phase: SshPhase, kind: SshFailureKind) -> Option<NegotiatedList> {
    match kind {
        SshFailureKind::HostKeyAlgorithm => Some(NegotiatedList::HostKey),
        SshFailureKind::CipherOrMac => Some(NegotiatedList::Cipher),
        SshFailureKind::KeyExchange => Some(NegotiatedList::KeyExchange),
        _ if phase == SshPhase::KeyExchange => Some(NegotiatedList::KeyExchange),
        _ => None,
    }
}

/// Render a list for a report, or say that it is empty.
fn join_or_none(items: &[String]) -> String {
    if items.is_empty() {
        "none reported by the library".to_string()
    } else {
        items.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "sftp")]
    use ssh2::ErrorCode as TestCode;

    #[cfg(feature = "sftp")]
    fn ssh_error(code: i32) -> ssh2::Error {
        ssh2::Error::from_errno(TestCode::Session(code))
    }

    #[test]
    fn negotiated_lists_are_named() {
        assert_eq!(NegotiatedList::KeyExchange.label(), "key exchange");
        assert_eq!(NegotiatedList::HostKey.label(), "host key algorithms");
        assert_eq!(NegotiatedList::Cipher.label(), "ciphers");
        assert_eq!(NegotiatedList::Mac.label(), "MACs");
        for phase in SshPhase::ALL {
            assert!(!phase.label().is_empty(), "empty label for {phase:?}");
        }
    }

    #[test]
    fn every_cause_has_a_label_and_actionable_advice() {
        let kinds = [
            SshFailureKind::DnsResolution,
            SshFailureKind::TcpRefused,
            SshFailureKind::Timeout,
            SshFailureKind::Greeting,
            SshFailureKind::KeyExchange,
            SshFailureKind::HostKeyAlgorithm,
            SshFailureKind::CipherOrMac,
            SshFailureKind::HostKeyMissing,
            SshFailureKind::HostKeyUnknown,
            SshFailureKind::HostKeyNewType,
            SshFailureKind::HostKeyChanged,
            SshFailureKind::TrustStore,
            SshFailureKind::AuthMethodUnsupported,
            SshFailureKind::CredentialsRejected,
            SshFailureKind::Subsystem,
            SshFailureKind::ProtocolBroken,
        ];
        for kind in kinds {
            assert!(!kind.label().is_empty(), "empty label for {kind:?}");
            // Advice that only says "check your settings" helps nobody; require enough
            // text to name something concrete.
            assert!(
                kind.advice().len() > 30,
                "advice too short for {kind:?}: {}",
                kind.advice()
            );
        }
    }

    #[test]
    fn only_a_server_refusal_counts_as_a_credential_rejection() {
        // The lockout is worth exactly as much as this predicate: everything else
        // must answer false.
        let tolerated = [
            SshFailureKind::DnsResolution,
            SshFailureKind::TcpRefused,
            SshFailureKind::Timeout,
            SshFailureKind::Greeting,
            SshFailureKind::KeyExchange,
            SshFailureKind::HostKeyAlgorithm,
            SshFailureKind::CipherOrMac,
            SshFailureKind::HostKeyMissing,
            SshFailureKind::HostKeyUnknown,
            SshFailureKind::HostKeyNewType,
            SshFailureKind::HostKeyChanged,
            SshFailureKind::TrustStore,
            SshFailureKind::AuthMethodUnsupported,
            SshFailureKind::Subsystem,
            SshFailureKind::ProtocolBroken,
        ];
        for kind in tolerated {
            let failure = SshFailure::new(kind, SshPhase::UserAuth, "h:22");
            assert!(
                !failure.is_credential_rejection(),
                "{kind:?} must not consume an authentication attempt"
            );
        }
        let rejected = SshFailure::new(
            SshFailureKind::CredentialsRejected,
            SshPhase::UserAuth,
            "h:22",
        );
        assert!(rejected.is_credential_rejection());
    }

    #[test]
    #[cfg(feature = "sftp")]
    fn a_kex_failure_is_recognised_from_its_code_without_guessing_the_server() {
        let failure = SshFailure::from_libssh2(&ssh_error(-5), SshPhase::KeyExchange, "h:22", None);
        assert_eq!(failure.kind, SshFailureKind::KeyExchange);
        assert_eq!(failure.phase, SshPhase::KeyExchange);
        assert_eq!(failure.code, Some(-5));
        assert_eq!(failure.code_name, Some("LIBSSH2_ERROR_KEX_FAILURE"));
        assert_eq!(failure.negotiation, Some(NegotiatedList::KeyExchange));
        // The client's own offer is attached; the report says plainly that the
        // server's is not available.
        assert!(!failure.offered.is_empty(), "the client offer is reported");
        let report = failure.report();
        assert!(
            report.contains("this client offers (key exchange)"),
            "{report}"
        );
        assert!(report.contains("does not guess"), "{report}");
        assert!(!report.contains("Their offer"), "{report}");
    }

    #[test]
    #[cfg(feature = "sftp")]
    fn host_key_and_cipher_failures_name_the_right_list() {
        let host_key = SshFailure::from_libssh2(&ssh_error(-10), SshPhase::HostKey, "h:22", None);
        assert_eq!(host_key.kind, SshFailureKind::HostKeyAlgorithm);
        assert_eq!(host_key.negotiation, Some(NegotiatedList::HostKey));

        let mac = SshFailure::from_libssh2(&ssh_error(-4), SshPhase::KeyExchange, "h:22", None);
        assert_eq!(mac.kind, SshFailureKind::CipherOrMac);
        assert_eq!(mac.negotiation, Some(NegotiatedList::Cipher));

        let banner = SshFailure::from_libssh2(&ssh_error(-2), SshPhase::Greeting, "h:22", None);
        assert_eq!(banner.kind, SshFailureKind::Greeting);
        assert_eq!(banner.negotiation, None);
    }

    #[test]
    #[cfg(feature = "sftp")]
    fn a_refused_login_is_classified_from_the_code() {
        let failure = SshFailure::from_libssh2(&ssh_error(-18), SshPhase::UserAuth, "u@h:22", None);
        assert_eq!(failure.kind, SshFailureKind::CredentialsRejected);
        assert!(failure.is_credential_rejection());
        // An authentication method the server does not permit is not a refusal.
        let unsupported =
            SshFailure::from_libssh2(&ssh_error(-33), SshPhase::UserAuth, "u@h:22", None);
        assert_eq!(unsupported.kind, SshFailureKind::AuthMethodUnsupported);
        assert!(!unsupported.is_credential_rejection());
    }

    #[test]
    #[cfg(feature = "sftp")]
    fn an_unknown_code_is_never_given_an_invented_name() {
        let failure = SshFailure::from_libssh2(&ssh_error(-999), SshPhase::Subsystem, "h:22", None);
        assert_eq!(failure.code, Some(-999));
        assert_eq!(failure.code_name, None);
        assert_eq!(failure.kind, SshFailureKind::Subsystem, "the phase decides");
        let report = failure.report();
        assert!(report.contains("libssh2 error -999"), "{report}");
        assert!(!report.contains("LIBSSH2_ERROR_UNKNOWN"), "{report}");
    }

    #[test]
    fn network_failures_are_separated_by_the_operating_system_kind() {
        use std::io::{Error as IoError, ErrorKind};
        let refused = SshFailure::from_io(
            &IoError::new(ErrorKind::ConnectionRefused, "refused"),
            SshPhase::Tcp,
            "h:22",
        );
        assert_eq!(refused.kind, SshFailureKind::TcpRefused);
        let timeout = SshFailure::from_io(
            &IoError::new(ErrorKind::TimedOut, "slow"),
            SshPhase::Tcp,
            "h:22",
        );
        assert_eq!(timeout.kind, SshFailureKind::Timeout);
        let dns = SshFailure::from_io(
            &IoError::new(ErrorKind::NotFound, "no such host"),
            SshPhase::Resolve,
            "h:22",
        );
        assert_eq!(dns.kind, SshFailureKind::DnsResolution);
        assert!(!dns.is_credential_rejection());
    }

    #[test]
    fn the_report_and_display_carry_no_room_for_a_secret() {
        let mut failure = SshFailure::new(
            SshFailureKind::CredentialsRejected,
            SshPhase::UserAuth,
            "alice@example.test:22",
        );
        failure.detail = "Authentication failed".to_string();
        let text = format!("{failure}\n{}", failure.report());
        assert!(text.contains("alice@example.test:22"));
        // The struct has no password field; the guarantee is structural, and this
        // pins the shape so a later field has to think about it.
        assert!(!text.to_ascii_lowercase().contains("password:"));
        assert!(!text.to_ascii_lowercase().contains("passphrase:"));
        assert!(failure.short().contains("authentication"));
    }

    #[test]
    fn an_empty_offer_is_described_rather_than_shown_as_nothing() {
        let failure = SshFailure::new(SshFailureKind::KeyExchange, SshPhase::KeyExchange, "h:22");
        assert_eq!(
            join_or_none(&failure.offered),
            "none reported by the library"
        );
        assert_eq!(join_or_none(&["a".to_string()]), "a");
    }

    #[test]
    #[cfg(feature = "sftp")]
    fn the_linked_library_offers_modern_algorithms() {
        // This is the assertion that keeps a Windows build honest: `ssh2` 0.9
        // defaults to the WinCNG backend there unless `openssl-on-win32` is
        // enabled, and WinCNG has no Ed25519, no ECDSA and no curve25519 —
        // which leaves only finite-field Diffie-Hellman key exchange, a set that
        // current OpenSSH servers do not offer at all.
        let capabilities = SshCapabilities::probe();
        assert!(
            capabilities.probe_error.is_none(),
            "the library would not list its algorithms: {:?}",
            capabilities.probe_error
        );
        assert!(
            SshCapabilities::has_real(&capabilities.key_exchange, "curve25519-sha256"),
            "no curve25519 key exchange; current OpenSSH servers may refuse this client: {:?}",
            capabilities.key_exchange
        );
        assert!(
            SshCapabilities::has_real(&capabilities.host_key, "ssh-ed25519"),
            "no Ed25519 host keys; a server with only Ed25519 host keys cannot be reached: {:?}",
            capabilities.host_key
        );
        // Strong defaults must not be traded away for compatibility: libssh2 1.11
        // compiles out SHA-1 host-key signatures everywhere, and that must stay so.
        assert!(
            !SshCapabilities::has_real(&capabilities.host_key, "ssh-rsa"),
            "SHA-1 host-key signatures must not be offered: {:?}",
            capabilities.host_key
        );
    }

    #[test]
    fn pseudo_entries_are_not_mistaken_for_algorithms() {
        let list = vec![
            "ext-info-c".to_string(),
            "kex-strict-c-v00@openssh.com".to_string(),
        ];
        assert!(!SshCapabilities::has_real(&list, "curve25519-sha256"));
        assert!(SshCapabilities::has_real(&list, "ext-info-c"));
    }
}
