//! The explicitly selected originals, exposed only during local analysis.

use std::collections::BTreeMap;

use super::{OfferedTool, ToolRound};
use rc_core::mcptools::{Danger, ToolDefinition, ToolTrust};
use rc_core::original_text::{MAX_ANALYSIS_RANGE_BYTES, MAX_TEXT_BYTES, TextRead, TextTarget};
use rc_core::policy::Policy;
use rc_llm::StreamControl;
use rc_runtime::{ToolBroker, ToolCallRequest, ToolOutcome, ToolTransport};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::Ordering;

pub(super) const SERVER: &str = rc_runtime::native::BUILTIN_SERVER;
pub(super) const TOOL: &str = "read_selected_text";

struct OriginalReadTransport {
    /// The approved set, by the path spelling the model was given. A path that is not
    /// in this map is refused: the model never gets to name a file it was not given.
    targets: BTreeMap<String, Arc<TextTarget>>,
    policy: Policy,
    include_source_bytes: bool,
    /// The largest single range this caller may ask for.
    ///
    /// The model-facing tool keeps the ordinary [`MAX_TEXT_BYTES`] contract, because that is one
    /// payload the owner asked to see. The application's own progressive analysis is a schedule of
    /// requests and raises the ceiling to what its budget allows — still bounded by
    /// [`MAX_ANALYSIS_RANGE_BYTES`], and still the same reader underneath.
    max_bytes: usize,
}

impl OriginalReadTransport {
    fn one(
        target: Arc<TextTarget>,
        policy: Policy,
        include_source_bytes: bool,
        max_bytes: usize,
    ) -> Self {
        let mut targets = BTreeMap::new();
        targets.insert(target.path().to_string_lossy().into_owned(), target);
        Self {
            targets,
            policy,
            include_source_bytes,
            max_bytes: max_bytes.clamp(4, MAX_ANALYSIS_RANGE_BYTES),
        }
    }
}

impl ToolTransport for OriginalReadTransport {
    fn call(&self, server: &str, tool: &str, arguments: &Value) -> Result<Value, String> {
        let args = arguments
            .as_object()
            .ok_or("Expected an object for selected original reading.")?;
        if server != SERVER || tool != TOOL {
            return Err("Only the exact selected original may be read.".into());
        }
        let target = args
            .get("path")
            .and_then(Value::as_str)
            .and_then(|path| self.targets.get(path))
            .ok_or("Only the exact selected originals may be read.")?;
        if args
            .keys()
            .any(|key| !matches!(key.as_str(), "path" | "offset" | "maximum_bytes"))
        {
            return Err("Unsupported selected-original range argument.".into());
        }
        let offset = match args.get("offset") {
            Some(value) => value.as_u64().ok_or("Invalid byte offset.")?,
            None => 0,
        };
        let maximum_bytes = match args.get("maximum_bytes") {
            Some(value) => value
                .as_u64()
                .and_then(|value| usize::try_from(value).ok())
                .filter(|value| (4..=self.max_bytes).contains(value))
                .ok_or("Invalid maximum byte count.")?,
            None => self.max_bytes,
        };
        let now = chrono::Utc::now().timestamp();
        let result = if self.max_bytes <= MAX_TEXT_BYTES {
            target.read_range(&self.policy, now, offset, maximum_bytes)?
        } else {
            target.read_analysis_range(&self.policy, now, offset, maximum_bytes)?
        };
        let mut response = json!({
            "path": target.path().to_str(),
            "text": result.text,
            "encoding": result.encoding,
            "truncated": result.truncated,
            "start_offset": result.start_offset,
            "next_offset": result.next_offset,
            "total_bytes": result.total_bytes,
            "eof": result.eof,
            "maximum_bytes": maximum_bytes,
        });
        if self.include_source_bytes {
            response["source_bytes"] = json!(result.source_bytes);
        }
        Ok(response)
    }
}

impl ToolRound {
    /// Replace all external tools with the local-only reader for this explicit mode.
    pub(in crate::model) fn with_original_reader(self, target: impl Into<Arc<TextTarget>>) -> Self {
        self.with_original_readers(vec![target.into()])
    }

    /// Offer every explicitly approved source. The tool still names an exact path per
    /// call, so cross-referencing a set never becomes an arbitrary path lookup: the
    /// enum is the whole vocabulary the model may mention, and the transport refuses
    /// anything outside it.
    pub(in crate::model) fn with_original_readers(mut self, targets: Vec<Arc<TextTarget>>) -> Self {
        let paths: Vec<String> = targets
            .iter()
            .map(|target| target.path().to_string_lossy().into_owned())
            .collect();
        let mut by_path = BTreeMap::new();
        for target in &targets {
            by_path.insert(target.path().to_string_lossy().into_owned(), target.clone());
        }
        let description = if targets.len() == 1 {
            "Read a bounded decoded text range (4–8192 bytes maximum) of the exact selected original. Omit offset and maximum_bytes for the first 8192 bytes. Continue at next_offset until eof; offsets are bytes, not lines. EOF alone does not establish full coverage. Read-only, no copies or writes; never claim unread ranges were analyzed."
        } else {
            "Read a bounded decoded text range (4–8192 bytes maximum) of one of the exact selected originals. Name the source with `path`; offsets are bytes within that source, not lines and not the set. Continue at next_offset until eof per source. EOF alone does not establish full coverage. Read-only, no copies or writes; never claim unread ranges were analyzed."
        };
        let definition = ToolDefinition {
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "enum": paths
                    },
                    "offset": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Byte offset; omit for zero. Continue at the returned next_offset."
                    },
                    "maximum_bytes": {
                        "type": "integer",
                        "minimum": 4,
                        "maximum": MAX_TEXT_BYTES,
                        "description": "Maximum original and decoded UTF-8 bytes; omit for 8192."
                    }
                },
                "required": ["path"],
                "additionalProperties": false
            })
            .to_string(),
            fingerprint: "builtin-original-text-v2".into(),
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
            description: description.into(),
            definition,
            configuration: None,
        }];
        self.transport = Arc::new(OriginalReadTransport {
            targets: by_path,
            policy: self.policy.clone(),
            include_source_bytes: false,
            max_bytes: MAX_TEXT_BYTES,
        });
        self
    }

    /// Read one range of an approved original on the application's own behalf.
    ///
    /// `max_bytes` is the caller's permitted ceiling for this read — the analysis budget's range
    /// size — and the transport refuses anything above it, so a smaller budget cannot be widened by
    /// a later request.
    pub(in crate::model) fn read_original_range(
        &self,
        target: &Arc<TextTarget>,
        offset: u64,
        maximum_bytes: usize,
        max_bytes: usize,
        connection: Option<&str>,
        control: &StreamControl,
    ) -> Result<TextRead, String> {
        let mut request = ToolCallRequest::new(
            format!(
                "analysis-{}-{}",
                std::process::id(),
                super::NEXT_TOOL_CALL.fetch_add(1, Ordering::Relaxed)
            ),
            SERVER,
            TOOL,
            json!({"path": target.path().to_str(), "offset": offset, "maximum_bytes": maximum_bytes}),
        );
        request.danger = Some(Danger::ReadOnly);
        request.trust = ToolTrust::Allow;
        request.model.clone_from(&self.model);
        request.connection_id = connection.map(str::to_string);
        let mut audit = self.audit.clone();
        // Raw bytes are only for the application checkpoint's fingerprint,
        // never part of a model-facing tool result.
        let transport =
            OriginalReadTransport::one(target.clone(), self.policy.clone(), true, max_bytes);
        match ToolBroker::new(transport).call_controlled(
            &self.policy,
            &mut audit,
            &request,
            control,
            || chrono::Utc::now().timestamp(),
            || self.admit(control),
        ) {
            ToolOutcome::Ran { result, .. } => {
                serde_json::from_value(result).map_err(|error| error.to_string())
            }
            ToolOutcome::Denied { denial, .. } => Err(denial.message),
            ToolOutcome::NeedsApproval { question, .. } => Err(question),
            ToolOutcome::Failed { error, .. } => Err(error),
        }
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
        let transport = OriginalReadTransport::one(Arc::new(target), policy, false, MAX_TEXT_BYTES);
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
