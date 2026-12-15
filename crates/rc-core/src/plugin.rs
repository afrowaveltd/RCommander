//! Plugin manifests: a panel source described by data (Phase 18.1 and the declarative tier of 18.2b).
//!
//! A `plugins/<id>/plugin.toml` file can turn a program into a panel: what to run to list the rows,
//! what to run when one is opened, which JSON field goes in which column, and which file operations
//! the place supports. No Rust code per plugin, and nothing an attacker who controls a *row* can
//! reach the arguments of a *command*.
//!
//! Three properties are deliberate and tested:
//!
//! 1. **A broken manifest is reported, never fatal.** Discovery returns the good ones plus a list of
//!    problems, so one community plugin with a typo cannot stop the application — the same contract
//!    the themes and the help topics already have.
//! 2. **Capabilities default to nothing.** A missing table means a listing you can read; nothing can
//!    delete, move or create. Declaring an operation that does not exist is a manifest error naming
//!    the operation, not a silently ignored line.
//! 3. **Arguments are fixed arrays with one substitution.** There is no shell, no globbing and no
//!    `eval`, so a row whose title is `; rm -rf ~` is a title.

use crate::error::{CoreError, CoreResult};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// What a manifest may declare about the file operations of its place.
///
/// These are names, not flags, because the manifest is data: the *application* maps them onto its
/// own capability set. An unknown name is an error with the name in it, so a manifest written for a
/// future version says so instead of quietly losing the permission.
pub const OPERATIONS: [&str; 6] = ["copy", "move", "create", "delete", "rename", "view"];

/// One column of the source's table.
#[derive(Clone, Debug, PartialEq)]
pub struct ManifestColumn {
    /// Stable id inside this source.
    pub id: String,
    /// Header text.
    pub label: String,
    /// The JSON field of a row that fills this cell.
    pub field: String,
    /// Preferred width in points; the first column flexes.
    pub width: f32,
    /// Right-align the cell.
    pub numeric: bool,
}

/// Where a source's rows come from.
///
/// Two backends, one shape. `Command` runs a program; `Mcp` calls a tool on a configured MCP
/// server. Everything downstream — the JSON array, the column mapping, the capability gate — is
/// identical, which is the point of the split: adding the second backend changed no column, no
/// panel and no key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Backend {
    /// A program that prints rows on stdout.
    #[default]
    Command,
    /// A tool on an MCP server the user configured.
    Mcp,
}

impl Backend {
    /// The name used in a manifest.
    pub fn name(self) -> &'static str {
        match self {
            Backend::Command => "command",
            Backend::Mcp => "mcp",
        }
    }

    /// Parse the manifest spelling.
    pub fn parse(name: &str) -> Option<Backend> {
        match name.trim().to_ascii_lowercase().as_str() {
            "" | "command" => Some(Backend::Command),
            "mcp" => Some(Backend::Mcp),
            _ => None,
        }
    }
}

/// The declared shape of one source.
#[derive(Clone, Debug, PartialEq)]
pub struct SourceSpec {
    /// Label shown in the path bar and the tab.
    pub name: String,
    /// Which backend produces the rows.
    pub backend: Backend,
    /// Name of the MCP server the `mcp` backend calls; empty for a command source.
    pub server: String,
    /// Fixed arguments added to every listing call (mcp backend only).
    pub list_arguments: std::collections::BTreeMap<String, String>,
    /// Arguments of the open call; a value of `{path}` is replaced by the row's key.
    pub open_arguments: std::collections::BTreeMap<String, String>,
    /// Argv that prints a JSON array of objects. Never empty.
    pub list: Vec<String>,
    /// Argv that opens one row; `{path}` is replaced by the row's key. Empty means "cannot open".
    pub open: Vec<String>,
    /// Which JSON field identifies a row. Empty means the row's index as a string.
    pub key: String,
    /// The table's columns; at least one, and the first is the row's name.
    pub columns: Vec<ManifestColumn>,
    /// Declared operations, validated against [`OPERATIONS`].
    pub operations: Vec<String>,
}

impl SourceSpec {
    /// The operations this place actually allows, as a set for the adapter to map.
    pub fn allows(&self, operation: &str) -> bool {
        self.operations
            .iter()
            .any(|declared| declared.eq_ignore_ascii_case(operation))
    }

    /// The column a cell asks for, by id.
    pub fn column(&self, id: &str) -> Option<&ManifestColumn> {
        self.columns.iter().find(|column| column.id == id)
    }

    /// The field whose value names a row.
    pub fn name_field(&self) -> Option<&str> {
        self.columns.first().map(|column| column.field.as_str())
    }
}

/// Identity and provenance of one plugin.
#[derive(Clone, Debug, PartialEq)]
pub struct PluginInfo {
    /// Also the URL scheme, and must equal the directory name.
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    /// The third-party work this plugin is built on, as the plugin itself declares it.
    ///
    /// Empty is normal and means "declares nothing", never "built on nothing": the manifest is the
    /// only source of this fact, and a plugin that does not say gets no credit line rather than a
    /// guessed one.
    pub credits: Vec<Credit>,
}

/// One third-party credit a plugin declares: a tool, who made it, and where to check it.
///
/// This exists because a plugin is somebody else's work, and the page that lists it is where that
/// belongs (STAB.6, and the standing principle in AGENTS.md). The record is inert — nothing is
/// fetched, resolved or executed — and the URLs are refused at parse time unless they are web
/// pages, so the only thing a view can do with a credit is show a link to the official project.
///
/// The licence and provenance are optional because not every credit can state them honestly: a
/// plugin may credit a service whose licence is not its own, or a tool it reaches without carrying
/// any of its code. When they are declared they must be checkable — a licence label a person can
/// read, and a link to the exact upstream revision rather than a home page — because a legal notice
/// nobody can follow is worse than none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Credit {
    /// The tool or project being credited, named the way its own project names it.
    pub name: String,
    /// The person or project that made it.
    pub author: String,
    /// The official project page: `https` (or `http`) only, with a host.
    pub url: String,
    /// The licence the credited work is distributed under, as its own project states it.
    ///
    /// A short label such as `MIT` or `Apache-2.0 OR MIT`; this application does not interpret it,
    /// compare it with a policy or claim that the plugin complies with it.
    pub license: Option<String>,
    /// The exact upstream source the plugin is built from, when it names one.
    ///
    /// Different from [`Self::url`]: the official page answers "what is this project", provenance
    /// answers "which revision of it". A view links it, so it follows the same web-page rule.
    pub provenance: Option<String>,
}

/// How many credits one manifest may declare.
///
/// A plugin page is not a bibliography. The limit is generous for real dependencies and small
/// enough that the credits cannot be used to push a paragraph past the person reading the list.
pub const MAX_CREDITS: usize = 8;

/// Longest name or author a credit may carry.
pub const MAX_CREDIT_TEXT: usize = 120;

/// Longest official link a credit may carry.
pub const MAX_CREDIT_URL: usize = 400;

/// Longest licence label a credit may carry.
///
/// Long enough for an SPDX expression such as `Apache-2.0 OR MIT`, short enough that it stays a
/// label beside the credit rather than a paragraph.
pub const MAX_CREDIT_LICENSE: usize = 64;

fn credit_error(why: impl std::fmt::Display) -> ManifestError {
    ManifestError::BadCredit(why.to_string())
}

/// Read the declared credits, keeping only what a page can honestly show.
fn parse_credits(raw: &[RawCredit]) -> Result<Vec<Credit>, ManifestError> {
    if raw.len() > MAX_CREDITS {
        return Err(credit_error(format!(
            "declares {} credits; at most {MAX_CREDITS} fit on one page",
            raw.len()
        )));
    }
    let mut credits = Vec::with_capacity(raw.len());
    for (index, credit) in raw.iter().enumerate() {
        let position = index + 1;
        let name = credit.name.trim();
        let author = credit.author.trim();
        let url = credit.url.trim();
        let text_ok = |text: &str| {
            !text.is_empty()
                && text.chars().count() <= MAX_CREDIT_TEXT
                && !text.chars().any(char::is_control)
        };
        if !text_ok(name) {
            return Err(credit_error(format!(
                "credit {position} needs a name of 1–{MAX_CREDIT_TEXT} printable characters"
            )));
        }
        if !text_ok(author) {
            return Err(credit_error(format!(
                "credit {position} (“{name}”) needs an author of 1–{MAX_CREDIT_TEXT} printable characters"
            )));
        }
        let Some(url) = official_url(url) else {
            return Err(credit_error(format!(
                "credit {position} (“{name}”) needs an official https:// link to its project page, not “{}”",
                abbreviate(url)
            )));
        };
        let license = match credit.license.as_deref() {
            None => None,
            Some(declared) => {
                let declared = declared.trim();
                if declared.is_empty()
                    || declared.chars().count() > MAX_CREDIT_LICENSE
                    || declared.chars().any(char::is_control)
                {
                    return Err(credit_error(format!(
                        "credit {position} (“{name}”) declares “license” as “{}”, which is not 1–{MAX_CREDIT_LICENSE} printable characters",
                        abbreviate(declared)
                    )));
                }
                Some(declared.to_string())
            }
        };
        let provenance = match credit.provenance.as_deref() {
            None => None,
            Some(declared) => {
                let declared = declared.trim();
                let Some(link) = web_url(declared) else {
                    return Err(credit_error(format!(
                        "credit {position} (“{name}”) declares “provenance” as “{}”, which is not an https:// link to the exact source",
                        abbreviate(declared)
                    )));
                };
                Some(link)
            }
        };
        credits.push(Credit {
            name: name.to_string(),
            author: author.to_string(),
            url,
            license,
            provenance,
        });
    }
    Ok(credits)
}

/// The link as it may be shown, or `None` when it is not an official web page.
///
/// Only `https` and `http` with a host are accepted: an attribution that points at `file:` or
/// `javascript:` is not an attribution, and a person clicking a credit must land on the project.
fn official_url(url: &str) -> Option<String> {
    web_url(url)
}

/// Any `https`/`http` link with a host that a view may offer.
///
/// The official page and the provenance share this rule: both are clickable, so neither may be a
/// local path, a script URL or a credential trick. The check is deliberately identical rather than
/// close — two link rules would drift.
fn web_url(url: &str) -> Option<String> {
    if url.is_empty() || url.len() > MAX_CREDIT_URL {
        return None;
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let host = rest.split('/').next().unwrap_or_default();
    // A host has to have something in it and cannot be a credential trick like `user@host`.
    if host.is_empty() || host.contains('@') || !host.contains(|c: char| c.is_alphanumeric()) {
        return None;
    }
    Some(url.to_string())
}

fn abbreviate(text: &str) -> String {
    text.chars().take(40).collect()
}

/// A parsed `plugin.toml`.
#[derive(Clone, Debug, PartialEq)]
pub struct PluginManifest {
    pub plugin: PluginInfo,
    pub source: SourceSpec,
    /// The folder the manifest was read from, so a plugin can carry its own helper script and the
    /// commands run with it as the working directory. Empty when the manifest was only parsed.
    pub directory: PathBuf,
}

/// Why a manifest was refused.
///
/// Every variant names what is wrong, because the message ends up in the status line: a user who
/// wrote `capabilities.allow = ["remove"]` needs to read "remove is not an operation".
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManifestError {
    /// The file could not be read.
    Unreadable(String),
    /// The TOML did not parse.
    Syntax(String),
    /// The id is empty, has an illegal character, or does not match the directory name.
    BadId(String),
    /// The id is used by another plugin.
    Duplicate(String),
    /// `source.list` is missing or empty.
    NoListCommand,
    /// No columns, or a column with an empty id/label/field.
    NoColumns(String),
    /// Two columns share an id.
    DuplicateColumn(String),
    /// A column id that is not usable as a key (`ext`, `size` and `date` are reserved by the panel).
    ReservedColumn(String),
    /// An operation name nobody knows.
    UnknownOperation(String),
    /// A backend name nobody knows.
    UnknownBackend(String),
    /// An `mcp` source without a server name.
    NoServer,
    /// A field that only makes sense for the other backend, so the file is honest about itself.
    WrongBackend {
        /// The field's name in the manifest.
        field: String,
        /// The backend it belongs to.
        backend: &'static str,
    },
    /// An `mcp` source that declares an operation its backend cannot perform.
    UnsupportedOperation {
        /// The declared operation.
        operation: String,
    },
    /// A declared third-party credit that cannot be shown honestly.
    BadCredit(String),
    /// The manifest is fine, but the MCP server it names is not configured.
    NeedsServer(String),
}

impl std::fmt::Display for ManifestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ManifestError::Unreadable(why) => write!(f, "cannot be read: {why}"),
            ManifestError::Syntax(why) => write!(f, "is not valid TOML: {why}"),
            ManifestError::BadId(why) => write!(f, "has an unusable id: {why}"),
            ManifestError::Duplicate(id) => write!(f, "reuses the id “{id}”"),
            ManifestError::NoListCommand => {
                write!(f, "must declare source.list: the argv that prints its rows")
            }
            ManifestError::NoColumns(why) => write!(f, "has no usable columns: {why}"),
            ManifestError::DuplicateColumn(id) => write!(f, "declares the column “{id}” twice"),
            ManifestError::ReservedColumn(id) => write!(
                f,
                "uses “{id}” as a column id, which the panel already uses for a file column"
            ),
            ManifestError::UnknownOperation(name) => write!(
                f,
                "declares the operation “{name}”, which does not exist ({})",
                OPERATIONS.join(", ")
            ),
            ManifestError::UnknownBackend(name) => write!(
                f,
                "declares the backend “{name}”; only command and mcp exist"
            ),
            ManifestError::NoServer => write!(
                f,
                "uses the mcp backend but names no server: add server = \"<name>\""
            ),
            ManifestError::WrongBackend { field, backend } => write!(
                f,
                "declares “{field}”, which only the {backend} backend understands"
            ),
            ManifestError::UnsupportedOperation { operation } => write!(
                f,
                "declares “{operation}”, which the mcp backend cannot do yet"
            ),
            ManifestError::BadCredit(why) => write!(f, "has an unusable credit: {why}"),
            ManifestError::NeedsServer(name) => write!(
                f,
                "needs the MCP server “{name}”, which is not configured; add it in the MCP agent panel first"
            ),
        }
    }
}

/// Column ids the panel itself formats, so a source may not take them over.
///
/// Reusing `size` or `date` would make the panel draw the filesystem's answer over the source's
/// cell in some views, which is exactly the sort of quiet inconsistency this project refuses.
const RESERVED_COLUMNS: [&str; 8] = [
    "name", "ext", "size", "date", "attrs", "comment", "mode", "link",
];

/// The on-disk shape. Kept separate from the validated model so the parse is a pure function.
#[derive(Debug, Default, serde::Deserialize)]
struct RawManifest {
    plugin: RawPlugin,
    source: RawSource,
}

#[derive(Debug, Default, serde::Deserialize)]
struct RawPlugin {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    credits: Vec<RawCredit>,
}

/// One `[[plugin.credits]]` entry, exactly as written.
#[derive(Debug, Default, serde::Deserialize)]
struct RawCredit {
    #[serde(default)]
    name: String,
    #[serde(default)]
    author: String,
    #[serde(default)]
    url: String,
    /// `None` when the key is absent; `Some("")` when it was written empty, which is refused
    /// rather than read as "no licence" — a declared field with no value is a mistake to fix.
    #[serde(default)]
    license: Option<String>,
    #[serde(default)]
    provenance: Option<String>,
}

#[derive(Debug, Default, serde::Deserialize)]
struct RawSource {
    #[serde(default)]
    name: String,
    #[serde(default)]
    backend: String,
    #[serde(default)]
    server: String,
    #[serde(default)]
    list_arguments: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    open_arguments: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    list: Vec<String>,
    #[serde(default)]
    open: Vec<String>,
    #[serde(default)]
    key: String,
    #[serde(default)]
    columns: Vec<RawColumn>,
    #[serde(default)]
    capabilities: RawCapabilities,
}

#[derive(Debug, Default, serde::Deserialize)]
struct RawColumn {
    #[serde(default)]
    id: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    field: String,
    #[serde(default)]
    width: f32,
    #[serde(default)]
    numeric: bool,
}

#[derive(Debug, Default, serde::Deserialize)]
struct RawCapabilities {
    #[serde(default)]
    allow: Vec<String>,
}

/// Whether a plugin id is usable as a URL scheme: lower case, digits, `-` and `_`, starting with a
/// letter. The same shape as a locale or theme id, and safe in a `scheme://path` string.
pub fn valid_id(id: &str) -> bool {
    let mut chars = id.chars();
    match chars.next() {
        Some(first) if first.is_ascii_lowercase() => {}
        _ => return false,
    }
    id.chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// Parse and validate one manifest.
///
/// `directory` is the name of the folder the manifest lives in; when it is not empty the id has to
/// match it, so a copied folder cannot impersonate another plugin's scheme.
pub fn parse(text: &str, directory: &str) -> Result<PluginManifest, ManifestError> {
    let raw: RawManifest =
        toml::from_str(text).map_err(|error| ManifestError::Syntax(error.to_string()))?;
    let id = raw.plugin.id.trim().to_string();
    if !valid_id(&id) {
        return Err(ManifestError::BadId(format!(
            "“{id}” — use lower-case letters, digits, “-” and “_”, starting with a letter"
        )));
    }
    if !directory.is_empty() && !id.eq_ignore_ascii_case(directory) {
        return Err(ManifestError::BadId(format!(
            "“{id}” does not match the folder “{directory}”"
        )));
    }
    if raw.source.list.is_empty() || raw.source.list[0].trim().is_empty() {
        return Err(ManifestError::NoListCommand);
    }
    let backend = Backend::parse(&raw.source.backend)
        .ok_or_else(|| ManifestError::UnknownBackend(raw.source.backend.clone()))?;
    let server = raw.source.server.trim().to_string();
    match backend {
        Backend::Mcp => {
            if server.is_empty() {
                return Err(ManifestError::NoServer);
            }
            // A tool name is one name. Extra elements would look like arguments and be ignored,
            // which is the kind of silent difference this project refuses.
            if raw.source.list.len() > 1 {
                return Err(ManifestError::NoListCommand);
            }
            if !raw.source.open.is_empty() && raw.source.open.len() > 1 {
                return Err(ManifestError::NoListCommand);
            }
        }
        Backend::Command => {
            if !server.is_empty() {
                return Err(ManifestError::WrongBackend {
                    field: "server".to_string(),
                    backend: "mcp",
                });
            }
            if !raw.source.list_arguments.is_empty() {
                return Err(ManifestError::WrongBackend {
                    field: "list_arguments".to_string(),
                    backend: "mcp",
                });
            }
            if !raw.source.open_arguments.is_empty() {
                return Err(ManifestError::WrongBackend {
                    field: "open_arguments".to_string(),
                    backend: "mcp",
                });
            }
        }
    }
    if raw.source.columns.is_empty() {
        return Err(ManifestError::NoColumns("it declares none".to_string()));
    }
    let mut columns = Vec::with_capacity(raw.source.columns.len());
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for (index, column) in raw.source.columns.iter().enumerate() {
        let column_id = column.id.trim().to_string();
        let label = column.label.trim().to_string();
        if column_id.is_empty() {
            return Err(ManifestError::NoColumns(format!(
                "column {} has no id",
                index + 1
            )));
        }
        if label.is_empty() {
            return Err(ManifestError::NoColumns(format!(
                "column “{column_id}” has no label"
            )));
        }
        // The first column's field defaults to the id, because that is the common case and the
        // name column is the one that must never be empty.
        let field = if column.field.trim().is_empty() {
            column_id.clone()
        } else {
            column.field.trim().to_string()
        };
        if RESERVED_COLUMNS.contains(&column_id.as_str()) {
            return Err(ManifestError::ReservedColumn(column_id));
        }
        if !seen.insert(column_id.clone()) {
            return Err(ManifestError::DuplicateColumn(column_id));
        }
        columns.push(ManifestColumn {
            id: column_id,
            label,
            field,
            width: if column.width > 0.0 {
                column.width
            } else if index == 0 {
                240.0
            } else {
                90.0
            },
            numeric: column.numeric,
        });
    }
    let mut operations = Vec::new();
    for operation in &raw.source.capabilities.allow {
        let operation = operation.trim().to_ascii_lowercase();
        if operation.is_empty() {
            continue;
        }
        if !OPERATIONS.contains(&operation.as_str()) {
            return Err(ManifestError::UnknownOperation(operation));
        }
        if !operations.contains(&operation) {
            operations.push(operation);
        }
    }
    if backend == Backend::Mcp
        && let Some(operation) = operations
            .iter()
            .find(|operation| operation.as_str() != "view")
    {
        return Err(ManifestError::UnsupportedOperation {
            operation: operation.clone(),
        });
    }
    let name = raw.source.name.trim().to_string();
    let plugin_name = raw.plugin.name.trim().to_string();
    Ok(PluginManifest {
        plugin: PluginInfo {
            id,
            name: if plugin_name.is_empty() {
                plugin_name_fallback(&raw.plugin.id)
            } else {
                plugin_name
            },
            version: raw.plugin.version.trim().to_string(),
            description: raw.plugin.description.trim().to_string(),
            credits: parse_credits(&raw.plugin.credits)?,
        },
        source: SourceSpec {
            name: if name.is_empty() {
                raw.plugin.name.trim().to_string()
            } else {
                name
            },
            backend,
            server,
            list_arguments: raw.source.list_arguments.clone(),
            open_arguments: raw.source.open_arguments.clone(),
            list: raw.source.list.clone(),
            open: raw.source.open.clone(),
            key: raw.source.key.trim().to_string(),
            columns,
            operations,
        },
        // Filled in by discovery, which is the only caller that knows where the file lives.
        directory: PathBuf::new(),
    })
}

fn plugin_name_fallback(id: &str) -> String {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        "Plugin".to_string()
    } else {
        trimmed.to_string()
    }
}

/// One manifest that was found and refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginProblem {
    /// Where the manifest was expected or found.
    pub path: PathBuf,
    /// Why it was refused, ready for the status line.
    pub reason: ManifestError,
}

impl std::fmt::Display for PluginProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.path.display(), self.reason)
    }
}

/// The outcome of looking for plugins.
#[derive(Debug, Default)]
pub struct Discovery {
    /// The manifests that parsed, sorted by id so registration is deterministic.
    pub plugins: Vec<PluginManifest>,
    /// The ones that did not, with the reason.
    pub problems: Vec<PluginProblem>,
    /// The directory that was scanned, for the diagnostics page.
    pub directory: PathBuf,
}

impl Discovery {
    pub fn is_empty(&self) -> bool {
        self.plugins.is_empty()
    }

    /// A one-line summary for the status line or the log.
    pub fn summary(&self) -> String {
        match (self.plugins.len(), self.problems.len()) {
            (0, 0) => "No plugins found".to_string(),
            (found, 0) => format!("{found} plugin(s)"),
            (0, broken) => format!("{broken} plugin(s) could not be loaded"),
            (found, broken) => format!("{found} plugin(s), {broken} could not be loaded"),
        }
    }
}

/// Scan `root/<id>/plugin.toml`, refusing with a reason instead of failing.
///
/// A missing root is not an error: it just means no plugin is installed, which is the normal state
/// of a fresh installation.
pub fn discover_in(root: &Path) -> Discovery {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Discovery {
            directory: root.to_path_buf(),
            ..Discovery::default()
        };
    };
    let mut found: Vec<(PathBuf, String)> = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let manifest_path = dir.join("plugin.toml");
        if !manifest_path.is_file() {
            // A folder without a manifest is not a plugin; that is not a problem worth reporting,
            // because people keep other things in the plugin directory.
            continue;
        }
        let directory_name = dir
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        found.push((manifest_path, directory_name));
    }
    discover_candidates(root, found)
}

// Separate directory enumeration from validation so duplicate IDs can be exercised
// on any filesystem, including case-insensitive Windows volumes.
fn discover_candidates(root: &Path, mut found: Vec<(PathBuf, String)>) -> Discovery {
    let mut discovery = Discovery {
        directory: root.to_path_buf(),
        ..Discovery::default()
    };
    found.sort();
    let mut ids: BTreeSet<String> = BTreeSet::new();
    for (path, directory_name) in found {
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) => {
                discovery.problems.push(PluginProblem {
                    path,
                    reason: ManifestError::Unreadable(error.to_string()),
                });
                continue;
            }
        };
        match parse(&text, &directory_name).map(|manifest| PluginManifest {
            directory: dir_of(&path),
            ..manifest
        }) {
            Ok(manifest) => {
                if !ids.insert(manifest.plugin.id.clone()) {
                    discovery.problems.push(PluginProblem {
                        path,
                        reason: ManifestError::Duplicate(manifest.plugin.id),
                    });
                    continue;
                }
                discovery.plugins.push(manifest);
            }
            Err(reason) => discovery.problems.push(PluginProblem { path, reason }),
        }
    }
    discovery
        .plugins
        .sort_by(|a, b| a.plugin.id.cmp(&b.plugin.id));
    discovery
}

/// Register one manifest by reading it from disk, for the "reload plugins" command.
pub fn load(path: &Path) -> CoreResult<PluginManifest> {
    let directory = path
        .parent()
        .and_then(|parent| parent.file_name())
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    let text = std::fs::read_to_string(path).map_err(|error| CoreError::io(path, error))?;
    parse(&text, &directory)
        .map(|manifest| PluginManifest {
            directory: dir_of(path),
            ..manifest
        })
        .map_err(|reason| CoreError::Invalid(format!("{} {reason}", path.display())))
}

/// The folder a `plugin.toml` lives in.
fn dir_of(manifest_path: &Path) -> PathBuf {
    manifest_path
        .parent()
        .map(|parent| parent.to_path_buf())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"
[plugin]
id = "notes"
name = "Notes"
version = "1.0"
description = "Every note as a folder of plain files"

[source]
name = "Notes"
list = ["notes-index", "--json"]
open = ["notes-open", "{path}"]
key = "id"

[[source.columns]]
id = "title"
label = "Title"
field = "title"
width = 280

[[source.columns]]
id = "words"
label = "Words"
field = "word_count"
numeric = true

[source.capabilities]
allow = ["view"]
"#;

    #[test]
    fn a_good_manifest_parses_into_a_source_spec() {
        let manifest = parse(GOOD, "notes").expect("parses");
        assert_eq!(manifest.plugin.id, "notes");
        assert_eq!(manifest.plugin.name, "Notes");
        assert_eq!(manifest.source.list, vec!["notes-index", "--json"]);
        assert_eq!(manifest.source.open, vec!["notes-open", "{path}"]);
        assert_eq!(manifest.source.key, "id");
        assert_eq!(manifest.source.columns.len(), 2);
        assert_eq!(manifest.source.columns[0].id, "title");
        assert_eq!(manifest.source.columns[0].field, "title");
        assert_eq!(manifest.source.columns[0].width, 280.0);
        assert!(!manifest.source.columns[0].numeric);
        // A declared width of zero falls back to something usable.
        assert_eq!(manifest.source.columns[1].width, 90.0);
        assert!(manifest.source.columns[1].numeric);
        assert_eq!(manifest.source.name_field(), Some("title"));
        assert!(manifest.source.allows("view"));
        assert!(!manifest.source.allows("delete"));
    }

    /// A manifest that credits two third-party projects, as a plugin page would show them.
    fn credited(name: &str, author: &str, url: &str) -> String {
        format!(
            "{GOOD}\n[[plugin.credits]]\nname = \"{name}\"\nauthor = \"{author}\"\nurl = \"{url}\"\n"
        )
    }

    #[test]
    fn a_manifest_may_credit_the_work_it_is_built_on() {
        // STAB.6: a plugin is somebody else's work, and the page that lists it is where that has to
        // be visible — the tool, who made it, and the official page a person can check. Nothing is
        // fetched or resolved here: the record is data for a link, not a request.
        let two = format!(
            "{}\n[[plugin.credits]]\nname = \"chrono\"\nauthor = \"chronotope\"\nurl = \"https://github.com/chronotope/chrono\"\n",
            credited(
                "quick-xml",
                "Johann Tuffe",
                "https://github.com/tafia/quick-xml"
            )
        );
        let manifest = parse(&two, "notes").expect("the manifest parses");
        assert_eq!(
            manifest.plugin.credits,
            vec![
                Credit {
                    name: "quick-xml".into(),
                    author: "Johann Tuffe".into(),
                    url: "https://github.com/tafia/quick-xml".into(),
                    license: None,
                    provenance: None,
                },
                Credit {
                    name: "chrono".into(),
                    author: "chronotope".into(),
                    url: "https://github.com/chronotope/chrono".into(),
                    license: None,
                    provenance: None,
                },
            ]
        );
        // A manifest written before credits existed still parses, and claims none.
        assert!(parse(GOOD, "notes").unwrap().plugin.credits.is_empty());
    }

    #[test]
    fn a_credit_needs_a_name_an_author_and_an_official_link() {
        // Each refusal names what is missing, because the message is what the plugin's author
        // reads. A link that is not a web page is refused rather than shown as a clickable
        // attribution: `file:` and `javascript:` are not "the official page".
        for (name, author, url, why) in [
            (
                "",
                "Johann Tuffe",
                "https://github.com/tafia/quick-xml",
                "name",
            ),
            (
                "quick-xml",
                "",
                "https://github.com/tafia/quick-xml",
                "author",
            ),
            ("quick-xml", "Johann Tuffe", "", "no url"),
            ("quick-xml", "Johann Tuffe", "file:///etc/passwd", "file"),
            (
                "quick-xml",
                "Johann Tuffe",
                "javascript:alert(1)",
                "javascript",
            ),
            ("quick-xml", "Johann Tuffe", "https://", "no host"),
            ("quick-xml", "Johann Tuffe", "not a url at all", "no scheme"),
            // A TOML escape, so the parser hands the credit a real control character. It is
            // *inside* the name on purpose: whitespace at the edges is trimmed, a line break in
            // the middle would break the label a person reads.
            (
                "quick\\nxml",
                "Johann Tuffe",
                "https://github.com/tafia/quick-xml",
                "control character",
            ),
        ] {
            let text = credited(name, author, url);
            match parse(&text, "notes") {
                Err(ManifestError::BadCredit(message)) => assert!(
                    message.contains("credit"),
                    "the refusal has to say where it came from ({why}): {message}"
                ),
                other => panic!("{why} must be refused, got {other:?}"),
            }
        }
    }

    #[test]
    fn a_credit_may_state_a_licence_and_where_the_work_came_from() {
        // STAB.6's record shape is name, author, official page, licence/provenance where
        // applicable. The two extra facts are optional, but when written they are validated like
        // the official link: a licence is a short printable label, provenance is a web link, and
        // an empty declared value is a mistake rather than an absence.
        let text = format!(
            "{GOOD}\n[[plugin.credits]]\nname = \"quick-xml\"\nauthor = \"Johann Tuffe\"\nurl = \"https://github.com/tafia/quick-xml\"\nlicense = \" MIT \"\nprovenance = \"https://github.com/tafia/quick-xml/tree/v0.41.0\"\n"
        );
        let credit = &parse(&text, "notes").unwrap().plugin.credits[0];
        assert_eq!(credit.license.as_deref(), Some("MIT"));
        assert_eq!(
            credit.provenance.as_deref(),
            Some("https://github.com/tafia/quick-xml/tree/v0.41.0")
        );

        // A credit written without either key parses and claims neither fact.
        let plain = parse(
            &credited(
                "quick-xml",
                "Johann Tuffe",
                "https://github.com/tafia/quick-xml",
            ),
            "notes",
        )
        .unwrap();
        assert!(plain.plugin.credits[0].license.is_none());
        assert!(plain.plugin.credits[0].provenance.is_none());

        for (field, value, why) in [
            ("license", "\"\"", "an empty licence"),
            ("license", "\"M\\tIT\"", "a control character"),
            ("provenance", "\"\"", "an empty provenance"),
            ("provenance", "\"file:///etc/passwd\"", "a file link"),
            ("provenance", "\"javascript:alert(1)\"", "a script link"),
            ("provenance", "\"https://\"", "no host"),
            ("provenance", "\"github.com/tafia/quick-xml\"", "no scheme"),
        ] {
            let broken = format!(
                "{GOOD}\n[[plugin.credits]]\nname = \"quick-xml\"\nauthor = \"Johann Tuffe\"\nurl = \"https://github.com/tafia/quick-xml\"\n{field} = {value}\n"
            );
            match parse(&broken, "notes") {
                Err(ManifestError::BadCredit(message)) => assert!(
                    message.contains("credit 1") && message.contains(field),
                    "the refusal names the credit and the field ({why}): {message}"
                ),
                other => panic!("{why} must be refused, got {other:?}"),
            }
        }

        let long_license = "x".repeat(MAX_CREDIT_LICENSE + 1);
        let broken = format!(
            "{GOOD}\n[[plugin.credits]]\nname = \"quick-xml\"\nauthor = \"Johann Tuffe\"\nurl = \"https://github.com/tafia/quick-xml\"\nlicense = \"{long_license}\"\n"
        );
        assert!(matches!(
            parse(&broken, "notes"),
            Err(ManifestError::BadCredit(_))
        ));
    }

    #[test]
    fn the_number_and_size_of_credits_are_bounded() {
        // A page is not a bibliography and a manifest is not a place to smuggle a paragraph past
        // the person reading the plugin list.
        let long_name = "x".repeat(MAX_CREDIT_TEXT + 1);
        assert!(matches!(
            parse(
                &credited(&long_name, "somebody", "https://example.org/x"),
                "notes"
            ),
            Err(ManifestError::BadCredit(_))
        ));
        let long_url = format!("https://example.org/{}", "y".repeat(MAX_CREDIT_URL));
        assert!(matches!(
            parse(&credited("a project", "somebody", &long_url), "notes"),
            Err(ManifestError::BadCredit(_))
        ));
        let mut many = GOOD.to_string();
        for index in 0..=MAX_CREDITS {
            many.push_str(&format!(
                "\n[[plugin.credits]]\nname = \"project {index}\"\nauthor = \"somebody\"\nurl = \"https://example.org/{index}\"\n"
            ));
        }
        match parse(&many, "notes") {
            Err(ManifestError::BadCredit(message)) => {
                assert!(message.contains(&MAX_CREDITS.to_string()), "{message}")
            }
            other => panic!("more than {MAX_CREDITS} credits must be refused, got {other:?}"),
        }
    }

    #[test]
    fn the_id_has_to_look_like_a_scheme_and_match_its_folder() {
        let upper = GOOD.replace("id = \"notes\"", "id = \"Notes\"");
        assert!(matches!(
            parse(&upper, "Notes"),
            Err(ManifestError::BadId(_))
        ));
        let spaced = GOOD.replace("id = \"notes\"", "id = \"my notes\"");
        assert!(matches!(parse(&spaced, ""), Err(ManifestError::BadId(_))));
        // A folder named differently would let a copied plugin answer another scheme.
        match parse(GOOD, "other") {
            Err(ManifestError::BadId(message)) => {
                assert!(message.contains("does not match"), "{message}");
            }
            other => panic!("expected a mismatch, got {other:?}"),
        }
        assert!(valid_id("a"));
        assert!(valid_id("craft-2_x"));
        assert!(!valid_id(""));
        assert!(!valid_id("2craft"));
        assert!(!valid_id("craft.x"));
    }

    #[test]
    fn a_manifest_without_a_list_command_or_columns_is_refused_by_name() {
        let no_list = GOOD.replace("list = [\"notes-index\", \"--json\"]", "");
        assert_eq!(parse(&no_list, "notes"), Err(ManifestError::NoListCommand));
        let blank_command = GOOD.replace("list = [\"notes-index\", \"--json\"]", "list = [\"  \"]");
        assert_eq!(
            parse(&blank_command, "notes"),
            Err(ManifestError::NoListCommand)
        );
        let no_columns = r#"
[plugin]
id = "notes"
[source]
list = ["notes-index"]
"#;
        assert!(matches!(
            parse(no_columns, "notes"),
            Err(ManifestError::NoColumns(_))
        ));
    }

    #[test]
    fn a_column_without_an_id_or_label_is_refused_with_its_position() {
        let text = r#"
[plugin]
id = "notes"
[source]
list = ["notes-index"]
[[source.columns]]
label = "Title"
"#;
        match parse(text, "notes") {
            Err(ManifestError::NoColumns(message)) => {
                assert!(message.contains("column 1"), "{message}");
            }
            other => panic!("expected a column error, got {other:?}"),
        }
        let text = r#"
[plugin]
id = "notes"
[source]
list = ["notes-index"]
[[source.columns]]
id = "title"
"#;
        match parse(text, "notes") {
            Err(ManifestError::NoColumns(message)) => {
                assert!(message.contains("title"), "{message}");
            }
            other => panic!("expected a column error, got {other:?}"),
        }
    }

    #[test]
    fn duplicate_and_reserved_column_ids_are_refused() {
        let duplicate = GOOD.replace(
            "id = \"words\"\nlabel = \"Words\"",
            "id = \"title\"\nlabel = \"Words\"",
        );
        assert_eq!(
            parse(&duplicate, "notes"),
            Err(ManifestError::DuplicateColumn("title".to_string()))
        );
        let reserved = GOOD.replace("id = \"words\"", "id = \"size\"");
        assert_eq!(
            parse(&reserved, "notes"),
            Err(ManifestError::ReservedColumn("size".to_string()))
        );
    }

    #[test]
    fn an_operation_that_does_not_exist_is_refused_with_its_name() {
        let text = GOOD.replace("allow = [\"view\"]", "allow = [\"view\", \"remove\"]");
        match parse(&text, "notes") {
            Err(ManifestError::UnknownOperation(name)) => assert_eq!(name, "remove"),
            other => panic!("expected an unknown operation, got {other:?}"),
        }
        // Names are case-insensitive and de-duplicated.
        let shouted = GOOD.replace("allow = [\"view\"]", "allow = [\"VIEW\", \"view\"]");
        let manifest = parse(&shouted, "notes").expect("parses");
        assert_eq!(manifest.source.operations, vec!["view"]);
    }

    const MCP: &str = r#"
[plugin]
id = "mail"
name = "MailCraft"

[source]
name = "Mail"
backend = "mcp"
server = "mailcraft"
list = ["list_messages"]
open = ["read_message"]
key = "id"

[source.list_arguments]
folder = "inbox"

[source.open_arguments]
id = "{path}"

[[source.columns]]
id = "subject"
label = "Subject"

[source.capabilities]
allow = ["view"]
"#;

    #[test]
    fn an_mcp_manifest_parses_with_its_tool_names_and_arguments() {
        let manifest = parse(MCP, "mail").expect("parses");
        assert_eq!(manifest.source.backend, Backend::Mcp);
        assert_eq!(manifest.source.server, "mailcraft");
        assert_eq!(manifest.source.list, vec!["list_messages"]);
        assert_eq!(manifest.source.open, vec!["read_message"]);
        assert_eq!(
            manifest.source.list_arguments.get("folder").unwrap(),
            "inbox"
        );
        assert_eq!(manifest.source.open_arguments.get("id").unwrap(), "{path}");
        // The command backend stays the default, so an existing manifest keeps working.
        let plain = parse(GOOD, "notes").expect("parses");
        assert_eq!(plain.source.backend, Backend::Command);
        assert!(plain.source.list_arguments.is_empty());
    }

    #[test]
    fn an_unknown_backend_is_refused_by_name() {
        let text = MCP.replace("backend = \"mcp\"", "backend = \"graphql\"");
        match parse(&text, "mail") {
            Err(ManifestError::UnknownBackend(name)) => assert_eq!(name, "graphql"),
            other => panic!("expected an unknown backend, got {other:?}"),
        }
        // An empty name means the default backend, not an error.
        let text = r#"
[plugin]
id = "notes"
[source]
backend = ""
list = ["notes-index"]
[[source.columns]]
id = "title"
label = "Title"
"#;
        let manifest = parse(text, "notes").expect("parses");
        assert_eq!(manifest.source.backend, Backend::Command);
    }

    #[test]
    fn an_mcp_source_must_name_a_server_and_a_single_tool() {
        let no_server = MCP.replace("server = \"mailcraft\"", "");
        assert_eq!(parse(&no_server, "mail"), Err(ManifestError::NoServer));
        // Two elements in `list` would look like arguments and be ignored: refused instead.
        let two = MCP.replace(
            "list = [\"list_messages\"]",
            "list = [\"list_messages\", \"inbox\"]",
        );
        assert_eq!(parse(&two, "mail"), Err(ManifestError::NoListCommand));
    }

    #[test]
    fn a_field_of_the_wrong_backend_is_refused_rather_than_ignored() {
        let command_with_server =
            GOOD.replace("key = \"id\"", "key = \"id\"\nserver = \"mailcraft\"");
        assert_eq!(
            parse(&command_with_server, "notes"),
            Err(ManifestError::WrongBackend {
                field: "server".to_string(),
                backend: "mcp",
            })
        );
        let command_with_arguments = GOOD.replace(
            "key = \"id\"",
            "key = \"id\"\n[source.list_arguments]\nfolder = \"inbox\"",
        );
        assert!(matches!(
            parse(&command_with_arguments, "notes"),
            Err(ManifestError::WrongBackend { .. })
        ));
    }

    #[test]
    fn an_mcp_source_cannot_claim_an_operation_it_cannot_perform() {
        let text = MCP.replace("allow = [\"view\"]", "allow = [\"view\", \"delete\"]");
        assert_eq!(
            parse(&text, "mail"),
            Err(ManifestError::UnsupportedOperation {
                operation: "delete".to_string()
            })
        );
    }

    #[test]
    fn a_missing_capabilities_table_means_a_listing_and_nothing_else() {
        let text = r#"
[plugin]
id = "notes"
[source]
list = ["notes-index"]
[[source.columns]]
id = "title"
label = "Title"
"#;
        let manifest = parse(text, "notes").expect("parses");
        assert!(manifest.source.operations.is_empty());
        for operation in OPERATIONS {
            assert!(!manifest.source.allows(operation), "{operation}");
        }
    }

    #[test]
    fn a_default_column_field_follows_its_id_and_the_first_column_takes_the_name_width() {
        let text = r#"
[plugin]
id = "notes"
[source]
list = ["notes-index"]
[[source.columns]]
id = "title"
label = "Title"
"#;
        let manifest = parse(text, "notes").expect("parses");
        assert_eq!(manifest.source.columns[0].field, "title");
        assert_eq!(manifest.source.columns[0].width, 240.0);
    }

    #[test]
    fn broken_toml_is_a_syntax_error_and_not_a_panic() {
        assert!(matches!(
            parse("this is not toml", "notes"),
            Err(ManifestError::Syntax(_))
        ));
        assert!(matches!(parse("", ""), Err(ManifestError::Syntax(_))));
    }

    #[test]
    fn discovery_returns_the_good_plugins_and_reports_the_bad_ones() {
        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("notes");
        std::fs::create_dir_all(&good).unwrap();
        std::fs::write(good.join("plugin.toml"), GOOD).unwrap();
        let broken = dir.path().join("broken");
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::write(broken.join("plugin.toml"), "not toml at all").unwrap();
        // A folder without a manifest is not a plugin and not a problem.
        std::fs::create_dir_all(dir.path().join("docs")).unwrap();
        let discovery = discover_in(dir.path());
        assert_eq!(discovery.plugins.len(), 1);
        assert_eq!(discovery.plugins[0].plugin.id, "notes");
        assert_eq!(discovery.problems.len(), 1);
        assert!(discovery.problems[0].path.ends_with("plugin.toml"));
        assert!(
            discovery.problems[0].to_string().contains("broken"),
            "the problem names its file: {}",
            discovery.problems[0]
        );
        assert_eq!(discovery.summary(), "1 plugin(s), 1 could not be loaded");
    }

    #[test]
    fn two_plugins_cannot_share_an_id() {
        // Two distinct manifests claim the same scheme. Put them in different parent
        // folders so this fixture also works on case-insensitive filesystems.
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("a").join("notes");
        let second = dir.path().join("b").join("NOTES");
        for path in [&first, &second] {
            std::fs::create_dir_all(path).unwrap();
            std::fs::write(path.join("plugin.toml"), GOOD).unwrap();
        }
        let second_manifest = second.join("plugin.toml");
        // Reverse input order to verify that discovery's deterministic sort decides the winner.
        let discovery = discover_candidates(
            dir.path(),
            vec![
                (second_manifest.clone(), "NOTES".to_string()),
                (first.join("plugin.toml"), "notes".to_string()),
            ],
        );
        assert_eq!(discovery.plugins.len(), 1);
        assert_eq!(discovery.plugins[0].plugin.id, "notes");
        assert_eq!(discovery.plugins[0].directory, first);
        assert_eq!(discovery.problems.len(), 1);
        assert_eq!(discovery.problems[0].path, second_manifest);
        assert_eq!(
            discovery.problems[0].reason,
            ManifestError::Duplicate("notes".to_string())
        );
        assert_eq!(discovery.summary(), "1 plugin(s), 1 could not be loaded");
    }

    #[test]
    fn an_id_that_disagrees_with_its_folder_is_reported_not_loaded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("folder-name");
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("plugin.toml"), GOOD).unwrap();
        let discovery = discover_in(dir.path());
        assert!(discovery.plugins.is_empty());
        assert_eq!(discovery.problems.len(), 1);
        assert!(matches!(
            discovery.problems[0].reason,
            ManifestError::BadId(_)
        ));
        assert_eq!(discovery.summary(), "1 plugin(s) could not be loaded");
    }

    #[test]
    fn a_missing_plugin_directory_is_simply_no_plugins() {
        let dir = tempfile::tempdir().unwrap();
        let discovery = discover_in(&dir.path().join("does-not-exist"));
        assert!(discovery.is_empty());
        assert!(discovery.problems.is_empty());
        assert_eq!(discovery.summary(), "No plugins found");
    }

    #[test]
    fn the_example_plugins_that_ship_with_the_repository_parse() {
        // `plugins/examples/<id>/plugin.toml` is documentation that can rot; this keeps it honest.
        // The examples live one level deeper than a real plugin so they are never loaded by
        // accident — a user copies the folder into `<config>/plugins`.
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|dir| dir.parent())
            .map(|dir| dir.join("plugins").join("examples"));
        let Some(root) = root.filter(|dir| dir.is_dir()) else {
            return;
        };
        let mut checked = 0;
        for entry in std::fs::read_dir(&root).unwrap().flatten() {
            let dir = entry.path();
            let manifest_path = dir.join("plugin.toml");
            if !manifest_path.is_file() {
                continue;
            }
            let folder = dir
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default();
            let text = std::fs::read_to_string(&manifest_path).unwrap();
            let manifest = parse(&text, &folder)
                .unwrap_or_else(|error| panic!("{folder}/plugin.toml: {error}"));
            // A shipped example must be complete: a panel with no columns or no place to read
            // from is not an example of anything.
            assert!(!manifest.source.columns.is_empty(), "{folder}");
            assert!(!manifest.source.list.is_empty(), "{folder}");
            checked += 1;
        }
        assert!(checked > 0, "the example plugin is missing from {root:?}");
    }

    #[test]
    fn load_reports_the_path_in_its_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes").join("plugin.toml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let error = load(&path).unwrap_err().to_string();
        assert!(error.contains("plugin.toml"), "{error}");
        std::fs::write(&path, GOOD).unwrap();
        assert_eq!(load(&path).unwrap().plugin.id, "notes");
    }
}
