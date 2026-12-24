//! The single error type of the remote file-system client.

use std::time::Duration;

use crate::ssh::SshFailure;

/// Everything that can go wrong while talking to an FTP, FTPS or SFTP server.
///
/// The variants are chosen so that the GUI can decide what to show without
/// knowing the protocol: [`RemoteError::Cancelled`] is not a failure (it ends a
/// transfer the user aborted), [`RemoteError::Unsupported`] means the feature
/// is simply not available here (the panel degrades to a message), and the rest
/// carry enough text to put into a log or a status bar.
#[derive(Debug, thiserror::Error)]
pub enum RemoteError {
    /// A local file-system or socket error that is not protocol specific.
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),

    /// The TCP connection to the server could not be established.
    #[error("cannot connect to {host}:{port}: {reason}")]
    Connect {
        /// Host that was contacted.
        host: String,
        /// Port that was contacted.
        port: u16,
        /// Why the connection failed.
        reason: String,
    },

    /// The server refused the credentials (FTP `530`, SFTP authentication error).
    #[error("authentication failed: {0}")]
    Authentication(String),

    /// The server sent something the client could not make sense of, or refused
    /// a command in a way that is not covered by a more specific variant.
    #[error("protocol error: {0}")]
    Protocol(String),

    /// The remote path does not exist.
    #[error("not found: {0}")]
    NotFound(String),

    /// The server refused the operation for permission reasons.
    #[error("permission denied: {0}")]
    PermissionDenied(String),

    /// The operation is not available — either the server does not implement it
    /// or this build of `rc-remote` has the required cargo feature disabled.
    #[error("unsupported: {0}")]
    Unsupported(String),

    /// The operation was cancelled through [`rc_core::ops::CancelToken`].
    #[error("operation cancelled")]
    Cancelled,

    /// The server did not answer within the configured timeout.
    #[error("timed out: {0}")]
    Timeout(String),

    /// An SSH or SFTP attempt stopped at a named phase, with the library's own code.
    ///
    /// This is deliberately a separate variant from [`RemoteError::Authentication`]:
    /// a key-exchange mismatch, an unreachable host or a host key awaiting the user's
    /// decision is not a refused credential and must never consume one of the five
    /// attempts that precede the authentication lockout. The carried
    /// [`SshFailure`] also knows the difference itself — see
    /// [`SshFailure::is_credential_rejection`] — so a caller that only matches on
    /// this variant still cannot count the wrong thing.
    // `#[source]` keeps the diagnostic reachable through the error chain, and `{0}`
    // keeps the same sentence a status bar already shows.
    #[error("{0}")]
    Ssh(#[source] Box<SshFailure>),
}

impl From<SshFailure> for RemoteError {
    /// Route a diagnostic failure to the variant the rest of the application keys on.
    ///
    /// A refused credential is the one cause that belongs to
    /// [`RemoteError::Authentication`], because that is what the authentication
    /// throttle counts and what the dialog offers to retype. Everything else keeps
    /// its diagnostic detail.
    fn from(failure: SshFailure) -> Self {
        if failure.is_credential_rejection() {
            return RemoteError::Authentication(failure.to_string());
        }
        RemoteError::Ssh(Box::new(failure))
    }
}

impl RemoteError {
    /// True when the failure is a user cancellation rather than a real error.
    pub fn is_cancelled(&self) -> bool {
        matches!(self, RemoteError::Cancelled)
    }

    /// True when the failure means "this build cannot do that", which the GUI
    /// should present as a capability message instead of an error dialog.
    pub fn is_unsupported(&self) -> bool {
        matches!(self, RemoteError::Unsupported(_))
    }

    /// Build a [`RemoteError::Timeout`] from the configured timeout.
    pub(crate) fn timeout(what: impl std::fmt::Display, after: Duration) -> Self {
        RemoteError::Timeout(format!("{what} (no answer within {:.1?})", after))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_implement_display_and_error() {
        let errors: Vec<RemoteError> = vec![
            RemoteError::Io(std::io::Error::new(std::io::ErrorKind::NotFound, "nope")),
            RemoteError::Connect {
                host: "h".into(),
                port: 21,
                reason: "refused".into(),
            },
            RemoteError::Authentication("bad password".into()),
            RemoteError::Protocol("garbage".into()),
            RemoteError::NotFound("/x".into()),
            RemoteError::PermissionDenied("/y".into()),
            RemoteError::Unsupported("nope".into()),
            RemoteError::Cancelled,
            RemoteError::Timeout("too slow".into()),
        ];
        for error in &errors {
            let text = error.to_string();
            assert!(!text.is_empty(), "empty Display for {error:?}");
            // `Error` is implemented: `source()` must not panic.
            let _ = std::error::Error::source(error);
        }
        assert!(errors[7].is_cancelled());
        assert!(!errors[6].is_cancelled());
        assert!(errors[6].is_unsupported());
        assert!(errors[1].to_string().contains("h:21"));
    }

    #[test]
    fn only_a_refused_credential_becomes_the_authentication_variant() {
        use crate::ssh::{SshFailure, SshFailureKind, SshPhase};
        // The authentication throttle counts `Authentication` and nothing else, so this
        // mapping is the guarantee that an algorithm mismatch, an unreachable host or a
        // cancelled identity question cannot lock a user out.
        let rejected = SshFailure::new(
            SshFailureKind::CredentialsRejected,
            SshPhase::UserAuth,
            "u@h:22",
        );
        let mapped: RemoteError = rejected.into();
        assert!(
            matches!(mapped, RemoteError::Authentication(_)),
            "{mapped:?}"
        );

        for kind in [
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
            SshFailureKind::LocalError,
        ] {
            let failure = SshFailure::new(kind, SshPhase::UserAuth, "u@h:22");
            let mapped: RemoteError = failure.into();
            assert!(
                matches!(mapped, RemoteError::Ssh(_)),
                "{kind:?} must not become an authentication failure: {mapped:?}"
            );
            assert!(!mapped.is_cancelled() && !mapped.is_unsupported());
            assert!(!mapped.to_string().is_empty());
        }
    }

    #[test]
    fn an_ssh_failure_keeps_the_detail_the_user_needs() {
        use crate::ssh::{SshFailure, SshFailureKind, SshPhase};
        let mut failure =
            SshFailure::new(SshFailureKind::KeyExchange, SshPhase::KeyExchange, "u@h:22");
        failure.code = Some(-5);
        failure.code_name = Some("LIBSSH2_ERROR_KEX_FAILURE");
        let error: RemoteError = failure.into();
        let text = error.to_string();
        assert!(text.contains("u@h:22"), "{text}");
        assert!(text.contains("key exchange"), "{text}");
        assert!(text.contains("-5"), "{text}");
        assert!(text.contains("LIBSSH2_ERROR_KEX_FAILURE"), "{text}");
        // `Error` is implemented for the carried diagnostic, so a source chain exists.
        assert!(std::error::Error::source(&error).is_some());
    }

    #[test]
    fn io_errors_convert_through_from() {
        let source = std::io::Error::new(std::io::ErrorKind::BrokenPipe, "gone");
        let error: RemoteError = source.into();
        assert!(matches!(error, RemoteError::Io(_)));
        assert!(std::error::Error::source(&error).is_some());
    }

    #[test]
    fn timeouts_mention_the_duration() {
        let error = RemoteError::timeout("reading a reply", Duration::from_secs(3));
        assert!(matches!(error, RemoteError::Timeout(_)));
        assert!(error.to_string().contains("3"));
    }
}

/// The step a connection attempt has reached.
///
/// Reported while connecting so the status line can say *what* is happening: a window that shows
/// "authenticating" for ten seconds is honest, one that shows nothing is not. It is also how a
/// failure explains itself — "the host key is not trusted" and "the socket was refused" are very
/// different problems and the step is what makes the difference visible.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectStage {
    /// Looking the host name up.
    Resolving,
    /// Opening the socket.
    Connecting,
    /// Exchanging keys with the server (SSH) or waiting for the greeting (FTP).
    Handshake,
    /// Checking the server's identity.
    HostKey,
    /// Presenting the password, the key or the agent's identities.
    Authenticating,
    /// Opening the file-transfer channel and reading the first directory.
    Opening,
}

impl ConnectStage {
    /// Localisation key of the stage.
    pub fn key(self) -> &'static str {
        match self {
            ConnectStage::Resolving => "connect.stage.resolving",
            ConnectStage::Connecting => "connect.stage.connecting",
            ConnectStage::Handshake => "connect.stage.handshake",
            ConnectStage::HostKey => "connect.stage.hostkey",
            ConnectStage::Authenticating => "connect.stage.authenticating",
            ConnectStage::Opening => "connect.stage.opening",
        }
    }

    /// Every stage, in order, for the tests and the documentation.
    pub const ALL: [ConnectStage; 6] = [
        ConnectStage::Resolving,
        ConnectStage::Connecting,
        ConnectStage::Handshake,
        ConnectStage::HostKey,
        ConnectStage::Authenticating,
        ConnectStage::Opening,
    ];
}

/// A cheap way to report stages without forcing every caller to care.
pub type StageReporter<'a> = &'a mut dyn FnMut(ConnectStage);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_implement_display_and_error() {
        let errors: Vec<RemoteError> = vec![
            RemoteError::Io(std::io::Error::new(std::io::ErrorKind::NotFound, "nope")),
            RemoteError::Connect {
                host: "h".into(),
                port: 21,
                reason: "refused".into(),
            },
            RemoteError::Authentication("bad password".into()),
            RemoteError::Protocol("garbage".into()),
            RemoteError::NotFound("/x".into()),
            RemoteError::PermissionDenied("/y".into()),
            RemoteError::Unsupported("nope".into()),
            RemoteError::Cancelled,
            RemoteError::Timeout("too slow".into()),
        ];
        for error in &errors {
            let text = error.to_string();
            assert!(!text.is_empty(), "empty Display for {error:?}");
            // `Error` is implemented: `source()` must not panic.
            let _ = std::error::Error::source(error);
        }
        assert!(errors[7].is_cancelled());
        assert!(!errors[6].is_cancelled());
        assert!(errors[6].is_unsupported());
        assert!(errors[1].to_string().contains("h:21"));
    }

    #[test]
    fn only_a_refused_credential_becomes_the_authentication_variant() {
        use crate::ssh::{SshFailure, SshFailureKind, SshPhase};
        // The authentication throttle counts `Authentication` and nothing else, so this
        // mapping is the guarantee that an algorithm mismatch, an unreachable host or a
        // cancelled identity question cannot lock a user out.
        let rejected = SshFailure::new(
            SshFailureKind::CredentialsRejected,
            SshPhase::UserAuth,
            "u@h:22",
        );
        let mapped: RemoteError = rejected.into();
        assert!(
            matches!(mapped, RemoteError::Authentication(_)),
            "{mapped:?}"
        );

        for kind in [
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
            SshFailureKind::LocalError,
        ] {
            let failure = SshFailure::new(kind, SshPhase::UserAuth, "u@h:22");
            let mapped: RemoteError = failure.into();
            assert!(
                matches!(mapped, RemoteError::Ssh(_)),
                "{kind:?} must not become an authentication failure: {mapped:?}"
            );
            assert!(!mapped.is_cancelled() && !mapped.is_unsupported());
            assert!(!mapped.to_string().is_empty());
        }
    }

    #[test]
    fn an_ssh_failure_keeps_the_detail_the_user_needs() {
        use crate::ssh::{SshFailure, SshFailureKind, SshPhase};
        let mut failure =
            SshFailure::new(SshFailureKind::KeyExchange, SshPhase::KeyExchange, "u@h:22");
        failure.code = Some(-5);
        failure.code_name = Some("LIBSSH2_ERROR_KEX_FAILURE");
        let error: RemoteError = failure.into();
        let text = error.to_string();
        assert!(text.contains("u@h:22"), "{text}");
        assert!(text.contains("key exchange"), "{text}");
        assert!(text.contains("-5"), "{text}");
        assert!(text.contains("LIBSSH2_ERROR_KEX_FAILURE"), "{text}");
        // `Error` is implemented for the carried diagnostic, so a source chain exists.
        assert!(std::error::Error::source(&error).is_some());
    }

    #[test]
    fn io_errors_convert_through_from() {
        let source = std::io::Error::new(std::io::ErrorKind::BrokenPipe, "gone");
        let error: RemoteError = source.into();
        assert!(matches!(error, RemoteError::Io(_)));
        assert!(std::error::Error::source(&error).is_some());
    }

    #[test]
    fn timeouts_mention_the_duration() {
        let error = RemoteError::timeout("reading a reply", Duration::from_secs(3));
        assert!(matches!(error, RemoteError::Timeout(_)));
        assert!(error.to_string().contains("3"));
    }
}

/// The step a connection attempt has reached.
///
/// Reported while connecting so the status line can say *what* is happening: a window that shows
/// "authenticating" for ten seconds is honest, one that shows nothing is not. It is also how a
/// failure explains itself — "the host key is not trusted" and "the socket was refused" are very
/// different problems and the step is what makes the difference visible.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectStage {
    /// Looking the host name up.
    Resolving,
    /// Opening the socket.
    Connecting,
    /// Exchanging keys with the server (SSH) or waiting for the greeting (FTP).
    Handshake,
    /// Checking the server's identity.
    HostKey,
    /// Presenting the password, the key or the agent's identities.
    Authenticating,
    /// Opening the file-transfer channel and reading the first directory.
    Opening,
}

impl ConnectStage {
    /// Localisation key of the stage.
    pub fn key(self) -> &'static str {
        match self {
            ConnectStage::Resolving => "connect.stage.resolving",
            ConnectStage::Connecting => "connect.stage.connecting",
            ConnectStage::Handshake => "connect.stage.handshake",
            ConnectStage::HostKey => "connect.stage.hostkey",
            ConnectStage::Authenticating => "connect.stage.authenticating",
            ConnectStage::Opening => "connect.stage.opening",
        }
    }

    /// Every stage, in order, for the tests and the documentation.
    pub const ALL: [ConnectStage; 6] = [
        ConnectStage::Resolving,
        ConnectStage::Connecting,
        ConnectStage::Handshake,
        ConnectStage::HostKey,
        ConnectStage::Authenticating,
        ConnectStage::Opening,
    ];
}

/// A cheap way to report stages without forcing every caller to care.
pub type StageReporter<'a> = &'a mut dyn FnMut(ConnectStage);
