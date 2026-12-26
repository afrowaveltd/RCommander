//! Declarative provider plugin packages discovered without recompiling the host (PROV.1/PROV.4).
//!
//! A provider plugin lives in `<profile>/plugins/providers/<id>/provider.toml` (bundled roots
//! follow the same convention as ordinary panel plugins). The manifest is read as plain data:
//! discovery never executes or loads anything. A broken or incompatible manifest is reported as
//! a problem and skipped, never fatal to the rest of the application.
//!
//! The manifest describes:
//!
//! * the plugin's stable identity, version and kind (`declarative` or `process`);
//! * version compatibility limits (application API version, optional app version range and
//!   provider protocol version);
//! * a provider definition built on a protocol family RCommander already implements
//!   (OpenAI-compatible Chat Completions, native Ollama, Anthropic Messages, native IPC);
//! * optional capability contributions — additional operations this extension supplies for
//!   connections using that definition, with an explicit deterministic priority.
//!
//! Plugins cannot self-verify availability or claim host-only provenance; those rules are
//! enforced by [`crate::provider_operations::CapabilityRegistry`].

use crate::provider_operations::{
    Availability, CATALOGUE_VERSION, CapabilitySource, OperationSupport, Provenance, SourceKind,
};
use std::path::{Path, PathBuf};

/// Manifest schema version understood by this host.
pub const PROVIDER_PLUGIN_SCHEMA: u32 = 1;
/// File name of a provider plugin manifest.
pub const PROVIDER_PLUGIN_MANIFEST: &str = "provider.toml";

/// Host facts compatibility limits are compared against.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostCompatibility {
    pub app_version: String,
    pub api_version: u32,
    pub provider_protocol: u32,
}

impl HostCompatibility {
    /// Current catalogue API version and provider process protocol version 1.
    pub fn new(app_version: impl Into<String>) -> Self {
        Self {
            app_version: app_version.into(),
            api_version: CATALOGUE_VERSION,
            provider_protocol: 1,
        }
    }
}

/// Compatibility limits declared by a plugin package (reusing the `compatibility_limits`
/// design from the plugin architecture plan).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompatibilityLimits {
    pub api_version: u32,
    pub min_app_version: Option<String>,
    pub max_app_version: Option<String>,
    pub provider_protocol: Option<u32>,
}

/// Result of checking a plugin against a host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompatibilityVerdict {
    Compatible,
    Incompatible(String),
}

impl CompatibilityVerdict {
    pub fn is_compatible(&self) -> bool {
        matches!(self, Self::Compatible)
    }
}

fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let trimmed = text.trim();
    let main = trimmed.split(['-', '+']).next()?;
    let mut parts = main.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

impl CompatibilityLimits {
    /// Compare this plugin's limits with the running host.
    pub fn check(&self, host: &HostCompatibility) -> CompatibilityVerdict {
        if self.api_version != host.api_version {
            return CompatibilityVerdict::Incompatible(format!(
                "plugin targets provider API {}, host provides {}",
                self.api_version, host.api_version
            ));
        }
        if let Some(required) = self.provider_protocol
            && required != host.provider_protocol
        {
            return CompatibilityVerdict::Incompatible(format!(
                "plugin targets provider protocol {}, host speaks {}",
                required, host.provider_protocol
            ));
        }
        if self.min_app_version.is_none() && self.max_app_version.is_none() {
            return CompatibilityVerdict::Compatible;
        }
        let Some(host_version) = parse_version(&host.app_version) else {
            return CompatibilityVerdict::Incompatible(format!(
                "host application version `{}` cannot be compared with the plugin's limit",
                host.app_version
            ));
        };
        if let Some(minimum) = &self.min_app_version {
            let Some(min) = parse_version(minimum) else {
                return CompatibilityVerdict::Incompatible(format!(
                    "plugin minimum application version `{minimum}` is not a version"
                ));
            };
            if host_version < min {
                return CompatibilityVerdict::Incompatible(format!(
                    "plugin needs RCommander {minimum} or newer, host is {}",
                    host.app_version
                ));
            }
        }
        if let Some(maximum) = &self.max_app_version {
            let Some(max) = parse_version(maximum) else {
                return CompatibilityVerdict::Incompatible(format!(
                    "plugin maximum application version `{maximum}` is not a version"
                ));
            };
            if host_version > max {
                return CompatibilityVerdict::Incompatible(format!(
                    "plugin supports RCommander up to {maximum}, host is {}",
                    host.app_version
                ));
            }
        }
        CompatibilityVerdict::Compatible
    }
}

/// Protocol family a declarative provider definition speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProviderProtocol {
    /// OpenAI-compatible Chat Completions (`/v1/models`, `/v1/chat/completions`).
    OpenAiChat,
    /// Native Ollama API.
    Ollama,
    /// Anthropic Messages.
    AnthropicMessages,
    /// Native local IPC (for example LocalMaxxer's framed stdio engine protocol).
    NativeIpc,
}

impl ProviderProtocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiChat => "openai_chat",
            Self::Ollama => "ollama",
            Self::AnthropicMessages => "anthropic_messages",
            Self::NativeIpc => "native_ipc",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "openai" | "openai_chat" | "openai_compatible" | "openai-compatible" => {
                Some(Self::OpenAiChat)
            }
            "ollama" | "ollama_compatible" => Some(Self::Ollama),
            "anthropic" | "anthropic_messages" | "anthropic_compatible" => {
                Some(Self::AnthropicMessages)
            }
            "native_ipc" | "native-local-ipc" | "ipc" => Some(Self::NativeIpc),
            _ => None,
        }
    }
}

/// The protocol family a connection kind speaks. Used to keep a management extension from
/// attaching to a connection of an unrelated protocol even when a definition id accidentally
/// collides.
pub fn protocol_family_of_kind(kind: crate::providers::ProviderKind) -> ProviderProtocol {
    match kind {
        crate::providers::ProviderKind::Ollama | crate::providers::ProviderKind::OllamaCloud => {
            ProviderProtocol::Ollama
        }
        crate::providers::ProviderKind::Strata
        | crate::providers::ProviderKind::LlamaCpp
        | crate::providers::ProviderKind::DeepSeek
        | crate::providers::ProviderKind::OpenAiCompatible => ProviderProtocol::OpenAiChat,
        crate::providers::ProviderKind::LocalMaxxer => ProviderProtocol::NativeIpc,
    }
}

/// The provider definition a plugin package contributes (data only, no host rebuild).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderPluginDefinition {
    pub id: String,
    pub display_name: String,
    pub protocol: ProviderProtocol,
    pub base_url: String,
    pub requires_auth: bool,
    pub dynamic_models: bool,
    pub description: Option<String>,
}

impl ProviderPluginDefinition {
    /// True when the configured endpoint is on this machine (decided from the address, never
    /// from the name).
    pub fn is_loopback(&self) -> bool {
        crate::providers::ProviderConnection::new(self.id.clone(), self.base_url.clone())
            .looks_local()
    }
}

/// One third-party credit declared by a plugin package (same honesty rules as panel plugins).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderPluginCredit {
    pub name: String,
    pub author: String,
    pub url: String,
    pub license: Option<String>,
    pub provenance: Option<String>,
}

/// Display level a declarative setup chapter contributes at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SetupChapterLevel {
    Simple,
    Advanced,
    Full,
}

impl SetupChapterLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Simple => "simple",
            Self::Advanced => "advanced",
            Self::Full => "full",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "simple" => Some(Self::Simple),
            "advanced" => Some(Self::Advanced),
            "full" => Some(Self::Full),
            _ => None,
        }
    }
}

/// Declarative Setup Guide chapter contributed by a provider package.
///
/// This is data only: the host renders it through the shared Guide contract for connections
/// whose `definition_id` matches the package definition. It carries no executable content,
/// commands or permission grants; an optional linked operation is only used to decide whether
/// the chapter is relevant, never executed by showing a chapter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderPluginSetupChapter {
    /// Stable suffix within the plugin; the effective host id is `plugin:<plugin.id>:<id>`.
    pub id: String,
    pub title: String,
    pub description: Option<String>,
    pub level: SetupChapterLevel,
    pub search_terms: Vec<String>,
    pub order: u32,
    /// Optional capability that gates whether the chapter is relevant for a connection.
    pub operation: Option<crate::provider_operations::ProviderOperation>,
}

/// A parsed provider plugin manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderPluginManifest {
    pub directory: PathBuf,
    pub manifest_path: PathBuf,
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    pub version: String,
    pub kind: SourceKind,
    pub description: Option<String>,
    pub compatibility: CompatibilityLimits,
    pub definition: ProviderPluginDefinition,
    pub contribution_priority: u8,
    pub operations: Vec<ProviderPluginOperation>,
    /// Declarative Setup Guide chapters scoped to this package's definition identity.
    pub setup_chapters: Vec<ProviderPluginSetupChapter>,
    /// For `process` plugins: fixed argv of the isolated worker (never executed by discovery).
    pub process_command: Option<Vec<String>>,
    pub credits: Vec<ProviderPluginCredit>,
}

/// One operation a plugin package contributes for connections of its provider definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderPluginOperation {
    pub operation: crate::provider_operations::ProviderOperation,
    /// When set, the host must receive explicit owner approval before running the operation.
    pub requires_authorization: Option<String>,
    pub note: Option<String>,
}

impl ProviderPluginManifest {
    /// Stable namespaced source id: `plugin:<id>@<version>`.
    pub fn source_id(&self) -> String {
        format!("plugin:{}@{}", self.id, self.version)
    }

    /// Build the capability source this package contributes to a connection instance.
    ///
    /// Every contribution is declared with [`Provenance::PluginReported`] and `verified =
    /// false`; only the host may later mark a probe result as verified.
    pub fn capability_source(&self) -> CapabilitySource {
        CapabilitySource {
            id: self.source_id(),
            kind: self.kind,
            version: self.version.clone(),
            priority: self.contribution_priority,
            application_api_version: self.compatibility.api_version,
            operations: self
                .operations
                .iter()
                .map(|contribution| {
                    let availability = match &contribution.requires_authorization {
                        Some(what) => Availability::RequiresAuthorization { what: what.clone() },
                        None => Availability::Supported,
                    };
                    let mut entry = OperationSupport::declared(
                        contribution.operation,
                        availability,
                        Provenance::PluginReported,
                    );
                    if let Some(note) = &contribution.note {
                        entry = entry.with_note(note.clone());
                    }
                    entry
                })
                .collect(),
        }
    }

    /// Check the package's compatibility limits against the host.
    pub fn compatibility_against(&self, host: &HostCompatibility) -> CompatibilityVerdict {
        self.compatibility.check(host)
    }
}

/// One manifest that could not be used, with its path so a view can show it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderPluginProblem {
    pub path: PathBuf,
    pub reason: String,
}

/// Result of scanning the provider plugin roots.
#[derive(Clone, Debug, Default)]
pub struct ProviderPluginCatalog {
    pub plugins: Vec<ProviderPluginManifest>,
    pub problems: Vec<ProviderPluginProblem>,
}

impl ProviderPluginCatalog {
    /// Scan `<plugins_root>/providers/*/provider.toml` (and a plugins root that already names
    /// `providers` directly). Order is deterministic by plugin id; duplicate ids are reported and
    /// the later package is skipped.
    pub fn discover_in(plugins_root: &Path) -> Self {
        let mut catalog = Self::default();
        let mut directories = Vec::new();
        let providers_root = plugins_root.join("providers");
        collect_package_directories(&providers_root, &mut directories);
        if plugins_root
            .file_name()
            .is_some_and(|name| name == "providers")
        {
            collect_package_directories(plugins_root, &mut directories);
        }
        directories.sort();
        directories.dedup();
        let mut seen_ids = std::collections::BTreeSet::new();
        for directory in directories {
            let manifest_path = directory.join(PROVIDER_PLUGIN_MANIFEST);
            if !manifest_path.is_file() {
                continue;
            }
            match read_manifest(&directory, &manifest_path) {
                Ok(manifest) => {
                    if !seen_ids.insert(manifest.id.clone()) {
                        catalog.problems.push(ProviderPluginProblem {
                            path: manifest_path,
                            reason: format!(
                                "duplicate provider plugin id `{}`; this package is ignored",
                                manifest.id
                            ),
                        });
                        continue;
                    }
                    catalog.plugins.push(manifest);
                }
                Err(reason) => catalog.problems.push(ProviderPluginProblem {
                    path: manifest_path,
                    reason,
                }),
            }
        }
        catalog
            .plugins
            .sort_by(|left, right| left.id.cmp(&right.id));
        catalog
    }

    /// Find a discovered package by its plugin id.
    pub fn find(&self, id: &str) -> Option<&ProviderPluginManifest> {
        self.plugins.iter().find(|plugin| plugin.id == id)
    }

    /// Packages defining one provider definition id (a definition may have several optional
    /// management packages, each contributing different operations).
    pub fn for_definition<'a>(&'a self, definition_id: &'a str) -> Vec<&'a ProviderPluginManifest> {
        self.plugins
            .iter()
            .filter(|plugin| plugin.definition.id == definition_id)
            .collect()
    }
}

fn collect_package_directories(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(read) = std::fs::read_dir(root) else {
        return;
    };
    for entry in read.filter_map(Result::ok) {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            out.push(entry.path());
        }
    }
}

fn read_manifest(directory: &Path, path: &Path) -> Result<ProviderPluginManifest, String> {
    let text =
        std::fs::read_to_string(path).map_err(|error| format!("cannot read manifest: {error}"))?;
    let value: toml::Value =
        toml::from_str(&text).map_err(|error| format!("invalid TOML: {error}"))?;
    let table = value
        .as_table()
        .ok_or_else(|| "manifest root must be a table".to_string())?;

    let schema_version = table
        .get("schema_version")
        .and_then(toml::Value::as_integer)
        .unwrap_or(PROVIDER_PLUGIN_SCHEMA as i64);
    if schema_version != PROVIDER_PLUGIN_SCHEMA as i64 {
        return Err(format!(
            "unsupported provider plugin schema {schema_version}; host understands {PROVIDER_PLUGIN_SCHEMA}"
        ));
    }

    let plugin = required_table(table, "plugin")?;
    let id = required_string(plugin, "id", "plugin.id")?;
    if id.is_empty()
        || !id.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-')
        })
    {
        return Err(format!(
            "plugin.id `{id}` must contain only ASCII letters, digits, dots, underscores or hyphens"
        ));
    }
    let name = required_string(plugin, "name", "plugin.name")?;
    let version = required_string(plugin, "version", "plugin.version")?;
    if parse_version(&version).is_none() {
        return Err(format!(
            "plugin.version `{version}` is not a dotted version"
        ));
    }
    let kind = match plugin
        .get("kind")
        .and_then(toml::Value::as_str)
        .unwrap_or("declarative")
        .trim()
    {
        "declarative" => SourceKind::DeclarativePlugin,
        "process" => SourceKind::ProcessPlugin,
        other => {
            return Err(format!(
                "plugin.kind `{other}` is not `declarative` or `process`"
            ));
        }
    };
    let description = plugin
        .get("description")
        .and_then(toml::Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string);
    let credits = parse_credits(plugin)?;

    let compatibility = optional_table(table, "compatibility")?
        .map(parse_compatibility)
        .transpose()?
        .unwrap_or(CompatibilityLimits {
            api_version: CATALOGUE_VERSION,
            min_app_version: None,
            max_app_version: None,
            provider_protocol: None,
        });

    let defines = required_table(table, "defines")?;
    let definition_id = required_string(defines, "id", "defines.id")?;
    let display_name = required_string(defines, "display_name", "defines.display_name")?;
    let protocol_text = required_string(defines, "protocol", "defines.protocol")?;
    let protocol = ProviderProtocol::parse(&protocol_text).ok_or_else(|| {
        format!(
            "defines.protocol `{protocol_text}` is not a known protocol family (openai_chat, ollama, anthropic_messages, native_ipc)"
        )
    })?;
    let base_url = defines
        .get("base_url")
        .and_then(toml::Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if protocol != ProviderProtocol::NativeIpc && base_url.is_empty() {
        return Err("defines.base_url is required for a network protocol".into());
    }
    if !base_url.is_empty()
        && !(base_url.starts_with("http://") || base_url.starts_with("https://"))
    {
        return Err(format!(
            "defines.base_url `{base_url}` must be an http(s) URL"
        ));
    }
    let requires_auth = defines
        .get("requires_auth")
        .and_then(toml::Value::as_bool)
        .unwrap_or(true);
    let dynamic_models = defines
        .get("dynamic_models")
        .and_then(toml::Value::as_bool)
        .unwrap_or(true);

    let setup_chapters = parse_setup_chapters(table)?;

    let mut contribution_priority = 100u8;
    let mut operations = Vec::new();
    if let Some(contribution) = optional_table(table, "contribution")? {
        if let Some(priority) = contribution
            .get("priority")
            .and_then(toml::Value::as_integer)
        {
            if !(0..=255).contains(&priority) {
                return Err("contribution.priority must be between 0 and 255".into());
            }
            contribution_priority = priority as u8;
        }
        if let Some(list) = contribution.get("operations") {
            let entries = list
                .as_array()
                .ok_or_else(|| "contribution.operations must be an array of tables".to_string())?;
            let mut seen = std::collections::BTreeSet::new();
            for entry in entries {
                let entry_table = entry.as_table().ok_or_else(|| {
                    "each contribution.operations entry must be a table".to_string()
                })?;
                let op_text = entry_table
                    .get("operation")
                    .and_then(toml::Value::as_str)
                    .ok_or_else(|| "contribution.operations entry needs `operation`".to_string())?;
                let operation = crate::provider_operations::ProviderOperation::parse(op_text)
                    .ok_or_else(|| {
                        format!(
                            "unknown provider operation `{op_text}` for catalogue version {CATALOGUE_VERSION}"
                        )
                    })?;
                if !seen.insert(operation) {
                    return Err(format!(
                        "operation `{}` is contributed twice",
                        operation.as_str()
                    ));
                }
                let note = entry_table
                    .get("note")
                    .and_then(toml::Value::as_str)
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                    .map(str::to_string);
                let requires_authorization = match entry_table.get("requires_authorization") {
                    None => None,
                    Some(toml::Value::Boolean(false)) => None,
                    Some(toml::Value::Boolean(true)) => {
                        Some(note.clone().unwrap_or_else(|| {
                            format!("owner approval for {}", operation.as_str())
                        }))
                    }
                    Some(toml::Value::String(text)) if !text.trim().is_empty() => {
                        Some(text.trim().to_string())
                    }
                    Some(_) => {
                        return Err(
                            "contribution.operations requires_authorization must be a boolean or a non-empty explanation"
                                .into(),
                        );
                    }
                };
                operations.push(ProviderPluginOperation {
                    operation,
                    requires_authorization,
                    note,
                });
            }
        }
    }

    let process_command = if kind == SourceKind::ProcessPlugin {
        let process = required_table(table, "process")?;
        let command = process
            .get("command")
            .and_then(toml::Value::as_array)
            .ok_or_else(|| "process.command must be a non-empty argv array".to_string())?;
        let argv: Vec<String> = command
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| "process.command entries must be strings".to_string())
            })
            .collect::<Result<_, _>>()?;
        if argv.is_empty() {
            return Err("process.command must not be empty".into());
        }
        Some(argv)
    } else {
        None
    };

    Ok(ProviderPluginManifest {
        directory: directory.to_path_buf(),
        manifest_path: path.to_path_buf(),
        schema_version: schema_version as u32,
        id,
        name,
        version,
        kind,
        description,
        compatibility,
        definition: ProviderPluginDefinition {
            id: definition_id,
            display_name,
            protocol,
            base_url,
            requires_auth,
            dynamic_models,
            description: defines
                .get("description")
                .and_then(toml::Value::as_str)
                .map(str::to_string),
        },
        contribution_priority,
        operations,
        setup_chapters,
        process_command,
        credits,
    })
}

fn parse_setup_chapters(
    table: &toml::map::Map<String, toml::Value>,
) -> Result<Vec<ProviderPluginSetupChapter>, String> {
    let Some(setup) = optional_table(table, "setup")? else {
        return Ok(Vec::new());
    };
    let Some(chapter_value) = setup.get("chapter") else {
        return Ok(Vec::new());
    };
    let entries = chapter_value
        .as_array()
        .ok_or_else(|| "setup.chapter must be an array of tables".to_string())?;
    if entries.len() > 16 {
        return Err("setup.chapter may contain at most 16 chapters".into());
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut chapters = Vec::new();
    for entry in entries {
        let entry = entry
            .as_table()
            .ok_or_else(|| "each setup.chapter entry must be a table".to_string())?;
        let id = required_string(entry, "id", "setup.chapter.id")?;
        if id.is_empty()
            || id.len() > 48
            || !id.chars().all(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-')
            })
        {
            return Err(format!(
                "setup.chapter.id `{id}` must be 1-48 ASCII letters, digits, dots, underscores or hyphens"
            ));
        }
        if !seen.insert(id.clone()) {
            return Err(format!("duplicate setup.chapter id `{id}`"));
        }
        let title = required_string(entry, "title", "setup.chapter.title")?;
        if title.len() > 80 {
            return Err(format!(
                "setup.chapter `{id}` title is longer than 80 characters"
            ));
        }
        let description = entry
            .get("description")
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string);
        if description.as_ref().is_some_and(|text| text.len() > 320) {
            return Err(format!(
                "setup.chapter `{id}` description is longer than 320 characters"
            ));
        }
        let level = match entry.get("level").and_then(toml::Value::as_str) {
            None => SetupChapterLevel::Advanced,
            Some(text) => SetupChapterLevel::parse(text).ok_or_else(|| {
                format!("setup.chapter `{id}` level must be simple, advanced or full")
            })?,
        };
        let order = entry
            .get("order")
            .and_then(toml::Value::as_integer)
            .map(|value| {
                if (0..=1000).contains(&value) {
                    Ok(value as u32)
                } else {
                    Err(format!(
                        "setup.chapter `{id}` order must be between 0 and 1000"
                    ))
                }
            })
            .transpose()?
            .unwrap_or(500);
        let operation = match entry.get("operation").and_then(toml::Value::as_str) {
            None => None,
            Some(text) => Some(
                crate::provider_operations::ProviderOperation::parse(text).ok_or_else(|| {
                    format!("setup.chapter `{id}` operation `{text}` is not a known operation")
                })?,
            ),
        };
        let mut search_terms = Vec::new();
        if let Some(terms) = entry.get("search_terms") {
            let terms = terms
                .as_array()
                .ok_or_else(|| format!("setup.chapter `{id}` search_terms must be an array"))?;
            if terms.len() > 12 {
                return Err(format!(
                    "setup.chapter `{id}` may have at most 12 search_terms"
                ));
            }
            for term in terms {
                let term = term
                    .as_str()
                    .ok_or_else(|| format!("setup.chapter `{id}` search_terms must be strings"))?
                    .trim();
                if !term.is_empty() && term.len() <= 64 {
                    search_terms.push(term.to_string());
                }
            }
        }
        chapters.push(ProviderPluginSetupChapter {
            id,
            title,
            description,
            level,
            search_terms,
            order,
            operation,
        });
    }
    chapters.sort_by(|left, right| (left.order, &left.id).cmp(&(right.order, &right.id)));
    Ok(chapters)
}

fn parse_compatibility(
    table: &toml::map::Map<String, toml::Value>,
) -> Result<CompatibilityLimits, String> {
    let api_version = table
        .get("api_version")
        .and_then(toml::Value::as_integer)
        .ok_or_else(|| "compatibility.api_version is required".to_string())?;
    if api_version < 0 {
        return Err("compatibility.api_version must be positive".into());
    }
    let provider_protocol = table
        .get("provider_protocol")
        .and_then(toml::Value::as_integer)
        .map(|value| {
            if value < 0 {
                Err("compatibility.provider_protocol must be positive".to_string())
            } else {
                Ok(value as u32)
            }
        })
        .transpose()?;
    Ok(CompatibilityLimits {
        api_version: api_version as u32,
        min_app_version: table
            .get("min_app_version")
            .and_then(toml::Value::as_str)
            .map(str::to_string),
        max_app_version: table
            .get("max_app_version")
            .and_then(toml::Value::as_str)
            .map(str::to_string),
        provider_protocol,
    })
}

fn parse_credits(
    plugin: &toml::map::Map<String, toml::Value>,
) -> Result<Vec<ProviderPluginCredit>, String> {
    let Some(list) = plugin.get("credits") else {
        return Ok(Vec::new());
    };
    let entries = list
        .as_array()
        .ok_or_else(|| "plugin.credits must be an array of tables".to_string())?;
    if entries.len() > 8 {
        return Err("plugin.credits may list at most 8 credits".into());
    }
    let mut credits = Vec::new();
    for entry in entries {
        let table = entry
            .as_table()
            .ok_or_else(|| "each plugin.credits entry must be a table".to_string())?;
        let name = required_string(table, "name", "plugin.credits.name")?;
        let author = required_string(table, "author", "plugin.credits.author")?;
        let url = required_string(table, "url", "plugin.credits.url")?;
        if !(url.starts_with("https://") || url.starts_with("http://"))
            || !url[url.find("://").map(|index| index + 3).unwrap_or(0)..].contains('.')
        {
            return Err(format!(
                "plugin.credits.url `{url}` must be an http(s) project page"
            ));
        }
        credits.push(ProviderPluginCredit {
            name,
            author,
            url,
            license: table
                .get("license")
                .and_then(toml::Value::as_str)
                .map(str::to_string),
            provenance: table
                .get("provenance")
                .and_then(toml::Value::as_str)
                .map(str::to_string),
        });
    }
    Ok(credits)
}

fn required_table<'a>(
    table: &'a toml::map::Map<String, toml::Value>,
    key: &str,
) -> Result<&'a toml::map::Map<String, toml::Value>, String> {
    table
        .get(key)
        .and_then(toml::Value::as_table)
        .ok_or_else(|| format!("manifest is missing the [{key}] table"))
}

fn optional_table<'a>(
    table: &'a toml::map::Map<String, toml::Value>,
    key: &str,
) -> Result<Option<&'a toml::map::Map<String, toml::Value>>, String> {
    match table.get(key) {
        None => Ok(None),
        Some(value) => value
            .as_table()
            .map(Some)
            .ok_or_else(|| format!("[{key}] must be a table")),
    }
}

fn required_string(
    table: &toml::map::Map<String, toml::Value>,
    key: &str,
    label: &str,
) -> Result<String, String> {
    table
        .get(key)
        .and_then(toml::Value::as_str)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("{label} is required"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_manifest(root: &Path, id: &str, body: &str) -> PathBuf {
        let directory = root.join("providers").join(id);
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join(PROVIDER_PLUGIN_MANIFEST);
        std::fs::write(&path, body).unwrap();
        directory
    }

    fn valid_manifest(id: &str, api_version: u32, min_app: &str) -> String {
        format!(
            r#"
schema_version = 1

[plugin]
id = "{id}"
name = "Synthetic provider"
version = "1.0.0"
kind = "declarative"

[compatibility]
api_version = {api_version}
min_app_version = "{min_app}"

[defines]
id = "synthetic-lmx"
display_name = "Synthetic LocalMaxxer"
protocol = "openai_chat"
base_url = "http://127.0.0.1:47831/v1"
requires_auth = false
dynamic_models = true

[contribution]
priority = 40

[[contribution.operations]]
operation = "set_context_size"
note = "adjusts context through the synthetic adapter"
"#
        )
    }

    #[test]
    fn a_declarative_package_is_discovered_without_compiling_or_executing_it() {
        let root = tempfile::tempdir().unwrap();
        write_manifest(
            root.path(),
            "synthetic.tuner",
            &valid_manifest("synthetic.tuner", 1, "0.1.0"),
        );
        let catalog = ProviderPluginCatalog::discover_in(root.path());
        assert!(catalog.problems.is_empty(), "{:?}", catalog.problems);
        assert_eq!(catalog.plugins.len(), 1);
        let plugin = &catalog.plugins[0];
        assert_eq!(plugin.source_id(), "plugin:synthetic.tuner@1.0.0");
        assert_eq!(plugin.kind, SourceKind::DeclarativePlugin);
        assert_eq!(plugin.definition.protocol, ProviderProtocol::OpenAiChat);
        assert!(plugin.definition.is_loopback());
        assert_eq!(plugin.operations.len(), 1);
        assert_eq!(plugin.contribution_priority, 40);
        let host = HostCompatibility::new("0.1.0");
        assert!(plugin.compatibility_against(&host).is_compatible());
        let source = plugin.capability_source();
        assert_eq!(source.id, "plugin:synthetic.tuner@1.0.0");
        assert!(source.operations.iter().all(|entry| !entry.verified));
        assert_eq!(source.operations[0].provenance, Provenance::PluginReported);
    }

    #[test]
    fn compatibility_limits_reject_old_hosts_wrong_api_and_wrong_protocol() {
        let mut plugin = {
            let root = tempfile::tempdir().unwrap();
            write_manifest(
                root.path(),
                "compat.case",
                &valid_manifest("compat.case", 1, "2.0.0"),
            );
            ProviderPluginCatalog::discover_in(root.path())
                .plugins
                .remove(0)
        };
        let old_host = HostCompatibility::new("0.1.0");
        assert!(matches!(
            plugin.compatibility_against(&old_host),
            CompatibilityVerdict::Incompatible(_)
        ));
        let new_host = HostCompatibility::new("2.4.0-local");
        assert!(plugin.compatibility_against(&new_host).is_compatible());
        let wrong_api = HostCompatibility {
            api_version: 9,
            ..new_host.clone()
        };
        assert!(matches!(
            plugin.compatibility_against(&wrong_api),
            CompatibilityVerdict::Incompatible(_)
        ));
        plugin.compatibility.provider_protocol = Some(2);
        assert!(matches!(
            plugin.compatibility_against(&new_host),
            CompatibilityVerdict::Incompatible(_)
        ));
        plugin.compatibility.provider_protocol = None;
        plugin.compatibility.max_app_version = Some("2.0.0".into());
        assert!(matches!(
            plugin.compatibility_against(&new_host),
            CompatibilityVerdict::Incompatible(_)
        ));
    }

    #[test]
    fn broken_or_unknown_manifests_are_reported_and_never_fatal() {
        let root = tempfile::tempdir().unwrap();
        write_manifest(
            root.path(),
            "good.plugin",
            &valid_manifest("good.plugin", 1, "0.1.0"),
        );
        write_manifest(root.path(), "broken.toml", "this is not = [ toml");
        write_manifest(
            root.path(),
            "unknown.op",
            &valid_manifest("unknown.op", 1, "0.1.0").replace("set_context_size", "teleport_model"),
        );
        let catalog = ProviderPluginCatalog::discover_in(root.path());
        assert_eq!(catalog.plugins.len(), 1);
        assert_eq!(catalog.plugins[0].id, "good.plugin");
        assert_eq!(catalog.problems.len(), 2);
        assert!(
            catalog
                .problems
                .iter()
                .any(|problem| problem.reason.contains("teleport_model"))
        );
        assert!(
            catalog
                .problems
                .iter()
                .any(|problem| problem.reason.contains("TOML"))
        );
    }

    #[test]
    fn process_plugins_declare_a_fixed_argv_and_are_still_not_executed_at_discovery() {
        let root = tempfile::tempdir().unwrap();
        let body = valid_manifest("proc.plugin", 1, "0.1.0")
            .replace("kind = \"declarative\"", "kind = \"process\"")
            + "\n[process]\ncommand = [\"lmx-plugin\", \"--stdio\"]\n";
        write_manifest(root.path(), "proc.plugin", &body);
        let catalog = ProviderPluginCatalog::discover_in(root.path());
        assert!(catalog.problems.is_empty(), "{:?}", catalog.problems);
        let plugin = &catalog.plugins[0];
        assert_eq!(plugin.kind, SourceKind::ProcessPlugin);
        assert_eq!(
            plugin.process_command.as_deref(),
            Some(["lmx-plugin".to_string(), "--stdio".to_string()].as_slice())
        );
        // Without a command the process package is refused.
        let bad = body.replace("command = [\"lmx-plugin\", \"--stdio\"]", "command = []");
        let directory = root.path().join("providers").join("bad-process");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join(PROVIDER_PLUGIN_MANIFEST), bad).unwrap();
        let catalog = ProviderPluginCatalog::discover_in(root.path());
        assert!(catalog.problems.iter().any(|problem| {
            problem.path.ends_with("bad-process/provider.toml")
                || problem.path.ends_with("bad-process\\provider.toml")
        }));
    }

    #[test]
    fn duplicate_plugin_ids_are_reported_and_the_first_package_wins() {
        let root = tempfile::tempdir().unwrap();
        write_manifest(
            root.path(),
            "a.first",
            &valid_manifest("dup.id", 1, "0.1.0"),
        );
        write_manifest(
            root.path(),
            "b.second",
            &valid_manifest("dup.id", 1, "0.1.0"),
        );
        let catalog = ProviderPluginCatalog::discover_in(root.path());
        assert_eq!(catalog.plugins.len(), 1);
        assert_eq!(catalog.problems.len(), 1);
        assert!(catalog.problems[0].reason.contains("duplicate"));
    }

    #[test]
    fn setup_chapters_are_declarative_data_only_and_validated() {
        use crate::provider_operations::ProviderOperation;
        let root = tempfile::tempdir().unwrap();
        let body = valid_manifest("chapter.plugin", 1, "0.1.0")
            + r#"
[[setup.chapter]]
id = "performance"
title = "Performance"
description = "Data only chapter"
level = "advanced"
order = 5
operation = "generate"
search_terms = ["vram", "gpu"]

[[setup.chapter]]
id = "diagnostics"
title = "Diagnostics"
level = "simple"
"#;
        write_manifest(root.path(), "chapter.plugin", &body);
        let catalog = ProviderPluginCatalog::discover_in(root.path());
        assert!(catalog.problems.is_empty(), "{:?}", catalog.problems);
        let plugin = &catalog.plugins[0];
        assert_eq!(plugin.setup_chapters.len(), 2);
        assert_eq!(plugin.setup_chapters[0].id, "performance");
        assert_eq!(plugin.setup_chapters[0].level, SetupChapterLevel::Advanced);
        assert_eq!(plugin.setup_chapters[0].order, 5);
        assert_eq!(
            plugin.setup_chapters[0].operation,
            Some(ProviderOperation::Generate)
        );
        assert_eq!(plugin.setup_chapters[1].level, SetupChapterLevel::Simple);
        // Declarative chapter data does not add executable operations or permissions.
        assert_eq!(plugin.operations.len(), 1);
        assert_eq!(plugin.kind, SourceKind::DeclarativePlugin);

        let duplicate = valid_manifest("chapter.duplicate", 1, "0.1.0")
            + r#"
[[setup.chapter]]
id = "same"
title = "One"
[[setup.chapter]]
id = "same"
title = "Two"
"#;
        write_manifest(root.path(), "chapter.duplicate", &duplicate);
        let catalog = ProviderPluginCatalog::discover_in(root.path());
        assert!(
            catalog
                .problems
                .iter()
                .any(|problem| problem.reason.contains("duplicate setup.chapter"))
        );

        let bad = valid_manifest("chapter.bad", 1, "0.1.0")
            + r#"
[[setup.chapter]]
id = "bad"
title = "Bad"
level = "teleport"
"#;
        write_manifest(root.path(), "chapter.bad", &bad);
        let catalog = ProviderPluginCatalog::discover_in(root.path());
        assert!(
            catalog
                .problems
                .iter()
                .any(|problem| problem.reason.contains("level"))
        );
    }
}
