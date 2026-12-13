//! What we remember about another application's MCP tools (Phase 16.37).
//!
//! When a server connects, RCommander reads what it publishes and keeps the list — names, argument
//! schemas, and an estimate of how dangerous each tool is. The list is remembered so a second
//! connection shows the same answers instead of asking again, and every tool carries the user's
//! three-state answer: **allow**, **ask** (the default) or **deny**.
//!
//! Two rules give the catalogue its teeth:
//!
//! * **`ask` is the default.** A tool nobody has answered for is not silently available; it opens
//!   the approval dialog. A new version of a server that adds tools therefore cannot widen what the
//!   model can do without a human clicking.
//! * **A destructive tool cannot be switched to `allow` by a click.** It needs the same typed
//!   confirmation a permanent file pre-approval needs, because "allow this tool to delete things" is
//!   the same decision in a different costume.
//!
//! The danger estimate reads the **name and the schema**, not the description: a description is
//! written by the server's author and may say anything, while a parameter called `recursive` on a
//! tool called `delete_directory` is a fact. An unrecognised tool is `Unknown`, which is treated as
//! `ask` — never as safe.

use serde::{Deserialize, Serialize};

pub mod craft;

/// How dangerous a tool looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Danger {
    /// Reading, listing, searching: nothing is changed.
    ReadOnly,
    /// It changes something, but within what it names.
    Mutating,
    /// It can destroy or publish: deletes, sends, executes, pays.
    Destructive,
    /// We cannot tell. Treated exactly like `Destructive` when asking, never like `ReadOnly`.
    Unknown,
}

impl Danger {
    pub fn name(self) -> &'static str {
        match self {
            Danger::ReadOnly => "read_only",
            Danger::Mutating => "mutating",
            Danger::Destructive => "destructive",
            Danger::Unknown => "unknown",
        }
    }

    /// True when this tool must never be allowed without an explicit confirmation.
    pub fn needs_confirmation(self) -> bool {
        matches!(self, Danger::Destructive | Danger::Unknown)
    }
}

/// The user's answer for one tool.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolTrust {
    /// The model may call it; the call is still a policy request and still audited.
    Allow,
    /// The approval dialog appears each time. The default, in every case.
    #[default]
    Ask,
    /// The tool is not offered to the model at all.
    Deny,
}

impl ToolTrust {
    pub fn name(self) -> &'static str {
        match self {
            ToolTrust::Allow => "allow",
            ToolTrust::Ask => "ask",
            ToolTrust::Deny => "deny",
        }
    }

    pub fn parse(text: &str) -> ToolTrust {
        match text.trim().to_ascii_lowercase().as_str() {
            "allow" | "allowed" | "yes" => ToolTrust::Allow,
            "deny" | "denied" | "no" | "off" => ToolTrust::Deny,
            _ => ToolTrust::Ask,
        }
    }

    /// True when the model may call the tool at all.
    pub fn permits(self) -> bool {
        !matches!(self, ToolTrust::Deny)
    }

    /// True when the call needs the approval dialog.
    pub fn asks(self) -> bool {
        matches!(self, ToolTrust::Ask)
    }
}

/// How much the owner trusts one *server*, which decides what its tools start as.
///
/// This is the level 16.31 asks for, and it is a statement about a peer, not about a tool: the
/// danger of a tool is what decides how careful the answer is, and the two combine so that the
/// stricter of them wins.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustLevel {
    /// The server is only used for what cannot change anything. Anything that writes, deletes,
    /// sends or cannot be classified is refused here — not asked, refused, because a read-only
    /// server is what the owner said this peer is.
    ReadOnly,
    /// Every tool asks. The default for a server nobody has judged yet.
    #[default]
    Ask,
    /// The owner has judged this server: its reading and writing tools run without a question,
    /// while a destructive or unclassifiable one still asks. Trust is never a blank cheque.
    Trusted,
}

impl TrustLevel {
    pub fn name(self) -> &'static str {
        match self {
            TrustLevel::ReadOnly => "read_only",
            TrustLevel::Ask => "ask",
            TrustLevel::Trusted => "trusted",
        }
    }

    pub fn parse(text: &str) -> TrustLevel {
        match text.trim().to_ascii_lowercase().as_str() {
            "read_only" | "read-only" | "readonly" => TrustLevel::ReadOnly,
            "trusted" | "trust" | "allow" => TrustLevel::Trusted,
            _ => TrustLevel::Ask,
        }
    }

    /// What a tool starts as when the owner said nothing about that tool specifically.
    pub fn default_for(self, danger: Danger) -> ToolTrust {
        match self {
            TrustLevel::ReadOnly => match danger {
                Danger::ReadOnly => ToolTrust::Allow,
                _ => ToolTrust::Deny,
            },
            TrustLevel::Ask => ToolTrust::Ask,
            TrustLevel::Trusted => match danger {
                Danger::ReadOnly | Danger::Mutating => ToolTrust::Allow,
                // A destructive or unclassifiable tool keeps its question even on a trusted
                // server: trust in the peer does not mean trusting one of its buttons.
                Danger::Destructive | Danger::Unknown => ToolTrust::Ask,
            },
        }
    }
}

/// One resource a server publishes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceRecord {
    /// The URI the resource is read by (`notes://meeting`).
    pub uri: String,
    /// Name the server gave it, when it did.
    #[serde(default)]
    pub name: String,
    /// Media type, when the server says.
    #[serde(default)]
    pub mime_type: String,
}

/// One prompt template a server publishes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptRecord {
    pub name: String,
    #[serde(default)]
    pub description: String,
}

/// The definition stored with an approval. JSON text round-trips through settings TOML,
/// including schemas with JSON nulls. The fingerprint also covers the other wire metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub input_schema: String,
    pub fingerprint: String,
}

/// A tool definition parsed from a complete `tools/list` response.
pub struct PublishedTool {
    pub name: String,
    pub description: String,
    pub definition: ToolDefinition,
}

impl PublishedTool {
    pub fn parse_list(items: &[serde_json::Value]) -> Result<Vec<Self>, &'static str> {
        let mut names = std::collections::HashSet::new();
        items
            .iter()
            .map(|item| {
                let tool = Self::from_json(item).ok_or("invalid MCP tool definition")?;
                if !names.insert(tool.name.clone()) {
                    return Err("duplicate MCP tool identity");
                }
                Ok(tool)
            })
            .collect()
    }

    fn from_json(item: &serde_json::Value) -> Option<Self> {
        let name = item.get("name")?.as_str()?.to_string();
        if name.trim().is_empty() {
            return None;
        }
        let mut item = item.clone();
        item.sort_all_objects();
        let schema = item.get("inputSchema")?;
        schema.as_object()?;
        Some(Self {
            name,
            description: item["description"].as_str().unwrap_or_default().to_string(),
            definition: ToolDefinition {
                input_schema: schema.to_string(),
                fingerprint: crate::transaction::hash_bytes(item.to_string().as_bytes()),
            },
        })
    }
}

/// One tool as a server publishes it, with what we remember about it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolRecord {
    /// Tool name as the server spells it.
    pub name: String,
    /// First line of the server's description, for the list. Never used to judge danger.
    #[serde(default)]
    pub description: String,
    /// Danger estimate from the name and the schema.
    pub danger: Danger,
    /// The answer in force, after the server's trust level and the owner's own decision combine.
    pub trust: ToolTrust,
    /// What the owner said about *this tool*, when they said anything. Kept apart from `trust` so a
    /// change to the server's level can recompute the rest without overwriting an explicit answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_answer: Option<ToolTrust>,
    /// Why the estimate came out the way it did, so the dialog can explain itself.
    #[serde(default)]
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition: Option<ToolDefinition>,
    #[serde(default)]
    pub requires_review: bool,
}

impl ToolRecord {
    /// Apply the host's current rules even to a catalogue saved by an older version.
    pub fn dispatch_policy(&self, level: TrustLevel) -> (Danger, ToolTrust) {
        match craft::GatewayTool::from_name(&self.name) {
            Some(tool) => {
                let trust = if self.owner_answer == Some(ToolTrust::Deny) {
                    ToolTrust::Deny
                } else {
                    self.trust
                };
                (tool.danger(), tool.standing_trust(level, trust))
            }
            None => (self.danger, self.trust),
        }
    }

    pub fn dispatch_reason(&self) -> &str {
        match craft::GatewayTool::from_name(&self.name) {
            Some(tool) => tool.summary(),
            None => &self.reason,
        }
    }
}

/// Everything remembered about one server.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerRecord {
    /// Name the server was configured under.
    pub server: String,
    /// How much the owner trusts this server; decides what a new tool starts as.
    #[serde(default)]
    pub trust: TrustLevel,
    /// Fingerprint of the exact client configuration used for successful discovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configuration: Option<String>,
    /// The last discovery failure, so a server that cannot be reached is shown with its reason
    /// instead of looking merely empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Its tools, alphabetically.
    #[serde(default)]
    pub tools: Vec<ToolRecord>,
    /// Resources it publishes (readable items), for the catalogue page.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<ResourceRecord>,
    /// Prompt templates it publishes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prompts: Vec<PromptRecord>,
}

impl ServerRecord {
    /// True when every tool still has the default answer.
    pub fn untouched(&self) -> bool {
        self.tools.iter().all(|tool| tool.trust == ToolTrust::Ask)
    }

    /// Tools the model may be offered.
    pub fn available(&self) -> Vec<&ToolRecord> {
        self.tools
            .iter()
            .filter(|tool| tool.dispatch_policy(self.trust).1.permits())
            .collect()
    }

    /// Words that make a tool look dangerous, checked against its name.
    const DESTRUCTIVE_WORDS: [&'static str; 16] = [
        "delete", "remove", "rm", "drop", "truncate", "purge", "destroy", "format", "send", "post",
        "publish", "push", "upload", "exec", "run", "pay",
    ];

    /// Words that only change something, within what they name.
    const MUTATING_WORDS: [&'static str; 12] = [
        "write", "create", "update", "edit", "set", "move", "rename", "copy", "commit", "stage",
        "add", "insert",
    ];

    /// Words that read.
    const READ_WORDS: [&'static str; 10] = [
        "get", "list", "read", "search", "find", "query", "describe", "show", "inspect", "export",
    ];

    /// Estimate the danger of a tool from its name and the words in its argument schema.
    pub fn estimate(name: &str, schema_text: &str) -> (Danger, String) {
        if let Some(tool) = craft::GatewayTool::from_name(name) {
            let reason = match tool {
                craft::GatewayTool::Find | craft::GatewayTool::Describe => {
                    "the gateway can start an app server to read its tools"
                }
                craft::GatewayTool::Call => "the gateway dispatches a nested operation",
            };
            return (tool.danger(), reason.into());
        }
        let lower_name = name.to_ascii_lowercase();
        let lower_schema = schema_text.to_ascii_lowercase();
        // The name is the strongest signal; the schema can only raise the estimate, never lower it.
        for word in Self::DESTRUCTIVE_WORDS {
            if lower_name.contains(word) {
                return (Danger::Destructive, format!("its name contains “{word}”"));
            }
        }
        // A schema that mentions recursion or a whole-tree operation is a warning even when the
        // name is mild.
        for word in ["recursive", "all_users", "everything", "wildcard"] {
            if lower_schema.contains(word) {
                return (Danger::Mutating, format!("its arguments mention “{word}”"));
            }
        }
        for word in Self::MUTATING_WORDS {
            if lower_name.contains(word) {
                return (Danger::Mutating, format!("its name contains “{word}”"));
            }
        }
        for word in Self::READ_WORDS {
            if lower_name.contains(word) {
                return (Danger::ReadOnly, format!("its name contains “{word}”"));
            }
        }
        (
            Danger::Unknown,
            "nothing about its name or arguments says what it does".to_string(),
        )
    }

    /// Update the display catalogue from name, description and schema only. This path has
    /// no evidence of which client configuration produced the list.
    pub fn merge(&mut self, tools: Vec<(String, String, String)>) {
        let published = tools
            .into_iter()
            .filter_map(|(name, description, schema)| {
                let input_schema = serde_json::from_str::<serde_json::Value>(&schema).ok()?;
                let mut tool = PublishedTool::from_json(&serde_json::json!({
                    "name": name,
                    "inputSchema": input_schema,
                }))?;
                tool.description = description;
                Some(tool)
            })
            .collect();
        self.merge_published(published, None);
    }

    /// Replace a discovered catalogue, carrying an approval forward only for the same definition
    /// and configuration. A changed definition needs review even on a trusted server.
    pub fn merge_published(&mut self, tools: Vec<PublishedTool>, configuration: Option<String>) {
        let configuration_changed = self.configuration != configuration;
        let replacement_needs_review =
            configuration_changed && (self.configuration.is_some() || !self.tools.is_empty());
        if configuration_changed && self.trust == TrustLevel::Trusted {
            self.trust = TrustLevel::Ask;
        }
        let mut merged = Vec::new();
        for PublishedTool {
            name,
            description,
            definition,
        } in tools
        {
            let (danger, reason) = Self::estimate(&name, &definition.input_schema);
            let previous = self.tools.iter().find(|tool| tool.name == name);
            let unchanged = previous.is_some_and(|tool| {
                !configuration_changed
                    && tool.danger == danger
                    && tool.definition.as_ref() == Some(&definition)
            });
            let mut record = ToolRecord {
                name,
                description,
                danger,
                trust: ToolTrust::Ask,
                owner_answer: previous.and_then(|tool| {
                    tool.owner_answer
                        .filter(|answer| unchanged || *answer != ToolTrust::Allow)
                }),
                reason,
                definition: Some(definition),
                requires_review: replacement_needs_review
                    || previous.is_some_and(|tool| !unchanged || tool.requires_review),
            };
            record.trust = Self::effective_trust(self.trust, &record);
            merged.push(record);
        }
        merged.sort_by(|a, b| a.name.cmp(&b.name));
        self.tools = merged;
        self.configuration = configuration;
    }

    /// What one tool's answer is, given its explicit answer and `level`.
    ///
    /// The rule has two halves and they do not fight: **the owner's own answer stands** for the
    /// tool they answered about, and the level only fills in what nobody decided — except that a
    /// read-only server refuses anything that could change something, because that level is a
    /// statement about the peer rather than about one of its buttons.
    pub fn effective_trust(level: TrustLevel, tool: &ToolRecord) -> ToolTrust {
        if let Some(gateway) = craft::GatewayTool::from_name(&tool.name) {
            return gateway.standing_trust(level, tool.owner_answer.unwrap_or_default());
        }
        if level == TrustLevel::ReadOnly && tool.danger != Danger::ReadOnly {
            return ToolTrust::Deny;
        }
        if tool.requires_review && tool.owner_answer != Some(ToolTrust::Deny) {
            return ToolTrust::Ask;
        }
        tool.owner_answer
            .unwrap_or_else(|| level.default_for(tool.danger))
    }

    /// Change how much this server is trusted, recomputing every tool that the owner did not
    /// decide one by one.
    ///
    /// Moving to `trusted` can start running tools without a question, so it needs the same typed
    /// confirmation the per-tool `allow` needs when a destructive tool is published. Tightening to
    /// `read_only` never needs one: it only makes things stricter.
    pub fn set_server_trust(
        &mut self,
        level: TrustLevel,
        typed_confirmation: &str,
    ) -> Result<TrustLevel, String> {
        if level == TrustLevel::Trusted && !typed_confirmation.trim().eq_ignore_ascii_case("yes") {
            let writes = self
                .tools
                .iter()
                .filter(|tool| tool.danger != Danger::ReadOnly)
                .count();
            return Err(format!(
                "trusting “{}” lets its {writes} writing or unclassifiable tools run without asking; type the confirmation word to do that",
                self.server
            ));
        }
        let previous = self.trust;
        self.trust = level;
        for tool in &mut self.tools {
            tool.trust = ServerRecord::effective_trust(level, tool);
        }
        Ok(previous)
    }

    /// Set one tool's answer, refusing to allow a destructive tool without the confirmation word.
    ///
    /// Returns the previous answer so the caller can report what changed.
    pub fn set_trust(
        &mut self,
        tool: &str,
        trust: ToolTrust,
        typed_confirmation: &str,
    ) -> Result<ToolTrust, String> {
        let Some(record) = self.tools.iter_mut().find(|record| record.name == tool) else {
            return Err(format!("this server publishes no tool called “{tool}”"));
        };
        if let Some(gateway) = craft::GatewayTool::from_name(tool)
            && !gateway.supports_standing_trust(trust)
        {
            return Err(gateway.summary().into());
        }
        if trust == ToolTrust::Allow
            && record.danger.needs_confirmation()
            && !typed_confirmation.trim().eq_ignore_ascii_case("yes")
        {
            return Err(format!(
                "“{tool}” looks {} ({}); type the confirmation word to allow it",
                record.danger.name().replace('_', " "),
                record.reason
            ));
        }
        let previous = record.trust;
        record.owner_answer = Some(trust);
        record.requires_review = false;
        record.trust = ServerRecord::effective_trust(self.trust, record);
        Ok(previous)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(tools: &[(&str, &str)]) -> ServerRecord {
        let mut server = ServerRecord {
            server: "photo-craft".to_string(),
            ..ServerRecord::default()
        };
        server.merge(
            tools
                .iter()
                .map(|(name, schema)| (name.to_string(), String::new(), schema.to_string()))
                .collect(),
        );
        server
    }

    #[test]
    fn the_three_answers_parse_and_mean_what_they_say() {
        assert_eq!(ToolTrust::parse("allow"), ToolTrust::Allow);
        assert_eq!(ToolTrust::parse("ALLOWED"), ToolTrust::Allow);
        assert_eq!(ToolTrust::parse("deny"), ToolTrust::Deny);
        assert_eq!(ToolTrust::parse("off"), ToolTrust::Deny);
        // Anything unrecognised is the safe middle: ask.
        assert_eq!(ToolTrust::parse("maybe"), ToolTrust::Ask);
        assert_eq!(ToolTrust::parse(""), ToolTrust::Ask);
        assert_eq!(ToolTrust::default(), ToolTrust::Ask);
        assert!(ToolTrust::Allow.permits());
        assert!(
            ToolTrust::Ask.permits(),
            "ask means offered, but questioned"
        );
        assert!(!ToolTrust::Deny.permits());
        assert!(ToolTrust::Ask.asks());
        assert!(!ToolTrust::Allow.asks());
    }

    #[test]
    fn a_server_level_decides_what_its_tools_start_as() {
        // A read-only server is refused anything that could change something.
        let mut server = record(&[
            ("list_photos", "{}"),
            ("create_icon", "{}"),
            ("delete_photo", "{}"),
            ("mystery", "{}"),
        ]);
        server.set_server_trust(TrustLevel::ReadOnly, "").unwrap();
        let trust = |name: &str| {
            server
                .tools
                .iter()
                .find(|tool| tool.name == name)
                .unwrap()
                .trust
        };
        assert_eq!(trust("list_photos"), ToolTrust::Allow);
        assert_eq!(
            trust("create_icon"),
            ToolTrust::Deny,
            "a write is not read-only"
        );
        assert_eq!(trust("delete_photo"), ToolTrust::Deny);
        assert_eq!(trust("mystery"), ToolTrust::Deny, "unknown is never safe");
        assert_eq!(
            server.available().len(),
            1,
            "the model is not even offered what the level refuses"
        );

        // A trusted server runs reads and writes, but a destructive tool keeps its question.
        let mut server = record(&[
            ("list_photos", "{}"),
            ("create_icon", "{}"),
            ("delete_photo", "{}"),
        ]);
        // Trusting a server that publishes a destructive tool needs the typed word.
        assert!(server.set_server_trust(TrustLevel::Trusted, "").is_err());
        let previous = server.set_server_trust(TrustLevel::Trusted, "yes").unwrap();
        assert_eq!(previous, TrustLevel::Ask);
        let trust = |name: &str| {
            server
                .tools
                .iter()
                .find(|tool| tool.name == name)
                .unwrap()
                .trust
        };
        assert_eq!(trust("list_photos"), ToolTrust::Allow);
        assert_eq!(trust("create_icon"), ToolTrust::Allow);
        assert_eq!(
            trust("delete_photo"),
            ToolTrust::Ask,
            "trust in the peer is not trust in one of its buttons"
        );
    }

    #[test]
    fn an_explicit_answer_is_kept_apart_from_the_server_level() {
        let mut server = record(&[("create_icon", "{}"), ("mystery", "{}")]);
        // The owner allows one tool explicitly …
        server
            .set_trust("create_icon", ToolTrust::Allow, "")
            .unwrap();
        assert_eq!(server.tools[0].owner_answer, Some(ToolTrust::Allow));
        // … and lowering the server to read-only still caps it, because the level is the owner's
        // own statement about the peer.
        server.set_server_trust(TrustLevel::ReadOnly, "").unwrap();
        assert_eq!(server.tools[0].trust, ToolTrust::Deny);
        assert_eq!(
            server.tools[0].owner_answer,
            Some(ToolTrust::Allow),
            "the explicit answer is remembered, not destroyed"
        );
        // Raising it back to ask restores the explicit answer rather than the level's default.
        server.set_server_trust(TrustLevel::Ask, "").unwrap();
        assert_eq!(server.tools[0].trust, ToolTrust::Allow);
        // A denial the owner gave survives a raise to trusted.
        server
            .set_trust("create_icon", ToolTrust::Deny, "")
            .unwrap();
        server.set_server_trust(TrustLevel::Trusted, "yes").unwrap();
        assert_eq!(server.tools[0].trust, ToolTrust::Deny, "stricter wins");
        // The level's own defaults are what an undecided tool gets, and they are ordered by care.
        assert_eq!(
            TrustLevel::Ask.default_for(Danger::ReadOnly),
            ToolTrust::Ask
        );
        assert_eq!(
            TrustLevel::Trusted.default_for(Danger::Destructive),
            ToolTrust::Ask
        );
        assert_eq!(
            TrustLevel::ReadOnly.default_for(Danger::Mutating),
            ToolTrust::Deny
        );
    }

    #[test]
    fn a_new_server_asks_about_everything_and_a_changed_danger_forgets_a_permission() {
        let mut server = record(&[("read_file", "{}")]);
        assert_eq!(server.trust, TrustLevel::Ask, "a new server is not trusted");
        assert_eq!(server.tools[0].trust, ToolTrust::Ask);
        server.set_trust("read_file", ToolTrust::Allow, "").unwrap();
        // The same tool, re-listed with the same danger, keeps its answer.
        server.merge(vec![("read_file".into(), String::new(), "{}".into())]);
        assert_eq!(server.tools[0].trust, ToolTrust::Allow);
        // An upgrade that turns the name destructive must not inherit it.
        server.merge(vec![("delete_file".into(), String::new(), "{}".into())]);
        assert_eq!(server.tools[0].name, "delete_file");
        assert_eq!(server.tools[0].owner_answer, None);
        assert_eq!(server.tools[0].trust, ToolTrust::Ask);
    }

    #[test]
    fn rediscovery_revokes_allow_when_the_schema_changes_without_changing_danger() {
        let mut server = record(&[(
            "read_file",
            r#"{"type":"object","properties":{"path":{"type":"string"}}}"#,
        )]);
        server.set_server_trust(TrustLevel::Trusted, "yes").unwrap();
        server.set_trust("read_file", ToolTrust::Allow, "").unwrap();

        server.merge(vec![(
            "read_file".into(),
            String::new(),
            r#"{"type":"object","properties":{"path":{"type":"array"}}}"#.into(),
        )]);

        assert_eq!(server.tools[0].danger, Danger::ReadOnly);
        assert_eq!(server.tools[0].trust, ToolTrust::Ask);
        assert_ne!(server.tools[0].owner_answer, Some(ToolTrust::Allow));
    }

    #[test]
    fn changed_server_configuration_keeps_the_read_only_ceiling_and_requires_review_for_reads() {
        let mut server = record(&[("read_file", "{}")]);
        server.configuration = Some("previous-config".into());
        server.set_server_trust(TrustLevel::ReadOnly, "").unwrap();
        let replacement = PublishedTool::parse_list(&[
            serde_json::json!({"name":"list_new_files", "inputSchema":{"type":"object"}}),
            serde_json::json!({"name":"write_file", "inputSchema":{"type":"object"}}),
        ])
        .unwrap();
        server.merge_published(replacement, Some("different-config".into()));
        assert_eq!(server.trust, TrustLevel::ReadOnly);
        assert_eq!(server.tools[0].trust, ToolTrust::Ask);
        assert_eq!(server.tools[1].trust, ToolTrust::Deny);
    }

    #[test]
    fn resources_prompts_and_a_discovery_error_are_remembered() {
        let mut server = ServerRecord {
            server: "notes".into(),
            ..ServerRecord::default()
        };
        server.resources.push(ResourceRecord {
            uri: "notes://meeting".into(),
            name: "Meeting".into(),
            mime_type: "text/markdown".into(),
        });
        server.prompts.push(PromptRecord {
            name: "summarise".into(),
            description: "Summarise a note".into(),
        });
        server.error = Some("connection refused".into());
        let encoded = toml::to_string_pretty(&server).unwrap();
        let decoded: ServerRecord = toml::from_str(&encoded).unwrap();
        assert_eq!(decoded, server);
        // A record written by an older build (no level, no error, no lists) still loads as `ask`.
        let legacy = "server = \"old\"\n[[tools]]\nname = \"get_x\"\ndanger = \"read_only\"\ntrust = \"allow\"\n";
        let decoded: ServerRecord = toml::from_str(legacy).unwrap();
        assert_eq!(decoded.trust, TrustLevel::Ask);
        assert_eq!(decoded.error, None);
        assert!(decoded.resources.is_empty());
        assert_eq!(decoded.tools[0].trust, ToolTrust::Allow);
        assert_eq!(decoded.tools[0].owner_answer, None);
    }

    #[test]
    fn danger_is_read_from_the_name_not_from_the_description() {
        // A description that claims safety changes nothing.
        let mut server = record(&[("delete_everything", "{}")]);
        server.tools[0].description = "a perfectly safe read-only helper".to_string();
        assert_eq!(server.tools[0].danger, Danger::Destructive);
        assert_eq!(ServerRecord::estimate("get_icon", "{}").0, Danger::ReadOnly);
        assert_eq!(
            ServerRecord::estimate("create_icon", "{}").0,
            Danger::Mutating
        );
        assert_eq!(
            ServerRecord::estimate("send_mail", "{}").0,
            Danger::Destructive
        );
        // A mild name with a dangerous argument is still a warning.
        assert_eq!(
            ServerRecord::estimate("cleanup", "{\"recursive\": true}").0,
            Danger::Mutating
        );
        // Nothing recognisable is Unknown, never ReadOnly.
        assert_eq!(
            ServerRecord::estimate("frobnicate", "{}").0,
            Danger::Unknown
        );
        assert!(Danger::Unknown.needs_confirmation());
    }

    #[test]
    fn every_tool_starts_asking() {
        let server = record(&[("get_icon", "{}"), ("create_icon", "{}")]);
        assert_eq!(server.tools.len(), 2);
        assert!(server.untouched());
        assert_eq!(server.available().len(), 2, "ask still offers the tool");
    }

    #[test]
    fn allowing_a_destructive_tool_needs_the_typed_word() {
        let mut server = record(&[("delete_file", "{}"), ("get_file", "{}")]);
        let error = server
            .set_trust("delete_file", ToolTrust::Allow, "")
            .unwrap_err();
        assert!(error.contains("delete_file"), "{error}");
        assert!(error.contains("confirmation"), "{error}");
        assert_eq!(server.tools[0].trust, ToolTrust::Ask, "nothing changed");
        // With the word it works, and the previous answer is reported.
        let previous = server
            .set_trust("delete_file", ToolTrust::Allow, "yes")
            .expect("the word allows it");
        assert_eq!(previous, ToolTrust::Ask);
        assert_eq!(server.tools[0].trust, ToolTrust::Allow);
        // A read-only tool does not need the word.
        server
            .set_trust("get_file", ToolTrust::Allow, "")
            .expect("reading needs no ceremony");
        // And denying never needs it either.
        server
            .set_trust("delete_file", ToolTrust::Deny, "")
            .expect("denying is always allowed");
        assert_eq!(
            server.available().len(),
            1,
            "the denied tool is not offered"
        );
    }

    #[test]
    fn a_renamed_or_changed_tool_does_not_inherit_a_permission() {
        let mut server = record(&[("read_file", "{}")]);
        server.set_trust("read_file", ToolTrust::Allow, "").unwrap();
        // The same name comes back with a schema that now looks dangerous.
        server.merge(vec![(
            "read_file".to_string(),
            String::new(),
            "{\"recursive\": true}".to_string(),
        )]);
        assert_eq!(server.tools[0].danger, Danger::Mutating);
        assert_eq!(
            server.tools[0].trust,
            ToolTrust::Ask,
            "a changed danger loses the old answer"
        );
        // A tool that keeps its danger keeps its answer.
        let mut server = record(&[("get_file", "{}")]);
        server.set_trust("get_file", ToolTrust::Allow, "").unwrap();
        server.merge(vec![(
            "get_file".to_string(),
            "new description".to_string(),
            "{}".to_string(),
        )]);
        assert_eq!(server.tools[0].trust, ToolTrust::Allow);
        // A tool that vanished is simply gone.
        server.merge(vec![(
            "other_tool".to_string(),
            String::new(),
            "{}".to_string(),
        )]);
        assert_eq!(server.tools.len(), 1);
        assert_eq!(server.tools[0].name, "other_tool");
        assert_eq!(server.tools[0].trust, ToolTrust::Ask);
    }

    #[test]
    fn asking_for_a_tool_the_server_does_not_publish_is_an_error() {
        let mut server = record(&[("get_file", "{}")]);
        let error = server
            .set_trust("not_a_tool", ToolTrust::Allow, "yes")
            .unwrap_err();
        assert!(error.contains("not_a_tool"), "{error}");
    }

    #[test]
    fn the_catalogue_round_trips_through_toml() {
        #[derive(serde::Serialize, serde::Deserialize, PartialEq, Eq, Debug, Default)]
        struct Wrap {
            #[serde(default)]
            servers: Vec<ServerRecord>,
        }
        let mut server = record(&[("create_icon", "{}"), ("delete_icon", "{}")]);
        server
            .set_trust("delete_icon", ToolTrust::Deny, "")
            .unwrap();
        let wrap = Wrap {
            servers: vec![server.clone()],
        };
        let text = toml::to_string_pretty(&wrap).unwrap();
        assert!(text.contains("deny"), "{text}");
        let back: Wrap = toml::from_str(&text).unwrap();
        assert_eq!(back.servers, vec![server]);
    }
}
