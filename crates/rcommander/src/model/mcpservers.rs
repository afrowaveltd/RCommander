//! The MCP server registry in the model (Phase 16.31).
//!
//! One page of the options dialog shows every MCP server the owner configured: what it publishes
//! (tools with their danger, resources, prompts), what was remembered the last time it answered,
//! and how much it is trusted. This module is the part that is not drawing:
//!
//! * **discovery** — connect, read what the server publishes, remember it, and record the failure
//!   when it does not answer, so a broken server is shown with its reason instead of looking
//!   merely empty;
//! * **trust** — the three-level answer about a *peer* (`read-only`, `ask`, `trusted`), with the
//!   typed confirmation that trusting a peer needs;
//! * **a plain-language summary** — "3 read-only, 1 destructive, 1 nobody recognised" — so the
//!   page says what the situation is in words rather than in numbers alone.
//!
//! Discovery deliberately does not *enable* anything: a new tool starts at whatever the server's
//! trust level says, and a tool whose danger changed loses whatever it was allowed to do.

use super::{CommandOutcome, Model};
use rc_core::mcptools::{Danger, PromptRecord, ResourceRecord, ServerRecord, TrustLevel};

/// What a discovery run needs from a connected server, so a test does not need a real one.
pub trait McpSession {
    /// The tools the server published when it connected: name, description, schema text.
    fn tools(&self) -> Vec<(String, String, String)>;
    fn resources(&mut self) -> Result<Vec<ResourceRecord>, String>;
    fn prompts(&mut self) -> Result<Vec<PromptRecord>, String>;
}

impl McpSession for rc_agent::McpClient {
    fn tools(&self) -> Vec<(String, String, String)> {
        rc_agent::McpClient::tools(self)
            .iter()
            .map(|tool| {
                (
                    tool.name.clone(),
                    tool.description.clone(),
                    serde_json::to_string(&tool.input_schema).unwrap_or_default(),
                )
            })
            .collect()
    }

    fn resources(&mut self) -> Result<Vec<ResourceRecord>, String> {
        rc_agent::McpClient::list_resources(self)
            .map(|items| {
                items
                    .iter()
                    .map(|item| ResourceRecord {
                        uri: item
                            .get("uri")
                            .and_then(|value| value.as_str())
                            .unwrap_or_default()
                            .to_string(),
                        name: item
                            .get("name")
                            .and_then(|value| value.as_str())
                            .unwrap_or_default()
                            .to_string(),
                        mime_type: item
                            .get("mimeType")
                            .and_then(|value| value.as_str())
                            .unwrap_or_default()
                            .to_string(),
                    })
                    .filter(|resource| !resource.uri.is_empty())
                    .collect()
            })
            .map_err(|error| error.to_string())
    }

    fn prompts(&mut self) -> Result<Vec<PromptRecord>, String> {
        rc_agent::McpClient::list_prompts(self)
            .map(|items| {
                items
                    .iter()
                    .map(|item| PromptRecord {
                        name: item
                            .get("name")
                            .and_then(|value| value.as_str())
                            .unwrap_or_default()
                            .to_string(),
                        description: item
                            .get("description")
                            .and_then(|value| value.as_str())
                            .unwrap_or_default()
                            .to_string(),
                    })
                    .filter(|prompt| !prompt.name.is_empty())
                    .collect()
            })
            .map_err(|error| error.to_string())
    }
}

impl Model {
    /// Every remembered server, in name order, for the page.
    pub fn mcp_servers(&self) -> Vec<&ServerRecord> {
        let mut records: Vec<&ServerRecord> = self.settings.agent.mcp_servers.iter().collect();
        records.sort_by(|left, right| left.server.cmp(&right.server));
        records
    }

    /// Remember what one server publishes, given a session a caller opened.
    ///
    /// The tools go through the catalogue's `merge`, so an answer survives only while the tool's
    /// danger is unchanged; resources and prompts are replaced wholesale, because they are pure
    /// description. A failed `resources/list` or `prompts/list` is *not* a failed server: both
    /// capabilities are optional in MCP, so the lack of them is recorded as "publishes none".
    pub fn remember_discovery<S: McpSession>(&mut self, server: &str, session: &mut S) -> usize {
        let tools = session.tools();
        let count = tools.len();
        let resources = session.resources().unwrap_or_default();
        let prompts = session.prompts().unwrap_or_default();
        let index = self
            .settings
            .agent
            .mcp_servers
            .iter()
            .position(|record| record.server == server);
        let mut record = match index {
            Some(index) => self.settings.agent.mcp_servers.remove(index),
            None => ServerRecord {
                server: server.to_string(),
                ..ServerRecord::default()
            },
        };
        record.merge(tools);
        record.resources = resources;
        record.prompts = prompts;
        // A successful run clears the previous failure: the page must not keep saying "cannot
        // reach it" after it answered.
        record.error = None;
        self.settings.agent.mcp_servers.push(record);
        self.settings_dirty = true;
        count
    }

    /// Record that a server could not be reached, keeping whatever was remembered before.
    pub fn remember_discovery_failure(&mut self, server: &str, error: impl Into<String>) {
        let error = error.into();
        let index = self
            .settings
            .agent
            .mcp_servers
            .iter()
            .position(|record| record.server == server);
        match index {
            Some(index) => {
                self.settings.agent.mcp_servers[index].error = Some(error);
            }
            None => self.settings.agent.mcp_servers.push(ServerRecord {
                server: server.to_string(),
                error: Some(error),
                ..ServerRecord::default()
            }),
        }
        self.settings_dirty = true;
    }

    /// Change how much one server is trusted.
    ///
    /// `trusted` needs the typed confirmation word, because it lets the server's writing tools run
    /// without a question; the two stricter levels never do.
    pub fn set_mcp_server_trust(
        &mut self,
        server: &str,
        level: TrustLevel,
        typed: &str,
    ) -> Result<TrustLevel, String> {
        let Some(index) = self
            .settings
            .agent
            .mcp_servers
            .iter()
            .position(|record| record.server == server)
        else {
            return Err(self.t("mcp.unknown_server").to_string());
        };
        let previous = self.settings.agent.mcp_servers[index].set_server_trust(level, typed)?;
        self.settings_dirty = true;
        self.audit.record(
            &format!("mcp:{server}"),
            "policy",
            &format!("trust:{}", level.name()),
            "",
            rc_core::audit::Verdict::Approved,
            "the owner changed how much this server is trusted",
        );
        Ok(previous)
    }

    /// What one server holds, in words: tools by danger, resources and prompts, or its error.
    pub fn mcp_server_summary(&self, record: &ServerRecord) -> String {
        if let Some(error) = &record.error {
            return self.tf("mcp.server.error", &[("reason", error)]);
        }
        let count = |danger: Danger| {
            record
                .tools
                .iter()
                .filter(|tool| tool.danger == danger)
                .count()
                .to_string()
        };
        self.tf(
            "mcp.server.summary",
            &[
                ("read", &count(Danger::ReadOnly)),
                ("write", &count(Danger::Mutating)),
                ("destroy", &count(Danger::Destructive)),
                ("unknown", &count(Danger::Unknown)),
                ("resources", &record.resources.len().to_string()),
                ("prompts", &record.prompts.len().to_string()),
            ],
        )
    }

    /// The danger of a tool in the owner's language.
    pub fn mcp_danger_label(&self, danger: Danger) -> String {
        let key = match danger {
            Danger::ReadOnly => "mcp.danger.read",
            Danger::Mutating => "mcp.danger.mutate",
            Danger::Destructive => "mcp.danger.destroy",
            Danger::Unknown => "mcp.danger.unknown",
        };
        self.t(key)
    }

    /// Open the options dialog on the MCP page.
    pub fn open_mcp_page(&mut self) -> CommandOutcome {
        self.open_options_on(super::dialogs::OptionsTab::Mcp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_core::mcptools::ToolTrust;

    /// A session that publishes a fixed catalogue, without a server.
    struct FakeSession {
        tools: Vec<(String, String, String)>,
        resources: Result<Vec<ResourceRecord>, String>,
        prompts: Result<Vec<PromptRecord>, String>,
    }

    impl FakeSession {
        fn new(tools: &[&str]) -> FakeSession {
            FakeSession {
                tools: tools
                    .iter()
                    .map(|name| ((*name).to_string(), String::new(), "{}".to_string()))
                    .collect(),
                resources: Ok(Vec::new()),
                prompts: Ok(Vec::new()),
            }
        }
    }

    impl McpSession for FakeSession {
        fn tools(&self) -> Vec<(String, String, String)> {
            self.tools.clone()
        }

        fn resources(&mut self) -> Result<Vec<ResourceRecord>, String> {
            self.resources.clone()
        }

        fn prompts(&mut self) -> Result<Vec<PromptRecord>, String> {
            self.prompts.clone()
        }
    }

    fn model(dir: &std::path::Path) -> Model {
        // The real English pack, so a failed assertion shows the sentence a person would read.
        let locale_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
        let strings = crate::i18n::TranslatorStrings::discover(&locale_dir, "en");
        let mut model = Model::boot(
            Settings::default(),
            Box::new(strings),
            Location::local(dir),
            Location::local(dir),
        );
        model.config_dir_override = Some(dir.to_path_buf());
        model.audit = rc_core::audit::AuditLog::new(dir.join("audit.log"), true);
        model
    }

    #[test]
    fn discovery_remembers_tools_resources_and_prompts() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model(dir.path());
        let mut session = FakeSession::new(&["get_photo", "create_icon", "delete_photo"]);
        session.resources = Ok(vec![ResourceRecord {
            uri: "craft://catalog".into(),
            name: "Catalog".into(),
            mime_type: "application/json".into(),
        }]);
        session.prompts = Ok(vec![PromptRecord {
            name: "describe".into(),
            description: "Describe an image".into(),
        }]);
        assert_eq!(model.remember_discovery("photo-craft", &mut session), 3);
        let record = model.mcp_servers()[0];
        assert_eq!(record.tools.len(), 3);
        assert_eq!(record.resources.len(), 1);
        assert_eq!(record.prompts.len(), 1);
        assert_eq!(record.error, None);
        // A new server is not trusted and its tools ask.
        assert_eq!(record.trust, TrustLevel::Ask);
        assert!(record.tools.iter().all(|tool| tool.trust == ToolTrust::Ask));
        // The summary counts what a person cares about.
        let summary = model.mcp_server_summary(record);
        assert!(summary.contains('1'), "{summary}");
    }

    #[test]
    fn a_server_that_publishes_no_prompts_is_not_a_broken_server() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model(dir.path());
        let mut session = FakeSession::new(&["get_photo"]);
        session.prompts = Err("method not found".into());
        model.remember_discovery("photo-craft", &mut session);
        let record = model.mcp_servers()[0];
        assert!(record.prompts.is_empty());
        assert_eq!(
            record.error, None,
            "an optional capability is not a failure"
        );
    }

    #[test]
    fn a_failure_is_recorded_and_cleared_by_a_later_success() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model(dir.path());
        let mut session = FakeSession::new(&["get_photo"]);
        model.remember_discovery("photo-craft", &mut session);
        model.remember_discovery_failure("photo-craft", "connection refused");
        let record = model.mcp_servers()[0];
        assert_eq!(record.error.as_deref(), Some("connection refused"));
        assert_eq!(record.tools.len(), 1, "what was remembered is kept");
        assert!(
            model
                .mcp_server_summary(record)
                .contains("connection refused"),
            "the page shows the reason"
        );
        model.remember_discovery("photo-craft", &mut session);
        assert_eq!(model.mcp_servers()[0].error, None);
    }

    #[test]
    fn trusting_a_server_needs_the_word_and_is_audited() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model(dir.path());
        let mut session = FakeSession::new(&["get_photo", "create_icon", "delete_photo"]);
        model.remember_discovery("photo-craft", &mut session);
        assert!(
            model
                .set_mcp_server_trust("photo-craft", TrustLevel::Trusted, "")
                .is_err()
        );
        assert_eq!(model.mcp_servers()[0].trust, TrustLevel::Ask);
        let previous = model
            .set_mcp_server_trust("photo-craft", TrustLevel::Trusted, "yes")
            .unwrap();
        assert_eq!(previous, TrustLevel::Ask);
        let record = model.mcp_servers()[0];
        assert_eq!(record.trust, TrustLevel::Trusted);
        let reads = record
            .tools
            .iter()
            .find(|tool| tool.name == "get_photo")
            .unwrap();
        assert_eq!(
            reads.trust,
            ToolTrust::Allow,
            "a trusted server answers reads"
        );
        let destructive = record
            .tools
            .iter()
            .find(|tool| tool.name == "delete_photo")
            .unwrap();
        assert_eq!(
            destructive.trust,
            ToolTrust::Ask,
            "a destructive tool keeps its question even on a trusted server"
        );
        // Tightening to read-only needs no word and refuses the writes.
        model
            .set_mcp_server_trust("photo-craft", TrustLevel::ReadOnly, "")
            .unwrap();
        let record = model.mcp_servers()[0];
        assert_eq!(
            record
                .tools
                .iter()
                .find(|tool| tool.name == "create_icon")
                .unwrap()
                .trust,
            ToolTrust::Deny
        );
        // Every change of trust is in the audit log.
        let events = model.audit().read();
        assert!(
            events
                .iter()
                .any(|event| event.target.starts_with("trust:"))
        );
    }

    #[test]
    fn the_offered_tools_follow_the_server_level() {
        use crate::model::toolchat::MAX_OFFERED_TOOLS;
        let dir = tempfile::tempdir().unwrap();
        let mut model = model(dir.path());
        let mut session = FakeSession::new(&["get_photo", "create_icon"]);
        model.remember_discovery("photo-craft", &mut session);
        assert_eq!(model.chat_tools().len(), 2, "both are offered and both ask");
        model
            .set_mcp_server_trust("photo-craft", TrustLevel::ReadOnly, "")
            .unwrap();
        let offered = model.chat_tools();
        assert_eq!(
            offered.len(),
            1,
            "a write is not even offered on a read-only server"
        );
        assert_eq!(offered[0].tool, "get_photo");
        assert_eq!(offered[0].trust, ToolTrust::Allow);
        // The cap stays a cap.
        let mut big = FakeSession::new(
            &(0..MAX_OFFERED_TOOLS + 5)
                .map(|index| format!("get_item_{index}"))
                .collect::<Vec<String>>()
                .iter()
                .map(String::as_str)
                .collect::<Vec<&str>>(),
        );
        model.remember_discovery("big", &mut big);
        assert_eq!(model.chat_tools().len(), MAX_OFFERED_TOOLS);
    }
}
