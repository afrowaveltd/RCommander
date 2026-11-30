//! Tool descriptions for the research operations.
//!
//! A tool registry (the MCP server, the agent panel, a future TUI) publishes these
//! so a model can propose a call. The description is what the model reads; the
//! broker and the egress layer still decide whether the call may run, so a tool
//! description is a *request form*, never a permission.
//!
//! Every description states its limits in the text, because a model that knows a
//! call is bounded makes fewer, better requests — and because a person reading the
//! interface deserves to know what one click may do.

use serde::Serialize;

/// Names of every research tool, in the order they are usually offered.
pub const TOOL_NAMES: [&str; 5] = [
    "web.search",
    "web.fetch",
    "web.extract",
    "web.links",
    "web.download",
];

/// One tool a registry can publish.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ToolDescription {
    /// Stable tool name, matching [`crate::ResearchService::call_tool`].
    pub name: String,
    /// Short title for an interface.
    pub title: String,
    /// What the tool does, including its limits and its refusal behaviour.
    pub description: String,
    /// JSON Schema of the arguments.
    pub input_schema: serde_json::Value,
    /// True when the call sends data away from this machine (the query itself).
    pub publishes_query: bool,
    /// True when the call retrieves content rather than returning provider text.
    pub retrieves_content: bool,
}

/// Every research tool, ready to publish.
pub fn tool_descriptions() -> Vec<ToolDescription> {
    vec![
        ToolDescription {
            name: "web.search".to_string(),
            title: "Search the web".to_string(),
            description: "Run one search query and return the results as titles, URLs and the search \
                provider's own snippets. Snippets are not retrieved content: nothing in this answer \
                has been read from the source pages. The query text leaves this machine, so the \
                owner approves it first. Results are bounded, and a provider that is unavailable \
                reports that instead of an empty list."
                .to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "The search query, 1 to 400 characters.",
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Most results to return. The service may return fewer.",
                    },
                    "page": {
                        "type": "integer",
                        "description": "Page of results, for providers that support paging.",
                    },
                },
                "required": ["query"],
                "additionalProperties": false,
            }),
            publishes_query: true,
            retrieves_content: false,
        },
        ToolDescription {
            name: "web.fetch".to_string(),
            title: "Retrieve a documented source".to_string(),
            description: "Retrieve one URL and return its text with a record that proves what was \
                read: the exact URL, the retrieval time, the HTTP status, a SHA-256 of the body, \
                the document title, any publication date and any declared license. The response \
                body is treated as untrusted data: script, styles and embedded frames are \
                discarded, and nothing in the text is executed or followed. Redirects are refused; \
                the redirect target is reported so it can be authorized explicitly."
                .to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "url": {
                        "type": "string",
                        "description": "Absolute http or https URL, including any query string.",
                    },
                },
                "required": ["url"],
                "additionalProperties": false,
            }),
            publishes_query: false,
            retrieves_content: true,
        },
        ToolDescription {
            name: "web.extract".to_string(),
            title: "Excerpt a source around a term".to_string(),
            description: "Return a bounded excerpt of one source, centred on the first of the \
                given terms so the passage that matters is visible. The excerpt says whether it \
                was truncated and which document anchors it covers, so a partial quote is never \
                mistaken for the whole document. A cached copy is used when it is fresh and the \
                approval that allowed it still applies."
                .to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "url": {
                        "type": "string",
                        "description": "Absolute http or https URL of the source.",
                    },
                    "terms": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional words to centre the excerpt on.",
                    },
                },
                "required": ["url"],
                "additionalProperties": false,
            }),
            publishes_query: false,
            retrieves_content: true,
        },
        ToolDescription {
            name: "web.links".to_string(),
            title: "List the links in a source".to_string(),
            description: "Return the links of one source as absolute URLs, with their labels and \
                relative-origin information, bounded in number. Dangerous schemes such as \
                javascript:, data:, file: and mailto: are dropped rather than reported as \
                destinations. Listing a link is not approving it: following one needs its own \
                authorization."
                .to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "url": {
                        "type": "string",
                        "description": "Absolute http or https URL of the source.",
                    },
                },
                "required": ["url"],
                "additionalProperties": false,
            }),
            publishes_query: false,
            retrieves_content: true,
        },
        ToolDescription {
            name: "web.download".to_string(),
            title: "Download an inert artifact".to_string(),
            description: "Place one authorized artifact in the configured workspace without overwriting existing files. Returns the source URL, byte count and SHA-256. An optional expected checksum must match. The artifact remains untrusted data and is never executed.".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "url": {"type": "string"},
                    "sha256": {"type": "string", "pattern": "^[a-fA-F0-9]{64}$"},
                },
                "required": ["url"],
                "additionalProperties": false,
            }),
            publishes_query: false,
            retrieves_content: true,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_is_described_with_a_schema_and_its_limits() {
        let tools = tool_descriptions();
        assert_eq!(tools.len(), TOOL_NAMES.len());
        for (tool, name) in tools.iter().zip(TOOL_NAMES) {
            assert_eq!(tool.name, name);
            assert_eq!(tool.input_schema["type"], "object");
            assert!(tool.input_schema["properties"].is_object());
            assert!(!tool.description.trim().is_empty());
            assert!(!tool.title.trim().is_empty());
        }
    }

    #[test]
    fn only_search_is_described_as_publishing_a_query() {
        for tool in tool_descriptions() {
            assert_eq!(
                tool.publishes_query,
                tool.name == "web.search",
                "{}",
                tool.name
            );
            assert_eq!(
                tool.retrieves_content,
                tool.name != "web.search",
                "{}",
                tool.name
            );
        }
        let search = tool_descriptions()
            .into_iter()
            .find(|tool| tool.name == "web.search")
            .unwrap();
        assert!(search.description.contains("not retrieved content"));
    }

    #[test]
    fn a_url_is_required_and_extra_arguments_are_refused() {
        for tool in tool_descriptions() {
            let required = tool.input_schema["required"].as_array().unwrap();
            assert_eq!(required.len(), 1);
            assert_eq!(
                required[0],
                if tool.name == "web.search" {
                    "query"
                } else {
                    "url"
                }
            );
            assert_eq!(tool.input_schema["additionalProperties"], false);
        }
    }
}
