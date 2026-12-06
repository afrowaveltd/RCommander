//! The one thing the lifecycle needs from the network: a bounded, read-only `GET`.
//!
//! The trait exists so a fixture can supply a transcript instead of a socket: every state in
//! [`super::ServiceState`] is decided by this module's own interpretation of the answers, and that
//! interpretation is what the tests have to prove. [`HttpProbe`] is the only implementation that
//! touches the machine, and it goes through the application's one scoped transport, so a loopback
//! identity read inherits the same proxy, TLS and address-scope rules as a chat request.
//!
//! Nothing here can authenticate, perform inference or follow a redirect: the transport already
//! refuses an unapproved destination, and an identity read is a `GET` of one short path.

use rc_llm::http::{HttpErrorKind, Target};
use std::time::Duration;

/// What one identity read returned, or why it could not be made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// The endpoint answered with this status and this (bounded) body.
    Status { status: u16, body: String },
    /// Nothing is listening on that port.
    ///
    /// This is the only answer that means "there is no service here", which is why it is a variant of
    /// its own rather than a generic failure: it is the state a start action exists for.
    Refused,
    /// The endpoint accepted the connection but answered nothing within the budget.
    TimedOut,
    /// The read could not be made for another reason, in bounded application-owned words.
    Failed(String),
}

/// Read the paths that carry one local engine's identity.
pub trait Probe {
    /// The endpoint being identified. Locality is decided from this, never from a name.
    fn target(&self) -> &Target;

    /// One bounded `GET` of `path`, relative to the target.
    fn get(&self, path: &str) -> Answer;
}

/// Longest transport explanation kept from a failed read.
const MAX_REASON: usize = 160;

/// Longest response body the identity reader keeps, so a hostile answer cannot grow a record.
const MAX_BODY: usize = 16 * 1024;

/// A real identity read over the application's scoped HTTP transport.
///
/// The timeout is the engine's own probe budget; a caller that wants a longer one builds another
/// probe rather than loosening this one.
pub struct HttpProbe {
    target: Target,
    timeout: Duration,
}

impl HttpProbe {
    pub fn new(target: Target, timeout: Duration) -> Self {
        Self { target, timeout }
    }
}

impl std::fmt::Debug for HttpProbe {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HttpProbe")
            .field("target", &self.target)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl Probe for HttpProbe {
    fn target(&self) -> &Target {
        &self.target
    }

    fn get(&self, path: &str) -> Answer {
        match rc_llm::http::get(&self.target, path, self.timeout) {
            Ok(response) => {
                let mut end = response.body.len().min(MAX_BODY);
                while !response.body.is_char_boundary(end) {
                    end -= 1;
                }
                Answer::Status {
                    status: response.status,
                    body: response.body[..end].to_string(),
                }
            }
            // A refused connection is the evidence that nothing is listening. Everything else is a
            // failure to read, which is not the same fact and must not be reported as one.
            Err(error) => match error.kind {
                HttpErrorKind::Connection => Answer::Refused,
                HttpErrorKind::TimedOut => Answer::TimedOut,
                _ => Answer::Failed(bounded(&error.to_string(), MAX_REASON)),
            },
        }
    }
}

/// Keep the first `limit` characters of an untrusted explanation, on a character boundary.
fn bounded(text: &str, limit: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= limit {
        return trimmed.to_string();
    }
    let kept: String = trimmed.chars().take(limit).collect();
    format!("{kept}…")
}
