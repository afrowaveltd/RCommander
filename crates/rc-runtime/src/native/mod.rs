//! Native tools that ship with the application, and the transport that carries them.
//!
//! Every tool the model may call still goes through the one broker: a native tool is not a
//! second authorization path, it is a different [`ToolTransport`] behind the same
//! [`rc_core::policy`] check, the same approval question, the same cancellation and the same
//! audit trail. What it replaces is the *transport*, not the broker.
//!
//! Two pieces:
//!
//! * [`NativeTools`] is a transport over an in-process registry. It answers only for
//!   [`BUILTIN_SERVER`], so a model cannot reach a native tool by naming an MCP server.
//! * [`Multiplexed`] is the composition the application uses: one route per server family and a
//!   fallback for everything else, so native and MCP tools coexist in a single offered catalogue
//!   and a single broker call.
//!
//! A native tool declares its own typed schema and description, and the registry is the only
//! place that decides what a model is offered.

mod developer;
mod discovery;
mod provider_tools;
mod system_info;
mod wait_tools;
mod workspace;

pub use developer::{
    CREATE_DIR_TOOL as PROJECT_CREATE_DIR_TOOL, CREATE_TOOL as PROJECT_CREATE_TOOL, DeveloperTools,
    FIND_TOOL as PROJECT_FIND_TOOL, LIST_TOOL as PROJECT_LIST_TOOL,
    PATCH_TOOL as PROJECT_PATCH_TOOL, READ_TOOL as PROJECT_READ_TOOL, RUN_TOOL as PROJECT_RUN_TOOL,
    SEARCH_TOOL as PROJECT_SEARCH_TOOL,
};
pub use discovery::{DESCRIBE_TOOL, DescribeCapability, SEARCH_TOOL, SearchCapabilities};
pub use provider_tools::ProviderAgentTools;
pub use system_info::{SYSTEM_INFO_TOOL, Section, SystemInfoTool};
pub use wait_tools::WaitAgentTools;
pub use workspace::{REQUEST_WORKSPACE_TOOL, WorkspaceRequestContext, WorkspaceRequestTool};

pub use crate::agent_provider_tools::{
    DIAGNOSE_PROVIDER_TOOL, INSPECT_PROVIDER_TOOL, INSPECT_RESOURCES_TOOL,
    INSPECT_SETUP_GUIDE_TOOL, LIST_PROVIDERS_TOOL, PROPOSE_PROVIDER_REPAIR_TOOL,
};

pub use crate::broker::ToolTransport;
use crate::broker::{DeclaredEffect, PreparedToolCall, ToolCallRequest};
use rc_core::mcptools::{Danger, ToolDefinition};
use rc_core::policy::Denial;
use serde_json::Value;
use std::sync::Arc;

/// The server family the application's own tools answer for.
///
/// The same name as the explicit original reader, because it is the same idea: capabilities that
/// belong to the application rather than to a configured MCP server.
pub const BUILTIN_SERVER: &str = "rcommander_builtin";

/// One capability the application implements itself.
///
/// `definition` is what the model is shown and `call` is what runs after the broker allowed it, so
/// a tool cannot describe itself one way and behave another.
pub trait NativeTool: Send + Sync {
    /// The tool name inside [`BUILTIN_SERVER`].
    fn name(&self) -> &'static str;
    /// The description offered to the model. Read before the tool is ever called.
    fn description(&self) -> &'static str;
    /// The typed argument schema, as a JSON Schema object.
    fn definition(&self) -> ToolDefinition;
    /// Run one allowed call. The arguments are exactly what the model produced.
    fn call(&self, arguments: &Value) -> Result<Value, String>;

    /// What the catalogue should assume this tool may do.
    ///
    /// Read-only by default, because that is what every tool that shipped before this question
    /// existed actually does. A tool that changes something says so here, and the broker then
    /// treats its calls accordingly.
    fn danger(&self) -> Danger {
        Danger::ReadOnly
    }

    /// The effect one exact call declares, when this tool can name its resource precisely.
    ///
    /// A tool that edits one named file can say "write this path", so the policy checks the grant
    /// that covers that path rather than treating the call as an unnamed execution. A tool that
    /// cannot say stays silent, and the broker keeps its conservative mapping.
    fn declared_effect(&self, _arguments: &Value) -> Option<crate::broker::DeclaredEffect> {
        None
    }
}

/// The tools the application ships, in the order a model is offered them.
///
/// Each one reads the real host. A caller that needs a described host — a test — constructs the
/// tool itself instead of using this list.
pub fn builtin_tools() -> Vec<Arc<dyn NativeTool>> {
    vec![Arc::new(SystemInfoTool::system())]
}

/// An in-process registry behind the ordinary transport contract.
#[derive(Clone)]
pub struct NativeTools {
    tools: Vec<Arc<dyn NativeTool>>,
}

impl NativeTools {
    pub fn new(tools: Vec<Arc<dyn NativeTool>>) -> Self {
        NativeTools { tools }
    }

    /// The registry the application ships.
    pub fn builtin() -> Self {
        NativeTools::new(builtin_tools())
    }

    /// The registry the application ships, with the catalogue it can search.
    ///
    /// The two discovery tools are added last, after everything they describe, so the catalogue
    /// they search is the rest of the application's own tools.
    pub fn with_discovery(index: Arc<rc_core::capabilities::CapabilityIndex>) -> Self {
        NativeTools::with_discovery_and(index, Vec::new())
    }

    /// The same registry with turn-specific tools before the discovery pair.
    ///
    /// A workspace request belongs to the chat turn, not to the project grant, so it is added here
    /// rather than to the globally shipped list. It is still a [`NativeTool`] behind the same
    /// broker and audit path as every other built-in.
    pub fn with_discovery_and(
        index: Arc<rc_core::capabilities::CapabilityIndex>,
        extra: Vec<Arc<dyn NativeTool>>,
    ) -> Self {
        let mut tools = builtin_tools();
        tools.extend(extra);
        tools.push(Arc::new(SearchCapabilities::new(index.clone())));
        tools.push(Arc::new(DescribeCapability::new(index)));
        NativeTools::new(tools)
    }

    /// The same registry with more tools appended.
    ///
    /// Used to add a family that only exists for some turns — the developer tools of an approved
    /// project, for instance — without a second registry or a second transport.
    pub fn with_tools(mut self, tools: Vec<Arc<dyn NativeTool>>) -> Self {
        self.tools.extend(tools);
        self
    }

    /// The tool with this name, if this registry has it.
    pub fn tool(&self, name: &str) -> Option<&Arc<dyn NativeTool>> {
        self.tools.iter().find(|tool| tool.name() == name)
    }

    /// Every tool, in offered order.
    pub fn tools(&self) -> &[Arc<dyn NativeTool>] {
        &self.tools
    }
}

impl std::fmt::Debug for NativeTools {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeTools")
            .field(
                "tools",
                &self
                    .tools
                    .iter()
                    .map(|tool| tool.name())
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl ToolTransport for NativeTools {
    fn declared_effect(
        &self,
        server: &str,
        tool: &str,
        arguments: &Value,
    ) -> Option<DeclaredEffect> {
        if server != BUILTIN_SERVER {
            return None;
        }
        self.tool(tool)?.declared_effect(arguments)
    }

    fn call(&self, server: &str, tool: &str, arguments: &Value) -> Result<Value, String> {
        if server != BUILTIN_SERVER {
            return Err(format!(
                "“{server}/{tool}” is not a built-in tool of this application."
            ));
        }
        let Some(native) = self.tool(tool) else {
            return Err(format!("“{server}/{tool}” is not a built-in tool."));
        };
        native.call(arguments)
    }
}

/// One route of a [`Multiplexed`] transport.
struct Route {
    server: String,
    transport: Arc<dyn ToolTransport>,
}

/// One transport that carries tool calls for several server families.
///
/// The broker still decides whether a call may happen; this only decides *who* carries it once it
/// may. A server with no route goes to the fallback, and an unknown server therefore fails in the
/// transport — after the policy decision — rather than silently reaching the wrong backend.
pub struct Multiplexed {
    routes: Vec<Route>,
    fallback: Arc<dyn ToolTransport>,
}

impl Multiplexed {
    /// A multiplexer that sends every unclaimed server to `fallback`.
    pub fn new(fallback: Arc<dyn ToolTransport>) -> Self {
        Multiplexed {
            routes: Vec::new(),
            fallback,
        }
    }

    /// Claim one server family for a dedicated transport.
    pub fn route(mut self, server: impl Into<String>, transport: Arc<dyn ToolTransport>) -> Self {
        let server = server.into();
        self.routes.retain(|route| route.server != server);
        self.routes.push(Route { server, transport });
        self
    }

    /// The transport that answers for a server name.
    fn transport_for(&self, server: &str) -> &Arc<dyn ToolTransport> {
        self.routes
            .iter()
            .find(|route| route.server == server)
            .map_or(&self.fallback, |route| &route.transport)
    }
}

impl std::fmt::Debug for Multiplexed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Multiplexed")
            .field(
                "routes",
                &self
                    .routes
                    .iter()
                    .map(|route| route.server.as_str())
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl ToolTransport for Multiplexed {
    fn declared_effect(
        &self,
        server: &str,
        tool: &str,
        arguments: &Value,
    ) -> Option<DeclaredEffect> {
        // Ask the route first and the fallback second: a route may answer for a family without
        // being the transport that ends up running the call.
        let routed = self.transport_for(server);
        if let Some(effect) = routed.declared_effect(server, tool, arguments) {
            return Some(effect);
        }
        if std::ptr::eq(
            std::sync::Arc::as_ptr(routed),
            std::sync::Arc::as_ptr(&self.fallback),
        ) {
            return None;
        }
        self.fallback.declared_effect(server, tool, arguments)
    }

    fn call(&self, server: &str, tool: &str, arguments: &Value) -> Result<Value, String> {
        self.transport_for(server).call(server, tool, arguments)
    }

    fn prepare<'a>(&'a self, request: &'a ToolCallRequest) -> Result<PreparedToolCall<'a>, Denial> {
        self.transport_for(&request.server).prepare(request)
    }

    fn prepare_controlled<'a>(
        &'a self,
        request: &'a ToolCallRequest,
        control: &rc_network::http::StreamControl,
    ) -> Result<PreparedToolCall<'a>, Denial> {
        self.transport_for(&request.server)
            .prepare_controlled(request, control)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;

    /// A transport that records what it was asked and answers with a marker.
    #[derive(Default)]
    struct Recorder {
        calls: Mutex<Vec<String>>,
        marker: &'static str,
    }

    impl Recorder {
        fn new(marker: &'static str) -> Arc<Recorder> {
            Arc::new(Recorder {
                calls: Mutex::new(Vec::new()),
                marker,
            })
        }
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl ToolTransport for Recorder {
        fn call(&self, server: &str, tool: &str, _arguments: &Value) -> Result<Value, String> {
            self.calls.lock().unwrap().push(format!("{server}/{tool}"));
            Ok(json!({ "by": self.marker }))
        }
    }

    /// A native tool with a fixed answer, so the registry can be tested without a host.
    struct Echo;

    impl NativeTool for Echo {
        fn name(&self) -> &'static str {
            "echo"
        }
        fn description(&self) -> &'static str {
            "Echo the offered arguments."
        }
        fn definition(&self) -> ToolDefinition {
            ToolDefinition {
                input_schema: json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                })
                .to_string(),
                fingerprint: "builtin-echo-v1".into(),
            }
        }
        fn call(&self, _arguments: &Value) -> Result<Value, String> {
            Ok(json!({ "echo": true }))
        }
    }

    /// The registry answers only for the built-in family, and an unknown name fails without
    /// reaching a tool.
    #[test]
    fn the_registry_answers_only_for_its_own_server_family() {
        let tools = NativeTools::new(vec![Arc::new(Echo)]);
        assert!(tools.tool("echo").is_some());
        assert!(tools.tool("get_system_info").is_none());
        assert_eq!(
            tools
                .call(BUILTIN_SERVER, "echo", &json!({}))
                .expect("the builtin answers"),
            json!({ "echo": true })
        );
        // A model must not reach a built-in by naming an MCP server.
        assert!(
            tools
                .call("some-mcp-server", "echo", &json!({}))
                .is_err_and(|error| error.contains("not a built-in tool of this application"))
        );
        assert!(
            tools
                .call(BUILTIN_SERVER, "not-a-tool", &json!({}))
                .is_err_and(|error| error.contains("not a built-in tool"))
        );
    }

    /// The multiplexer routes each server family to its own transport and leaves the rest to the
    /// fallback, so native and MCP tools share one broker call.
    #[test]
    fn the_multiplexer_routes_each_family_to_its_own_transport() {
        let native = Recorder::new("native");
        let mcp = Recorder::new("mcp");
        let transport = Multiplexed::new(mcp.clone()).route(BUILTIN_SERVER, native.clone());
        assert_eq!(
            transport
                .call(BUILTIN_SERVER, "get_system_info", &json!({}))
                .unwrap()["by"],
            "native"
        );
        assert_eq!(
            transport.call("notes", "read_note", &json!({})).unwrap()["by"],
            "mcp"
        );
        assert_eq!(native.calls(), vec!["rcommander_builtin/get_system_info"]);
        assert_eq!(mcp.calls(), vec!["notes/read_note"]);
        // Re-routing the same server replaces the earlier transport rather than shadowing it.
        let replacement = Recorder::new("replacement");
        let transport = transport.route(BUILTIN_SERVER, replacement.clone());
        assert_eq!(
            transport
                .call(BUILTIN_SERVER, "get_system_info", &json!({}))
                .unwrap()["by"],
            "replacement"
        );
        assert_eq!(
            native.calls().len(),
            1,
            "the replaced route is not used again"
        );
        assert!(format!("{transport:?}").contains("rcommander_builtin"));
    }

    /// Preparation has to follow the same route, or an MCP connection would be prepared for a
    /// built-in tool and the brokered call would be made against the wrong backend.
    #[test]
    fn preparation_follows_the_route_as_well_as_invocation() {
        struct Preparing {
            seen: Mutex<Vec<String>>,
        }
        impl ToolTransport for Preparing {
            fn call(&self, server: &str, tool: &str, _arguments: &Value) -> Result<Value, String> {
                Ok(json!({ "called": format!("{server}/{tool}") }))
            }
            fn prepare<'a>(
                &'a self,
                request: &'a ToolCallRequest,
            ) -> Result<PreparedToolCall<'a>, Denial> {
                self.seen
                    .lock()
                    .unwrap()
                    .push(format!("prepared {}/{}", request.server, request.tool));
                Ok(Box::new(|| Ok(json!({ "prepared": true }))))
            }
        }
        let native = Arc::new(Preparing {
            seen: Mutex::new(Vec::new()),
        });
        let mcp = Arc::new(Preparing {
            seen: Mutex::new(Vec::new()),
        });
        let transport = Multiplexed::new(mcp.clone()).route(BUILTIN_SERVER, native.clone());
        let request = ToolCallRequest::new("r1", BUILTIN_SERVER, "get_system_info", json!({}));
        let prepared = transport.prepare(&request).unwrap();
        assert_eq!(prepared().unwrap(), json!({ "prepared": true }));
        assert_eq!(
            native.seen.lock().unwrap().as_slice(),
            ["prepared rcommander_builtin/get_system_info"]
        );
        assert!(mcp.seen.lock().unwrap().is_empty());
        let other = ToolCallRequest::new("r2", "notes", "read_note", json!({}));
        transport.prepare(&other).expect("prepared")().expect("the prepared call runs");
        assert_eq!(
            mcp.seen.lock().unwrap().as_slice(),
            ["prepared notes/read_note"]
        );
        assert_eq!(native.seen.lock().unwrap().len(), 1);
    }

    /// The shipped registry offers exactly the tools this unit adds, each with a usable schema.
    #[test]
    fn the_shipped_registry_offers_the_documented_tools() {
        let tools = NativeTools::builtin();
        let names: Vec<&str> = tools.tools().iter().map(|tool| tool.name()).collect();
        assert_eq!(names, vec![SYSTEM_INFO_TOOL]);
        for tool in tools.tools() {
            assert!(
                !tool.description().is_empty(),
                "{} needs a description",
                tool.name()
            );
            let definition = tool.definition();
            let schema: Value = serde_json::from_str(&definition.input_schema)
                .expect("a native tool ships a JSON schema");
            assert_eq!(schema["type"], "object");
            assert!(schema.get("properties").is_some());
            assert!(!definition.fingerprint.is_empty());
        }
    }
}

#[cfg(test)]
mod declared_effect_tests {
    use super::*;
    use serde_json::json;

    /// A shared transport must forward every method, including the ones added later.
    #[test]
    fn a_shared_transport_forwards_a_declared_effect() {
        let scope = std::sync::Arc::new(
            rc_core::developer::ProjectScope::new("t", [std::env::temp_dir()]).unwrap(),
        );
        let file = std::env::temp_dir().join("probe-declared-effect.txt");
        std::fs::write(&file, "x").unwrap();
        let native = NativeTools::new(
            DeveloperTools::new(
                scope,
                std::env::temp_dir().join("backups"),
                rc_core::policy::DenySet::default(),
            )
            .tools(),
        );
        let direct: Arc<dyn ToolTransport> = Arc::new(native);
        let shared: Arc<dyn ToolTransport> = Arc::new(direct);
        let effect = shared
            .declared_effect(
                BUILTIN_SERVER,
                crate::native::developer::PATCH_TOOL,
                &json!({ "path": file.file_name().unwrap().to_string_lossy() }),
            )
            .expect("the shared transport still declares the write");
        assert_eq!(effect.operation, rc_core::policy::Operation::Write);
    }

    #[test]
    fn a_multiplexer_forwards_a_declared_effect_to_its_route() {
        let scope = std::sync::Arc::new(
            rc_core::developer::ProjectScope::new("t", [std::env::temp_dir()]).unwrap(),
        );
        let file = std::env::temp_dir().join("probe-declared-effect.txt");
        std::fs::write(&file, "x").unwrap();
        let native = NativeTools::new(
            DeveloperTools::new(
                scope,
                std::env::temp_dir().join("backups"),
                rc_core::policy::DenySet::default(),
            )
            .tools(),
        );
        let fallback = NativeTools::new(Vec::new());
        let multiplexed =
            Multiplexed::new(Arc::new(fallback)).route(BUILTIN_SERVER, Arc::new(native));
        let transport: Arc<dyn ToolTransport> = Arc::new(multiplexed);
        let effect = transport
            .declared_effect(
                BUILTIN_SERVER,
                crate::native::developer::PATCH_TOOL,
                &json!({ "path": file.file_name().unwrap().to_string_lossy() }),
            )
            .expect("the routed tool declares its write");
        assert_eq!(effect.operation, rc_core::policy::Operation::Write);
    }
}
