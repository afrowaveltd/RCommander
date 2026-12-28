//! The catalogue the model may search, and the index over it (TR.1).
//!
//! The tool list a model is handed is capped ([`super::toolchat::MAX_OFFERED_TOOLS`]), because a
//! long list of full argument schemas crowds the prompt and makes a small model choose worse. The
//! cap has a cost: a tool past its end was simply unreachable. This module turns what the
//! application already remembers — its own built-in tools and the MCP catalogue — into
//! [`CapabilityRecord`]s, so the two discovery tools can answer "is there a tool for this?" and
//! name an exact definition the next round can offer.
//!
//! Three things are deliberately *not* the same question, and the records keep them apart:
//!
//! * **Readiness.** A remembered tool with a published schema is `Ready`. One whose definition was
//!   invalidated, or never discovered, is `Unverified` — it exists, but nothing exact can be bound
//!   until its server is connected again. A server whose last discovery failed contributes its
//!   `Unreachable` record instead of disappearing, so "cannot be reached" is not confused with
//!   "does not exist".
//! * **Authorization.** The owner's answer travels with the record. A `deny` record is discoverable
//!   by exact identity (so a person can find out why a tool is missing) and never bound.
//! * **Reach.** A built-in tool runs here. A configured server that needs a connection is `Remote`,
//!   using the same classification the offered list uses.
//!
//! Nothing here offers, authorizes or runs anything: it is the index the discovery tools read.

use rc_core::capabilities::{CapabilityIndex, CapabilityRecord, Locality, Readiness};
use rc_core::mcptools::craft::GatewayTool;
use rc_core::mcptools::{Danger, ToolTrust};

use super::Model;

/// How a remembered MCP tool is described to a model. The server's own sentence is untrusted text
/// from another application, so it is quoted as a description rather than offered as instruction —
/// the same rule the offered list follows.
fn mcp_summary(name: &str, server: &str, description: &str) -> String {
    let first = description.lines().next().unwrap_or_default().trim();
    if first.is_empty() {
        format!("The tool “{name}” of the MCP server “{server}”")
    } else {
        format!("The tool “{name}” of the MCP server “{server}”: {first}")
    }
}

impl Model {
    /// Every tool this installation knows about, in the order the application prefers to offer it:
    /// its own tools first, then configured servers by name, each with its tools by name.
    ///
    /// This is deliberately *not* the offered list. It includes tools the cap cannot hold, tools
    /// whose definition is missing and servers that are currently unreachable, because those are
    /// exactly the entries a model needs to be able to ask about.
    pub fn catalogue_records(&self) -> Vec<CapabilityRecord> {
        let mut records = Vec::new();
        // The application's own tools, as they ship. The two discovery tools are left out: they are
        // always offered, so there is nothing to find, and a record of the index inside the index
        // would be a description that can never be accurate.
        for native in rc_runtime::native::builtin_tools() {
            let definition = native.definition();
            records.push(CapabilityRecord {
                server: rc_runtime::native::BUILTIN_SERVER.to_string(),
                tool: native.name().to_string(),
                summary: native.description().to_string(),
                keywords: rc_core::capabilities::search_words(native.name(), native.description()),
                categories: rc_core::capabilities::infer_categories(&[
                    native.name(),
                    native.description(),
                ]),
                // The tool's own answer, so a built-in that changes something is not described as
                // a read.
                danger: native.danger(),
                // A built-in tool is the application's own and already offered under the owner's
                // standing allowance; it is still a policy request and still audited.
                trust: ToolTrust::Allow,
                locality: Locality::Local,
                readiness: Readiness::Ready,
                readiness_reason: String::new(),
                revision: definition.fingerprint,
                configuration: None,
                schema: Some(definition.input_schema),
            });
        }

        // The 2C provider/setup/resource tools are part of the application's own catalogue too,
        // so a small model can discover them by purpose when the offered list is full.
        for (_, name, description, definition) in
            rc_runtime::agent_provider_tools::tool_descriptors()
        {
            let summary: String = description.chars().take(240).collect();
            records.push(CapabilityRecord {
                server: rc_runtime::native::BUILTIN_SERVER.to_string(),
                tool: name.clone(),
                summary,
                keywords: rc_core::capabilities::search_words(&name, &description),
                categories: rc_core::capabilities::infer_categories(&[&name, &description]),
                danger: Danger::ReadOnly,
                trust: ToolTrust::Allow,
                locality: Locality::Local,
                readiness: Readiness::Ready,
                readiness_reason: String::new(),
                revision: definition.fingerprint,
                configuration: None,
                schema: Some(definition.input_schema),
            });
        }

        // 2E.4 agent-facing waiting and continuation tools are discoverable by purpose even when
        // not offered (the owner has not granted the independent permission yet).
        for (wait_tool, name, description, definition) in
            rc_runtime::task_wait_tools::tool_descriptors()
        {
            let summary: String = description.chars().take(240).collect();
            records.push(CapabilityRecord {
                server: rc_runtime::native::BUILTIN_SERVER.to_string(),
                tool: name.clone(),
                summary,
                keywords: rc_core::capabilities::search_words(&name, &description),
                categories: rc_core::capabilities::infer_categories(&[&name, &description]),
                danger: if wait_tool.mutates_state() {
                    Danger::Mutating
                } else {
                    Danger::ReadOnly
                },
                trust: ToolTrust::Allow,
                locality: Locality::Local,
                readiness: Readiness::Ready,
                readiness_reason: String::new(),
                revision: definition.fingerprint,
                configuration: None,
                schema: Some(definition.input_schema),
            });
        }

        let connector = super::mcpservers::ClientConnector::from_settings(&self.settings);
        let mut servers: Vec<_> = self.settings.agent.mcp_servers.iter().collect();
        servers.sort_by(|left, right| left.server.cmp(&right.server));
        for record in servers {
            // The explicit original reader is not a configured server: its tool exists only for a
            // turn that was given sources, and offering it here would promise a capability the
            // answer does not have.
            if record.server == rc_runtime::native::BUILTIN_SERVER {
                continue;
            }
            let reaches_network =
                super::toolchat::configured_server_reaches_network(&connector, &record.server);
            if record.tools.is_empty()
                && let Some(error) = &record.error
            {
                // A server that could not be reached says so rather than vanishing.
                records.push(CapabilityRecord {
                    server: record.server.clone(),
                    tool: "server".to_string(),
                    summary: format!(
                        "The MCP server “{}” could not be reached: {error}",
                        record.server
                    ),
                    keywords: vec![record.server.clone()],
                    categories: Vec::new(),
                    danger: Danger::Unknown,
                    trust: ToolTrust::Ask,
                    locality: Locality::Remote,
                    readiness: Readiness::Unreachable,
                    readiness_reason: error.clone(),
                    revision: String::new(),
                    configuration: record.configuration.clone(),
                    schema: None,
                });
                continue;
            }
            for tool in &record.tools {
                let (danger, trust) = tool.dispatch_policy(record.trust);
                let (readiness, readiness_reason) = match (&tool.definition, &record.error) {
                    (Some(_), _) => (Readiness::Ready, String::new()),
                    (None, Some(error)) => (Readiness::Unreachable, error.clone()),
                    (None, None) if tool.requires_review => (
                        Readiness::Unverified,
                        "its definition changed and has not been reviewed".to_string(),
                    ),
                    (None, None) => (
                        Readiness::Unverified,
                        "its definition has not been discovered on this machine".to_string(),
                    ),
                };
                records.push(CapabilityRecord {
                    server: record.server.clone(),
                    tool: tool.name.clone(),
                    summary: GatewayTool::from_name(&tool.name).map_or_else(
                        || mcp_summary(&tool.name, &record.server, &tool.description),
                        |tool| tool.summary().into(),
                    ),
                    keywords: rc_core::capabilities::search_words(&tool.name, &tool.description),
                    categories: rc_core::capabilities::infer_categories(&[
                        &tool.name,
                        &tool.description,
                    ]),
                    danger,
                    trust,
                    locality: if reaches_network {
                        Locality::Remote
                    } else {
                        Locality::Local
                    },
                    readiness,
                    readiness_reason,
                    revision: tool
                        .definition
                        .as_ref()
                        .map(|definition| definition.fingerprint.clone())
                        .unwrap_or_default(),
                    configuration: record.configuration.clone(),
                    schema: tool
                        .definition
                        .as_ref()
                        .map(|definition| definition.input_schema.clone()),
                });
            }
        }
        records
    }

    /// The deterministic index the discovery tools answer from.
    pub fn capability_index(&self) -> CapabilityIndex {
        CapabilityIndex::build(self.catalogue_records())
    }
}

#[cfg(test)]
mod tests;
