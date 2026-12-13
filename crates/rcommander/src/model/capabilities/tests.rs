//! What the application's catalogue says about its own tools and the remembered servers.

use crate::model::Model;
use rc_core::capabilities::CapabilityQuery;
use rc_core::config::Settings;
use rc_core::location::Location;
use rc_core::mcptools::ToolTrust;

fn model(dir: &std::path::Path) -> Model {
    let mut model = Model::for_test(
        Settings::default(),
        Location::local(dir),
        Location::local(dir),
    );
    model.config_dir_override = Some(dir.to_path_buf());
    model.set_audit(rc_core::audit::AuditLog::new(dir.join("audit.log"), true));
    model
}

fn tools() -> Vec<(String, String, String)> {
    vec![
        (
            "render_icon".to_string(),
            "Draw an SVG icon at a requested size.".to_string(),
            r#"{"type":"object","properties":{"size":{"type":"integer"}}}"#.to_string(),
        ),
        (
            "delete_document".to_string(),
            "Remove a stored document.".to_string(),
            r#"{"type":"object","properties":{"id":{"type":"string"}}}"#.to_string(),
        ),
    ]
}

#[test]
fn the_applications_own_tools_are_in_the_catalogue_and_ready() {
    let dir = tempfile::tempdir().unwrap();
    let model = model(dir.path());
    let index = model.capability_index();
    let id = format!(
        "{}__{}",
        rc_runtime::native::BUILTIN_SERVER,
        rc_runtime::native::SYSTEM_INFO_TOOL
    );
    let described = index.describe(&id).unwrap();
    assert_eq!(described.readiness, rc_core::capabilities::Readiness::Ready);
    assert_eq!(described.locality, rc_core::capabilities::Locality::Local);
    assert_eq!(described.trust, ToolTrust::Allow);
    assert!(!described.revision.is_empty(), "a fingerprint is required");
    // The discovery tools are always offered, so they are not records to be found.
    assert!(
        index
            .describe(&format!(
                "{}__{}",
                rc_runtime::native::BUILTIN_SERVER,
                rc_runtime::native::SEARCH_TOOL
            ))
            .is_err()
    );
}

#[test]
fn a_remembered_server_is_discoverable_and_bindable() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model(dir.path());
    model.remember_mcp_tools("craft", tools());
    let index = model.capability_index();
    let page = index.search(&CapabilityQuery::new("icon")).unwrap();
    assert_eq!(page.matches[0].id, "craft__render_icon");
    assert_eq!(page.matches[0].categories, ["images", "graphics"]);
    let described = index.describe("craft__render_icon").unwrap();
    let bound = index
        .bind("craft__render_icon", &described.revision)
        .unwrap();
    assert_eq!(bound.tool, "render_icon");
    assert!(bound.schema.contains("\"size\""));
}

#[test]
fn a_tool_the_owner_denied_is_never_offered_by_discovery() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model(dir.path());
    model.remember_mcp_tools("craft", tools());
    model
        .set_mcp_tool_trust("craft", "render_icon", ToolTrust::Deny, "")
        .expect("denying a read-only tool needs no confirmation word");
    let index = model.capability_index();
    assert!(
        index
            .search(&CapabilityQuery::new("render_icon"))
            .unwrap()
            .matches
            .is_empty()
    );
    // It can still be asked about by identity, and the answer is that it is not offered.
    let described = index.describe("craft__render_icon").unwrap();
    assert_eq!(described.trust, ToolTrust::Deny);
    assert!(
        index
            .bind("craft__render_icon", &described.revision)
            .is_err()
    );
}

#[test]
fn a_server_that_could_not_be_reached_says_so_instead_of_disappearing() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model(dir.path());
    let mut record = rc_core::mcptools::ServerRecord {
        server: "notes".to_string(),
        ..Default::default()
    };
    record.error = Some("connection refused".to_string());
    model.settings.agent.mcp_servers.push(record);
    let index = model.capability_index();
    let page = index.search(&CapabilityQuery::new("notes")).unwrap();
    assert_eq!(page.matches.len(), 1);
    assert_eq!(
        page.matches[0].readiness,
        rc_core::capabilities::Readiness::Unreachable
    );
    // It is not ready, so it is not bindable — the readiness answer is the refusal.
    let described = index.describe("notes__server").unwrap();
    assert!(index.bind("notes__server", &described.revision).is_err());
}

#[test]
fn a_tool_whose_definition_was_invalidated_is_known_but_not_bindable() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model(dir.path());
    model.remember_mcp_tools("craft", tools());
    // What a stale definition looks like after the invalidation path ran.
    let mut server = model.mcp_catalogue("craft").cloned().expect("stored");
    for tool in &mut server.tools {
        tool.definition = None;
        tool.requires_review = true;
    }
    model.store_mcp_catalogue(server);
    let index = model.capability_index();
    let page = index.search(&CapabilityQuery::new("render_icon")).unwrap();
    assert_eq!(
        page.matches[0].readiness,
        rc_core::capabilities::Readiness::Unverified
    );
    let described = index.describe("craft__render_icon").unwrap();
    assert!(described.readiness_reason.contains("reviewed"));
    assert!(index.bind("craft__render_icon", "").is_err());
}

#[test]
fn the_catalogue_is_deterministic_across_index_builds() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = model(dir.path());
    model.remember_mcp_tools("zeta", tools());
    model.remember_mcp_tools("alpha", tools());
    let first = model.capability_index();
    let second = model.capability_index();
    assert_eq!(first.revision(), second.revision());
    assert_eq!(
        first
            .search(&CapabilityQuery::new("document"))
            .unwrap()
            .wire(),
        second
            .search(&CapabilityQuery::new("document"))
            .unwrap()
            .wire()
    );
}
