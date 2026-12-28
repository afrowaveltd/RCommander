//! Host integration for the agent-facing waiting/continuation tools (Milestone 2E.4).
//!
//! Builds the single shared live context from the profile's authoritative `TaskWaitService`, the
//! same scoped permission store used by provider tools, the logical agent identity and the chat
//! audit forward. Tools are offered only when the owner granted the covering permission (so an
//! unauthorized tool costs no chat context window) while remaining discoverable in the capability
//! catalogue; the runtime service re-checks every call independently of the broker.

use super::Model;
use rc_core::agent_tools::{AgentToolGrant, AgentToolPermission};
use rc_runtime::agent_provider_tools::SharedAuditSink;
use rc_runtime::task_wait_tools::{self, WaitAgentTool, WaitToolContext};
use serde_json::Value;
use std::sync::Arc;

impl Model {
    /// Live context for waiting/continuation tools. Read-only construction; safe on the UI thread.
    pub fn wait_tool_context(&self) -> WaitToolContext {
        let observer_available = self
            .task_wait_worker
            .as_ref()
            .is_some_and(|worker| !worker.is_finished());
        WaitToolContext {
            service: self.task_wait_service.clone(),
            permissions: self.agent_tool_permissions.clone(),
            agent_id: self.current_agent_id(),
            model_id: self.current_serving_model_id(),
            now: chrono::Local::now().timestamp(),
            observer_available,
            audit: Some(SharedAuditSink::new(super::toolchat::AuditForward::new(
                self.chat_audit.0.clone(),
            ))),
        }
    }

    fn wait_tool_permission_allowed(
        grants: &[AgentToolGrant],
        agent: &str,
        permission: AgentToolPermission,
        now: i64,
    ) -> bool {
        grants.iter().any(|grant| {
            grant.covers_for(permission, agent, None, now) && grant.allows_task(None)
        })
    }

    /// Waiting/continuation tools currently offered to chat: only those whose independent scoped
    /// permission covers the acting logical agent and a task scope. `inspect_wait`/`list_waits`
    /// are offered for either own-wait inspection or explicit shared-wait inspection.
    pub fn offered_wait_agent_tools(&self) -> Vec<Arc<dyn rc_runtime::native::NativeTool>> {
        let now = chrono::Local::now().timestamp();
        let agent = self.current_agent_id();
        let grants = self.agent_tool_permissions.snapshot();
        let allowed: Vec<WaitAgentTool> = WaitAgentTool::ALL
            .into_iter()
            .filter(|tool| match tool {
                WaitAgentTool::InspectWait | WaitAgentTool::ListWaits => {
                    Self::wait_tool_permission_allowed(
                        &grants,
                        &agent,
                        AgentToolPermission::WaitOwnInspect,
                        now,
                    ) || Self::wait_tool_permission_allowed(
                        &grants,
                        &agent,
                        AgentToolPermission::WaitSharedInspect,
                        now,
                    )
                }
                _ => Self::wait_tool_permission_allowed(
                    &grants,
                    &agent,
                    tool.permission(),
                    now,
                ),
            })
            .collect();
        if allowed.is_empty() {
            return Vec::new();
        }
        rc_runtime::native::WaitAgentTools::new(self.wait_tool_context()).tools_for(&allowed)
    }

    /// Call one waiting/continuation tool directly on the owner thread (tests/headless use).
    pub fn call_wait_agent_tool(&self, tool: WaitAgentTool, arguments: &Value) -> Value {
        task_wait_tools::call_tool(&self.wait_tool_context(), tool, arguments)
    }
}
