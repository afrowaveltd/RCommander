//! Wire operations of the Craft gateway that need stricter handling than a catalogue estimate.

use super::{Danger, ToolTrust, TrustLevel};
use serde_json::Value;

pub const PROJECT_URL: &str = "https://github.com/storytold/craft-ai-integrations";

#[derive(Clone, Copy, PartialEq, Eq)]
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
                "Describe one tool in a named Craft app. This may start the app server and requires one-time approval."
            }
            Self::Call => "Craft nested execution requires a verified, revision-bound tool route.",
        }
    }

    pub fn supports_standing_trust(self, trust: ToolTrust) -> bool {
        trust == ToolTrust::Deny || (trust == ToolTrust::Ask && self != Self::Call)
    }

    pub(super) fn standing_trust(self, level: TrustLevel, stored: ToolTrust) -> ToolTrust {
        if self == Self::Call || level == TrustLevel::ReadOnly || stored == ToolTrust::Deny {
            ToolTrust::Deny
        } else {
            ToolTrust::Ask
        }
    }

    /// Validate the scope before contacting a gateway. Finding tools without `app` starts
    /// every configured child. The current call protocol cannot bind an approved nested revision.
    pub fn lookup_target(self, arguments: &Value) -> Result<String, &'static str> {
        if self == Self::Call {
            return Err("Craft nested execution requires a verified, revision-bound tool route");
        }
        let app = arguments
            .get("app")
            .and_then(Value::as_str)
            .map(|app| app.trim().to_ascii_lowercase())
            .filter(|app| {
                !app.is_empty()
                    && app.len() <= 40
                    && app.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
                    })
            })
            .ok_or("Craft tool lookup requires one app ID from craft_list_apps")?;
        if self == Self::Find {
            return Ok(app);
        }
        let tool = arguments
            .get("tool")
            .and_then(Value::as_str)
            .filter(|tool| {
                !tool.is_empty()
                    && tool.len() <= 128
                    && tool.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')
                    })
            })
            .ok_or("Craft tool description requires an exact tool name")?;
        Ok(format!("{app}/{tool}"))
    }
}
