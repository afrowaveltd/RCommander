//! Wire operations of the Craft gateway that need stricter handling than a catalogue estimate.
//!
//! The gateway publishes four tools. A *lookup* (`craft_find_tools`, `craft_describe_tool`) can
//! start an app's server, so it is a mutating operation that asks every time. A nested *call*
//! (`craft_call_tool`) runs one tool of one app: it is the gateway's generic dispatcher, and the
//! gateway decides what to run from an app ID and a tool name.
//!
//! That last sentence is the whole reason this module exists. Approving the gateway says nothing
//! about the app tool it will run, and the gateway checks a nested tool by *name* only — an app
//! that restarts between the description and the call may answer with a different definition. So a
//! nested call is never authorized by the gateway's answer: it needs the exact definition a human
//! reviewed, carried from the review to the dispatch ([`NestedTarget`]), and checked again against
//! the live app immediately before the call.
//!
//! Upstream contract reviewed 2026-12-12 at `145a4f1c9c6b`:
//! `crates/app/ai-mcp/src/apps/tools.rs` (the four definitions) and
//! `crates/app/ai-mcp/src/apps/mod.rs` (`Hub::describe_tool`, `Hub::call_tool`).

use super::{Danger, PublishedTool, ServerRecord, ToolDefinition, ToolTrust, TrustLevel};
use serde_json::Value;

pub const PROJECT_URL: &str = "https://github.com/storytold/craft-ai-integrations";

/// The gateway's description tool: how one app tool's exact definition is read.
pub const DESCRIBE_TOOL: &str = "craft_describe_tool";

/// The gateway's generic dispatcher: it runs one app's tool.
pub const CALL_TOOL: &str = "craft_call_tool";

/// The largest app-tool definition this application holds for one nested call.
///
/// A definition is another application's data and is kept only to validate and bind one reviewed
/// call, so it is bounded rather than trusted: a definition larger than this is refused, never
/// truncated.
pub const MAX_NESTED_SCHEMA_BYTES: usize = 16 * 1024;

/// The gateway tool a wire name names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GatewayTool {
    Find,
    Describe,
    Call,
}

impl GatewayTool {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "craft_find_tools" => Some(Self::Find),
            "craft_describe_tool" => Some(Self::Describe),
            "craft_call_tool" => Some(Self::Call),
            _ => None,
        }
    }

    pub fn danger(self) -> Danger {
        match self {
            Self::Find | Self::Describe => Danger::Mutating,
            Self::Call => Danger::Destructive,
        }
    }

    pub fn summary(self) -> &'static str {
        match self {
            Self::Find => {
                "Find tools in one Craft app named by craft_list_apps. This may start the app server and requires one-time approval."
            }
            Self::Describe => {
                "Describe one tool in a named Craft app. This may start the app server and requires one-time approval. Exactly the definition it describes is what craft_call_tool may then run."
            }
            Self::Call => {
                "Run one tool of one Craft app. Only a definition described and reviewed in this request can run, and every call needs its own approval."
            }
        }
    }

    /// Which standing answers this tool can have at all.
    ///
    /// The dispatcher is offered as a question and can be refused outright, but it can never be
    /// *allowed* by a click: that answer would authorize every app tool the gateway publishes,
    /// which is exactly the decision a person has to make per call.
    pub fn supports_standing_trust(self, trust: ToolTrust) -> bool {
        self != Self::Call || trust != ToolTrust::Allow
    }

    /// The answer in force for this tool, whatever a profile stored.
    ///
    /// A lookup and a nested call both ask every time, because both run another application's
    /// code; a read-only server refuses both, because that level is a statement about the peer and
    /// neither operation is confined to reading.
    pub(super) fn standing_trust(self, level: TrustLevel, stored: ToolTrust) -> ToolTrust {
        if stored == ToolTrust::Deny || level == TrustLevel::ReadOnly {
            return ToolTrust::Deny;
        }
        ToolTrust::Ask
    }

    /// Validate the scope before contacting a gateway, and name it.
    ///
    /// Finding tools without `app` starts every configured child, so one app is required. A nested
    /// call cannot name its own scope: what it may run is the reviewed definition, which this
    /// application holds rather than the model ([`NestedTarget`]).
    pub fn lookup_target(self, arguments: &Value) -> Result<String, &'static str> {
        if self == Self::Call {
            return Err(
                "Craft nested execution requires the described definition of the app tool it names",
            );
        }
        let app = app_id(arguments)?;
        if self == Self::Find {
            return Ok(app);
        }
        Ok(format!("{app}/{}", tool_name(arguments)?))
    }
}

/// The app ID a lookup or call names, normalized the way the gateway normalizes it.
///
/// The registry specifies the alphabet and length (lower-case letters, digits and `-`, at most 40);
/// anything else is refused here rather than sent on.
pub fn app_id(arguments: &Value) -> Result<String, &'static str> {
    arguments
        .get("app")
        .and_then(Value::as_str)
        .map(|app| app.trim().to_ascii_lowercase())
        .filter(|app| {
            !app.is_empty()
                && app.len() <= 40
                && app
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        })
        .ok_or("Craft tool operations require one app ID from craft_list_apps")
}

/// The tool name a lookup or nested call names.
pub fn tool_name(arguments: &Value) -> Result<String, &'static str> {
    arguments
        .get("tool")
        .and_then(Value::as_str)
        .filter(|tool| {
            !tool.is_empty()
                && tool.len() <= 128
                && tool
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        })
        .map(str::to_string)
        .ok_or("Craft tool operations require an exact tool name")
}

/// The app and tool a nested call names, validated before anything is looked up.
pub fn nested_target_from(arguments: &Value) -> Result<(String, String), &'static str> {
    Ok((app_id(arguments)?, tool_name(arguments)?))
}

/// One app tool whose exact definition was reviewed, ready to be carried to a dispatch.
///
/// The gateway dispatches by app and tool *name*. This value is what makes a call version-bound
/// instead: it carries the definition a person approved, so the transport can refuse a different
/// one, validate the arguments against the reviewed schema, and send the reviewed app and tool
/// rather than whatever the model's JSON happens to name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NestedTarget {
    /// App ID, normalized the way the gateway normalizes it.
    pub app: String,
    /// The tool's exact name in that app.
    pub tool: String,
    /// The definition the model was shown and the owner approved.
    pub definition: ToolDefinition,
    /// What this application estimates the app's tool may do, from its name and schema.
    pub danger: Danger,
}

impl NestedTarget {
    /// Review one described definition.
    ///
    /// The definition is another application's data: it is fingerprinted, bounded, and required to
    /// describe the tool that was asked for. It is never read as an instruction, and its estimated
    /// danger comes from this application's own rules rather than from anything the app claims.
    pub fn review(app: &str, tool: &str, published: &Value) -> Result<Self, &'static str> {
        let described = PublishedTool::from_json(published)
            .ok_or("the app's tool definition is not a usable MCP tool definition")?;
        if described.name != tool {
            return Err("the app described a different tool than the one that was asked for");
        }
        if described.definition.input_schema.len() > MAX_NESTED_SCHEMA_BYTES {
            return Err("the app's tool definition is too large to review in one call");
        }
        let (danger, _) = ServerRecord::estimate(tool, &described.definition.input_schema);
        Ok(Self {
            app: app.to_string(),
            tool: tool.to_string(),
            definition: described.definition,
            danger,
        })
    }

    /// `app/tool@revision`: the exact reviewed operation, for the audit and for a refusal message.
    pub fn scope(&self) -> String {
        format!("{}/{}@{}", self.app, self.tool, self.definition.fingerprint)
    }

    /// True when these wire arguments name this reviewed app and tool.
    pub fn names(&self, app: &str, tool: &str) -> bool {
        self.app == app && self.tool == tool
    }

    /// The app arguments a nested call passes, and nothing else.
    ///
    /// The call has to name this reviewed app and tool: a definition is reviewed for one operation,
    /// and a call that names another one is a different decision, not the same one with a typo. Two
    /// further refusals are deliberate. A `timeoutSeconds` member is not forwarded: the gateway
    /// stops the app's server when a call reaches that deadline, which loses unsaved work in a
    /// session without a window (the upstream `craft_call_tool` description says so). Anything that
    /// is not an object cannot be validated against the reviewed schema, so it is refused rather
    /// than guessed at.
    pub fn app_arguments(&self, arguments: &Value) -> Result<Value, &'static str> {
        let (app, tool) = nested_target_from(arguments)?;
        if !self.names(&app, &tool) {
            return Err(
                "Craft nested execution names a different app tool than the reviewed definition",
            );
        }
        if arguments
            .get("timeoutSeconds")
            .is_some_and(|value| !value.is_null())
        {
            return Err(
                "Craft nested execution does not pass a timeout: the gateway stops the app's server when one expires, losing unsaved work",
            );
        }
        match arguments.get("arguments") {
            None | Some(Value::Null) => Ok(serde_json::json!({})),
            Some(value @ Value::Object(_)) => Ok(value.clone()),
            Some(_) => Err("Craft nested execution requires the app's arguments to be an object"),
        }
    }

    /// The sentence a person reads before approving one nested call.
    ///
    /// It says what will run, that the definition is checked again immediately before it runs, and
    /// that this answer covers one call — because the whole point of a per-call approval is that
    /// one approval cannot authorize an operation nobody read.
    pub fn question(&self) -> String {
        let shape = match self.danger {
            Danger::ReadOnly => "its definition only reads",
            Danger::Mutating => "its definition changes something in the app",
            Danger::Destructive => "its definition can destroy, send or run something",
            Danger::Unknown => "nothing about its name or arguments says what it does",
        };
        format!(
            " It runs the Craft app “{}”'s tool “{}”; {shape}. That definition is checked again \
             against the app just before the call, and this answer covers this call only.",
            self.app, self.tool
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn definition(name: &str, schema: Value) -> Value {
        json!({
            "name": name,
            "description": "does something",
            "inputSchema": schema,
            "annotations": {"readOnlyHint": true},
        })
    }

    fn target(name: &str, schema: Value) -> NestedTarget {
        NestedTarget::review("pdfcraft", name, &definition(name, schema)).unwrap()
    }

    #[test]
    fn a_lookup_and_a_nested_call_both_ask_and_a_read_only_server_refuses_them() {
        for tool in [GatewayTool::Find, GatewayTool::Describe, GatewayTool::Call] {
            assert_eq!(
                tool.standing_trust(TrustLevel::Ask, ToolTrust::Ask),
                ToolTrust::Ask
            );
            assert_eq!(
                tool.standing_trust(TrustLevel::Trusted, ToolTrust::Allow),
                ToolTrust::Ask,
                "{tool:?} is never covered by the gateway's standing answer"
            );
            assert_eq!(
                tool.standing_trust(TrustLevel::Ask, ToolTrust::Deny),
                ToolTrust::Deny
            );
            assert_eq!(
                tool.standing_trust(TrustLevel::ReadOnly, ToolTrust::Allow),
                ToolTrust::Deny,
                "{tool:?} runs another application, which a read-only peer does not"
            );
        }
    }

    #[test]
    fn the_dispatcher_can_be_asked_or_refused_but_never_allowed_standing() {
        assert!(GatewayTool::Find.supports_standing_trust(ToolTrust::Allow));
        assert!(GatewayTool::Describe.supports_standing_trust(ToolTrust::Allow));
        assert!(!GatewayTool::Call.supports_standing_trust(ToolTrust::Allow));
        assert!(GatewayTool::Call.supports_standing_trust(ToolTrust::Ask));
        assert!(GatewayTool::Call.supports_standing_trust(ToolTrust::Deny));
    }

    #[test]
    fn a_nested_call_cannot_name_its_own_scope() {
        let arguments = json!({"app": "pdfcraft", "tool": "recognize", "arguments": {}});
        assert!(GatewayTool::Call.lookup_target(&arguments).is_err());
        assert_eq!(
            GatewayTool::Describe.lookup_target(&arguments).unwrap(),
            "pdfcraft/recognize"
        );
        assert_eq!(nested_target_from(&arguments).unwrap().1, "recognize");
    }

    #[test]
    fn a_reviewed_definition_is_fingerprinted_bounded_and_named_exactly() {
        let review = target("recognize", json!({"type": "object"}));
        assert_eq!(review.app, "pdfcraft");
        assert_eq!(
            review.scope(),
            format!("pdfcraft/recognize@{}", review.definition.fingerprint)
        );
        // The same definition reviewed twice is the same revision; a changed schema is not.
        let same = target("recognize", json!({"type": "object"}));
        assert_eq!(review, same);
        let changed = target("recognize", json!({"type": "object", "required": ["page"]}));
        assert_ne!(
            review.definition.fingerprint,
            changed.definition.fingerprint
        );

        let wrong = NestedTarget::review("pdfcraft", "recognize", &definition("export", json!({})));
        assert!(
            wrong.is_err(),
            "a definition of another tool is not this tool"
        );
        assert!(
            NestedTarget::review("pdfcraft", "recognize", &json!({"name": "recognize"})).is_err()
        );
        let huge = "x".repeat(MAX_NESTED_SCHEMA_BYTES + 1);
        let oversized = definition("recognize", json!({"type": "object", "description": huge}));
        assert!(NestedTarget::review("pdfcraft", "recognize", &oversized).is_err());
    }

    #[test]
    fn a_reviewed_call_passes_only_the_apps_arguments_and_never_a_timeout() {
        let review = target("recognize", json!({"type": "object"}));
        let named = json!({"app": "PDFCraft", "tool": "recognize"});
        assert_eq!(review.app_arguments(&named).unwrap(), json!({}));
        assert_eq!(
            review
                .app_arguments(&json!({
                    "app": "pdfcraft",
                    "tool": "recognize",
                    "arguments": {"page": 1}
                }))
                .unwrap(),
            json!({"page": 1})
        );
        // A call that names another app tool is a different decision, not this one.
        let other = json!({"app": "gridcraft", "tool": "export"});
        assert!(
            review
                .app_arguments(&other)
                .unwrap_err()
                .contains("different app tool")
        );
        let text = json!({"app": "pdfcraft", "tool": "recognize", "arguments": "page 1"});
        assert!(review.app_arguments(&text).unwrap_err().contains("object"));
        let timeout = json!({
            "app": "pdfcraft",
            "tool": "recognize",
            "arguments": {},
            "timeoutSeconds": 30
        });
        assert!(
            review
                .app_arguments(&timeout)
                .unwrap_err()
                .contains("timeout")
        );
    }

    #[test]
    fn the_question_names_what_runs_and_how_far_the_answer_reaches() {
        let reading = target("search_notes", json!({"type": "object"}));
        assert_eq!(reading.danger, Danger::ReadOnly);
        assert!(reading.question().contains("pdfcraft"));
        assert!(reading.question().contains("search_notes"));
        assert!(reading.question().contains("only reads"));
        assert!(reading.question().contains("this call only"));

        let running = target("run_command", json!({"type": "object"}));
        assert_eq!(running.danger, Danger::Destructive);
        assert!(running.question().contains("destroy, send or run"));

        let unclassified = target("zap", json!({"type": "object"}));
        assert_eq!(unclassified.danger, Danger::Unknown);
        assert!(unclassified.question().contains("says what it does"));
    }
}
