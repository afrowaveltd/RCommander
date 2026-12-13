//! Reviewed manual options and brokered availability checks for optional Craft applications.

use super::{ClientConnector, Model, OfferedTool, ToolBroker, ToolCallRequest, ToolOutcome};
use crate::model::{CommandOutcome, dialogs::McpSessionEnd};
use rc_core::capabilities::acquisition::{CraftApp, craft_app};
use rc_core::mcptools::craft::{GatewayTool, app_id};
use rc_llm::StreamControl;
use serde_json::{Value, json};
use std::sync::mpsc::{self, Receiver, TryRecvError};

const LIST: &str = "craft_list_apps";
const FIND: &str = "craft_find_tools";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CraftOffer {
    pub server: String,
    pub app: CraftApp,
    pub(super) configuration: String,
}

/// Recognize gateway lookup failures tied to the exact app the owner approved.
pub(super) fn missing_app(
    called: &OfferedTool,
    arguments: &Value,
    error: &str,
) -> Option<CraftOffer> {
    if called.reaches_network
        || !matches!(
            GatewayTool::from_name(&called.tool),
            Some(GatewayTool::Find | GatewayTool::Describe)
        )
    {
        return None;
    }
    let app = craft_app(&app_id(arguments).ok()?)?;
    let reported = error.strip_prefix(&format!("“{}” reported an error: ", called.label()))?;
    let unregistered = reported
        .strip_prefix(&format!("no app `{}`", app.id))
        .is_some_and(|rest| rest.is_empty() || rest.starts_with("; available: "));
    let executable_missing = reported.starts_with(&format!("could not start {} (", app.name))
        && (reported.ends_with("(os error 2)") || reported.ends_with("(os error 3)"));
    (unregistered || executable_missing).then_some(CraftOffer {
        server: called.server.clone(),
        configuration: called.configuration.clone()?,
        app,
    })
}

#[derive(Default)]
pub(in crate::model) struct CraftAcquisition {
    active: Vec<CraftOffer>,
    declined: Vec<CraftOffer>,
    check: Option<AvailabilityCheck>,
}

struct AvailabilityCheck {
    offer: CraftOffer,
    control: StreamControl,
    reply: Receiver<Result<(), ()>>,
}

impl Model {
    pub fn craft_offer(&self) -> Option<&CraftOffer> {
        self.craft_acquisition.active.first()
    }

    pub(crate) fn offer_craft_app(&mut self, offer: CraftOffer) {
        let state = &mut self.craft_acquisition;
        if state.active.len() < 8
            && !state.active.contains(&offer)
            && !state.declined.contains(&offer)
        {
            state.active.push(offer);
        }
    }

    pub fn decline_craft_offer(&mut self, offer: &CraftOffer) {
        let state = &mut self.craft_acquisition;
        if state.active.contains(offer) {
            state.active.retain(|entry| entry != offer);
            state.declined.push(offer.clone());
        }
        if state
            .check
            .as_ref()
            .is_some_and(|check| &check.offer == offer)
        {
            self.cancel_craft_check();
        }
    }

    pub fn craft_check_running(&self) -> bool {
        self.craft_acquisition.check.is_some()
    }

    pub(in crate::model) fn cancel_craft_check(&mut self) {
        if let Some(check) = self.craft_acquisition.check.take() {
            check.control.cancel();
            self.end_mcp_sessions(Some(&check.offer.server));
        }
    }

    pub fn request_craft_check(&mut self, offer: &CraftOffer) -> CommandOutcome {
        if self.craft_check_running() || !self.craft_acquisition.active.contains(offer) {
            return CommandOutcome::None;
        }
        self.request_mcp_session_end(McpSessionEnd::RefreshCraft(offer.clone()))
    }

    pub(super) fn start_craft_check(&mut self, offer: CraftOffer) -> CommandOutcome {
        if !self.craft_acquisition.active.contains(&offer) {
            return CommandOutcome::None;
        }
        let connector = ClientConnector::from_settings(&self.settings);
        let configured = connector.configuration(&offer.server).is_ok_and(|config| {
            matches!(config.transport, rc_agent::Transport::Stdio { .. })
                && config.fingerprint() == offer.configuration
        });
        let tools = self.mcp_offered_tools();
        let available_tool = |name| {
            tools
                .iter()
                .find(|tool| {
                    tool.server == offer.server
                        && tool.tool == name
                        && tool.configuration.as_deref() == Some(&offer.configuration)
                })
                .cloned()
        };
        let (Some(list), Some(find)) = (available_tool(LIST), available_tool(FIND)) else {
            return self.craft_check_refused(&offer);
        };
        if !configured {
            return self.craft_check_refused(&offer);
        }
        self.cancel_chat_job();
        self.end_mcp_sessions(Some(&offer.server));
        let round = self.tool_round();
        let (send, reply) = mpsc::channel();
        let control = StreamControl::default();
        let worker_control = control.clone();
        let app = offer.app.id;
        let spawn = std::thread::Builder::new()
            .name("craft-availability".into())
            .spawn(move || {
                let broker = ToolBroker::new(round.transport.clone());
                let mut audit = round.audit.clone();
                let mut call = |tool: &OfferedTool, arguments| {
                    let mut request = ToolCallRequest::new(
                        format!(
                            "craft-check-{}",
                            super::NEXT_TOOL_CALL
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                        ),
                        &tool.server,
                        &tool.tool,
                        arguments,
                    );
                    request.model = "owner Craft availability check".into();
                    request.trust = tool.trust;
                    request.danger = tool.danger;
                    request.approved_once = true;
                    round.admit(&worker_control).map_err(|_| ())?;
                    match broker.call_controlled(
                        &round.policy,
                        &mut audit,
                        &request,
                        &worker_control,
                        || chrono::Utc::now().timestamp(),
                        || round.admit(&worker_control),
                    ) {
                        ToolOutcome::Ran { result, .. } => Ok(result),
                        _ => Err(()),
                    }
                };
                let _ = send.send(check_access(app, &list, &find, &mut call));
            });
        if spawn.is_err() {
            return self.craft_check_refused(&offer);
        }
        self.craft_acquisition.check = Some(AvailabilityCheck {
            offer,
            control,
            reply,
        });
        CommandOutcome::Ok
    }

    pub fn poll_craft_check(&mut self) {
        let Some(check) = self.craft_acquisition.check.as_ref() else {
            return;
        };
        let result = match check.reply.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Disconnected) => Err(()),
            Err(TryRecvError::Empty) => return,
        };
        let offer = check.offer.clone();
        self.craft_acquisition.check = None;
        self.drain_chat_audit();
        if result.is_ok()
            && ClientConnector::from_settings(&self.settings)
                .configuration(&offer.server)
                .is_ok_and(|config| config.fingerprint() == offer.configuration)
        {
            self.craft_acquisition
                .active
                .retain(|entry| entry != &offer);
            let message = self.tf("mcp.craft.available", &[("app", offer.app.name)]);
            self.chat_note(message.clone());
            self.report(message);
        } else {
            self.end_mcp_sessions(Some(&offer.server));
            self.craft_check_refused(&offer);
        }
    }

    fn craft_check_refused(&mut self, offer: &CraftOffer) -> CommandOutcome {
        let message = self.tf("mcp.craft.check_failed", &[("app", offer.app.name)]);
        self.report_error(&message);
        CommandOutcome::Failed(message)
    }
}

fn listed_app<'a>(list: &'a Value, app: &str) -> Option<&'a Value> {
    let mut entries = list
        .get("apps")?
        .as_array()?
        .iter()
        .filter(|entry| entry.get("app").and_then(Value::as_str) == Some(app));
    let found = entries.next()?;
    entries.next().is_none().then_some(found)
}

fn check_access(
    app: &str,
    list: &OfferedTool,
    find: &OfferedTool,
    call: &mut impl FnMut(&OfferedTool, Value) -> Result<Value, ()>,
) -> Result<(), ()> {
    listed_app(&call(list, json!({}))?, app).ok_or(())?;
    let hits = call(find, json!({"app":app, "query":"", "limit":1}))?;
    if !hits
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|tools| {
            tools.iter().any(|tool| {
                tool["app"] == app && tool["tool"].as_str().is_some_and(|name| !name.is_empty())
            })
        })
    {
        return Err(());
    }
    let list = call(list, json!({}))?;
    let found = listed_app(&list, app).ok_or(())?;
    if found["started"] == true && found["tools"].as_u64().is_some_and(|count| count > 0) {
        Ok(())
    } else {
        Err(())
    }
}
