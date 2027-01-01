//! KIT.1 activity toolkits, deterministic catalogue discovery and optional recommendations.
//!
//! Toolkits are selection state over the existing capability catalogue. Selecting or preparing a
//! toolkit never grants a permission, never opens a transport and never executes a tool: every
//! actual call still goes through the existing broker, policy and approval path. The service is
//! transport-independent and persists its state in the existing profile session database.

use rc_core::agent_tools::AgentToolPermission;
use rc_core::capabilities::{
    CapabilityIndex, CapabilityQuery, CapabilityRecord, Locality, Readiness,
};
use rc_core::mcptools::{Danger, ToolTrust};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub mod benchmark;
pub mod service;
#[cfg(test)]
mod tests;

pub use service::{
    DEFAULT_RECOMMENDATION_BATCH, MAX_RECOMMENDATION_BATCH, MAX_TOOLKIT_TOOL_TEXT_CHARS,
    RECOMMENDATION_TTL_SECONDS, TOOLKIT_STATE_SCHEMA_VERSION, ToolkitBindingView, ToolkitContext,
    ToolkitContextOptions, ToolkitContextSummary, ToolkitInvocationStage, ToolkitMetricRow,
    ToolkitMetricsView, ToolkitMissing, ToolkitOperationResult, ToolkitPresetView,
    ToolkitProviderContext, ToolkitRecommendationState, ToolkitRecommendationTool,
    ToolkitRecommendationView, ToolkitScope, ToolkitService, ToolkitTaskOperation,
    ToolkitTaskRequest, ToolkitToolView, ToolkitView, has_any_toolkit_state,
};

/// Stable toolkit schema version.
pub const TOOLKIT_SCHEMA_VERSION: u32 = 1;

/// Canonical toolkit families used for deterministic matching.
pub const FAMILY_FILESYSTEM: &str = "filesystem";
pub const FAMILY_GIT: &str = "git";
pub const FAMILY_RUST_DEVELOPMENT: &str = "rust_development";
pub const FAMILY_DOCUMENT: &str = "document";
pub const FAMILY_TRANSLATION: &str = "translation";
pub const FAMILY_MAILBOX: &str = "mailbox";
pub const FAMILY_ORDERS: &str = "orders";
pub const FAMILY_COLLABORATION: &str = "collaboration";
pub const FAMILY_DEVELOPMENT: &str = "development";
pub const FAMILY_NETWORK: &str = "network";

/// Where a discoverable capability comes from. Transports stay distinct: discovering a
/// file-manager tool never exposes it through the external-collaboration MCP and vice versa.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolkitSource {
    Native,
    Developer,
    ExternalCollaboration,
    FileManagerMcp,
    PluginMcp,
    ModelTool,
}

impl ToolkitSource {
    pub fn code(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Developer => "developer",
            Self::ExternalCollaboration => "external_collaboration",
            Self::FileManagerMcp => "file_manager_mcp",
            Self::PluginMcp => "plugin_mcp",
            Self::ModelTool => "model_tool",
        }
    }
}

/// Actor-visible availability of a catalogue entry or toolkit member.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolkitAvailability {
    Available,
    Unavailable,
    Unauthorized,
    Untrusted,
    Stale,
    Missing,
}

impl ToolkitAvailability {
    pub fn code(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Unavailable => "unavailable",
            Self::Unauthorized => "unauthorized",
            Self::Untrusted => "untrusted",
            Self::Stale => "stale",
            Self::Missing => "missing",
        }
    }
}

/// One installed (or known conditional) capability in the toolkit catalogue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolkitEntry {
    pub record: CapabilityRecord,
    pub source: ToolkitSource,
    pub required_permissions: Vec<AgentToolPermission>,
    pub any_of_permissions: bool,
    pub installed: bool,
    pub available: bool,
    pub availability_reason: String,
    pub families: Vec<String>,
}

impl ToolkitEntry {
    /// Build a discoverable entry from an existing capability record.
    pub fn from_record(record: CapabilityRecord, source: ToolkitSource) -> Self {
        let families = derive_families(
            &record.server,
            &record.tool,
            &record.summary,
            &record.categories,
            &record.keywords,
            record.locality,
        );
        ToolkitEntry {
            record,
            source,
            required_permissions: Vec::new(),
            any_of_permissions: false,
            installed: true,
            available: true,
            availability_reason: String::new(),
            families,
        }
    }

    pub fn with_required_permissions(mut self, permissions: Vec<AgentToolPermission>) -> Self {
        let mut seen = BTreeSet::new();
        self.required_permissions = permissions
            .into_iter()
            .filter(|permission| seen.insert(*permission))
            .collect();
        self
    }

    pub fn with_any_of_permissions(mut self, any_of: bool) -> Self {
        self.any_of_permissions = any_of;
        self
    }

    pub fn with_families(mut self, families: &[&str]) -> Self {
        self.families = families
            .iter()
            .map(|family| (*family).to_string())
            .collect();
        self.families.sort();
        self.families.dedup();
        self
    }

    pub fn with_available(mut self, available: bool, reason: impl Into<String>) -> Self {
        self.available = available;
        self.availability_reason = reason.into();
        self
    }

    pub fn with_installed(mut self, installed: bool, reason: impl Into<String>) -> Self {
        self.installed = installed;
        self.availability_reason = reason.into();
        self
    }

    pub fn id(&self) -> String {
        self.record.id()
    }

    /// Availability for one actor's granted permissions. `None` is a local owner/native caller
    /// with no external-session permission subset; explicit deny trust still applies.
    pub fn availability_for(
        &self,
        granted: Option<&BTreeSet<AgentToolPermission>>,
    ) -> (ToolkitAvailability, String) {
        if self.record.trust == ToolTrust::Deny {
            return (
                ToolkitAvailability::Untrusted,
                "the owner denied this tool".to_string(),
            );
        }
        if !self.installed {
            return (
                ToolkitAvailability::Unavailable,
                if self.availability_reason.is_empty() {
                    "not installed".to_string()
                } else {
                    self.availability_reason.clone()
                },
            );
        }
        if !self.available {
            return (
                ToolkitAvailability::Unavailable,
                if self.availability_reason.is_empty() {
                    "no verified binding is currently available".to_string()
                } else {
                    self.availability_reason.clone()
                },
            );
        }
        if !self.record.readiness.is_ready()
            || self.record.schema.is_none()
            || self.record.revision.is_empty()
        {
            return (
                ToolkitAvailability::Stale,
                if self.record.readiness_reason.is_empty() {
                    "tool definition is not verified".to_string()
                } else {
                    self.record.readiness_reason.clone()
                },
            );
        }
        if let Some(granted) = granted {
            let missing: Vec<&str> = self
                .required_permissions
                .iter()
                .filter(|permission| !granted.contains(permission))
                .map(|permission| permission.code())
                .collect();
            let satisfied = if self.any_of_permissions {
                self.required_permissions.is_empty()
                    || self
                        .required_permissions
                        .iter()
                        .any(|permission| granted.contains(permission))
            } else {
                missing.is_empty()
            };
            if !satisfied {
                return (
                    ToolkitAvailability::Unauthorized,
                    if self.any_of_permissions {
                        format!(
                            "requires at least one owner-granted permission: {}",
                            self.required_permissions
                                .iter()
                                .map(|permission| permission.code())
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    } else {
                        format!(
                            "requires owner-granted permission(s): {}",
                            missing.join(", ")
                        )
                    },
                );
            }
        }
        (ToolkitAvailability::Available, String::new())
    }

    pub fn required_permission_codes(&self) -> Vec<String> {
        self.required_permissions
            .iter()
            .map(|permission| permission.code().to_string())
            .collect()
    }
}

/// A deterministic catalogue of toolkit entries.
#[derive(Clone, Debug)]
pub struct ToolkitCatalogue {
    entries: Vec<ToolkitEntry>,
    by_id: BTreeMap<String, usize>,
    index: CapabilityIndex,
    revision: String,
}

impl ToolkitCatalogue {
    pub fn new(mut entries: Vec<ToolkitEntry>) -> Self {
        entries.sort_by_key(|entry| entry.record.id());
        entries.dedup_by(|later, first| later.record.id() == first.record.id());
        let records: Vec<CapabilityRecord> =
            entries.iter().map(|entry| entry.record.clone()).collect();
        let index = CapabilityIndex::build(records);
        let revision = index.revision().to_string();
        let by_id = entries
            .iter()
            .enumerate()
            .map(|(position, entry)| (entry.record.id(), position))
            .collect();
        ToolkitCatalogue {
            entries,
            by_id,
            index,
            revision,
        }
    }

    /// Add discoverable records from another existing catalogue source (native built-ins,
    /// configured MCP servers, plugins). Existing ids win; no tool is fabricated or authorized.
    pub fn with_records(self, records: Vec<CapabilityRecord>) -> Self {
        let mut entries = self.entries;
        let existing: BTreeSet<String> = entries.iter().map(|entry| entry.record.id()).collect();
        for record in records {
            if existing.contains(&record.id()) {
                continue;
            }
            let source = source_for_server(&record.server);
            entries.push(ToolkitEntry::from_record(record, source));
        }
        Self::new(entries)
    }

    /// Add native developer project tools bound to a verified project scope. They are advertised
    /// only when an actual `DeveloperTools` binding produces them for the supplied project root.
    pub fn with_developer_tools(
        self,
        project_scope: std::sync::Arc<rc_core::developer::ProjectScope>,
        backups_root: std::path::PathBuf,
    ) -> Self {
        let developer = crate::native::DeveloperTools::new(
            project_scope,
            backups_root,
            rc_core::policy::DenySet::resolved(Vec::<std::path::PathBuf>::new()),
        );
        let mut entries = self.entries;
        let existing: BTreeSet<String> = entries.iter().map(|entry| entry.record.id()).collect();
        for tool in developer.tools() {
            let definition = tool.definition();
            let name = tool.name();
            let description = tool.description();
            let record = CapabilityRecord {
                server: crate::native::BUILTIN_SERVER.to_string(),
                tool: name.to_string(),
                summary: description.to_string(),
                keywords: rc_core::capabilities::search_words(name, description),
                categories: rc_core::capabilities::infer_categories(&[name, description]),
                danger: tool.danger(),
                trust: ToolTrust::Allow,
                locality: Locality::Local,
                readiness: Readiness::Ready,
                readiness_reason: String::new(),
                revision: definition.fingerprint,
                configuration: None,
                schema: Some(definition.input_schema),
            };
            if existing.contains(&record.id()) {
                continue;
            }
            let mut families = vec![FAMILY_DEVELOPMENT, FAMILY_RUST_DEVELOPMENT];
            if name.contains("file")
                || name.contains("directory")
                || name.contains("read")
                || name.contains("search")
                || name.contains("patch")
                || name.contains("create")
            {
                families.push(FAMILY_FILESYSTEM);
            }
            entries.push(
                ToolkitEntry::from_record(record, ToolkitSource::Developer)
                    .with_families(&families),
            );
        }
        Self::new(entries)
    }

    pub fn from_records(records: Vec<CapabilityRecord>) -> Self {
        let entries = records
            .into_iter()
            .map(|record| {
                let source = source_for_server(&record.server);
                ToolkitEntry::from_record(record, source)
            })
            .collect();
        Self::new(entries)
    }

    /// Build from the actual installed runtime sources available without a live GUI profile:
    /// the 30 external collaboration operations, the file-manager MCP catalogue, and the native
    /// built-in tools. Developer project tools are added by the GUI catalogue only when a real
    /// approved project binding exists.
    pub fn runtime_default() -> Self {
        let mut entries = Vec::new();
        for operation in crate::external_sessions::ExternalOperation::ALL {
            let schema = operation.input_schema();
            let description = operation.description();
            let tool = operation.tool_name();
            let schema_text = schema.to_string();
            let record = CapabilityRecord {
                server: "external_collaboration".to_string(),
                tool: tool.to_string(),
                summary: description.to_string(),
                keywords: rc_core::capabilities::search_words(tool, description),
                categories: rc_core::capabilities::infer_categories(&[tool, description]),
                danger: if operation.mutates_state() {
                    Danger::Mutating
                } else {
                    Danger::ReadOnly
                },
                trust: ToolTrust::Ask,
                locality: Locality::Local,
                readiness: Readiness::Ready,
                readiness_reason: String::new(),
                revision: rc_core::transaction::hash_bytes(
                    format!("{tool}|{description}|{schema_text}").as_bytes(),
                ),
                configuration: None,
                schema: Some(schema_text),
            };
            let mut permissions = operation.any_permissions();
            if permissions.is_empty() {
                permissions.extend(operation.permission());
            }
            let any_of = permissions.len() > 1;
            let mut entry = ToolkitEntry::from_record(record, ToolkitSource::ExternalCollaboration)
                .with_required_permissions(permissions)
                .with_any_of_permissions(any_of);
            if !entry
                .families
                .iter()
                .any(|family| family == FAMILY_COLLABORATION)
            {
                entry.families.push(FAMILY_COLLABORATION.to_string());
            }
            entries.push(entry);
        }
        for tool in rc_agent::server::catalogue_descriptors(true, true) {
            let schema = tool.input_schema.clone();
            let schema_text = schema.to_string();
            let summary = format!("{}: {}", tool.title, tool.description);
            let record = CapabilityRecord {
                server: "file_manager_mcp".to_string(),
                tool: tool.name.clone(),
                summary,
                keywords: rc_core::capabilities::search_words(&tool.name, &tool.description),
                categories: rc_core::capabilities::infer_categories(&[
                    &tool.name,
                    &tool.description,
                ]),
                danger: if tool.destructive {
                    Danger::Destructive
                } else {
                    Danger::ReadOnly
                },
                trust: ToolTrust::Ask,
                locality: Locality::Local,
                readiness: Readiness::Ready,
                readiness_reason: String::new(),
                revision: rc_core::transaction::hash_bytes(
                    format!("{}|{}|{}", tool.name, tool.description, schema_text).as_bytes(),
                ),
                configuration: None,
                schema: Some(schema_text),
            };
            entries.push(ToolkitEntry::from_record(
                record,
                ToolkitSource::FileManagerMcp,
            ));
        }
        for native in crate::native::builtin_tools() {
            let definition = native.definition();
            let summary = native.description().to_string();
            let record = CapabilityRecord {
                server: crate::native::BUILTIN_SERVER.to_string(),
                tool: native.name().to_string(),
                keywords: rc_core::capabilities::search_words(native.name(), &summary),
                categories: rc_core::capabilities::infer_categories(&[native.name(), &summary]),
                summary,
                danger: native.danger(),
                trust: ToolTrust::Allow,
                locality: Locality::Local,
                readiness: Readiness::Ready,
                readiness_reason: String::new(),
                revision: definition.fingerprint,
                configuration: None,
                schema: Some(definition.input_schema),
            };
            entries.push(ToolkitEntry::from_record(record, ToolkitSource::Native));
        }
        Self::new(entries)
    }

    pub fn entries(&self) -> &[ToolkitEntry] {
        &self.entries
    }

    pub fn records(&self) -> &[CapabilityRecord] {
        self.index.records()
    }

    pub fn index(&self) -> &CapabilityIndex {
        &self.index
    }

    pub fn revision(&self) -> &str {
        &self.revision
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entry_by_id(&self, id: &str) -> Option<&ToolkitEntry> {
        self.by_id
            .get(&normalise_id(id))
            .map(|index| &self.entries[*index])
    }

    /// Resolve an exact capability id, `server/tool`, or an unambiguous bare tool name without
    /// any inference. Ambiguous bare names return a typed error instead of guessing.
    pub fn resolve(&self, token: &str) -> Result<&ToolkitEntry, ToolkitError> {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return Err(ToolkitError::new(
                "toolkit_tool_not_found",
                "A tool identifier must not be empty.",
            ));
        }
        let normalised = normalise_id(trimmed);
        if let Some(entry) = self.entry_by_id(&normalised) {
            return Ok(entry);
        }
        let lower = trimmed.to_ascii_lowercase();
        let matches: Vec<&ToolkitEntry> = self
            .entries
            .iter()
            .filter(|entry| entry.record.tool.to_ascii_lowercase() == lower)
            .collect();
        match matches.len() {
            0 => Err(ToolkitError::new(
                "toolkit_tool_not_found",
                format!("No installed toolkit capability has the identity `{trimmed}`."),
            )),
            1 => Ok(matches[0]),
            _ => Err(ToolkitError::new(
                "toolkit_tool_ambiguous",
                format!(
                    "`{trimmed}` names more than one tool; use the qualified server__tool identity."
                ),
            )),
        }
    }

    /// Explicit exact tool mentions embedded in natural-language request text. Qualified ids
    /// (`server__tool`) and underscore tool names are matched on token boundaries; negative
    /// clauses are excluded so "do not give me git_log" stays a restriction.
    pub fn exact_tool_mentions(&self, text: &str) -> Vec<&ToolkitEntry> {
        let lower = text.to_ascii_lowercase();
        let mut mentions = Vec::new();
        for entry in &self.entries {
            let tool = entry.record.tool.to_ascii_lowercase();
            let identity = entry.record.id().to_ascii_lowercase();
            let qualified = lower.contains(&identity);
            let bare = (tool.contains('_') || tool.chars().count() >= 6)
                && lower
                    .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .any(|word| word == tool);
            if !qualified && !bare {
                continue;
            }
            if token_in_negative_clause(&lower, &tool)
                || token_in_negative_clause(&lower, &identity)
            {
                continue;
            }
            mentions.push(entry);
        }
        mentions.sort_by_key(|entry| entry.id());
        mentions
    }

    /// Resolve a token that is either an exact tool identity/name or a known toolkit family.
    pub fn resolve_family_or_tool<'a>(
        &'a self,
        token: &'a str,
    ) -> Result<ToolkitResolvedToken<'a>, ToolkitError> {
        if let Some(family) = canonical_family(token) {
            return Ok(ToolkitResolvedToken::Family(family));
        }
        self.resolve(token).map(ToolkitResolvedToken::Tool)
    }

    /// Deterministic explicit catalogue search (compact candidates, never schemas).
    pub fn search(
        &self,
        query: &str,
        granted: Option<&BTreeSet<AgentToolPermission>>,
        include_unavailable: bool,
        limit: usize,
    ) -> Result<Vec<ToolkitCatalogueMatch>, ToolkitError> {
        let limit = limit.clamp(1, 20);
        let page = self
            .index
            .search(&CapabilityQuery {
                text: query.to_string(),
                ..CapabilityQuery::new(query)
            })
            .map_err(|error| ToolkitError::new("toolkit_catalogue_error", format!("{error:?}")))?;
        let mut matches = Vec::new();
        for candidate in page.matches {
            let Some(entry) = self.entry_by_id(&candidate.id) else {
                continue;
            };
            let (availability, reason) = entry.availability_for(granted);
            if !include_unavailable && availability != ToolkitAvailability::Available {
                continue;
            }
            matches.push(self.match_view(entry, availability, reason));
            if matches.len() >= limit {
                break;
            }
        }
        if matches.len() < limit && !query.trim().is_empty() {
            // Exact identity resolution must work even when the deterministic scorer did not
            // rank a long identity in the top page.
            let exact = self.resolve(query).ok().map(|entry| {
                let (availability, reason) = entry.availability_for(granted);
                (entry, availability, reason)
            });
            if let Some((entry, availability, reason)) = exact
                && !matches.iter().any(|row| row.id == entry.id())
                && (include_unavailable || availability == ToolkitAvailability::Available)
            {
                matches.insert(0, self.match_view(entry, availability, reason));
                matches.truncate(limit);
            }
        }
        Ok(matches)
    }

    fn match_view(
        &self,
        entry: &ToolkitEntry,
        availability: ToolkitAvailability,
        reason: String,
    ) -> ToolkitCatalogueMatch {
        ToolkitCatalogueMatch {
            id: entry.id(),
            server: entry.record.server.clone(),
            tool: entry.record.tool.clone(),
            source: entry.source,
            summary: entry.record.summary.clone(),
            categories: entry.record.categories.clone(),
            families: entry.families.clone(),
            danger: entry.record.danger,
            trust: entry.record.trust,
            locality: entry.record.locality,
            readiness: entry.record.readiness,
            availability,
            availability_reason: reason,
            required_permissions: entry.required_permission_codes(),
            schema_bytes: entry.record.schema_bytes(),
            revision: entry.record.revision.clone(),
            reason: "deterministic_catalogue_match".to_string(),
        }
    }

    /// Explicit catalogue lookup for one exact identity. Only this operation returns the schema.
    pub fn describe(
        &self,
        token: &str,
        granted: Option<&BTreeSet<AgentToolPermission>>,
    ) -> Result<ToolkitToolDescription, ToolkitError> {
        let entry = self.resolve(token)?;
        let (availability, reason) = entry.availability_for(granted);
        Ok(ToolkitToolDescription {
            id: entry.id(),
            server: entry.record.server.clone(),
            tool: entry.record.tool.clone(),
            source: entry.source,
            summary: entry.record.summary.clone(),
            families: entry.families.clone(),
            danger: entry.record.danger,
            trust: entry.record.trust,
            locality: entry.record.locality,
            readiness: entry.record.readiness,
            availability,
            availability_reason: reason,
            required_permissions: entry.required_permission_codes(),
            revision: entry.record.revision.clone(),
            schema: entry.record.schema.clone(),
            schema_bytes: entry.record.schema_bytes(),
            content_trust: "data_only".to_string(),
        })
    }

    /// Catalogue inventory counts from actual entries. No schema content is included.
    pub fn inventory(&self) -> ToolkitInventory {
        let mut by_source: BTreeMap<ToolkitSource, usize> = BTreeMap::new();
        let mut families: BTreeMap<String, usize> = BTreeMap::new();
        for entry in &self.entries {
            *by_source.entry(entry.source).or_default() += 1;
            for family in &entry.families {
                *families.entry(family.clone()).or_default() += 1;
            }
        }
        let source_rows = by_source
            .into_iter()
            .map(|(source, count)| ToolkitSourceCount {
                source: source.code().to_string(),
                count,
            })
            .collect();
        let family_rows = families
            .into_iter()
            .map(|(family, count)| ToolkitFamilyCount { family, count })
            .collect();
        let installed = self.entries.iter().filter(|entry| entry.installed).count();
        let available = self
            .entries
            .iter()
            .filter(|entry| entry.availability_for(None).0 == ToolkitAvailability::Available)
            .count();
        ToolkitInventory {
            total: self.entries.len(),
            installed,
            available,
            by_source: source_rows,
            families: family_rows,
            external_collaboration_operations: self
                .entries
                .iter()
                .filter(|entry| entry.source == ToolkitSource::ExternalCollaboration)
                .count(),
            file_manager_mcp_tools: self
                .entries
                .iter()
                .filter(|entry| entry.source == ToolkitSource::FileManagerMcp)
                .count(),
            native_tools: self
                .entries
                .iter()
                .filter(|entry| entry.source == ToolkitSource::Native)
                .count(),
            catalogue_revision: self.revision.clone(),
            content_trust: "data_only".to_string(),
        }
    }

    /// Entries tagged with one canonical family.
    pub fn entries_in_family(&self, family: &str) -> Vec<&ToolkitEntry> {
        self.entries
            .iter()
            .filter(|entry| entry.families.iter().any(|held| held == family))
            .collect()
    }

    pub fn full_schema_bytes(&self) -> usize {
        self.entries
            .iter()
            .map(|entry| entry.record.schema_bytes())
            .sum()
    }
}

/// Result of resolving a token against the catalogue.
#[derive(Clone, Debug)]
pub enum ToolkitResolvedToken<'a> {
    Family(String),
    Tool(&'a ToolkitEntry),
}

/// Compact search/explain row for one catalogue entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolkitCatalogueMatch {
    pub id: String,
    pub server: String,
    pub tool: String,
    pub source: ToolkitSource,
    pub summary: String,
    pub categories: Vec<String>,
    pub families: Vec<String>,
    pub danger: Danger,
    pub trust: ToolTrust,
    pub locality: Locality,
    pub readiness: Readiness,
    pub availability: ToolkitAvailability,
    pub availability_reason: String,
    pub required_permissions: Vec<String>,
    pub schema_bytes: usize,
    pub revision: String,
    pub reason: String,
}

/// Explicit one-tool catalogue lookup, including the schema only on demand.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolkitToolDescription {
    pub id: String,
    pub server: String,
    pub tool: String,
    pub source: ToolkitSource,
    pub summary: String,
    pub families: Vec<String>,
    pub danger: Danger,
    pub trust: ToolTrust,
    pub locality: Locality,
    pub readiness: Readiness,
    pub availability: ToolkitAvailability,
    pub availability_reason: String,
    pub required_permissions: Vec<String>,
    pub revision: String,
    pub schema: Option<String>,
    pub schema_bytes: usize,
    pub content_trust: String,
}

/// Inventory counts for the actual catalogue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolkitInventory {
    pub total: usize,
    pub installed: usize,
    pub available: usize,
    pub by_source: Vec<ToolkitSourceCount>,
    pub families: Vec<ToolkitFamilyCount>,
    pub external_collaboration_operations: usize,
    pub file_manager_mcp_tools: usize,
    pub native_tools: usize,
    pub catalogue_revision: String,
    pub content_trust: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolkitSourceCount {
    pub source: String,
    pub count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolkitFamilyCount {
    pub family: String,
    pub count: usize,
}

/// A typed toolkit service error with a stable machine code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolkitError {
    code: &'static str,
    message: String,
}

impl ToolkitError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        ToolkitError {
            code,
            message: message.into(),
        }
    }

    pub fn code(&self) -> &'static str {
        self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "ok": false,
            "error": {"code": self.code, "message": self.message},
        })
    }
}

impl std::fmt::Display for ToolkitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ToolkitError {}

impl From<crate::durable_tasks::TaskError> for ToolkitError {
    fn from(error: crate::durable_tasks::TaskError) -> Self {
        ToolkitError::new("toolkit_storage_error", error.to_string())
    }
}

impl From<crate::session_store::StorageError> for ToolkitError {
    fn from(error: crate::session_store::StorageError) -> Self {
        ToolkitError::new("toolkit_storage_error", error.to_string())
    }
}

fn source_for_server(server: &str) -> ToolkitSource {
    match server {
        crate::native::BUILTIN_SERVER => ToolkitSource::Native,
        "external_collaboration" => ToolkitSource::ExternalCollaboration,
        "file_manager_mcp" => ToolkitSource::FileManagerMcp,
        _ => ToolkitSource::PluginMcp,
    }
}

/// Normalise `server.tool` / `server/tool` spellings to the canonical `server__tool` identity.
pub fn normalise_id(id: &str) -> String {
    id.trim().to_ascii_lowercase().replace(['.', '/'], "__")
}

/// Canonical family for an alias token or phrase, if known. No inference is involved.
fn token_in_negative_clause(lower_text: &str, token: &str) -> bool {
    for clause in lower_text.split(['.', ';', ',', '!', '?', '\n']) {
        let clause = clause.trim();
        if clause.is_empty() || !clause.contains(token) {
            continue;
        }
        if [
            "do not give me",
            "don't give me",
            "do not include",
            "don't include",
            "do not add",
            "don't add",
            "do not prepare",
            "don't prepare",
            "without ",
            "but not ",
            "not ",
            "no ",
            "avoid ",
            "except ",
            "exclude ",
        ]
        .iter()
        .any(|phrase| clause.contains(phrase))
        {
            return true;
        }
    }
    false
}

pub fn canonical_family(text: &str) -> Option<String> {
    let lower = text.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    for (family, aliases) in family_aliases() {
        if aliases.iter().any(|alias| {
            lower == *alias
                || (alias.contains(' ') && lower.contains(alias))
                || (!alias.contains(' ')
                    && lower
                        .split(|c: char| !c.is_alphanumeric() && c != '_')
                        .any(|word| word == *alias))
        }) {
            return Some(family.to_string());
        }
    }
    None
}

/// Families matched inside a free-text request, in stable canonical order.
pub(crate) fn intent_allows_mutation(lower_text: &str) -> bool {
    let words: Vec<&str> = lower_text
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|word| !word.is_empty())
        .collect();
    if words.windows(2).any(|pair| {
        matches!(
            pair,
            ["git", "commit"] | ["create", "commit"] | ["make", "commit"] | ["new", "commit"]
        )
    }) {
        return true;
    }
    [
        "write", "save", "edit", "modify", "create", "delete", "remove", "rename", "move", "copy",
        "replace", "apply", "build", "compile", "test", "run", "install", "publish", "send",
        "upload", "push", "merge", "revert", "reset", "fix", "patch",
    ]
    .iter()
    .any(|verb| words.iter().any(|word| word == verb))
}

pub(crate) fn entries_has_mutating_family(catalogue: &ToolkitCatalogue, family: &str) -> bool {
    catalogue
        .entries_in_family(family)
        .iter()
        .any(|entry| entry.record.danger != Danger::ReadOnly)
}

pub fn families_in_text(text: &str) -> Vec<String> {
    let lower = text.to_ascii_lowercase();
    let mut matched = Vec::new();
    for (family, aliases) in family_aliases() {
        let hit = aliases.iter().any(|alias| {
            if alias.contains(' ') || alias.contains('-') {
                lower.contains(alias)
            } else {
                lower
                    .split(|c: char| !c.is_alphanumeric())
                    .any(|word| word == *alias)
            }
        });
        if hit {
            matched.push(family.to_string());
        }
    }
    matched
}

fn family_aliases() -> Vec<(&'static str, Vec<&'static str>)> {
    vec![
        (
            FAMILY_FILESYSTEM,
            vec![
                "filesystem",
                "filesystem tools",
                "file",
                "files",
                "directory",
                "directories",
                "folder",
                "folders",
            ],
        ),
        (
            FAMILY_GIT,
            vec![
                "git",
                "git tools",
                "repository",
                "version control",
                "commit",
                "commits",
                "branch",
                "branches",
            ],
        ),
        (
            FAMILY_RUST_DEVELOPMENT,
            vec![
                "rust",
                "rust tools",
                "rust development",
                "rust development tools",
                "cargo",
                "rustc",
                "compilation",
                "compiler",
            ],
        ),
        (
            FAMILY_DOCUMENT,
            vec![
                "document",
                "documents",
                "document tools",
                "docs",
                "documentation",
                "markdown",
                "office",
                "text file",
                "text files",
                "read text",
                "write text",
            ],
        ),
        (
            FAMILY_TRANSLATION,
            vec![
                "translation",
                "translation tools",
                "translations",
                "translate",
                "translator",
                "localization",
                "localisation",
            ],
        ),
        (FAMILY_MAILBOX, vec!["mailbox", "mail", "email", "emails"]),
        (
            FAMILY_ORDERS,
            vec!["order", "orders", "workplace order", "workplace orders"],
        ),
        (
            FAMILY_COLLABORATION,
            vec![
                "collaboration",
                "collaborate",
                "consultation",
                "consultations",
                "agent",
                "agents",
                "wait",
                "continuation",
            ],
        ),
        (
            FAMILY_DEVELOPMENT,
            vec![
                "development",
                "developer",
                "coding",
                "code",
                "project",
                "build",
                "test",
                "tests",
            ],
        ),
        (
            FAMILY_NETWORK,
            vec![
                "network",
                "network tools",
                "internet",
                "web",
                "http",
                "remote",
                "browser",
                "online",
            ],
        ),
    ]
}

/// Deterministic family tags derived from a record's identity, categories and keywords.
pub fn derive_families(
    server: &str,
    tool: &str,
    summary: &str,
    categories: &[String],
    keywords: &[String],
    locality: Locality,
) -> Vec<String> {
    let name = tool.to_ascii_lowercase();
    let haystack = format!(
        "{} {} {} {}",
        name,
        server.to_ascii_lowercase(),
        categories.join(" ").to_ascii_lowercase(),
        keywords.join(" ").to_ascii_lowercase()
    );
    let mut families = BTreeSet::new();
    let filesystem_names = [
        "list_directory",
        "list_panels",
        "get_active_panel",
        "navigate",
        "get_selection",
        "select",
        "copy",
        "move",
        "delete",
        "create_directory",
        "rename",
        "file_info",
        "read_text_file",
        "write_text_file",
        "search_files",
        "disk_space",
        "find_project_files",
        "list_project_directory",
        "read_project_lines",
        "apply_project_patch",
        "create_project_text_file",
        "create_project_directory",
        "search_project",
    ];
    if filesystem_names.contains(&name.as_str())
        || haystack.contains("filesystem")
        || haystack.contains("file_manager")
    {
        families.insert(FAMILY_FILESYSTEM);
    }
    if name.starts_with("git_") || haystack.contains("git") {
        families.insert(FAMILY_GIT);
        families.insert(FAMILY_DEVELOPMENT);
    }
    let document_names = [
        "read_text_file",
        "write_text_file",
        "file_info",
        "search_files",
        "list_directory",
        "help_read",
        "help_search",
        "read_project_lines",
        "create_project_text_file",
        "search_project",
    ];
    if document_names.contains(&name.as_str())
        || haystack.contains("document")
        || haystack.contains("text")
        || haystack.contains("markdown")
    {
        families.insert(FAMILY_DOCUMENT);
    }
    if haystack.contains("translat") || haystack.contains("localiz") || haystack.contains("localis")
    {
        families.insert(FAMILY_TRANSLATION);
    }
    if name.contains("mail") || haystack.contains("mailbox") || haystack.contains("email") {
        families.insert(FAMILY_MAILBOX);
    }
    if (name.contains("order") && !name.contains("reorder")) || haystack.contains("orders") {
        families.insert(FAMILY_ORDERS);
    }
    if server == "external_collaboration" {
        families.insert(FAMILY_COLLABORATION);
    }
    let development_names = [
        "find_project_files",
        "list_project_directory",
        "search_project",
        "read_project_lines",
        "apply_project_patch",
        "create_project_text_file",
        "create_project_directory",
        "run_project_command",
    ];
    if development_names.contains(&name.as_str())
        || haystack.contains("cargo")
        || haystack.contains("rust")
        || haystack.contains("develop")
        || haystack.contains("project")
    {
        families.insert(FAMILY_DEVELOPMENT);
    }
    if development_names.contains(&name.as_str())
        || haystack.contains("rust")
        || haystack.contains("cargo")
        || haystack.contains("build")
        || haystack.contains("compile")
    {
        families.insert(FAMILY_RUST_DEVELOPMENT);
    }
    if locality == Locality::Remote
        || haystack.contains("network")
        || haystack.contains("browser")
        || haystack.contains("http")
    {
        families.insert(FAMILY_NETWORK);
    }
    // `summary` is deliberately only used for families that are unambiguous hints; it is never
    // used to infer permission or trust.
    let _ = summary;
    families.into_iter().map(str::to_string).collect()
}
