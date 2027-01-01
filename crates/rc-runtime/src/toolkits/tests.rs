//! KIT.1 toolkit tests: deterministic discovery, ownership, recommendations, context economy,
//! durability, isolation and the mandatory two-agent acceptance scenario.

use super::*;
use crate::durable_tasks::{SqliteTaskStore, TaskStore};
use crate::external_sessions::{
    ExternalClientClaim, ExternalOperation, ExternalSessionCredentials, ExternalSessionRequest,
    ExternalSessionService, ExternalTaskType, SubmitExternalTaskRequest,
};
use crate::session_store::SESSION_DATABASE_FILE;
use rc_core::agent_tools::AgentToolPermission;
use rc_core::capabilities::{CapabilityRecord, Locality, Readiness};
use rc_core::developer::ProjectScope;
use rc_core::mcptools::Danger;
use rc_core::mcptools::ToolTrust;
use rc_core::policy::DenySet;
use serde_json::Value;
use std::collections::BTreeSet;
use std::sync::{Arc, Barrier};
use tempfile::TempDir;

struct Fixture {
    dir: TempDir,
    profile_id: String,
    store: SqliteTaskStore,
    project_dir: std::path::PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let profile_id = format!("kit1-profile-{:?}", std::time::SystemTime::now());
        let profile = dir.path().join("profile");
        std::fs::create_dir_all(&profile).unwrap();
        let store =
            SqliteTaskStore::open_for_profile(profile.join(SESSION_DATABASE_FILE), &profile_id)
                .unwrap();
        let project_dir = dir.path().join("project");
        std::fs::create_dir_all(project_dir.join("src")).unwrap();
        std::fs::write(
            project_dir.join("Cargo.toml"),
            "[package]\nname = \"kit1-fixture\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        std::fs::write(project_dir.join("src/main.rs"), "fn main() {}\n").unwrap();
        Fixture {
            dir,
            profile_id,
            store,
            project_dir,
        }
    }

    fn catalogue(&self) -> ToolkitCatalogue {
        self.catalogue_with(true, None, None)
    }

    fn catalogue_with(
        &self,
        include_translation: bool,
        remove_suffix: Option<&str>,
        bump_revision_suffix: Option<&str>,
    ) -> ToolkitCatalogue {
        let mut entries = ToolkitCatalogue::runtime_default().entries().to_vec();
        let scope = Arc::new(ProjectScope::new("kit1-fixture", [&self.project_dir]).unwrap());
        let developer = crate::native::DeveloperTools::new(
            scope,
            self.dir.path().join("backups"),
            DenySet::resolved(Vec::<std::path::PathBuf>::new()),
        );
        for tool in developer.tools() {
            let definition = tool.definition();
            let name = tool.name();
            let summary = tool.description().to_string();
            let record = CapabilityRecord {
                server: crate::native::BUILTIN_SERVER.to_string(),
                tool: name.to_string(),
                summary,
                keywords: rc_core::capabilities::search_words(name, tool.description()),
                categories: rc_core::capabilities::infer_categories(&[name, tool.description()]),
                danger: tool.danger(),
                trust: ToolTrust::Allow,
                locality: Locality::Local,
                readiness: Readiness::Ready,
                readiness_reason: String::new(),
                revision: definition.fingerprint,
                configuration: None,
                schema: Some(definition.input_schema),
            };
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
        if include_translation {
            let schema = r#"{"type":"object","properties":{"text":{"type":"string"},"target_language":{"type":"string"}},"required":["text","target_language"],"additionalProperties":false}"#;
            entries.push(
                ToolkitEntry::from_record(
                    CapabilityRecord {
                        server: "local_plugin".to_string(),
                        tool: "translate_document".to_string(),
                        summary: "Translate a document into a target language with the configured local translation plugin.".to_string(),
                        keywords: vec!["translate".into(), "translation".into(), "document".into()],
                        categories: vec!["translation".into(), "document".into()],
                        danger: Danger::ReadOnly,
                        trust: ToolTrust::Ask,
                        locality: Locality::Local,
                        readiness: Readiness::Ready,
                        readiness_reason: String::new(),
                        revision: rc_core::transaction::hash_bytes(format!("translate_document|{schema}").as_bytes()),
                        configuration: None,
                        schema: Some(schema.to_string()),
                    },
                    ToolkitSource::PluginMcp,
                )
                .with_families(&[FAMILY_TRANSLATION, FAMILY_DOCUMENT]),
            );
        }
        if let Some(suffix) = remove_suffix {
            entries.retain(|entry| !entry.record.tool.ends_with(suffix));
        }
        if let Some(suffix) = bump_revision_suffix
            && let Some(entry) = entries
                .iter_mut()
                .find(|entry| entry.record.tool.ends_with(suffix))
        {
            entry.record.revision = format!("{}-changed", entry.record.revision);
            entry.record.summary = format!("{} (definition changed)", entry.record.summary);
        }
        ToolkitCatalogue::new(entries)
    }

    fn service(&self, catalogue: &ToolkitCatalogue) -> ToolkitService {
        ToolkitService::new(self.store.clone(), catalogue.clone())
    }

    fn context(&self, principal: &str, activity: &str) -> ToolkitContext {
        ToolkitContext::new(
            ToolkitScope::new(self.profile_id.clone(), principal)
                .with_workspace(Some("workspace-a".into())),
            activity,
        )
    }

    fn external_service(&self, catalogue: &ToolkitCatalogue) -> ExternalSessionService {
        ExternalSessionService::new(
            self.store.clone(),
            self.dir.path().join("task-evidence"),
            self.profile_id.clone(),
        )
        .with_observer(true)
        .with_toolkit_catalogue(catalogue.clone())
    }
}

fn request(operation: ToolkitTaskOperation) -> ToolkitTaskRequest {
    ToolkitTaskRequest {
        operation: Some(operation),
        ..ToolkitTaskRequest::default()
    }
}

fn approve_session(
    service: &ExternalSessionService,
    client_id: &str,
    agent: &str,
    permissions: &[AgentToolPermission],
    at: i64,
) -> ExternalSessionCredentials {
    let response = service
        .request_session(
            ExternalSessionRequest {
                client: ExternalClientClaim {
                    client_id: client_id.to_string(),
                    client_instance_id: format!("{client_id}-instance"),
                    display_name: format!("KIT.1 client {client_id}"),
                    transport: "stdio_mcp".into(),
                    logical_agent_id: agent.to_string(),
                    serving_provider_id: Some("fixture-provider".into()),
                    serving_model_id: Some("fixture-model".into()),
                },
                requested_permissions: permissions.to_vec(),
                requested_task_types: vec![ExternalTaskType::Toolkit],
                requested_duration_seconds: Some(3600),
                project_ref: None,
                workspace_ref: None,
                requested_task_ids: Vec::new(),
                note: Some("kit1 fixture".into()),
            },
            at,
        )
        .unwrap();
    let credentials = ExternalSessionCredentials {
        session_id: response["session_id"].as_str().unwrap().to_string(),
        client_id: client_id.to_string(),
        client_instance_id: format!("{client_id}-instance"),
        client_secret: response["client_secret"].as_str().unwrap().to_string(),
    };
    service
        .approve_session(&credentials.session_id, "owner", None, at)
        .unwrap();
    credentials
}

fn submit_toolkit(
    service: &ExternalSessionService,
    credentials: &ExternalSessionCredentials,
    key: &str,
    toolkit: ToolkitTaskRequest,
    at: i64,
) -> Result<Value, crate::external_sessions::ExternalSessionError> {
    service.submit_task(
        credentials,
        SubmitExternalTaskRequest {
            idempotency_key: key.to_string(),
            correlation_id: None,
            task_type: ExternalTaskType::Toolkit,
            title: format!(
                "Toolkit {}",
                toolkit.operation.map(|op| op.code()).unwrap_or("request")
            ),
            text: None,
            project_ref: None,
            workspace_ref: None,
            toolkit: Some(toolkit),
            capability: None,
        },
        at,
    )
}

fn result_from_evidence(
    service: &ExternalSessionService,
    credentials: &ExternalSessionCredentials,
    task_id: &str,
    at: i64,
) -> Value {
    let result = service.inspect_result(credentials, task_id, at).unwrap();
    let evidence_ids = result["result"]["evidence_refs"]
        .as_array()
        .unwrap()
        .clone();
    let evidence_id = evidence_ids[0].as_str().unwrap();
    let mut text = String::new();
    let mut offset = 0usize;
    for _ in 0..64 {
        let evidence = service
            .retrieve_evidence(credentials, evidence_id, offset, Some(4_096), at)
            .unwrap();
        let excerpt = evidence["evidence"]["excerpt"].as_str().unwrap_or_default();
        text.push_str(excerpt);
        let further = evidence["evidence"]["further_content_available"]
            .as_bool()
            .unwrap_or(false);
        if !further {
            break;
        }
        offset = evidence["evidence"]["next_offset"]
            .as_u64()
            .map(|value| value as usize)
            .unwrap_or(text.len());
    }
    serde_json::from_str(&text).unwrap_or_else(|_| panic!("toolkit evidence was not JSON: {text}"))
}

fn external_context(
    fixture: &Fixture,
    credentials: &ExternalSessionCredentials,
    agent: &str,
    activity: Option<&str>,
) -> ToolkitContext {
    let granted: BTreeSet<AgentToolPermission> = [
        AgentToolPermission::ExternalTaskSubmit,
        AgentToolPermission::ExternalTaskInspect,
        AgentToolPermission::ExternalEvidenceRetrieve,
        AgentToolPermission::ContinuationEventInspect,
    ]
    .into_iter()
    .collect();
    let scope = ToolkitScope::new(fixture.profile_id.clone(), agent)
        .with_session(Some(credentials.session_id.clone()));
    let mut context = if let Some(activity) = activity {
        ToolkitContext::new(scope, activity)
    } else {
        ToolkitContext::current(scope)
    };
    context.granted_permissions = Some(granted);
    context
}

#[test]
fn mandatory_acceptance_two_agents_rust_and_translation_toolkits_with_tasks() {
    let fixture = Fixture::new();
    let catalogue = fixture.catalogue();
    assert_eq!(catalogue.inventory().external_collaboration_operations, 30);
    assert!(catalogue.inventory().file_manager_mcp_tools >= 15);
    let external = fixture.external_service(&catalogue);
    let at = 1_950_000_000;
    let permissions = [
        AgentToolPermission::ExternalTaskSubmit,
        AgentToolPermission::ExternalTaskInspect,
        AgentToolPermission::ExternalEvidenceRetrieve,
        AgentToolPermission::ContinuationEventInspect,
    ];
    let agent_a = approve_session(&external, "kit1-a", "agent.rust", &permissions, at);
    let agent_b = approve_session(
        &external,
        "kit1-b",
        "agent.translator",
        &permissions,
        at + 1,
    );
    let request_a = ToolkitTaskRequest {
        operation: Some(ToolkitTaskOperation::Prepare),
        request_text: Some(
            "Please prepare filesystem, Git and Rust development tools for this project.".into(),
        ),
        ..ToolkitTaskRequest::default()
    };
    let submitted_a = submit_toolkit(
        &external,
        &agent_a,
        "kit1-a-prepare",
        request_a.clone(),
        at + 2,
    )
    .expect("toolkit request A");
    let task_a = submitted_a["receipt"]["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    let request_b = ToolkitTaskRequest {
        operation: Some(ToolkitTaskOperation::Prepare),
        request_text: Some("Please prepare document and translation tools.".into()),
        ..ToolkitTaskRequest::default()
    };
    let submitted_b = submit_toolkit(
        &external,
        &agent_b,
        "kit1-b-prepare",
        request_b.clone(),
        at + 3,
    )
    .expect("toolkit request B");
    let task_b = submitted_b["receipt"]["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(task_a, task_b);
    let task_store = external.store().clone();
    assert_eq!(
        task_store.load_task(&task_a).unwrap().unwrap().task_type,
        "toolkit"
    );
    assert_eq!(
        task_store.load_task(&task_b).unwrap().unwrap().task_type,
        "toolkit"
    );
    // Completion uses the existing durable event infrastructure; no inference provider is needed.
    let report = external.execute_queued_tasks(10, at + 4).unwrap();
    assert_eq!(report.examined, 2);
    assert_eq!(report.completed, 2);
    assert_eq!(report.failed, 0);
    let result_a = result_from_evidence(&external, &agent_a, &task_a, at + 5);
    let result_b = result_from_evidence(&external, &agent_b, &task_b, at + 6);
    assert_eq!(result_a["ok"], true);
    assert_eq!(result_b["ok"], true);
    assert_eq!(result_a["operation"], "prepare");
    assert_eq!(result_a["inference_used"], false);
    assert_eq!(result_a["executed_tools"], false);
    assert_eq!(result_a["permissions_changed"], false);
    assert_eq!(result_a["files_changed"], false);
    assert_eq!(result_a["network_used"], false);
    assert_eq!(
        result_a["original_text"],
        request_a.request_text.clone().unwrap()
    );
    let tools_a = result_a["toolkit"]["effective_tools"].as_array().unwrap();
    assert!(
        tools_a
            .iter()
            .any(|tool| tool["id"] == "file_manager_mcp__list_directory")
    );
    assert!(
        tools_a
            .iter()
            .any(|tool| tool["id"] == "file_manager_mcp__git_status")
    );
    assert!(tools_a.iter().any(|tool| {
        tool["id"]
            .as_str()
            .unwrap()
            .starts_with("rcommander_builtin__")
            && tool["families"]
                .as_array()
                .unwrap()
                .iter()
                .any(|family| family == "rust_development")
    }));
    let tools_b = result_b["toolkit"]["effective_tools"].as_array().unwrap();
    assert!(
        tools_b
            .iter()
            .any(|tool| tool["id"] == "file_manager_mcp__read_text_file")
    );
    assert!(
        tools_b
            .iter()
            .any(|tool| tool["id"] == "local_plugin__translate_document")
    );
    assert!(
        !tools_b
            .iter()
            .any(|tool| tool["id"] == "file_manager_mcp__git_status")
    );
    assert!(!tools_b.iter().any(|tool| {
        tool["families"]
            .as_array()
            .unwrap()
            .iter()
            .any(|family| family == "rust_development")
    }));
    assert!(!tools_b.is_empty());
    let completed_events = task_store
        .list_continuation_events(&crate::task_events::ContinuationEventQuery {
            recipient: None,
            task_id: Some(task_a.clone()),
            waiting_id: None,
            delivery_state: None,
            include_fenced: true,
            limit: 50,
        })
        .unwrap();
    assert!(completed_events.iter().any(|event| {
        event.category == crate::task_events::ContinuationEventCategory::TaskCompleted
    }));
    // Preparing tools caused no execution, file write or permission change.
    assert_eq!(
        std::fs::read_to_string(fixture.project_dir.join("src/main.rs")).unwrap(),
        "fn main() {}\n"
    );
    // Direct follow-up on the same persisted toolkit states through the authenticated context.
    let ctx_a = external_context(&fixture, &agent_a, "agent.rust", None);
    let ctx_b = external_context(&fixture, &agent_b, "agent.translator", None);
    let service = fixture.service(&catalogue);
    let view_a = service
        .execute(&ctx_a, &request(ToolkitTaskOperation::Inspect), at + 7)
        .unwrap();
    let view_b = service
        .execute(&ctx_b, &request(ToolkitTaskOperation::Inspect), at + 7)
        .unwrap();
    assert!(!view_a.toolkit.as_ref().unwrap().available_tools.is_empty());
    assert!(
        view_a
            .toolkit
            .as_ref()
            .unwrap()
            .available_tools
            .iter()
            .all(|id| !id.starts_with("local_plugin__"))
    );
    assert!(
        view_b
            .toolkit
            .as_ref()
            .unwrap()
            .available_tools
            .iter()
            .all(|id| !id.contains("git_status"))
    );
    // 6. Agent A pins a filesystem tool.
    let mut pin = request(ToolkitTaskOperation::Pin);
    pin.tool_id = Some("file_manager_mcp__list_directory".into());
    let pinned = service.execute(&ctx_a, &pin, at + 8).unwrap();
    assert!(
        pinned
            .toolkit
            .as_ref()
            .unwrap()
            .pinned_tools
            .contains(&"file_manager_mcp__list_directory".to_string())
    );
    // 7-9. Switch temporarily to documentation, request docs tools, return unrelated tools,
    // and keep the pin and Agent A's original Rust membership.
    let mut switch_docs = request(ToolkitTaskOperation::SwitchActivity);
    switch_docs.activity_id = Some("documentation".into());
    switch_docs.activity_revision = Some(1);
    let docs_state = service.execute(&ctx_a, &switch_docs, at + 9).unwrap();
    assert_eq!(
        docs_state.toolkit.as_ref().unwrap().activity_id,
        "documentation"
    );
    assert_eq!(
        docs_state.toolkit.as_ref().unwrap().effective_tools.len(),
        1
    );
    assert_eq!(
        docs_state.toolkit.as_ref().unwrap().effective_tools[0].id,
        "file_manager_mcp__list_directory"
    );
    assert!(docs_state.toolkit.as_ref().unwrap().effective_tools[0].pinned);
    let mut prepare_docs = request(ToolkitTaskOperation::Add);
    prepare_docs.request_text = Some("document tools".into());
    prepare_docs.tools = vec!["document".into()];
    let docs_added = service.execute(&ctx_a, &prepare_docs, at + 10).unwrap();
    assert!(
        docs_added
            .toolkit
            .as_ref()
            .unwrap()
            .available_tools
            .iter()
            .any(|id| id.contains("read_text_file"))
    );
    let mut return_doc = request(ToolkitTaskOperation::Return);
    return_doc.tools = vec!["file_manager_mcp__search_files".into()];
    let returned = service.execute(&ctx_a, &return_doc, at + 11).unwrap();
    assert!(
        returned
            .removed
            .contains(&"file_manager_mcp__search_files".to_string())
    );
    let retained_view = returned.toolkit.as_ref().unwrap();
    assert!(
        retained_view
            .pinned_tools
            .contains(&"file_manager_mcp__list_directory".to_string())
    );
    assert!(
        retained_view
            .available_tools
            .contains(&"file_manager_mcp__list_directory".to_string())
    );
    assert!(
        !retained_view
            .available_tools
            .contains(&"file_manager_mcp__search_files".to_string())
    );
    let mut back_rust = request(ToolkitTaskOperation::SwitchActivity);
    back_rust.activity_id = Some("default".into());
    back_rust.activity_revision = Some(1);
    let rust_again = service.execute(&ctx_a, &back_rust, at + 12).unwrap();
    assert!(
        rust_again
            .toolkit
            .as_ref()
            .unwrap()
            .available_tools
            .iter()
            .any(|id| id.contains("git_status"))
    );
    // 10. Delayed recommendation from an obsolete activity revision is discarded.
    let mut switch_planning = request(ToolkitTaskOperation::SwitchActivity);
    switch_planning.activity_id = Some("planning".into());
    switch_planning.activity_revision = Some(1);
    service.execute(&ctx_a, &switch_planning, at + 13).unwrap();
    let mut recommend = request(ToolkitTaskOperation::Recommend);
    recommend.request_text = Some("document tools".into());
    recommend.max_batch = Some(4);
    let recommendation = service.execute(&ctx_a, &recommend, at + 13).unwrap();
    let rec = recommendation
        .recommendation
        .clone()
        .expect("recommendation batch");
    assert!(
        (3..=4).contains(&rec.tools.len()),
        "expected bounded 3-5 batch, got {}",
        rec.tools.len()
    );
    let mut switch_docs_again = request(ToolkitTaskOperation::SwitchActivity);
    switch_docs_again.activity_id = Some("documentation".into());
    switch_docs_again.activity_revision = Some(2);
    service
        .execute(&ctx_a, &switch_docs_again, at + 14)
        .unwrap();
    let mut bump_planning = request(ToolkitTaskOperation::SwitchActivity);
    bump_planning.activity_id = Some("planning".into());
    bump_planning.activity_revision = Some(2);
    service.execute(&ctx_a, &bump_planning, at + 15).unwrap();
    let mut accept_stale = request(ToolkitTaskOperation::AcceptRecommendation);
    accept_stale.recommendation_id = Some(rec.id.clone());
    accept_stale.tool_id = Some(rec.tools[0].tool_id.clone());
    let before_stale = service
        .execute(&ctx_a, &request(ToolkitTaskOperation::Inspect), at + 16)
        .unwrap();
    let stale = service.execute(&ctx_a, &accept_stale, at + 17).unwrap_err();
    assert_eq!(stale.code(), "toolkit_recommendation_stale");
    let after_stale = service
        .execute(&ctx_a, &request(ToolkitTaskOperation::Inspect), at + 18)
        .unwrap();
    assert_eq!(
        before_stale.toolkit.unwrap().record_revision,
        after_stale.toolkit.unwrap().record_revision
    );
    let mut back_rust_final = request(ToolkitTaskOperation::SwitchActivity);
    back_rust_final.activity_id = Some("default".into());
    back_rust_final.activity_revision = Some(1);
    service.execute(&ctx_a, &back_rust_final, at + 18).unwrap();
    // 11. Agent B's toolkit is unaffected by Agent A changes.
    let view_b_after = service
        .execute(&ctx_b, &request(ToolkitTaskOperation::Inspect), at + 19)
        .unwrap();
    let ids_b = view_b_after.toolkit.unwrap().available_tools;
    assert!(ids_b.iter().any(|id| id.contains("translate_document")));
    assert!(!ids_b.iter().any(|id| id.contains("git_")));
    // 12. Permission revocation takes effect even for pinned/prepared tools.
    let permission_ctx = ToolkitContext::new(
        ToolkitScope::new(fixture.profile_id.clone(), "agent.permission")
            .with_workspace(Some("workspace-a".into())),
        "orders",
    )
    .with_granted_permissions(Some(
        [
            AgentToolPermission::ExternalOrdersObserve,
            AgentToolPermission::ExternalTaskSubmit,
        ]
        .into_iter()
        .collect(),
    ));
    let mut add_order = request(ToolkitTaskOperation::Add);
    add_order.tools = vec!["rc_order".into()];
    let order_view = service
        .execute(&permission_ctx, &add_order, at + 20)
        .unwrap();
    assert!(
        order_view
            .toolkit
            .as_ref()
            .unwrap()
            .available_tools
            .iter()
            .any(|id| id == "external_collaboration__rc_order")
    );
    let mut pin_order = request(ToolkitTaskOperation::Pin);
    pin_order.tool_id = Some("external_collaboration__rc_order".into());
    service
        .execute(&permission_ctx, &pin_order, at + 21)
        .unwrap();
    let revoked_ctx = ToolkitContext::new(
        ToolkitScope::new(fixture.profile_id.clone(), "agent.permission")
            .with_workspace(Some("workspace-a".into())),
        "orders",
    )
    .with_granted_permissions(Some(
        [AgentToolPermission::ExternalTaskSubmit]
            .into_iter()
            .collect(),
    ));
    let revoked_view = service
        .execute(
            &revoked_ctx,
            &request(ToolkitTaskOperation::Inspect),
            at + 22,
        )
        .unwrap();
    let row = revoked_view
        .toolkit
        .as_ref()
        .unwrap()
        .effective_tools
        .iter()
        .find(|row| row.id == "external_collaboration__rc_order")
        .unwrap();
    assert_eq!(row.availability, ToolkitAvailability::Unauthorized);
    assert!(row.pinned);
    let mut use_tool = request(ToolkitTaskOperation::Use);
    use_tool.tool_id = Some("external_collaboration__rc_order".into());
    assert_eq!(
        service
            .execute(&revoked_ctx, &use_tool, at + 23)
            .unwrap_err()
            .code(),
        "toolkit_tool_unavailable"
    );
    // 13. Restart preserves valid state and removes stale bindings.
    let valid_service = fixture.service(&catalogue);
    let before_restart = valid_service
        .execute(&ctx_a, &request(ToolkitTaskOperation::Inspect), at + 24)
        .unwrap();
    let before_ids = before_restart
        .toolkit
        .as_ref()
        .unwrap()
        .available_tools
        .clone();
    let changed = fixture.catalogue_with(true, None, Some("git_status"));
    let restarted = fixture.service(&changed);
    let after_restart = restarted
        .execute(&ctx_a, &request(ToolkitTaskOperation::Inspect), at + 25)
        .unwrap();
    assert!(
        after_restart
            .pruned
            .iter()
            .any(|id| id == "file_manager_mcp__git_status")
    );
    assert!(
        after_restart
            .toolkit
            .as_ref()
            .unwrap()
            .available_tools
            .contains(&"file_manager_mcp__list_directory".to_string())
    );
    assert!(
        after_restart
            .toolkit
            .as_ref()
            .unwrap()
            .available_tools
            .iter()
            .all(|id| id != "file_manager_mcp__git_status")
    );
    assert!(before_ids.contains(&"file_manager_mcp__git_status".to_string()));
    // 14. Empty toolkit recovery: reset then explicitly request another tool again.
    let reset = restarted
        .execute(&ctx_a, &request(ToolkitTaskOperation::Reset), at + 26)
        .unwrap();
    let reset_view = reset.toolkit.unwrap();
    assert!(reset_view.explicit_tools.is_empty());
    assert!(reset_view.recommended_tools.is_empty());
    assert!(
        reset_view
            .pinned_tools
            .contains(&"file_manager_mcp__list_directory".to_string())
    );
    let mut unpin = request(ToolkitTaskOperation::Unpin);
    unpin.tool_id = Some("file_manager_mcp__list_directory".into());
    restarted.execute(&ctx_a, &unpin, at + 27).unwrap();
    let empty = restarted
        .execute(&ctx_a, &request(ToolkitTaskOperation::Inspect), at + 28)
        .unwrap();
    assert!(empty.toolkit.as_ref().unwrap().effective_tools.is_empty());
    let mut add_again = request(ToolkitTaskOperation::Add);
    add_again.tools = vec!["file_manager_mcp__list_directory".into()];
    let recovered = restarted.execute(&ctx_a, &add_again, at + 29).unwrap();
    assert_eq!(
        recovered.added,
        vec!["file_manager_mcp__list_directory".to_string()]
    );
    let mut add_b = request(ToolkitTaskOperation::Add);
    add_b.tools = vec!["file_manager_mcp__read_text_file".into()];
    let recovered_b = restarted.execute(&ctx_b, &add_b, at + 30).unwrap();
    assert!(
        recovered_b
            .toolkit
            .as_ref()
            .unwrap()
            .available_tools
            .contains(&"file_manager_mcp__read_text_file".to_string())
    );
    let _ = ExternalOperation::Orders;
}

#[test]
fn discovery_context_efficiency_read_only_negation_missing_and_zero_side_effects() {
    let fixture = Fixture::new();
    let catalogue = fixture.catalogue();
    let service = fixture.service(&catalogue);
    let ctx = fixture.context("owner.discovery", "default");
    let at = 1_950_100_000;
    let tasks_before = service
        .store()
        .list_tasks(&crate::durable_tasks::TaskQuery::default())
        .unwrap()
        .tasks
        .len();
    let metrics_before = service
        .execute(&ctx, &request(ToolkitTaskOperation::Metrics), at)
        .unwrap();
    assert!(metrics_before.metrics.unwrap().rows.is_empty());
    // Zero-side-effect discovery: search/describe/inventory/explain do not create toolkit state.
    let mut search = request(ToolkitTaskOperation::Search);
    search.query = Some("git status".into());
    search.limit = Some(5);
    let found = service.execute(&ctx, &search, at + 1).unwrap();
    assert!(
        found
            .matches
            .iter()
            .any(|row| row.id == "file_manager_mcp__git_status"
                && row.source == ToolkitSource::FileManagerMcp)
    );
    assert!(
        found
            .matches
            .iter()
            .all(|row| row.id != "file_manager_mcp__git_status"
                || row.source == ToolkitSource::FileManagerMcp)
    );
    let search_json = serde_json::to_string(&found.matches).unwrap();
    assert!(!search_json.contains("\"schema\""));
    let mut describe = request(ToolkitTaskOperation::Describe);
    describe.tool_id = Some("file_manager_mcp__git_status".into());
    let described = service.execute(&ctx, &describe, at + 2).unwrap();
    let description = described.description.unwrap();
    assert_eq!(description.source, ToolkitSource::FileManagerMcp);
    assert!(description.schema.as_ref().unwrap().contains("\"repo\""));
    assert_eq!(description.availability, ToolkitAvailability::Available);
    let inventory = service
        .execute(&ctx, &request(ToolkitTaskOperation::Inventory), at + 3)
        .unwrap();
    let inventory = inventory.inventory.unwrap();
    assert_eq!(inventory.external_collaboration_operations, 30);
    assert!(inventory.file_manager_mcp_tools >= 15);
    assert!(
        inventory
            .by_source
            .iter()
            .any(|row| row.source == "external_collaboration" && row.count == 30)
    );
    assert!(
        inventory
            .by_source
            .iter()
            .any(|row| row.source == "file_manager_mcp")
    );
    let mut explain = request(ToolkitTaskOperation::Explain);
    explain.request_text = Some("documentation tools".into());
    let explained = service.execute(&ctx, &explain, at + 4).unwrap();
    assert!(explained.toolkit.is_some());
    let metrics_after = service
        .execute(&ctx, &request(ToolkitTaskOperation::Metrics), at + 5)
        .unwrap();
    assert!(
        metrics_after.metrics.unwrap().rows.is_empty(),
        "discovery must not consume metrics or state"
    );
    assert_eq!(
        service
            .store()
            .list_tasks(&crate::durable_tasks::TaskQuery::default())
            .unwrap()
            .tasks
            .len(),
        tasks_before
    );
    assert_eq!(
        std::fs::read_to_string(fixture.project_dir.join("src/main.rs")).unwrap(),
        "fn main() {}\n"
    );
    // Natural language: filesystem + read-only + negated network.
    let mut read_only = request(ToolkitTaskOperation::Prepare);
    read_only.request_text =
        Some("I need filesystem tools, but read-only. Do not give me network tools.".into());
    let prepared = service.execute(&ctx, &read_only, at + 6).unwrap();
    let view = prepared.toolkit.unwrap();
    assert!(!view.effective_tools.is_empty());
    assert!(
        view.effective_tools
            .iter()
            .all(|row| row.danger == "read_only")
    );
    assert!(
        view.effective_tools
            .iter()
            .all(|row| !row.families.iter().any(|family| family == FAMILY_NETWORK))
    );
    assert!(prepared.missing.iter().all(|row| row.token != "network"));
    // Context efficiency: compact view has no schemas and is measured against full injection.
    let context_opts = ToolkitContextOptions::default();
    let compact = service.render_provider_context(&view, &context_opts);
    assert_eq!(compact.tools.len().min(8), compact.tools.len());
    assert!(compact.tools.iter().all(|tool| tool.schema.is_none()));
    assert!(!compact.discovery_hint.is_empty());
    assert!(compact.measured_bytes < view.context.full_catalogue_schema_bytes);
    assert!(compact.estimated_tokens < view.context.full_catalogue_estimated_tokens);
    let compact_again = service.render_provider_context(&view, &context_opts);
    assert_eq!(
        compact.context_fingerprint,
        compact_again.context_fingerprint
    );
    assert_eq!(compact.measured_bytes, compact_again.measured_bytes);
    assert!(!compact.cache_reusable_if_fingerprint_unchanged);
    assert!(compact.context_fingerprint_stable);
    let with_schema = service.render_provider_context(
        &view,
        &ToolkitContextOptions {
            max_tools: 2,
            include_schemas: true,
            max_schema_bytes: 2048,
            token_budget: None,
        },
    );
    assert_eq!(with_schema.tools.len(), 2);
    assert!(with_schema.tools.iter().any(|tool| tool.schema.is_some()));
    let tiny = service.render_provider_context(
        &view,
        &ToolkitContextOptions {
            token_budget: Some(8),
            ..ToolkitContextOptions::default()
        },
    );
    assert!(tiny.budget_exhausted);
    assert!(tiny.tools.is_empty());
    assert!(!tiny.discovery_hint.is_empty());
    // Missing capability is reported honestly for a catalogue without any translation binding.
    let no_translation = fixture.catalogue_with(false, None, None);
    let service_no_translation = fixture.service(&no_translation);
    let ctx_missing = fixture.context("owner.missing", "default");
    let mut ask_translation = request(ToolkitTaskOperation::Prepare);
    ask_translation.request_text = Some("Please prepare document and translation tools.".into());
    let missing_result = service_no_translation
        .execute(&ctx_missing, &ask_translation, at + 7)
        .unwrap();
    assert!(
        missing_result
            .missing
            .iter()
            .any(|row| row.token == "translation"
                && row.availability == ToolkitAvailability::Missing)
    );
    assert!(
        missing_result
            .toolkit
            .as_ref()
            .unwrap()
            .effective_tools
            .iter()
            .all(|row| !row
                .families
                .iter()
                .any(|family| family == FAMILY_TRANSLATION))
    );
    // Explicit priority over negation, clarification, and unauthorized visibility.
    let mut explicit_priority = request(ToolkitTaskOperation::Prepare);
    explicit_priority.request_text = Some("Do not give me git tools.".into());
    explicit_priority.tools = vec!["file_manager_mcp__git_status".into()];
    let explicit_result = service.execute(&ctx, &explicit_priority, at + 8).unwrap();
    assert!(
        explicit_result
            .toolkit
            .as_ref()
            .unwrap()
            .available_tools
            .contains(&"file_manager_mcp__git_status".to_string())
    );
    let mut unclear = request(ToolkitTaskOperation::Prepare);
    unclear.request_text = Some("Please prepare the tools I need.".into());
    let clarify = service
        .execute(
            &fixture.context("owner.clarify", "default"),
            &unclear,
            at + 9,
        )
        .unwrap();
    assert!(clarify.needs_clarification);
    assert!(!clarify.clarification_options.is_empty());
    assert!(clarify.toolkit.unwrap().effective_tools.is_empty());
    let restricted_ctx = fixture
        .context("owner.restricted", "default")
        .with_granted_permissions(Some(BTreeSet::new()));
    let mut add_order = request(ToolkitTaskOperation::Add);
    add_order.tools = vec!["rc_order".into()];
    let restricted = service
        .execute(&restricted_ctx, &add_order, at + 10)
        .unwrap();
    assert!(
        restricted
            .unauthorized
            .iter()
            .any(|row| row.token == "external_collaboration__rc_order"
                && row.availability == ToolkitAvailability::Unauthorized)
    );
    assert!(restricted.toolkit.unwrap().effective_tools.is_empty());
}

#[test]
fn recommendations_selection_rejection_expiry_catalogue_change_and_metrics() {
    let fixture = Fixture::new();
    let catalogue = fixture.catalogue();
    let service = fixture.service(&catalogue);
    let ctx = fixture.context("owner.recs", "recommend");
    let at = 1_950_200_000;
    // Pin and explicit selections are preserved and excluded from recommendations.
    let mut pin = request(ToolkitTaskOperation::Pin);
    pin.tool_id = Some("file_manager_mcp__list_directory".into());
    service.execute(&ctx, &pin, at).unwrap();
    let mut add = request(ToolkitTaskOperation::Add);
    add.tools = vec!["file_manager_mcp__read_text_file".into()];
    service.execute(&ctx, &add, at + 1).unwrap();
    let mut recommend = request(ToolkitTaskOperation::Recommend);
    recommend.request_text = Some("document tools".into());
    recommend.max_batch = Some(4);
    let prepared = service.execute(&ctx, &recommend, at + 2).unwrap();
    let rec = prepared.recommendation.unwrap();
    assert_eq!(rec.tools.len(), 4);
    assert!(
        rec.tools
            .iter()
            .all(|tool| tool.tool_id != "file_manager_mcp__list_directory"
                && tool.tool_id != "file_manager_mcp__read_text_file")
    );
    assert!(rec.tools.iter().all(|tool| tool.schema_bytes > 0));
    let metrics = service
        .execute(&ctx, &request(ToolkitTaskOperation::Metrics), at + 3)
        .unwrap();
    let rows = metrics.metrics.unwrap().rows;
    for tool in &rec.tools {
        let row = rows.iter().find(|row| row.tool_id == tool.tool_id).unwrap();
        assert_eq!(row.offered, 1);
        assert_eq!(row.selected, 0);
        assert_eq!(row.used, 0);
    }
    // Invalid selection must not consume the batch.
    let mut invalid = request(ToolkitTaskOperation::AcceptRecommendation);
    invalid.recommendation_id = Some(rec.id.clone());
    invalid.tool_id = Some("file_manager_mcp__git_push".into());
    assert_eq!(
        service.execute(&ctx, &invalid, at + 4).unwrap_err().code(),
        "toolkit_tool_not_in_recommendation"
    );
    // Reject a separate batch; it cannot later be selected.
    let second = service
        .execute(&ctx, &recommend, at + 5)
        .unwrap()
        .recommendation
        .unwrap();
    let mut reject = request(ToolkitTaskOperation::RejectRecommendation);
    reject.recommendation_id = Some(second.id.clone());
    let rejected = service.execute(&ctx, &reject, at + 6).unwrap();
    assert_eq!(rejected.recommendation.as_ref().unwrap().state, "rejected");
    let mut accept_rejected = request(ToolkitTaskOperation::AcceptRecommendation);
    accept_rejected.recommendation_id = Some(second.id.clone());
    accept_rejected.tool_id = Some(second.tools[0].tool_id.clone());
    assert_eq!(
        service
            .execute(&ctx, &accept_rejected, at + 7)
            .unwrap_err()
            .code(),
        "toolkit_recommendation_decided"
    );
    // The first batch is still offered and can be selected.
    let chosen = rec.tools[0].tool_id.clone();
    let mut accept = request(ToolkitTaskOperation::AcceptRecommendation);
    accept.recommendation_id = Some(rec.id.clone());
    accept.tool_id = Some(chosen.clone());
    let selected = service.execute(&ctx, &accept, at + 8).unwrap();
    assert!(selected.added.contains(&chosen) || selected.unchanged.contains(&chosen));
    assert_eq!(selected.unused_siblings_removed.len(), 3);
    let view = selected.toolkit.unwrap();
    assert!(view.available_tools.contains(&chosen));
    assert!(
        view.available_tools
            .contains(&"file_manager_mcp__list_directory".to_string()),
        "pin preserved"
    );
    assert!(
        view.available_tools
            .contains(&"file_manager_mcp__read_text_file".to_string()),
        "explicit selection preserved"
    );
    assert!(view.recommended_tools.contains(&chosen));
    let metrics = service
        .execute(&ctx, &request(ToolkitTaskOperation::Metrics), at + 9)
        .unwrap()
        .metrics
        .unwrap();
    let selected_row = metrics
        .rows
        .iter()
        .find(|row| row.tool_id == chosen)
        .unwrap();
    assert_eq!(selected_row.selected, 1);
    assert_eq!(
        selected_row.used, 0,
        "selection is distinct from actual use"
    );
    for sibling in rec.tools.iter().filter(|tool| tool.tool_id != chosen) {
        let row = metrics
            .rows
            .iter()
            .find(|row| row.tool_id == sibling.tool_id)
            .unwrap();
        assert!(row.expired >= 1);
    }
    // `use` is metadata-only: it validates membership and never claims an execution.
    let mut use_member = request(ToolkitTaskOperation::Use);
    use_member.tool_id = Some(chosen.clone());
    let used = service.execute(&ctx, &use_member, at + 10).unwrap();
    assert!(!used.executed_tools);
    let metrics = service
        .execute(&ctx, &request(ToolkitTaskOperation::Metrics), at + 11)
        .unwrap()
        .metrics
        .unwrap();
    let row = metrics
        .rows
        .iter()
        .find(|row| row.tool_id == chosen)
        .unwrap();
    assert_eq!(row.used, 0, "metadata-only use never increments execution");
    assert_eq!(row.executed, 0);
    assert_eq!(row.invocation_attempted, 0);
    // Authoritative broker-receipt accounting: executed/failed require a receipt id.
    assert_eq!(
        service
            .record_invocation_stage(&ctx.scope, &chosen, rc_runtime_stage(), None, at + 11,)
            .unwrap_err()
            .code(),
        "toolkit_broker_receipt_required"
    );
    service
        .record_invocation_stage(
            &ctx.scope,
            &chosen,
            crate::toolkits::ToolkitInvocationStage::InvocationAttempted,
            None,
            at + 11,
        )
        .unwrap();
    service
        .record_invocation_stage(
            &ctx.scope,
            &chosen,
            crate::toolkits::ToolkitInvocationStage::InvocationAuthorized,
            Some("receipt-1"),
            at + 11,
        )
        .unwrap();
    service
        .record_invocation_stage(
            &ctx.scope,
            &chosen,
            crate::toolkits::ToolkitInvocationStage::Executed,
            Some("receipt-1"),
            at + 11,
        )
        .unwrap();
    let metrics = service
        .execute(&ctx, &request(ToolkitTaskOperation::Metrics), at + 11)
        .unwrap()
        .metrics
        .unwrap();
    let row = metrics
        .rows
        .iter()
        .find(|row| row.tool_id == chosen)
        .unwrap();
    assert_eq!(row.invocation_attempted, 1);
    assert_eq!(row.invocation_authorized, 1);
    assert_eq!(row.executed, 1);
    assert_eq!(row.used, 1, "legacy used aliases executed receipts");
    service
        .record_invocation_stage(
            &ctx.scope,
            &chosen,
            crate::toolkits::ToolkitInvocationStage::Failed,
            Some("receipt-2"),
            at + 11,
        )
        .unwrap();
    service
        .record_invocation_stage(
            &ctx.scope,
            &chosen,
            crate::toolkits::ToolkitInvocationStage::Cancelled,
            None,
            at + 11,
        )
        .unwrap();
    let metrics = service
        .execute(&ctx, &request(ToolkitTaskOperation::Metrics), at + 11)
        .unwrap()
        .metrics
        .unwrap();
    let row = metrics
        .rows
        .iter()
        .find(|row| row.tool_id == chosen)
        .unwrap();
    assert_eq!(row.failed, 1);
    assert_eq!(row.cancelled, 1);
    let mut use_other = request(ToolkitTaskOperation::Use);
    use_other.tool_id = Some("file_manager_mcp__git_log".into());
    assert_eq!(
        service
            .execute(&ctx, &use_other, at + 12)
            .unwrap_err()
            .code(),
        "toolkit_tool_not_selected"
    );
    // Expiration of unused recommendations.
    let third = service
        .execute(&ctx, &recommend, at + 13)
        .unwrap()
        .recommendation
        .unwrap();
    let mut accept_expired = request(ToolkitTaskOperation::AcceptRecommendation);
    accept_expired.recommendation_id = Some(third.id.clone());
    accept_expired.tool_id = Some(third.tools[0].tool_id.clone());
    assert_eq!(
        service
            .execute(
                &ctx,
                &accept_expired,
                at + 13 + RECOMMENDATION_TTL_SECONDS + 1
            )
            .unwrap_err()
            .code(),
        "toolkit_recommendation_expired"
    );
    // Changed catalogue discards a recommendation instead of selecting stale schemas.
    let fourth = service
        .execute(&ctx, &recommend, at + 14 + RECOMMENDATION_TTL_SECONDS)
        .unwrap()
        .recommendation
        .unwrap();
    let changed = fixture.catalogue_with(true, None, Some("write_text_file"));
    let changed_service = fixture.service(&changed);
    let mut accept_changed = request(ToolkitTaskOperation::AcceptRecommendation);
    accept_changed.recommendation_id = Some(fourth.id.clone());
    accept_changed.tool_id = Some(fourth.tools[0].tool_id.clone());
    assert_eq!(
        changed_service
            .execute(&ctx, &accept_changed, at + 15 + RECOMMENDATION_TTL_SECONDS)
            .unwrap_err()
            .code(),
        "toolkit_recommendation_stale"
    );
}

#[test]
fn isolation_concurrent_modifications_presets_overlapping_and_idempotence() {
    let fixture = Fixture::new();
    let catalogue = fixture.catalogue();
    let service = fixture.service(&catalogue);
    let at = 1_950_300_000;
    let scope_a = ToolkitScope::new(fixture.profile_id.clone(), "owner.isolation")
        .with_order(Some("ord:a".into()), Some(1));
    let scope_b = ToolkitScope::new(fixture.profile_id.clone(), "owner.isolation")
        .with_order(Some("ord:b".into()), Some(1));
    let scope_a_r2 = ToolkitScope::new(fixture.profile_id.clone(), "owner.isolation")
        .with_order(Some("ord:a".into()), Some(2));
    let ctx_a = ToolkitContext::new(scope_a.clone(), "dev");
    let ctx_b = ToolkitContext::new(scope_b.clone(), "dev");
    let ctx_a_r2 = ToolkitContext::new(scope_a_r2.clone(), "dev");
    let mut add = request(ToolkitTaskOperation::Add);
    add.tools = vec!["file_manager_mcp__list_directory".into()];
    service.execute(&ctx_a, &add, at).unwrap();
    add.tools = vec!["file_manager_mcp__git_status".into()];
    service.execute(&ctx_b, &add, at + 1).unwrap();
    let view_a = service
        .execute(&ctx_a, &request(ToolkitTaskOperation::Inspect), at + 2)
        .unwrap()
        .toolkit
        .unwrap();
    let view_b = service
        .execute(&ctx_b, &request(ToolkitTaskOperation::Inspect), at + 2)
        .unwrap()
        .toolkit
        .unwrap();
    assert_eq!(
        view_a.available_tools,
        vec!["file_manager_mcp__list_directory".to_string()]
    );
    assert_eq!(
        view_b.available_tools,
        vec!["file_manager_mcp__git_status".to_string()]
    );
    // Assignment revision change binds a fresh toolkit and leaves the old revision immutable.
    let view_r2 = service
        .execute(&ctx_a_r2, &request(ToolkitTaskOperation::Inspect), at + 3)
        .unwrap()
        .toolkit
        .unwrap();
    assert!(view_r2.effective_tools.is_empty());
    let view_a_again = service
        .execute(&ctx_a, &request(ToolkitTaskOperation::Inspect), at + 3)
        .unwrap()
        .toolkit
        .unwrap();
    assert_eq!(view_a_again.available_tools, view_a.available_tools);
    // Different profile and principal are isolated even with identical ids.
    let other_profile = ToolkitContext::new(
        ToolkitScope::new("another-profile", "owner.isolation")
            .with_order(Some("ord:a".into()), Some(1)),
        "dev",
    );
    let other_principal = ToolkitContext::new(
        ToolkitScope::new(fixture.profile_id.clone(), "owner.other")
            .with_order(Some("ord:a".into()), Some(1)),
        "dev",
    );
    assert!(
        service
            .execute(
                &other_profile,
                &request(ToolkitTaskOperation::Inspect),
                at + 4
            )
            .unwrap()
            .toolkit
            .unwrap()
            .effective_tools
            .is_empty()
    );
    assert!(
        service
            .execute(
                &other_principal,
                &request(ToolkitTaskOperation::Inspect),
                at + 4
            )
            .unwrap()
            .toolkit
            .unwrap()
            .effective_tools
            .is_empty()
    );
    // Overlapping membership: returning from one activity keeps the tool in the other.
    let ctx_second = ToolkitContext::new(scope_a.clone(), "review");
    let mut add_git = request(ToolkitTaskOperation::Add);
    add_git.tools = vec!["file_manager_mcp__git_log".into()];
    service.execute(&ctx_a, &add_git, at + 6).unwrap();
    service.execute(&ctx_second, &add_git, at + 6).unwrap();
    let mut ret = request(ToolkitTaskOperation::Return);
    ret.tools = vec!["file_manager_mcp__git_log".into()];
    service.execute(&ctx_a, &ret, at + 7).unwrap();
    let second_view = service
        .execute(&ctx_second, &request(ToolkitTaskOperation::Inspect), at + 8)
        .unwrap()
        .toolkit
        .unwrap();
    assert!(
        second_view
            .available_tools
            .contains(&"file_manager_mcp__git_log".to_string())
    );
    let a_view = service
        .execute(&ctx_a, &request(ToolkitTaskOperation::Inspect), at + 8)
        .unwrap()
        .toolkit
        .unwrap();
    assert!(
        !a_view
            .available_tools
            .contains(&"file_manager_mcp__git_log".to_string())
    );
    // Idempotent initialization and repeated prepare.
    let init_one = service
        .execute(&ctx_second, &request(ToolkitTaskOperation::Inspect), at + 9)
        .unwrap()
        .toolkit
        .unwrap();
    let init_two = service
        .execute(&ctx_second, &request(ToolkitTaskOperation::Inspect), at + 9)
        .unwrap()
        .toolkit
        .unwrap();
    assert_eq!(init_one.record_revision, init_two.record_revision);
    let mut repeat_prepare = request(ToolkitTaskOperation::Prepare);
    repeat_prepare.request_text = Some("Please prepare filesystem tools.".into());
    let first_prepare = service
        .execute(&ctx_second, &repeat_prepare, at + 10)
        .unwrap();
    let second_prepare = service
        .execute(&ctx_second, &repeat_prepare, at + 11)
        .unwrap();
    assert!(second_prepare.added.is_empty());
    assert!(!second_prepare.unchanged.is_empty());
    assert_eq!(
        first_prepare.toolkit.unwrap().record_revision,
        second_prepare.toolkit.unwrap().record_revision
    );
    // Personal presets are private and applying one preserves explicit/pinned choices.
    let mut save = request(ToolkitTaskOperation::SavePreset);
    save.preset_name = Some("dev-core".into());
    save.tools = vec![
        "file_manager_mcp__list_directory".into(),
        "file_manager_mcp__git_status".into(),
    ];
    service.execute(&ctx_second, &save, at + 12).unwrap();
    let presets = service
        .execute(
            &ctx_second,
            &request(ToolkitTaskOperation::ListPresets),
            at + 13,
        )
        .unwrap()
        .presets;
    assert!(presets.iter().any(|preset| preset.name == "dev-core"));
    let other_presets = service
        .execute(
            &other_principal,
            &request(ToolkitTaskOperation::ListPresets),
            at + 13,
        )
        .unwrap()
        .presets;
    assert!(other_presets.is_empty());
    let mut apply_other = request(ToolkitTaskOperation::ApplyPreset);
    apply_other.preset_name = Some("dev-core".into());
    assert_eq!(
        service
            .execute(&other_principal, &apply_other, at + 14)
            .unwrap_err()
            .code(),
        "toolkit_preset_not_found"
    );
    let ctx_preset_use = ToolkitContext::new(scope_b.clone(), "fresh");
    let applied = service
        .execute(&ctx_preset_use, &apply_other, at + 15)
        .unwrap();
    assert!(
        applied
            .added
            .contains(&"file_manager_mcp__git_status".to_string())
    );
    assert!(
        applied
            .added
            .contains(&"file_manager_mcp__list_directory".to_string())
    );
    let mut delete = request(ToolkitTaskOperation::DeletePreset);
    delete.preset_name = Some("dev-core".into());
    service.execute(&ctx_second, &delete, at + 16).unwrap();
    assert!(
        service
            .execute(
                &ctx_second,
                &request(ToolkitTaskOperation::ListPresets),
                at + 17
            )
            .unwrap()
            .presets
            .is_empty()
    );
    // Concurrent modifications serialize and retain both additions.
    let ctx_c = ToolkitContext::new(scope_b.clone(), "concurrent");
    let service_one = service.clone();
    let service_two = service.clone();
    let barrier = Arc::new(Barrier::new(2));
    let c_one = ctx_c.clone();
    let c_two = ctx_c.clone();
    let b_one = barrier.clone();
    let b_two = barrier.clone();
    let first = std::thread::spawn(move || {
        b_one.wait();
        let mut req = request(ToolkitTaskOperation::Add);
        req.tools = vec!["file_manager_mcp__file_info".into()];
        let _ = service_one.execute(&c_one, &req, 1_950_300_100);
    });
    let second = std::thread::spawn(move || {
        b_two.wait();
        let mut req = request(ToolkitTaskOperation::Add);
        req.tools = vec!["file_manager_mcp__disk_space".into()];
        let _ = service_two.execute(&c_two, &req, 1_950_300_101);
    });
    first.join().unwrap();
    second.join().unwrap();
    let concurrent_view = service
        .execute(&ctx_c, &request(ToolkitTaskOperation::Inspect), at + 20)
        .unwrap()
        .toolkit
        .unwrap();
    assert!(
        concurrent_view
            .available_tools
            .contains(&"file_manager_mcp__file_info".to_string())
    );
    assert!(
        concurrent_view
            .available_tools
            .contains(&"file_manager_mcp__disk_space".to_string())
    );
}

#[test]
fn durable_toolkit_tasks_duplicates_revocation_cancellation_and_no_action() {
    let fixture = Fixture::new();
    let catalogue = fixture.catalogue();
    let external = fixture.external_service(&catalogue);
    let at = 1_950_400_000;
    let permissions = [
        AgentToolPermission::ExternalTaskSubmit,
        AgentToolPermission::ExternalTaskInspect,
        AgentToolPermission::ExternalEvidenceRetrieve,
        AgentToolPermission::ContinuationEventInspect,
    ];
    let agent = approve_session(&external, "kit1-tasks", "agent.tasks", &permissions, at);
    let prepare = ToolkitTaskRequest {
        operation: Some(ToolkitTaskOperation::Prepare),
        request_text: Some("Please prepare filesystem tools.".into()),
        ..ToolkitTaskRequest::default()
    };
    let first = submit_toolkit(&external, &agent, "kit1-dup", prepare.clone(), at + 1).unwrap();
    let task_id = first["receipt"]["task_id"].as_str().unwrap().to_string();
    let duplicate_before =
        submit_toolkit(&external, &agent, "kit1-dup", prepare.clone(), at + 2).unwrap();
    assert_eq!(duplicate_before["receipt"]["task_id"], task_id);
    let conflict = submit_toolkit(
        &external,
        &agent,
        "kit1-dup",
        ToolkitTaskRequest {
            operation: Some(ToolkitTaskOperation::Prepare),
            request_text: Some("Please prepare git tools.".into()),
            ..ToolkitTaskRequest::default()
        },
        at + 3,
    )
    .unwrap_err();
    assert_eq!(conflict.code(), "idempotency_conflict");
    let report = external.execute_queued_tasks(10, at + 4).unwrap();
    assert_eq!(report.completed, 1);
    let duplicate_after =
        submit_toolkit(&external, &agent, "kit1-dup", prepare.clone(), at + 5).unwrap();
    assert_eq!(duplicate_after["receipt"]["task_id"], task_id);
    let ctx = external_context(&fixture, &agent, "agent.tasks", None);
    let service = fixture.service(&catalogue);
    let view_after = service
        .execute(&ctx, &request(ToolkitTaskOperation::Inspect), at + 6)
        .unwrap()
        .toolkit
        .unwrap();
    let count_after = view_after.record_revision;
    let duplicate_execute = external.execute_queued_tasks(10, at + 7).unwrap();
    assert_eq!(duplicate_execute.completed, 0);
    let view_again = service
        .execute(&ctx, &request(ToolkitTaskOperation::Inspect), at + 8)
        .unwrap()
        .toolkit
        .unwrap();
    assert_eq!(view_after.available_tools, view_again.available_tools);
    assert_eq!(count_after, view_again.record_revision);
    // No-action conversation completes deterministically without changing the toolkit.
    let no_action = ToolkitTaskRequest {
        operation: Some(ToolkitTaskOperation::Prepare),
        request_text: Some("I am only discussing PostgreSQL. Do not prepare anything.".into()),
        ..ToolkitTaskRequest::default()
    };
    let no_action_submit =
        submit_toolkit(&external, &agent, "kit1-noaction", no_action, at + 9).unwrap();
    let no_action_task = no_action_submit["receipt"]["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    external.execute_queued_tasks(10, at + 10).unwrap();
    let no_action_result = result_from_evidence(&external, &agent, &no_action_task, at + 11);
    assert_eq!(no_action_result["no_action"], true);
    assert_eq!(no_action_result["inference_used"], false);
    let view_no_action = service
        .execute(&ctx, &request(ToolkitTaskOperation::Inspect), at + 12)
        .unwrap()
        .toolkit
        .unwrap();
    assert_eq!(view_after.available_tools, view_no_action.available_tools);
    assert_eq!(count_after, view_no_action.record_revision);
    // A cancelled task does not consume a recommendation batch or mutate the toolkit.
    let rec_request = ToolkitTaskRequest {
        operation: Some(ToolkitTaskOperation::Recommend),
        request_text: Some("document tools".into()),
        max_batch: Some(4),
        activity_id: Some("cancel-rec".into()),
        ..ToolkitTaskRequest::default()
    };
    let rec_submit = submit_toolkit(&external, &agent, "kit1-rec", rec_request, at + 13).unwrap();
    let rec_task = rec_submit["receipt"]["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    external.execute_queued_tasks(10, at + 14).unwrap();
    let rec_result = result_from_evidence(&external, &agent, &rec_task, at + 15);
    let rec_id = rec_result["recommendation"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let chosen_tool = rec_result["recommendation"]["tools"][0]["tool_id"]
        .as_str()
        .unwrap()
        .to_string();
    let accept_request = ToolkitTaskRequest {
        operation: Some(ToolkitTaskOperation::AcceptRecommendation),
        activity_id: Some("cancel-rec".into()),
        recommendation_id: Some(rec_id.clone()),
        tool_id: Some(chosen_tool.clone()),
        ..ToolkitTaskRequest::default()
    };
    let accept_submit = submit_toolkit(
        &external,
        &agent,
        "kit1-accept-cancel",
        accept_request,
        at + 16,
    )
    .unwrap();
    let accept_task = accept_submit["receipt"]["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    let stored = external.store().load_task(&accept_task).unwrap().unwrap();
    external
        .store()
        .cancel_task(
            &accept_task,
            stored.record_revision,
            at + 17,
            Some("owner cancelled"),
        )
        .unwrap();
    external.execute_queued_tasks(10, at + 18).unwrap();
    let rec_ctx = ToolkitContext::new(
        ToolkitScope::new(fixture.profile_id.clone(), "agent.tasks")
            .with_session(Some(agent.session_id.clone())),
        "cancel-rec",
    )
    .with_granted_permissions(Some(permissions.iter().copied().collect()));
    let rec_view_still = service
        .execute(&rec_ctx, &request(ToolkitTaskOperation::Inspect), at + 19)
        .unwrap();
    assert!(
        !rec_view_still
            .toolkit
            .as_ref()
            .unwrap()
            .available_tools
            .contains(&chosen_tool)
    );
    let mut accept_direct = request(ToolkitTaskOperation::AcceptRecommendation);
    accept_direct.recommendation_id = Some(rec_id);
    accept_direct.tool_id = Some(chosen_tool.clone());
    let accepted = service.execute(&rec_ctx, &accept_direct, at + 20).unwrap();
    assert!(accepted.added.contains(&chosen_tool));
    // Revocation before queued toolkit execution fails the submission and changes nothing.
    let add_request = ToolkitTaskRequest {
        operation: Some(ToolkitTaskOperation::Add),
        activity_id: Some("after-revoke".into()),
        tools: vec!["file_manager_mcp__list_directory".into()],
        ..ToolkitTaskRequest::default()
    };
    let revoked_submit =
        submit_toolkit(&external, &agent, "kit1-revoke", add_request, at + 21).unwrap();
    let revoked_task = revoked_submit["receipt"]["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    external
        .revoke_session(&agent.session_id, "owner", Some("test revocation"), at + 22)
        .unwrap();
    let report = external.execute_queued_tasks(10, at + 23).unwrap();
    assert_eq!(report.failed, 0);
    let result_view = external.inspect_task(&agent, &revoked_task, at + 24);
    assert!(result_view.is_err());
    let submission_state: i64 = external
        .store()
        .database()
        .read(|connection| {
            connection
                .query_row(
                    "SELECT COUNT(*) FROM external_task_submissions WHERE task_id = ?1 AND state = 'failed' AND record_json LIKE '%session_revoked%'",
                    [&revoked_task],
                    |row| row.get(0),
                )
                .map_err(crate::session_store::map_sql_error)
        })
        .unwrap();
    assert_eq!(submission_state, 1);
    let revoked_ctx = ToolkitContext::new(
        ToolkitScope::new(fixture.profile_id.clone(), "agent.tasks")
            .with_session(Some(agent.session_id.clone())),
        "after-revoke",
    );
    let after_revoke = fixture
        .service(&catalogue)
        .execute(
            &revoked_ctx,
            &request(ToolkitTaskOperation::Inspect),
            at + 25,
        )
        .unwrap();
    assert!(after_revoke.toolkit.unwrap().effective_tools.is_empty());
}

#[test]
fn benchmark_deterministic_baseline_reproducible_across_catalogue_sizes() {
    let fixture = Fixture::new();
    let catalogue = fixture.catalogue_with(false, None, None);
    let cases = benchmark::default_heldout_cases();
    let reports = benchmark::benchmark_deterministic_suite(
        &fixture.store,
        &catalogue,
        "kit1_heldout",
        &cases,
        1_950_500_000,
    );
    assert_eq!(reports.len(), 3);
    assert!(reports[0].catalogue_entries < 100);
    assert_eq!(reports[1].catalogue_entries, 100);
    assert_eq!(reports[2].catalogue_entries, 1_000);
    let baseline = &reports[0];
    assert!(
        baseline.top3_rate >= 0.9,
        "top3={} report={}",
        baseline.top3_rate,
        serde_json::to_string_pretty(baseline).unwrap()
    );
    assert!(baseline.top5_rate >= 0.95);
    assert_eq!(baseline.correct_abstention_rate, 1.0);
    assert_eq!(baseline.total_inference_calls, 0);
    assert_eq!(baseline.model_retries, 0);
    assert!(baseline.context_fingerprint_stable);
    assert!(
        !baseline.cache_reusable,
        "fingerprints never claim real prompt-cache hits"
    );
    assert!(baseline.prompt_cache_hits_measured.is_none());
    assert_eq!(baseline.recommendation_batch_limit, 4);
    assert!(baseline.top5_bounded_by_batch);
    assert!(baseline.activity_switch_isolated);
    assert!(baseline.parallel_orders_isolated);
    assert!(
        baseline
            .model_adapters
            .iter()
            .all(|adapter| !adapter.available && !adapter.measured)
    );
    assert!(
        baseline.context.full_catalogue_injection_bytes
            > baseline.context.activity_toolkit_view_bytes
    );
    assert!(baseline.context.provider_context_bytes > 0);
    assert!(
        baseline.context.full_catalogue_injection_bytes > baseline.context.provider_context_bytes
    );
    assert!(
        baseline.context.full_catalogue_injection_bytes
            > baseline.context.recommendation_view_bytes
    );
    for report in &reports {
        assert_eq!(report.total_inference_calls, 0);
        assert_eq!(
            report.correct_abstention_rate,
            1.0,
            "report={}",
            serde_json::to_string_pretty(report).unwrap()
        );
        assert!(
            report.top3_rate >= 0.9,
            "report={}",
            serde_json::to_string_pretty(report).unwrap()
        );
        assert!(report.context_fingerprint_stable);
        assert!(!report.cache_reusable);
    }
    println!(
        "KIT1_BENCHMARK_REPORTS={}",
        serde_json::to_string_pretty(&reports).unwrap()
    );
}

#[test]
fn kit2_fresh_heldout_benchmark_reports_exact_binding_multi_coverage_effects_and_clarification() {
    let fixture = Fixture::new();
    let catalogue = fixture.catalogue_with(false, None, None);
    let cases = benchmark::fresh_heldout_cases();
    let report = benchmark::benchmark_deterministic(
        &fixture.store,
        &catalogue,
        "kit2_fresh",
        &cases,
        1_951_000_000,
    );
    println!(
        "KIT2_FRESH_BENCHMARK={}",
        serde_json::to_string_pretty(&report).unwrap()
    );
    assert_eq!(report.exact_binding_cases, 2);
    assert_eq!(report.exact_binding_accuracy, 1.0);
    assert!(report.multi_capability_cases >= 2);
    assert!(report.complete_multi_capability_cases < report.multi_capability_cases);
    assert!(report.complete_multi_capability_coverage_rate < 1.0);
    let doc_translate = report
        .results
        .iter()
        .find(|row| row.id == "kx_multi_document_translation")
        .unwrap();
    assert!(!doc_translate.family_coverage_complete);
    assert!(
        doc_translate
            .missing_families
            .contains(&"translation".to_string())
    );
    let git_log = report
        .results
        .iter()
        .find(|row| row.id == "kx_git_log_exact_mention")
        .unwrap();
    assert_eq!(
        git_log.recommended.first().map(String::as_str),
        Some("file_manager_mcp__git_log")
    );
    assert!(git_log.top1);
    assert!(git_log.effect_class_ok);
    assert_eq!(report.incorrect_effect_class_recommendations, 0);
    assert!(report.quality_clarification_rate >= 0.0);
    assert!(report.correct_abstention_rate >= 0.75);
    assert_eq!(report.total_inference_calls, 0);
}

#[test]
fn kit2_late_catalogue_exact_selection_finds_tools_at_the_end_of_a_large_catalogue() {
    let fixture = Fixture::new();
    let base = fixture.catalogue_with(false, None, None);
    let catalogue = benchmark::synthetic_catalogue(&base, 1_000);
    let service = ToolkitService::new(fixture.store.clone(), catalogue.clone());
    let mut measured = Vec::new();
    for index in [100usize, 500, 995] {
        let tool_id = catalogue.entries()[index].id();
        let context = ToolkitContext::new(
            ToolkitScope::new(fixture.profile_id.clone(), format!("late-{index}")),
            "default",
        );
        let started = std::time::Instant::now();
        let result = service
            .execute(
                &context,
                &ToolkitTaskRequest {
                    operation: Some(ToolkitTaskOperation::Prepare),
                    request_text: Some(tool_id.clone()),
                    ..Default::default()
                },
                1_952_000_000 + index as i64,
            )
            .unwrap();
        let micros = started.elapsed().as_micros() as u64;
        let view = result.toolkit.unwrap();
        assert!(
            view.effective_tools.iter().any(|tool| tool.id == tool_id),
            "late catalogue tool {tool_id} at index {index} must be selected"
        );
        assert!(view.available_tools.contains(&tool_id));
        measured.push(serde_json::json!({
            "index": index,
            "tool_id": tool_id,
            "latency_micros": micros,
            "explicit": view.explicit_tools.contains(&tool_id),
        }));
    }
    println!(
        "KIT2_LATE_CATALOGUE_SELECTION={}",
        serde_json::json!(measured)
    );
}

fn rc_runtime_stage() -> crate::toolkits::ToolkitInvocationStage {
    crate::toolkits::ToolkitInvocationStage::Executed
}

#[test]
fn kit2_benchmark_separates_available_coverage_from_unavailable_capability_identification() {
    let fixture = Fixture::new();
    let cases = benchmark::fresh_heldout_cases();
    let with_fixture = benchmark::benchmark_deterministic(
        &fixture.store,
        &fixture.catalogue_with(true, None, None),
        "kit2_fresh_translation_fixture",
        &cases,
        1_953_000_000,
    );
    let without_fixture = benchmark::benchmark_deterministic(
        &fixture.store,
        &fixture.catalogue_with(false, None, None),
        "kit2_fresh_no_translation_fixture",
        &cases,
        1_953_000_001,
    );
    let with_case = with_fixture
        .results
        .iter()
        .find(|row| row.id == "kx_multi_document_translation")
        .unwrap();
    let without_case = without_fixture
        .results
        .iter()
        .find(|row| row.id == "kx_multi_document_translation")
        .unwrap();
    // With the translation fixture the translation family is available and measured for coverage.
    assert!(with_case.expected_unavailable_families.is_empty());
    assert!(
        with_case
            .expected_available_families
            .contains(&"translation".to_string())
    );
    // Without the fixture, translation is an unavailable capability identified honestly instead
    // of being counted as missed coverage of an available tool.
    assert_eq!(
        without_case.expected_unavailable_families,
        vec!["translation".to_string()]
    );
    assert!(
        without_case
            .identified_unavailable_families
            .contains(&"translation".to_string()),
        "without fixture case={}",
        serde_json::to_string_pretty(without_case).unwrap()
    );
    assert!(
        without_case
            .expected_available_families
            .contains(&"document".to_string()),
        "available families stay measured separately"
    );
    assert!(without_fixture.unavailable_capability_cases >= 1);
    assert!(
        without_fixture.unavailable_capability_identification_rate > 0.0,
        "report={}",
        serde_json::to_string_pretty(&without_fixture).unwrap()
    );
    assert_eq!(
        without_fixture.unavailable_capability_correctly_identified_cases,
        without_fixture.unavailable_capability_cases
    );
    // Existing baseline metrics are preserved unchanged alongside the new separated metrics.
    assert_eq!(without_fixture.exact_binding_cases, 2);
    assert_eq!(without_fixture.exact_binding_accuracy, 1.0);
    println!(
        "KIT2_SEPARATED_BENCHMARK={}",
        serde_json::json!({
            "with_fixture": {
                "available_cases": with_fixture.available_capability_cases,
                "available_complete": with_fixture.available_capability_complete_coverage_cases,
                "unavailable_cases": with_fixture.unavailable_capability_cases,
                "unavailable_identified": with_fixture.unavailable_capability_correctly_identified_cases,
            },
            "without_fixture": {
                "available_cases": without_fixture.available_capability_cases,
                "available_complete": without_fixture.available_capability_complete_coverage_cases,
                "unavailable_cases": without_fixture.unavailable_capability_cases,
                "unavailable_identified": without_fixture.unavailable_capability_correctly_identified_cases,
            }
        })
    );
}
