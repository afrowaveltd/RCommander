//! The research tools as a broker transport (Phase 37.2 / 16.32).
//!
//! `rc-research` owns the retrieval work; this module is the seam that makes the
//! `web.*` tools *calls a model proposes* rather than functions a model can reach.
//! The existing [`ToolBroker`] decides whether a proposal may run, and only then
//! calls this transport, so a denial still performs no network activity.
//!
//! The distinction the broker cares about is published here as data:
//!
//! * every research tool is `ReadOnly` in the file sense — it changes nothing local;
//! * every research tool reaches the network;
//! * `web.search` additionally *publishes* the query, which the broker's operation
//!   mapping does not express, so [`ResearchTransport::requires_publication`] states
//!   it and the caller adds `Operation::Publish` to the request it builds.
//!
//! Nothing here approves anything. A transport that ran a call without the broker
//! would be exactly the bypass this module exists to avoid.

use crate::broker::ToolTransport;
use rc_core::mcptools::Danger;
use rc_research::ResearchService;
use serde_json::Value;
use std::sync::Arc;

/// The synthetic server name the web research tools appear under.
pub const RESEARCH_SERVER: &str = "web";

/// The synthetic server name the read-only GitHub tools appear under.
pub const GITHUB_SERVER: &str = "github";

/// A transport that answers `web.*` tool calls through the research service.
pub struct ResearchTransport {
    service: Arc<ResearchService>,
}

impl std::fmt::Debug for ResearchTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResearchTransport")
            .field("service", &self.service)
            .finish()
    }
}

impl ResearchTransport {
    pub fn new(service: Arc<ResearchService>) -> Self {
        ResearchTransport { service }
    }

    /// The service, so a caller can also use it directly (a manual search, the UI).
    pub fn service(&self) -> &Arc<ResearchService> {
        &self.service
    }

    /// Whether this server name belongs to the research transport.
    pub fn owns(server: &str) -> bool {
        server == RESEARCH_SERVER || server == GITHUB_SERVER
    }

    /// The read-only GitHub tool names, without the `github.` prefix.
    pub fn github_tools() -> &'static [&'static str] {
        &[
            "repository",
            "tree",
            "file",
            "readme",
            "issues",
            "pull_requests",
            "pull_request_checks",
            "releases",
            "compare",
            "license",
        ]
    }

    /// Whether the name belongs to a namespace this transport answers.
    pub fn owns_name(name: &str) -> bool {
        name.split_once('.')
            .is_some_and(|(server, _)| Self::owns(server))
    }

    /// The tool names this transport answers, without the `web.` prefix.
    pub fn tools() -> &'static [&'static str] {
        &["search", "fetch", "extract", "links", "download"]
    }

    /// Whether a call sends data away from this machine beyond the URL itself.
    pub fn requires_publication(tool: &str) -> bool {
        tool == "search"
    }

    /// What the catalogue should record for a research tool.
    ///
    /// `ReadOnly` is honest for the local file system; the network operation the
    /// broker adds is what makes the call approval-worthy, and a retrieval is not a
    /// mutation of anything this machine owns.
    pub fn danger(tool: &str) -> Option<Danger> {
        match tool {
            "download" => Some(Danger::Mutating),
            _ if Self::tools().contains(&tool) || Self::github_tools().contains(&tool) => {
                Some(Danger::ReadOnly)
            }
            _ => None,
        }
    }

    /// Whether the tool reaches the network. Always true here.
    pub fn reaches_network(tool: &str) -> bool {
        Self::tools().contains(&tool) || Self::github_tools().contains(&tool)
    }
}

impl ToolTransport for ResearchTransport {
    fn call(&self, server: &str, tool: &str, arguments: &Value) -> Result<Value, String> {
        if !Self::owns(server) {
            return Err(format!("the research transport does not serve `{server}`"));
        }
        self.service
            .call_tool(&format!("{server}.{tool}"), arguments)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_transport_only_owns_its_own_server() {
        assert!(ResearchTransport::owns("web"));
        assert!(!ResearchTransport::owns("rcommander"));
        assert_eq!(ResearchTransport::tools().len(), 5);
        assert_eq!(
            ResearchTransport::danger("download"),
            Some(Danger::Mutating)
        );
        assert!(ResearchTransport::danger("fetch").is_some());
        assert!(ResearchTransport::danger("delete_everything").is_none());
        assert!(ResearchTransport::reaches_network("links"));
        assert!(!ResearchTransport::reaches_network("not_a_tool"));
    }

    #[test]
    fn the_transport_owns_the_github_namespace_too() {
        assert!(ResearchTransport::owns(GITHUB_SERVER));
        assert!(ResearchTransport::owns_name("github.file"));
        assert!(ResearchTransport::owns_name("web.fetch"));
        assert!(!ResearchTransport::owns_name("list_directory"));
        assert_eq!(ResearchTransport::github_tools().len(), 10);
        assert_eq!(ResearchTransport::danger("compare"), Some(Danger::ReadOnly));
        assert!(ResearchTransport::reaches_network("license"));
        assert!(!ResearchTransport::requires_publication("file"));
    }

    #[test]
    fn only_search_publishes_the_query() {
        assert!(ResearchTransport::requires_publication("search"));
        for tool in ["fetch", "extract", "links"] {
            assert!(!ResearchTransport::requires_publication(tool), "{tool}");
        }
    }
}
