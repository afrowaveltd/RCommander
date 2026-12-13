//! Asking the user about a server's identity.
//!
//! # Why this is a decision and not a rule
//!
//! Whether a newly presented host key belongs to the server the user thinks they are
//! connecting to is not something this program can know. A reinstall, a rotation, a
//! load balancer with several keys and an interception all present a key that differs
//! from the one remembered, and only the person holding the other end — or the
//! administrator they can telephone — can tell them apart. So the honest options are:
//!
//! * a policy that refuses (`Strict`) for unattended and enterprise use;
//! * a policy that accepts the first key it sees (`TrustOnFirstUse`) for convenience;
//! * a policy that says nothing is trusted automatically (`Ignore`) for a device that
//!   genuinely has no identity to verify;
//! * and this: ask, once, with enough information for the person to decide.
//!
//! [`HostTrustPrompt`] is that last one. It is passed to the connection attempt rather
//! than stored in a profile, so a headless caller (a background transfer, a test, an
//! agent) simply has no prompt and therefore cannot answer a question on the user's
//! behalf.
//!
//! # The rules the prompt is built to keep
//!
//! * The question is asked **before** any credential is sent: the host key is
//!   verified between the handshake and the authentication, and the connection is
//!   abandoned if the answer is no.
//! * A known and matching key never asks — [`HostTrustRequest`] is only produced for
//!   a key that is not already trusted.
//! * A *changed* key is never overwritten silently. Confirming it is an explicit act
//!   that removes the old entry and records the new one; a one-time approval records
//!   nothing at all.
//! * A one-time approval applies to exactly one presented key for one connection
//!   attempt. Nothing is persisted, so a later attempt re-verifies the key it actually
//!   receives and must ask again — which is what makes an approval granted for one key
//!   unable to authorize a different one.
//! * An unanswered question is a refusal. A prompt that times out, or a connection the
//!   user cancels, cancels the attempt; it is not an authentication failure and must
//!   never count against the login throttle.

/// What the user decided about a server's identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostTrustDecision {
    /// Accept the key and record it as trusted from now on.
    TrustAndRemember,
    /// Accept the key for this connection only; record nothing.
    TrustOnce,
    /// Abandon this connection.
    Cancel,
}

impl HostTrustDecision {
    /// Identifier used in the settings file and in tests.
    pub fn id(self) -> &'static str {
        match self {
            HostTrustDecision::TrustAndRemember => "remember",
            HostTrustDecision::TrustOnce => "once",
            HostTrustDecision::Cancel => "cancel",
        }
    }

    /// True when the decision permits this connection to continue.
    pub fn allows_connection(self) -> bool {
        !matches!(self, HostTrustDecision::Cancel)
    }

    /// True when the decision should be written to the trusted-key store.
    pub fn persists(self) -> bool {
        matches!(self, HostTrustDecision::TrustAndRemember)
    }
}

/// Why the user is being asked, which decides how carefully the question is worded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostTrustSituation {
    /// Nothing is known about this host yet.
    FirstUse,
    /// The host is trusted, but not with this key type.
    NewKeyType {
        /// The key types already trusted for this host and port.
        known_algorithms: Vec<String>,
    },
    /// A key of an already-trusted type has changed.
    Changed {
        /// The algorithm both the old and the new key use.
        algorithm: String,
        /// OpenSSH-style fingerprint of the key that was trusted.
        trusted_fingerprint: String,
    },
}

impl HostTrustSituation {
    /// True when accepting must warn about a possible interception.
    pub fn is_frightening(&self) -> bool {
        matches!(self, HostTrustSituation::Changed { .. })
    }

    /// The decision offered as the safest default for this situation.
    ///
    /// Never `TrustAndRemember` for a changed key: a user who presses Enter on a
    /// pre-selected confirmation would silently replace a verified identity. For a
    /// changed key the pre-selected action is therefore to cancel.
    pub fn default_decision(&self) -> HostTrustDecision {
        match self {
            HostTrustSituation::FirstUse | HostTrustSituation::NewKeyType { .. } => {
                HostTrustDecision::TrustAndRemember
            }
            HostTrustSituation::Changed { .. } => HostTrustDecision::Cancel,
        }
    }
}

/// One question about one server identity.
///
/// Everything in it is safe to show and safe to log: a host, a port, an algorithm and
/// a fingerprint. There is deliberately no field that could carry a password, a
/// passphrase or a private key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostTrustRequest {
    /// `user@host:port`, for context in the message.
    pub endpoint: String,
    /// Host name or address as typed.
    pub host: String,
    /// Port connected to.
    pub port: u16,
    /// The key algorithm the server presented.
    pub algorithm: String,
    /// OpenSSH-style `SHA256:…` fingerprint of the presented key.
    pub fingerprint: String,
    /// Why the question is being asked.
    pub situation: HostTrustSituation,
}

impl HostTrustRequest {
    /// The decision offered by default.
    pub fn default_decision(&self) -> HostTrustDecision {
        self.situation.default_decision()
    }

    /// One-line summary, for a status line or an audit record.
    pub fn summary(&self) -> String {
        match &self.situation {
            HostTrustSituation::FirstUse => {
                format!("first connection to {} ({})", self.endpoint, self.algorithm)
            }
            HostTrustSituation::NewKeyType { known_algorithms } => format!(
                "{} presented {} which is new; {} was trusted",
                self.endpoint,
                self.algorithm,
                known_algorithms.join(", ")
            ),
            HostTrustSituation::Changed { algorithm, .. } => {
                format!("{} presented a different {algorithm} key", self.endpoint)
            }
        }
    }
}

/// Something that can put a [`HostTrustRequest`] in front of a human.
///
/// Implementations are expected to block the *calling worker thread* until the human
/// answers or the wait times out; they must never block the thread that draws the
/// window. `Send` is required because the connection attempt runs on a worker.
pub trait HostTrustPrompt: Send {
    /// Ask the user, blocking this thread.
    ///
    /// Returning [`HostTrustDecision::Cancel`] is always a valid answer and must be
    /// used when no decision can be obtained — an absent window, a timeout, a closed
    /// dialog. Uncertainty must never turn into consent.
    fn ask(&self, request: &HostTrustRequest) -> HostTrustDecision;
}

/// A prompt that never consents, used wherever no human is present.
///
/// This is what a headless caller gets, so "there is nobody to ask" can never be
/// mistaken for "the user agreed".
#[derive(Clone, Copy, Debug, Default)]
pub struct RefuseHostTrust;

impl HostTrustPrompt for RefuseHostTrust {
    fn ask(&self, _request: &HostTrustRequest) -> HostTrustDecision {
        HostTrustDecision::Cancel
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn only_a_remembered_decision_is_written_to_the_store() {
        assert!(HostTrustDecision::TrustAndRemember.persists());
        assert!(!HostTrustDecision::TrustOnce.persists());
        assert!(!HostTrustDecision::Cancel.persists());
        assert!(HostTrustDecision::TrustAndRemember.allows_connection());
        assert!(HostTrustDecision::TrustOnce.allows_connection());
        assert!(!HostTrustDecision::Cancel.allows_connection());
        for decision in [
            HostTrustDecision::TrustAndRemember,
            HostTrustDecision::TrustOnce,
            HostTrustDecision::Cancel,
        ] {
            assert!(!decision.id().is_empty());
        }
    }

    #[test]
    fn a_changed_key_is_never_the_default_accepted_answer() {
        // The dialog pre-selects `default_decision`; a changed key must therefore
        // pre-select cancellation, or a careless Enter would replace a verified
        // identity with an unverified one.
        let changed = HostTrustSituation::Changed {
            algorithm: "ssh-ed25519".to_string(),
            trusted_fingerprint: "SHA256:old".to_string(),
        };
        assert_eq!(changed.default_decision(), HostTrustDecision::Cancel);
        assert!(changed.is_frightening());
        assert!(!changed.default_decision().allows_connection());

        let first = HostTrustRequest {
            endpoint: "alice@host:22".into(),
            host: "host".into(),
            port: 22,
            algorithm: "ssh-ed25519".into(),
            fingerprint: "SHA256:new".into(),
            situation: HostTrustSituation::FirstUse,
        };
        assert_eq!(
            first.default_decision(),
            HostTrustDecision::TrustAndRemember
        );
        assert!(!first.situation.is_frightening());
        assert!(first.summary().contains("first connection"));
    }

    #[test]
    fn a_new_key_type_is_not_described_as_a_change() {
        let request = HostTrustRequest {
            endpoint: "bob@server:2222".into(),
            host: "server".into(),
            port: 2222,
            algorithm: "rsa-sha2-512".into(),
            fingerprint: "SHA256:rsa".into(),
            situation: HostTrustSituation::NewKeyType {
                known_algorithms: vec!["ssh-ed25519".to_string()],
            },
        };
        assert!(
            !request.situation.is_frightening(),
            "adding a type is milder"
        );
        let summary = request.summary();
        assert!(summary.contains("rsa-sha2-512"), "{summary}");
        assert!(summary.contains("ssh-ed25519"), "{summary}");
        assert!(
            !summary.to_ascii_lowercase().contains("changed"),
            "{summary}"
        );
    }

    #[test]
    fn the_refusing_prompt_never_consents_and_yields_no_secret() {
        let request = HostTrustRequest {
            endpoint: "u@h:22".into(),
            host: "h".into(),
            port: 22,
            algorithm: "ssh-ed25519".into(),
            fingerprint: "SHA256:x".into(),
            situation: HostTrustSituation::FirstUse,
        };
        assert_eq!(RefuseHostTrust.ask(&request), HostTrustDecision::Cancel);
        assert!(!RefuseHostTrust.ask(&request).allows_connection());
    }

    /// A prompt that answers a fixed decision and records what it was asked.
    struct RecordingPrompt {
        decision: HostTrustDecision,
        seen: Mutex<Vec<HostTrustRequest>>,
    }

    impl HostTrustPrompt for RecordingPrompt {
        fn ask(&self, request: &HostTrustRequest) -> HostTrustDecision {
            self.seen.lock().unwrap().push(request.clone());
            self.decision
        }
    }

    #[test]
    fn a_prompt_can_be_questioned_from_a_worker_thread() {
        // `Send` is the property the connection worker needs; this pins it.
        let prompt: Box<dyn HostTrustPrompt> = Box::new(RecordingPrompt {
            decision: HostTrustDecision::TrustOnce,
            seen: Mutex::new(Vec::new()),
        });
        let handle = std::thread::spawn(move || {
            let request = HostTrustRequest {
                endpoint: "u@h:22".into(),
                host: "h".into(),
                port: 22,
                algorithm: "ssh-ed25519".into(),
                fingerprint: "SHA256:x".into(),
                situation: HostTrustSituation::FirstUse,
            };
            prompt.ask(&request)
        });
        assert_eq!(handle.join().unwrap(), HostTrustDecision::TrustOnce);
    }
}
