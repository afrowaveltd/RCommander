//! A single explicitly selected original, exposed only during local analysis.
use super::{OfferedTool, ToolRound};
use rc_core::mcptools::{Danger, ToolDefinition, ToolTrust};
use rc_core::original_text::{MAX_TEXT_BYTES, TextTarget};
use rc_core::policy::Policy;
use rc_runtime::ToolTransport;
use serde_json::{Value, json};

pub(super) const SERVER: &str = "rcommander_builtin";
pub(super) const TOOL: &str = "read_selected_text";

struct OriginalReadTransport {
    target: TextTarget,
    policy: Policy,
}

impl ToolTransport for OriginalReadTransport {
    fn call(&self, server: &str, tool: &str, arguments: &Value) -> Result<Value, String> {
        if server != SERVER
            || tool != TOOL
            || arguments != &json!({"path": self.target.path().to_str()})
        {
            return Err("Only the exact selected original may be read.".into());
        }
        let result = self
            .target
            .read(&self.policy, chrono::Utc::now().timestamp())?;
        Ok(json!({
            "path": self.target.path().to_str(),
            "text": result.text,
            "truncated": result.truncated,
            "maximum_bytes": MAX_TEXT_BYTES,
        }))
    }
}

impl ToolRound {
    /// Replace all external tools with the local-only reader for this explicit mode.
    pub(in crate::model) fn with_original_reader(mut self, target: TextTarget) -> Self {
        let definition = ToolDefinition {
            input_schema: json!({
                "type": "object",
                "properties": {"path": {
                    "type": "string",
                    "enum": [target.path().to_str()]
                }},
                "required": ["path"],
                "additionalProperties": false
            })
            .to_string(),
            fingerprint: "builtin-original-text-v1".into(),
        };
        self.tools = vec![OfferedTool {
            offered_name: format!("{SERVER}__{TOOL}"),
            server: SERVER.into(),
            tool: TOOL.into(),
            // The user selected this original; the transport still checks the exact
            // path and read policy, and chat keeps the result local.
            trust: ToolTrust::Allow,
            danger: Some(Danger::ReadOnly),
            reaches_network: false,
            definition,
            configuration: None,
        }];
        self.transport = std::sync::Arc::new(OriginalReadTransport {
            target,
            policy: self.policy.clone(),
        });
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_selected_range_reports_real_coverage_and_rejects_bad_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report.log");
        std::fs::write(&path, "abcdž🙂END").unwrap();
        let policy = Policy::for_user_profile(None);
        let target = TextTarget::capture(&path, &policy, 0).unwrap();
        let transport = OriginalReadTransport { target, policy };
        let first = transport
            .call(
                SERVER,
                TOOL,
                &json!({"path": path.to_str(), "maximum_bytes": 4}),
            )
            .unwrap();
        assert_eq!(first["text"], "abcd");
        assert_eq!(first["start_offset"], 0);
        assert_eq!(first["next_offset"], 4);
        assert_eq!(first["total_bytes"], 13);
        assert_eq!(first["eof"], false);
        let second = transport
            .call(
                SERVER,
                TOOL,
                &json!({"path": path.to_str(), "offset": first["next_offset"]}),
            )
            .unwrap();
        assert_eq!(second["text"], "ž🙂END");
        assert_eq!(second["start_offset"], 4);
        assert_eq!(second["next_offset"], 13);
        assert_eq!(second["eof"], true);
        let legacy = transport
            .call(SERVER, TOOL, &json!({"path": path.to_str()}))
            .unwrap();
        assert_eq!(legacy["text"], "abcdž🙂END");
        for arguments in [
            json!({"path": dir.path().join("other.log").to_str(), "offset": 4}),
            json!({"path": path.to_str(), "offset": -1}),
            json!({"path": path.to_str(), "offset": 5}),
            json!({"path": path.to_str(), "offset": 14}),
            json!({"path": path.to_str(), "offset": "4"}),
            json!({"path": path.to_str(), "maximum_bytes": 0}),
            json!({"path": path.to_str(), "maximum_bytes": MAX_TEXT_BYTES + 1}),
            json!({"path": path.to_str(), "maximum_bytes": null}),
            json!({"path": path.to_str(), "unexpected": true}),
        ] {
            assert!(transport.call(SERVER, TOOL, &arguments).is_err());
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "abcdž🙂END");
    }
}
