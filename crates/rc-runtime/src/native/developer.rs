//! The developer tools a scoped task may call (TR.2).
//!
//! These four tools are the model-facing half of [`rc_core::developer`]: find a file, search the
//! project's text, read a range of lines, and apply anchored edits. They hold the *confinement* —
//! the canonical roots the owner approved — and nothing else. Whether a call may happen is decided
//! for every call by the ordinary policy and broker, which is why `apply_project_patch` declares
//! its exact write and path: a task-scoped grant can cover that path, and a call outside it is not
//! magically inside because the model asked twice.
//!
//! Nothing here runs a program, writes outside the roots, or removes anything. A patch that would
//! change a file the caller has not read at that revision is refused, and every refusal is a
//! sentence a model can act on.
//!
//! The three read tools name what they read — the exact file, or the project root for the two that
//! walk it — because an undeclared read-only call is admitted without any policy check. Their
//! definition revisions moved to `v2` when that and the deny-list rule changed, so a definition a
//! person reviewed earlier is not mistaken for this one.

use super::NativeTool;
use crate::broker::DeclaredEffect;
use rc_core::developer::{
    DevError, Edit, MAX_COMMAND_SECONDS, ProjectCommand, ProjectScope, RunOutcome, apply_patch,
    find_files, read_lines, run_command, search_content,
};
use rc_core::mcptools::{Danger, ToolDefinition};
use rc_core::policy::{DenySet, Operation};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

/// Find files by name.
pub const FIND_TOOL: &str = "find_project_files";
/// List one directory, including empty folders.
pub const LIST_TOOL: &str = "list_project_directory";
/// Search the project's text.
pub const SEARCH_TOOL: &str = "search_project";
/// Read a bounded range of lines.
pub const READ_TOOL: &str = "read_project_lines";
/// Apply anchored edits to one file.
pub const PATCH_TOOL: &str = "apply_project_patch";
/// Create a new text file, without replacing anything.
pub const CREATE_TOOL: &str = "create_project_text_file";
/// Create one new directory, without replacing anything.
pub const CREATE_DIR_TOOL: &str = "create_project_directory";
/// Run one of the project's own build or test commands.
pub const RUN_TOOL: &str = "run_project_command";

/// The developer tools for one approved project scope.
#[derive(Clone, Debug)]
pub struct DeveloperTools {
    scope: Arc<ProjectScope>,
    /// Where the transaction keeps its verified backups.
    backups: PathBuf,
    /// The paths the policy protects, resolved once for the whole task.
    ///
    /// It is a constructor argument rather than a default because a default of "nothing is denied"
    /// is exactly the hole this carries: a project tool that forgot to ask would list and read the
    /// owner's secret folders inside a granted tree.
    denials: DenySet,
    /// The build and test commands the project's own manifests declare.
    ///
    /// Detected by the host from the project, never proposed by a model: a task may run what the
    /// project already says it runs.
    commands: Arc<Vec<ProjectCommand>>,
}

impl DeveloperTools {
    pub fn new(
        scope: Arc<ProjectScope>,
        backups: impl Into<PathBuf>,
        denials: DenySet,
    ) -> DeveloperTools {
        let commands = Arc::new(rc_core::developer::detect_commands(&scope));
        DeveloperTools {
            scope,
            backups: backups.into(),
            denials,
            commands,
        }
    }

    /// The same tools over an explicit command list.
    ///
    /// For a host that already decided which commands this task may run — a reviewed list, or a
    /// test — instead of the ones the project's manifests declare.
    pub fn with_commands(
        scope: Arc<ProjectScope>,
        backups: impl Into<PathBuf>,
        commands: Vec<ProjectCommand>,
        denials: DenySet,
    ) -> DeveloperTools {
        DeveloperTools {
            scope,
            backups: backups.into(),
            denials,
            commands: Arc::new(commands),
        }
    }

    /// The commands this project declares, for the report and the tool schema.
    pub fn commands(&self) -> &[ProjectCommand] {
        &self.commands
    }

    /// The scope these tools are confined to, for the report and the audit line.
    pub fn scope(&self) -> &ProjectScope {
        &self.scope
    }

    /// The paths this task's policy protects.
    pub fn denials(&self) -> &DenySet {
        &self.denials
    }

    /// The tools, in the order the catalogue offers them.
    pub fn tools(&self) -> Vec<Arc<dyn NativeTool>> {
        let shared = Arc::new(self.clone());
        let mut tools: Vec<Arc<dyn NativeTool>> = vec![
            Arc::new(FindFiles {
                tools: shared.clone(),
            }),
            Arc::new(ListDirectory {
                tools: shared.clone(),
            }),
            Arc::new(SearchProject {
                tools: shared.clone(),
            }),
            Arc::new(ReadLines {
                tools: shared.clone(),
            }),
            Arc::new(ApplyPatch {
                tools: shared.clone(),
            }),
            Arc::new(CreateTextFile {
                tools: shared.clone(),
            }),
            Arc::new(CreateDirectory {
                tools: shared.clone(),
            }),
        ];
        // A project that declares no command has nothing to run, so the runner that could do
        // nothing is not offered: an empty capability is worse than an absent one.
        if !self.commands.is_empty() {
            tools.push(Arc::new(RunCommand { tools: shared }));
        }
        tools
    }
}

/// The exact file a patch argument names, resolved inside the scope.
///
/// The declared resource is the canonical path the policy will check, not the portable spelling the
/// model wrote: a grant is expressed in canonical roots, and a relative path resolved against the
/// process directory would name a different file — or none at all. When it cannot be resolved, the
/// declaration is withheld and the broker falls back to its conservative mapping.
/// The resource a call that reads the whole project names.
///
/// The walk reads every file under the root, so the root is what a grant and the deny list are
/// checked against. With several roots the effect would have to name all of them and a declared
/// effect names one resource, so it stays silent rather than declaring half a check — the per-file
/// deny list in the walk still applies in that case.
fn read_root_effect(scope: &ProjectScope) -> Option<DeclaredEffect> {
    match scope.roots() {
        [root] => Some(DeclaredEffect {
            operation: Operation::Read,
            resource: root.clone(),
        }),
        _ => None,
    }
}

/// The exact file a read argument names, resolved inside the scope.
///
/// The same reasoning as [`patch_effect`]: the resource the policy checks is the canonical file, and
/// an unresolvable path withholds the declaration instead of declaring a guess.
fn read_file_effect(scope: &ProjectScope, arguments: &Value) -> Option<DeclaredEffect> {
    let path = arguments.get("path")?.as_str()?.trim();
    if path.is_empty() {
        return None;
    }
    let resolved = scope.resolve_existing(path).ok()?;
    Some(DeclaredEffect {
        operation: Operation::Read,
        resource: resolved,
    })
}

fn patch_effect(scope: &ProjectScope, arguments: &Value) -> Option<DeclaredEffect> {
    let path = arguments.get("path")?.as_str()?.trim();
    if path.is_empty() {
        return None;
    }
    let resolved = scope.resolve_existing(path).ok()?;
    Some(DeclaredEffect {
        operation: Operation::Write,
        resource: resolved,
    })
}

/// Refuse arguments the schema does not describe.
fn reject_unknown(arguments: &Value, tool: &str, allowed: &[&str]) -> Result<Value, String> {
    let object = arguments
        .as_object()
        .ok_or_else(|| format!("Expected an object for {tool}."))?;
    if let Some(key) = object.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(format!("Unsupported {tool} argument “{key}”."));
    }
    Ok(arguments.clone())
}

/// The sentence a refusal becomes, without the internal enum leaking into the transcript.
fn refused(error: DevError) -> String {
    error.message()
}

/// Find files by name in the project.
struct FindFiles {
    tools: Arc<DeveloperTools>,
}

impl NativeTool for FindFiles {
    fn name(&self) -> &'static str {
        FIND_TOOL
    }

    fn description(&self) -> &'static str {
        concat!(
            "Find files in the project this task was given, by a case-insensitive part of the ",
            "file name. An empty pattern lists what is there. Returns portable relative paths and ",
            "sizes, and says when the answer was cut short. A path the policy's deny list protects ",
            "is skipped and counted, and is never named. Read-only."
        )
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            input_schema: json!({
                "type": "object",
                "properties": {
                    "pattern": {
                        "type": "string",
                        "description": "Part of a file name, case-insensitive. Omit to list the project."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "How many files to return at most."
                    }
                },
                "additionalProperties": false
            })
            .to_string(),
            fingerprint: "builtin-find-project-files-v2".into(),
        }
    }

    fn call(&self, arguments: &Value) -> Result<Value, String> {
        let object = reject_unknown(arguments, self.name(), &["pattern", "limit"])?;
        let pattern = object
            .get("pattern")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let limit = object
            .get("limit")
            .and_then(Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or(50);
        let found =
            find_files(&self.tools.scope, pattern, limit, &self.tools.denials).map_err(refused)?;
        Ok(json!({
            "root": self.tools.scope.id(),
            "files": found
                .files
                .iter()
                .map(|file| json!({ "path": file.path, "bytes": file.bytes }))
                .collect::<Vec<_>>(),
            "truncated": found.truncated,
            // A count, never the names: the denied paths are what the owner chose not to share, and
            // this answer may travel to a hosted model.
            "denied": found.denied,
        }))
    }

    fn declared_effect(&self, _arguments: &Value) -> Option<DeclaredEffect> {
        read_root_effect(&self.tools.scope)
    }
}

/// List one directory inside the project.
struct ListDirectory {
    tools: Arc<DeveloperTools>,
}

impl NativeTool for ListDirectory {
    fn name(&self) -> &'static str {
        LIST_TOOL
    }

    fn description(&self) -> &'static str {
        concat!(
            "List the direct children of one folder inside the project, including empty folders. ",
            "Each entry gives its name, kind, byte size for files and modification time. Symlinks ",
            "are reported as “symlink” and are not followed. Paths are relative to the project ",
            "root; pass an empty path for the root. Read-only."
        )
    }

    fn declared_effect(&self, arguments: &Value) -> Option<DeclaredEffect> {
        let path = arguments.get("path").and_then(Value::as_str).unwrap_or("");
        let resolved = self.tools.scope.resolve_existing(path).ok()?;
        Some(DeclaredEffect {
            operation: Operation::Read,
            resource: resolved,
        })
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Folder to list, relative to the project root; empty for the root."
                    }
                },
                "additionalProperties": false
            })
            .to_string(),
            fingerprint: "builtin-list-project-directory-v1".into(),
        }
    }

    fn call(&self, arguments: &Value) -> Result<Value, String> {
        const MAX_ENTRIES: usize = 500;
        let object = reject_unknown(arguments, self.name(), &["path"])?;
        let path = object.get("path").and_then(Value::as_str).unwrap_or("");
        let resolved = self.tools.scope.resolve_existing(path).map_err(refused)?;
        if !resolved.is_dir() {
            return Err(format!(
                "“{}” is not a folder; use read_project_lines for a file.",
                resolved.display()
            ));
        }
        let mut entries = Vec::new();
        let mut denied = 0_usize;
        for entry in std::fs::read_dir(&resolved)
            .map_err(|error| format!("The folder could not be listed: {error}"))?
        {
            let entry = entry.map_err(|error| format!("A folder entry failed: {error}"))?;
            let entry_path = entry.path();
            if self.tools.denials.denies(&entry_path) {
                denied += 1;
                continue;
            }
            let metadata = std::fs::symlink_metadata(&entry_path)
                .map_err(|error| format!("Entry metadata failed: {error}"))?;
            let file_type = metadata.file_type();
            let kind = if file_type.is_symlink() {
                "symlink"
            } else if file_type.is_dir() {
                "directory"
            } else if file_type.is_file() {
                "file"
            } else {
                "other"
            };
            let modified = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|time| time.as_secs());
            entries.push(json!({
                "name": entry.file_name().to_string_lossy(),
                "kind": kind,
                "size": if file_type.is_file() { metadata.len() } else { 0 },
                "modified": modified,
            }));
        }
        entries.sort_by(|left, right| {
            left["name"]
                .as_str()
                .unwrap_or_default()
                .cmp(right["name"].as_str().unwrap_or_default())
        });
        let truncated = entries.len() > MAX_ENTRIES;
        entries.truncate(MAX_ENTRIES);
        Ok(json!({
            "path": if path.trim().is_empty() { ".".to_string() } else { path.to_string() },
            "entries": entries,
            "truncated": truncated,
            "denied": denied,
        }))
    }
}

/// Create one directory inside the project.
struct CreateDirectory {
    tools: Arc<DeveloperTools>,
}

impl CreateDirectory {
    fn resolve(&self, path: &str) -> Result<PathBuf, String> {
        let resolved = self.tools.scope.resolve_new(path).map_err(refused)?;
        if self.tools.denials.denies(&resolved) {
            return Err(format!(
                "“{}” is protected by the owner's deny list.",
                resolved.display()
            ));
        }
        Ok(resolved)
    }
}

impl NativeTool for CreateDirectory {
    fn name(&self) -> &'static str {
        CREATE_DIR_TOOL
    }

    fn description(&self) -> &'static str {
        concat!(
            "Create one new folder inside the project. The parent must already exist and the ",
            "destination must not exist: a create never replaces anything. For a nested path, ",
            "create each component in turn. Returns the portable path."
        )
    }

    fn danger(&self) -> Danger {
        Danger::Mutating
    }

    fn declared_effect(&self, arguments: &Value) -> Option<DeclaredEffect> {
        let path = arguments.get("path")?.as_str()?;
        if path.trim().is_empty() {
            return None;
        }
        let resolved = self.tools.scope.resolve_new(path).ok()?;
        Some(DeclaredEffect {
            operation: Operation::Create,
            resource: resolved,
        })
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "New folder, relative to the project root."
                    }
                },
                "required": ["path"],
                "additionalProperties": false
            })
            .to_string(),
            fingerprint: "builtin-create-project-directory-v1".into(),
        }
    }

    fn call(&self, arguments: &Value) -> Result<Value, String> {
        let object = reject_unknown(arguments, self.name(), &["path"])?;
        let path = object
            .get("path")
            .and_then(Value::as_str)
            .ok_or("“path” is required: the new folder to create.")?;
        let resolved = self.resolve(path)?;
        std::fs::create_dir(&resolved).map_err(|error| {
            format!(
                "The new folder “{}” could not be created: {error}",
                resolved.display()
            )
        })?;
        let relative = self
            .tools
            .scope
            .roots()
            .iter()
            .find_map(|root| resolved.strip_prefix(root).ok())
            .map(|path| path.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|| resolved.display().to_string());
        Ok(json!({ "path": relative, "created": true }))
    }
}

struct SearchProject {
    tools: Arc<DeveloperTools>,
}

impl NativeTool for SearchProject {
    fn name(&self) -> &'static str {
        SEARCH_TOOL
    }

    fn description(&self) -> &'static str {
        concat!(
            "Search the text of the files in this project for an exact string. Returns the file, ",
            "the 1-based line and the line itself, and says when a ceiling stopped the search. ",
            "Binary files are skipped, and so is every path the policy's deny list protects: those ",
            "are counted and never named. Read-only."
        )
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "The exact text to look for, case-sensitive."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "How many matches to return at most."
                    }
                },
                "required": ["query"],
                "additionalProperties": false
            })
            .to_string(),
            fingerprint: "builtin-search-project-v2".into(),
        }
    }

    fn call(&self, arguments: &Value) -> Result<Value, String> {
        let object = reject_unknown(arguments, self.name(), &["query", "limit"])?;
        let query = object
            .get("query")
            .and_then(Value::as_str)
            .ok_or("“query” is required: the exact text to look for.")?;
        let limit = object
            .get("limit")
            .and_then(Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or(50);
        let found = search_content(&self.tools.scope, query, limit, &self.tools.denials)
            .map_err(refused)?;
        Ok(json!({
            "hits": found
                .hits
                .iter()
                .map(|hit| json!({ "path": hit.path, "line": hit.line, "text": hit.text }))
                .collect::<Vec<_>>(),
            "scanned": found.scanned,
            "truncated": found.truncated,
            // See the find answer: a count, and never a name.
            "denied": found.denied,
        }))
    }

    fn declared_effect(&self, _arguments: &Value) -> Option<DeclaredEffect> {
        read_root_effect(&self.tools.scope)
    }
}

/// Read a bounded range of lines.
struct ReadLines {
    tools: Arc<DeveloperTools>,
}

impl NativeTool for ReadLines {
    fn name(&self) -> &'static str {
        READ_TOOL
    }

    fn description(&self) -> &'static str {
        concat!(
            "Read a range of lines from one file in this project. Lines are 1-based and inclusive; ",
            "the answer gives the range actually returned, where to continue, how the file is ",
            "written and the revision an edit must name back. Read-only."
        )
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Path relative to the project root, for example src/main.rs."
                    },
                    "first_line": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "First line to return, 1-based. Defaults to 1."
                    },
                    "lines": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "How many lines to return. Defaults to 120."
                    }
                },
                "required": ["path"],
                "additionalProperties": false
            })
            .to_string(),
            fingerprint: "builtin-read-project-lines-v2".into(),
        }
    }

    fn call(&self, arguments: &Value) -> Result<Value, String> {
        let object = reject_unknown(arguments, self.name(), &["path", "first_line", "lines"])?;
        let path = object
            .get("path")
            .and_then(Value::as_str)
            .ok_or("“path” is required: the file to read.")?;
        let first_line = object
            .get("first_line")
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .unwrap_or(1);
        let lines = object
            .get("lines")
            .and_then(Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or(120);
        let read = read_lines(&self.tools.scope, path, first_line, lines).map_err(refused)?;
        Ok(json!({
            "path": read.path,
            "first_line": read.first_line,
            "last_line": read.last_line,
            "total_lines": read.total_lines,
            "text": read.text,
            "next_line": read.next,
            "encoding": read.encoding,
            "newline": read.newline,
            "revision": read.revision,
        }))
    }

    fn declared_effect(&self, arguments: &Value) -> Option<DeclaredEffect> {
        // A read tool used to declare nothing, and an undeclared read-only call is admitted without
        // any policy check at all. Naming the file is what makes the owner's deny list apply to an
        // explicit read, exactly as it already applied to an edit.
        read_file_effect(&self.tools.scope, arguments)
    }
}

/// Apply anchored edits to one file.
struct ApplyPatch {
    tools: Arc<DeveloperTools>,
}

impl NativeTool for ApplyPatch {
    fn name(&self) -> &'static str {
        PATCH_TOOL
    }

    fn description(&self) -> &'static str {
        concat!(
            "Replace exact text in one file of this project. Every edit names the text it replaces, ",
            "which must appear exactly once; the file must still be the revision read_project_lines ",
            "returned. Nothing is written if any edit does not match, a verified backup is taken ",
            "first, and the answer includes the diff and the new revision. Cannot create, delete ",
            "or run anything."
        )
    }

    fn danger(&self) -> Danger {
        Danger::Mutating
    }

    fn declared_effect(&self, arguments: &Value) -> Option<DeclaredEffect> {
        patch_effect(&self.tools.scope, arguments)
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Path relative to the project root."
                    },
                    "revision": {
                        "type": "string",
                        "description": "The revision read_project_lines returned for this file."
                    },
                    "edits": {
                        "type": "array",
                        "minItems": 1,
                        "items": {
                            "type": "object",
                            "properties": {
                                "find": {
                                    "type": "string",
                                    "description": "The exact text to replace; it must appear once."
                                },
                                "replace": {
                                    "type": "string",
                                    "description": "What replaces it."
                                }
                            },
                            "required": ["find", "replace"],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["path", "revision", "edits"],
                "additionalProperties": false
            })
            .to_string(),
            fingerprint: "builtin-apply-project-patch-v1".into(),
        }
    }

    fn call(&self, arguments: &Value) -> Result<Value, String> {
        let object = reject_unknown(arguments, self.name(), &["path", "revision", "edits"])?;
        let path = object
            .get("path")
            .and_then(Value::as_str)
            .ok_or("“path” is required: the file to edit.")?;
        let revision = object
            .get("revision")
            .and_then(Value::as_str)
            .ok_or("“revision” is required: the revision the file was read at.")?;
        let edits: Vec<Edit> = object
            .get("edits")
            .and_then(Value::as_array)
            .ok_or("“edits” is required: what to replace.")?
            .iter()
            .map(|edit| {
                let find = edit.get("find").and_then(Value::as_str).ok_or_else(|| {
                    "Every edit needs “find”: the exact text to replace.".to_string()
                })?;
                let replace = edit
                    .get("replace")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "Every edit needs “replace”: what replaces it.".to_string())?;
                Ok(Edit::new(find, replace))
            })
            .collect::<Result<Vec<_>, String>>()?;
        let outcome = apply_patch(
            &self.tools.scope,
            &self.tools.backups,
            path,
            revision,
            &edits,
        )
        .map_err(refused)?;
        Ok(json!({
            "path": outcome.path,
            "revision": outcome.revision,
            "applied": outcome.applied,
            "diff": outcome.diff,
        }))
    }
}

/// Create a new text file inside the project, without replacing anything.
struct CreateTextFile {
    tools: Arc<DeveloperTools>,
}

impl NativeTool for CreateTextFile {
    fn name(&self) -> &'static str {
        CREATE_TOOL
    }

    fn description(&self) -> &'static str {
        concat!(
            "When asked to create a new project file, call this tool with the full UTF-8 ",
            "content before replying. Code in chat does not save a file. The parent must ",
            "exist. Never replaces a file. For edits use read_project_lines and ",
            "apply_project_patch. Returns the relative path and byte count."
        )
    }

    fn danger(&self) -> Danger {
        Danger::Mutating
    }

    fn declared_effect(&self, arguments: &Value) -> Option<DeclaredEffect> {
        let path = arguments.get("path")?.as_str()?.trim();
        if path.is_empty() {
            return None;
        }
        let resolved = self.tools.scope.resolve_new(path).ok()?;
        Some(DeclaredEffect {
            operation: Operation::Create,
            resource: resolved,
        })
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Path of the new file, relative to the project root."
                    },
                    "content": {
                        "type": "string",
                        "description": "Initial UTF-8 text. It is written exactly as given."
                    }
                },
                "required": ["path", "content"],
                "additionalProperties": false
            })
            .to_string(),
            fingerprint: "builtin-create-project-text-file-v1".into(),
        }
    }

    fn call(&self, arguments: &Value) -> Result<Value, String> {
        const MAX_CREATED_BYTES: usize = 1024 * 1024;
        let object = reject_unknown(arguments, self.name(), &["path", "content"])?;
        let path = object
            .get("path")
            .and_then(Value::as_str)
            .ok_or("“path” is required: the new file to create.")?;
        let content = object
            .get("content")
            .and_then(Value::as_str)
            .ok_or("“content” is required: the initial text.")?;
        if content.len() > MAX_CREATED_BYTES {
            return Err(format!(
                "The initial text is larger than {MAX_CREATED_BYTES} bytes; split it instead."
            ));
        }
        let resolved = self.tools.scope.resolve_new(path).map_err(refused)?;
        if self.tools.denials.denies(&resolved) {
            return Err(format!(
                "“{}” is protected by the owner's deny list.",
                resolved.display()
            ));
        }
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&resolved)
            .map_err(|error| {
                format!(
                    "The new file “{}” could not be created: {error}",
                    resolved.display()
                )
            })?;
        if let Err(error) = std::io::Write::write_all(&mut file, content.as_bytes()) {
            drop(file);
            let _ = std::fs::remove_file(&resolved);
            return Err(format!(
                "The new file “{}” could not be written: {error}",
                resolved.display()
            ));
        }
        let relative = self
            .tools
            .scope
            .roots()
            .iter()
            .find_map(|root| resolved.strip_prefix(root).ok())
            .map(|path| path.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|| resolved.display().to_string());
        let revision = read_lines(&self.tools.scope, &relative, 1, 1)
            .map(|read| read.revision)
            .unwrap_or_default();
        Ok(json!({
            "path": relative,
            "bytes": content.len(),
            "revision": revision,
            "created": true,
        }))
    }
}

/// Run one of the project's own build or test commands.
struct RunCommand {
    tools: Arc<DeveloperTools>,
}

impl NativeTool for RunCommand {
    fn name(&self) -> &'static str {
        RUN_TOOL
    }

    fn description(&self) -> &'static str {
        concat!(
            "Run one build or test command this project declares, by its identity, at the project ",
            "root. The command line is fixed by the project's own manifest — no shell, no extra ",
            "arguments. Running a project's tests executes that project's code, so this needs the ",
            "owner's separate approval for execution; reading and writing files never grants it. ",
            "Output is bounded and a deadline stops a command that overruns."
        )
    }

    fn danger(&self) -> Danger {
        // It runs the project's own code, which can do anything that code can do.
        Danger::Destructive
    }

    fn declared_effect(&self, arguments: &Value) -> Option<DeclaredEffect> {
        let command = arguments.get("command")?.as_str()?.trim();
        let known = self
            .tools
            .commands
            .iter()
            .find(|known| known.id == command)?;
        Some(DeclaredEffect {
            operation: Operation::Execute,
            resource: PathBuf::from(known.line()),
        })
    }

    fn definition(&self) -> ToolDefinition {
        let mut properties = serde_json::Map::new();
        properties.insert(
            "command".to_string(),
            json!({
                "type": "string",
                "enum": self.tools.commands.iter().map(|command| command.id).collect::<Vec<_>>(),
                "description": "The identity of a command this project declares."
            }),
        );
        properties.insert(
            "timeout_seconds".to_string(),
            json!({
                "type": "integer",
                "minimum": 1,
                "maximum": MAX_COMMAND_SECONDS,
                "description": "How long it may run before it is stopped. Defaults to 120."
            }),
        );
        ToolDefinition {
            input_schema: json!({
                "type": "object",
                "properties": properties,
                "required": ["command"],
                "additionalProperties": false
            })
            .to_string(),
            fingerprint: "builtin-run-project-command-v1".into(),
        }
    }

    fn call(&self, arguments: &Value) -> Result<Value, String> {
        let object = reject_unknown(arguments, self.name(), &["command", "timeout_seconds"])?;
        let command = object
            .get("command")
            .and_then(Value::as_str)
            .ok_or("“command” is required: one of this project's command identities.")?;
        let seconds = object
            .get("timeout_seconds")
            .and_then(Value::as_u64)
            .unwrap_or(rc_core::developer::DEFAULT_COMMAND_SECONDS);
        let outcome: RunOutcome = run_command(
            &self.tools.scope,
            &self.tools.commands,
            command,
            std::time::Duration::from_secs(seconds),
        )
        .map_err(refused)?;
        Ok(json!({
            "command": outcome.command,
            "exit_code": outcome.exit_code,
            "timed_out": outcome.timed_out,
            "succeeded": outcome.succeeded(),
            "elapsed_ms": outcome.elapsed_ms,
            "stdout": outcome.stdout,
            "stderr": outcome.stderr,
            "output_truncated": outcome.output_truncated,
        }))
    }
}

#[cfg(test)]
mod tests;
