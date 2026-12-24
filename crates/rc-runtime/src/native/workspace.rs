//! Ask the owner to create a task workspace before any project tools exist (STAB.15b.1).
//!
//! This tool performs no filesystem change. It resolves the exact folder the agent is asking for,
//! under the approved project root or the private per-task root, reports whether it already exists,
//! and returns an offer the surface shows to the owner. Only the owner's approval creates the folder
//! and grants the task scope; a model cannot grant itself access by calling this tool.

use super::NativeTool;
use rc_core::mcptools::ToolDefinition;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Ask the owner to create a folder and make it the task workspace.
pub const REQUEST_WORKSPACE_TOOL: &str = "request_workspace";

/// Where a request may create a folder.
///
/// The private root is the current user's `~/rc`, as the plan specifies. An existing project grant
/// is the other allowed parent, so a task already working in a folder asks for a child of that
/// folder rather than a second unrelated grant.
#[derive(Clone, Debug)]
pub struct WorkspaceRequestContext {
    private_root: PathBuf,
    project_root: Option<PathBuf>,
}

impl WorkspaceRequestContext {
    pub fn new(private_root: impl Into<PathBuf>, project_root: Option<PathBuf>) -> Self {
        WorkspaceRequestContext {
            private_root: private_root.into(),
            project_root,
        }
    }

    /// The host's private root, when the home directory is available.
    pub fn for_host(project_root: Option<PathBuf>) -> Option<Self> {
        let home = rc_core::drive::home_dir()?;
        Some(WorkspaceRequestContext::new(home.join("rc"), project_root))
    }

    fn parent(&self) -> &Path {
        self.project_root.as_deref().unwrap_or(&self.private_root)
    }

    fn inside_project(&self) -> bool {
        self.project_root.is_some()
    }
}

/// A proposal, never an action.
pub struct WorkspaceRequestTool {
    context: WorkspaceRequestContext,
}

impl WorkspaceRequestTool {
    pub fn new(context: WorkspaceRequestContext) -> Self {
        WorkspaceRequestTool { context }
    }
}

impl NativeTool for WorkspaceRequestTool {
    fn name(&self) -> &'static str {
        REQUEST_WORKSPACE_TOOL
    }

    fn description(&self) -> &'static str {
        concat!(
            "Ask the owner to create a new folder and make it this task's workspace. Use this ",
            "when the request needs a folder that does not exist yet, for example “create a ",
            "folder named notes and work in it”. This call creates nothing and grants nothing: ",
            "it returns the exact proposed path and the owner approves or declines it in the ",
            "application. Never claim the folder exists or was created from this result."
        )
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            input_schema: json!({
                "type": "object",
                "properties": {
                    "name": {
                        "type": "string",
                        "description": "One folder name, without a path separator or a trailing dot."
                    }
                },
                "required": ["name"],
                "additionalProperties": false
            })
            .to_string(),
            fingerprint: "builtin-request-workspace-v1".into(),
        }
    }

    fn call(&self, arguments: &Value) -> Result<Value, String> {
        let object = reject_unknown(arguments, self.name(), &["name"])?;
        let raw = object
            .get("name")
            .and_then(Value::as_str)
            .ok_or("“name” is required: one folder name without a path separator.")?;
        let name = folder_name(raw)?;
        let parent = self.context.parent();
        let parent_exists = parent.is_dir();
        let display_parent = parent
            .canonicalize()
            .unwrap_or_else(|_| parent.to_path_buf());
        let path = display_parent.join(name);
        // `symlink_metadata` sees a broken link as an existing entry: creating over it would
        // replace something the owner did not offer.
        let exists = std::fs::symlink_metadata(&path).is_ok();
        Ok(json!({
            "status": "approval_required",
            "name": name,
            "path": display_path(&path),
            "parent": display_path(&display_parent),
            "parent_exists": parent_exists,
            "exists": exists,
            "inside_project": self.context.inside_project(),
            "note": "Nothing has been created. The owner must approve this exact folder in the application."
        }))
    }
}

/// A path for the owner to read, without the Windows verbatim prefix that
/// `canonicalize` adds. The approval still refers to the same resolved entry.
fn display_path(path: &Path) -> String {
    let text = path.display().to_string();
    #[cfg(windows)]
    {
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{rest}");
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return rest.to_string();
        }
    }
    text
}

/// One portable folder name.
///
/// The rule is deliberately conservative on every platform: a name that Windows would interpret as
/// a device, or that any platform would treat as a path, never becomes a proposal.
fn folder_name(raw: &str) -> Result<&str, String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err("The folder name is empty.".into());
    }
    if name != raw {
        return Err("The folder name must not begin or end with whitespace.".into());
    }
    if name == "." || name == ".." {
        return Err(
            "The folder name must name a new child, not the current or parent folder.".into(),
        );
    }
    if name
        .chars()
        .any(|character| matches!(character, '/' | '\\' | '\0') || character.is_control())
    {
        return Err("The folder name must be one name, without a path separator.".into());
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Err("The folder name must not end with a dot or a space.".into());
    }
    if name.chars().count() > 80 {
        return Err("The folder name is too long (80 characters at most).".into());
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim_end()
        .to_ascii_uppercase();
    const RESERVED: [&str; 23] = [
        "CON", "PRN", "AUX", "NUL", "CLOCK$", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6",
        "COM7", "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8",
        "LPT9",
    ];
    if RESERVED.contains(&stem.as_str()) {
        return Err(format!(
            "“{name}” is reserved on Windows and cannot be a portable folder name."
        ));
    }
    Ok(name)
}

fn reject_unknown(arguments: &Value, tool: &str, allowed: &[&str]) -> Result<Value, String> {
    let object = arguments
        .as_object()
        .ok_or_else(|| format!("“{tool}” expects a JSON object of arguments."))?;
    if let Some(unknown) = object.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(format!("“{unknown}” is not a parameter of “{tool}”."));
    }
    Ok(arguments.clone())
}

#[cfg(test)]
mod tests;
