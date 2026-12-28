//! In-process native adapters for the agent-facing waiting and continuation tools (Milestone 2E.4).
//!
//! Each adapter is a thin typed shim over [`crate::task_wait_tools`], so the same permission
//! check, task scope validation, revalidation and audit path is used by the native tool registry,
//! direct model calls and future headless clients. Read tools declare `ReadOnly`; state-changing
//! tools declare `Mutating`. The broker's danger class never confers the scoped permission — the
//! service checks it independently.

use super::NativeTool;
use crate::task_wait_tools::{self, WaitAgentTool, WaitToolContext};
use rc_core::mcptools::{Danger, ToolDefinition};
use serde_json::Value;
use std::sync::Arc;

#[derive(Clone)]
pub struct WaitAgentTools {
    context: Arc<WaitToolContext>,
}

impl WaitAgentTools {
    pub fn new(context: WaitToolContext) -> WaitAgentTools {
        WaitAgentTools {
            context: Arc::new(context),
        }
    }

    pub fn context(&self) -> &WaitToolContext {
        &self.context
    }

    pub fn tools(&self) -> Vec<Arc<dyn NativeTool>> {
        self.tools_for(&WaitAgentTool::ALL)
    }

    /// Only the tools in `allowed`, in the given order. The host offers a tool only when the
    /// owner granted its scoped permission, so an unauthorized tool costs no context window.
    pub fn tools_for(&self, allowed: &[WaitAgentTool]) -> Vec<Arc<dyn NativeTool>> {
        allowed
            .iter()
            .map(|tool| {
                Arc::new(WaitToolAdapter {
                    tool: *tool,
                    context: self.context.clone(),
                }) as Arc<dyn NativeTool>
            })
            .collect()
    }
}

impl std::fmt::Debug for WaitAgentTools {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("WaitAgentTools")
    }
}

struct WaitToolAdapter {
    tool: WaitAgentTool,
    context: Arc<WaitToolContext>,
}

impl NativeTool for WaitToolAdapter {
    fn name(&self) -> &'static str {
        self.tool.tool_name()
    }

    fn description(&self) -> &'static str {
        self.tool.description()
    }

    fn definition(&self) -> ToolDefinition {
        self.tool.definition()
    }

    fn call(&self, arguments: &Value) -> Result<Value, String> {
        Ok(task_wait_tools::call_tool(
            &self.context,
            self.tool,
            arguments,
        ))
    }

    fn danger(&self) -> Danger {
        if self.tool.mutates_state() {
            Danger::Mutating
        } else {
            Danger::ReadOnly
        }
    }
}
