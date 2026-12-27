//! The six provider/setup/resource agent tools as in-process native tools (Milestone 2C).
//!
//! Each tool is only a thin typed adapter: the work, permission check, audit record and
//! revalidation live in [`crate::agent_provider_tools`], so the same contract is shared with
//! future MCP clients, the Setup Guide assistant and headless callers. Passing through the
//! ordinary broker means the call is still admitted, quoted as data and audited by the one
//! authorization path; the scoped [`rc_core::agent_tools::AgentToolPermissions`] check inside the
//! service is the separate permission these passive reads require, and the broker's read-only
//! danger class never confers it.
//!
//! None of these tools contacts a provider, starts an engine, discovers or downloads a model,
//! runs inference, reserves memory or changes configuration.

use super::NativeTool;
use crate::agent_provider_tools::{self, ProviderAgentTool, ProviderToolContext};
use rc_core::mcptools::{Danger, ToolDefinition};
use serde_json::Value;
use std::sync::Arc;

/// One context shared by the six tools of one chat round.
#[derive(Clone)]
pub struct ProviderAgentTools {
    context: Arc<ProviderToolContext>,
}

impl ProviderAgentTools {
    pub fn new(context: ProviderToolContext) -> ProviderAgentTools {
        ProviderAgentTools {
            context: Arc::new(context),
        }
    }

    pub fn context(&self) -> &ProviderToolContext {
        &self.context
    }

    /// The six tools, in the stable order the catalogue offers them.
    pub fn tools(&self) -> Vec<Arc<dyn NativeTool>> {
        self.tools_for(&ProviderAgentTool::ALL)
    }

    /// Only the tools in `allowed`, in the given order. The host offers a provider tool to a
    /// chat only when the owner granted its permission, so an unauthorized tool costs no context
    /// window; the service still checks the permission on every call.
    pub fn tools_for(&self, allowed: &[ProviderAgentTool]) -> Vec<Arc<dyn NativeTool>> {
        allowed
            .iter()
            .map(|tool| {
                Arc::new(ProviderToolAdapter {
                    tool: *tool,
                    context: self.context.clone(),
                }) as Arc<dyn NativeTool>
            })
            .collect()
    }
}

impl std::fmt::Debug for ProviderAgentTools {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ProviderAgentTools")
    }
}

struct ProviderToolAdapter {
    tool: ProviderAgentTool,
    context: Arc<ProviderToolContext>,
}

impl NativeTool for ProviderToolAdapter {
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
        Ok(agent_provider_tools::call_tool(
            &self.context,
            self.tool,
            arguments,
        ))
    }

    fn danger(&self) -> Danger {
        Danger::ReadOnly
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resource_coordination::ResourceSnapshot;
    use rc_core::agent_tools::{AgentToolGrant, AgentToolPermission, AgentToolPermissions};
    use rc_core::config::Settings;
    use std::collections::BTreeMap;

    fn context() -> ProviderToolContext {
        let directory = std::env::temp_dir();
        ProviderToolContext {
            settings: Settings::default(),
            plugin_root: directory.join("plugins"),
            definition_dirs: vec![directory.join("providers")],
            host_version: "0.1.0".into(),
            evidence_path: None,
            credentials: BTreeMap::new(),
            credential_generations: BTreeMap::new(),
            credential_fingerprints: BTreeMap::new(),
            strata_surfaces: BTreeMap::new(),
            resource_snapshot: ResourceSnapshot::without_gpu(1, 1),
            resource_coordinator: None,
            permissions: AgentToolPermissions::default(),
            audit: None,
            agent_id: "test-agent".into(),
            model_id: "test-model".into(),
            proposal_registry: None,
            now: 1_000,
        }
    }

    #[test]
    fn the_registry_offers_six_read_only_tools_with_typed_schemas() {
        let tools = ProviderAgentTools::new(context()).tools();
        assert_eq!(tools.len(), 6);
        let names: Vec<&str> = tools.iter().map(|tool| tool.name()).collect();
        assert_eq!(
            names,
            vec![
                agent_provider_tools::LIST_PROVIDERS_TOOL,
                agent_provider_tools::INSPECT_PROVIDER_TOOL,
                agent_provider_tools::DIAGNOSE_PROVIDER_TOOL,
                agent_provider_tools::INSPECT_SETUP_GUIDE_TOOL,
                agent_provider_tools::INSPECT_RESOURCES_TOOL,
                agent_provider_tools::PROPOSE_PROVIDER_REPAIR_TOOL,
            ]
        );
        for tool in &tools {
            assert_eq!(tool.danger(), Danger::ReadOnly);
            assert!(!tool.description().is_empty());
            let schema: Value = serde_json::from_str(&tool.definition().input_schema).unwrap();
            assert_eq!(schema["type"], "object");
            assert_eq!(schema["additionalProperties"], false);
        }
    }

    #[test]
    fn a_call_without_the_scoped_permission_returns_a_structured_refusal_not_data() {
        let registry = crate::native::NativeTools::new(ProviderAgentTools::new(context()).tools());
        let result = registry
            .tool(agent_provider_tools::LIST_PROVIDERS_TOOL)
            .expect("registered provider tool")
            .call(&serde_json::json!({}))
            .unwrap();
        assert_eq!(result["status"], "denied");
        assert_eq!(result["reason_code"], "permission_required");
        assert!(result["data"].is_null());
        // Granting inventory makes the same call succeed without any contact or change.
        let mut granted = context();
        granted.permissions = AgentToolPermissions::from_grants(vec![
            AgentToolGrant::new("g", "inventory", &[AgentToolPermission::ProviderInventory])
                .any_connection(),
        ]);
        let registry = crate::native::NativeTools::new(ProviderAgentTools::new(granted).tools());
        let result = registry
            .tool(agent_provider_tools::LIST_PROVIDERS_TOOL)
            .expect("registered provider tool")
            .call(&serde_json::json!({}))
            .unwrap();
        assert_eq!(result["status"], "ok");
        assert_eq!(result["data"]["connections"].as_array().unwrap().len(), 0);
    }
}
