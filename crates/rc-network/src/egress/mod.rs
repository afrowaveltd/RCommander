//! Shared egress broker and destination validation (Phase 37.1 / 16.36 / 16.0f).
//!
//! `rc-network::http` speaks HTTP; `rc-network::proxy` picks the physical hop.
//! This module answers the earlier question: **may this caller reach this logical
//! destination at all, and for how much?** Research fetches and downloads use
//! [`EgressBroker`]. Further adapters can use the same boundary as they adopt
//! the broker.
//!
//! ```text
//! caller session ─┐
//! existing policy ─┼→ authorize ─→ resolve ─→ validate zones ─→ pin addresses
//! egress grant ───┘      │                                            │
//!                        └── refusal: typed code + remedy + audit     └→ one-use dispatch
//! ```
//!
//! The pieces are deliberately separate files:
//!
//! * [`address`] — what kind of address a name really points at.
//! * [`destination`] — one normalized logical destination and origin scopes.
//! * [`grant`] — the bounded permission and its consumption.
//! * [`broker`] — the decision, the evidence and the transport hand-off.
//!
//! Keeping redirects unsupported is a deliberate choice: the transport reports
//! where a redirect pointed, and the caller must authorize that destination
//! explicitly. Following redirects automatically would let the remote server
//! choose a destination the user never approved.

pub mod address;
pub mod broker;
pub mod destination;
pub mod grant;

pub use address::{AddressClass, AddressRefusal, Zone};
pub use broker::{
    AuthorizedEgress, CallerScope, CallerSession, DenialReason, DownloadEffect, EgressAccess,
    EgressBroker, EgressDenial, EgressError, EgressRequest, EgressResponse,
    INFERENCE_EXCHANGE_SECONDS, INFERENCE_GRANT_BYTES, INFERENCE_GRANT_REQUEST_BYTES,
    INFERENCE_GRANT_SECONDS, INFERENCE_MAX_REQUEST_BYTES, INFERENCE_REQUEST_BYTES, InferenceAccess,
    Remedy, exact_origin, max_origins, supported_schemes,
};
pub use destination::{
    DestinationError, Host, LogicalDestination, OriginScope, Scheme, parse_host,
};
pub use grant::{EgressGrant, GrantError, GrantExhausted, GrantSummary};

use rc_core::policy::Operation;

/// What a caller wants to do over the network.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WebOperation {
    /// Retrieve one document without sending anything but its URL.
    Fetch,
    /// Run a query. The query itself leaves the machine, so this is publication.
    Search,
    /// Retrieve a file into a scoped local destination.
    Download,
    /// Verify connectivity to an explicitly authorized inert destination.
    Probe,
    /// Exchange JSON-RPC with one configured MCP endpoint.
    Mcp,
    /// Send reviewed input to one inference endpoint.
    Inference,
}

impl WebOperation {
    /// Stable name, used as the audit operation and in tool results.
    pub fn name(self) -> &'static str {
        match self {
            WebOperation::Fetch => "web.fetch",
            WebOperation::Search => "web.search",
            WebOperation::Download => "web.download",
            WebOperation::Probe => "web.probe",
            WebOperation::Mcp => "mcp.http",
            WebOperation::Inference => "inference.publish",
        }
    }

    /// What the caller is doing, in words a user can read.
    pub fn description(self) -> String {
        match self {
            WebOperation::Fetch => "retrieve a document from a remote server".to_string(),
            WebOperation::Search => "send a query to a search service".to_string(),
            WebOperation::Download => "download a file from a remote server".to_string(),
            WebOperation::Probe => "verify connectivity to an authorized destination".to_string(),
            WebOperation::Mcp => "exchange JSON-RPC with the configured MCP endpoint".to_string(),
            WebOperation::Inference => {
                "send reviewed input to the selected inference endpoint".to_string()
            }
        }
    }

    /// The existing policy operation this maps to.
    ///
    /// A fetch discloses only the URL, so it is `Network`. A search sends the
    /// query text, so it is `Publish`: the user must decide that the words leave
    /// the machine. A download is a network read; its local write is a separate
    /// `Write` check performed by the download service.
    pub fn policy_operation(self) -> Operation {
        match self {
            WebOperation::Fetch
            | WebOperation::Download
            | WebOperation::Probe
            | WebOperation::Mcp => Operation::Network,
            WebOperation::Search | WebOperation::Inference => Operation::Publish,
        }
    }

    pub fn default_purpose(self) -> &'static str {
        match self {
            WebOperation::Fetch => "retrieve a document",
            WebOperation::Search => "search for sources",
            WebOperation::Download => "download an authorized artifact",
            WebOperation::Probe => "verify connectivity",
            WebOperation::Mcp => "exchange MCP messages",
            WebOperation::Inference => "analyze approved originals",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operations_map_to_the_existing_policy_vocabulary() {
        assert_eq!(WebOperation::Fetch.policy_operation(), Operation::Network);
        assert_eq!(
            WebOperation::Download.policy_operation(),
            Operation::Network
        );
        assert_eq!(WebOperation::Probe.policy_operation(), Operation::Network);
        // A search sends the user's words somewhere, so it needs publication.
        assert_eq!(WebOperation::Search.policy_operation(), Operation::Publish);
        assert_eq!(WebOperation::Fetch.name(), "web.fetch");
        assert!(WebOperation::Search.description().contains("query"));
    }
}
