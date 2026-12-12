//! What the two discovery tools say, and what they refuse to say.

use super::*;
use rc_core::capabilities::{CapabilityRecord, Locality};
use rc_core::mcptools::{Danger, ToolTrust};

fn record(server: &str, tool: &str) -> CapabilityRecord {
    CapabilityRecord {
        server: server.to_string(),
        tool: tool.to_string(),
        summary: format!("The {tool} tool of {server}"),
        keywords: Vec::new(),
        categories: vec!["images".to_string()],
        danger: Danger::Mutating,
        trust: ToolTrust::Ask,
        locality: Locality::Remote,
        readiness: Readiness::Ready,
        readiness_reason: String::new(),
        revision: format!("rev-{server}-{tool}"),
        configuration: Some(format!("config-{server}")),
        schema: Some(
            json!({
                "type": "object",
                "properties": { "size": { "type": "integer" } },
                "required": ["size"]
            })
            .to_string(),
        ),
    }
}

fn index(records: Vec<CapabilityRecord>) -> Arc<CapabilityIndex> {
    Arc::new(CapabilityIndex::build(records))
}

#[test]
fn a_search_returns_short_candidates_and_a_usable_identity() {
    let tools = SearchCapabilities::new(index(vec![
        record("craft", "render_icon"),
        record("craft", "make_glyph"),
    ]));
    let answer = tools.call(&json!({ "query": "render_icon" })).unwrap();
    assert_eq!(answer["matches"][0]["id"], "craft__render_icon");
    assert_eq!(answer["matches"][0]["reason"], "exact_name");
    assert_eq!(answer["total"], 1);
    // The schema is *not* part of a search result: that is the whole point of the page.
    assert!(answer["matches"][0].get("schema").is_none());
    assert!(answer["matches"][0].get("input_schema").is_none());
}

#[test]
fn a_search_that_finds_nothing_says_what_to_do_instead() {
    let tools = SearchCapabilities::new(index(vec![record("craft", "render_icon")]));
    let answer = tools
        .call(&json!({ "query": "diagnose audio hiss" }))
        .unwrap();
    assert_eq!(answer["total"], 0);
    assert!(
        answer["notice"]
            .as_str()
            .unwrap_or_default()
            .contains("No tool in this catalogue matches")
    );
}

#[test]
fn a_search_refuses_arguments_it_does_not_understand() {
    let tools = SearchCapabilities::new(index(vec![record("craft", "render_icon")]));
    assert!(
        tools
            .call(&json!({ "query": "x", "max_results": 3 }))
            .is_err()
    );
    assert!(tools.call(&json!([1, 2, 3])).is_err());
}

#[test]
fn a_stale_cursor_is_answered_with_what_to_do_rather_than_a_wrong_page() {
    let first = index(vec![
        record("craft", "render_one"),
        record("craft", "render_two"),
        record("craft", "render_three"),
    ]);
    let tools = SearchCapabilities::new(first.clone());
    let page = tools
        .call(&json!({ "query": "render", "limit": 1 }))
        .unwrap();
    let cursor = page["next"].as_str().expect("a next page").to_string();

    let grown = SearchCapabilities::new(index(vec![
        record("craft", "render_one"),
        record("craft", "render_two"),
        record("craft", "render_three"),
        record("craft", "render_four"),
    ]));
    let refused = grown
        .call(&json!({ "query": "render", "limit": 1, "cursor": cursor }))
        .unwrap_err();
    assert!(refused.contains("catalogue changed"), "{refused}");
}

#[test]
fn a_described_definition_carries_the_exact_schema_and_a_binding() {
    let tools = DescribeCapability::new(index(vec![record("craft", "render_icon")]));
    let answer = tools.call(&json!({ "id": "craft__render_icon" })).unwrap();
    assert_eq!(answer["bindable"], true);
    assert_eq!(answer["binding"]["id"], "craft__render_icon");
    assert_eq!(answer["binding"]["revision"], "rev-craft-render_icon");
    assert_eq!(
        answer["input_schema"]["properties"]["size"]["type"],
        "integer"
    );
    assert_eq!(answer["trust"], "ask");
    assert_eq!(answer["locality"], "remote");
}

#[test]
fn a_denied_tool_is_described_but_never_made_bindable() {
    let mut denied = record("mail", "send_message");
    denied.trust = ToolTrust::Deny;
    let tools = DescribeCapability::new(index(vec![denied]));
    let answer = tools.call(&json!({ "id": "mail__send_message" })).unwrap();
    assert_eq!(answer["bindable"], false);
    assert!(answer.get("binding").is_none());
    assert!(
        answer["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("denied by the owner")
    );
    // The schema is not handed out for something that may not be called.
    assert!(answer["input_schema"].is_null());
}

#[test]
fn a_tool_whose_definition_is_unknown_is_refused_with_the_reason() {
    let mut unverified = record("files", "read_text");
    unverified.readiness = Readiness::Unverified;
    unverified.readiness_reason = "a different schema was published".to_string();
    unverified.schema = None;
    let tools = DescribeCapability::new(index(vec![unverified]));
    let answer = tools.call(&json!({ "id": "files__read_text" })).unwrap();
    assert_eq!(answer["bindable"], false);
    assert_eq!(answer["readiness"], "unverified");
    assert!(
        answer["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("cannot be called yet")
    );
}

#[test]
fn a_revision_that_changed_between_search_and_describe_is_refused() {
    let tools = DescribeCapability::new(index(vec![record("craft", "render_icon")]));
    let answer = tools
        .call(&json!({ "id": "craft__render_icon", "revision": "rev-craft-render_icon-old" }))
        .unwrap();
    assert_eq!(answer["bindable"], false);
    assert!(
        answer["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("changed since it was described")
    );
}

#[test]
fn an_unknown_identity_is_reported_and_nothing_is_bound() {
    let tools = DescribeCapability::new(index(vec![record("craft", "render_icon")]));
    assert_eq!(
        tools
            .call(&json!({ "id": "craft__paint_wall" }))
            .unwrap_err(),
        "No tool is known as “craft__paint_wall”."
    );
    assert!(tools.call(&json!({})).is_err());
    assert!(
        tools
            .call(&json!({ "id": "craft__render_icon", "deep": true }))
            .is_err()
    );
}

#[test]
fn the_two_discovery_tools_have_tiny_schemas_worth_offering() {
    let search = SearchCapabilities::new(index(vec![record("craft", "render_icon")]));
    let describe = DescribeCapability::new(index(vec![record("craft", "render_icon")]));
    for definition in [search.definition(), describe.definition()] {
        assert!(
            definition.input_schema.len() < 1_200,
            "a discovery tool cost {} bytes of schema",
            definition.input_schema.len()
        );
        assert!(serde_json::from_str::<Value>(&definition.input_schema).is_ok());
    }
}

#[test]
fn browsing_lists_the_families_a_catalogue_actually_has() {
    let mut document = record("files", "read_text");
    document.categories = vec!["documents".to_string()];
    let tools = SearchCapabilities::new(index(vec![
        record("craft", "render_icon"),
        record("craft", "resize_image"),
        document,
    ]));
    let answer = tools.call(&json!({})).unwrap();
    let categories: Vec<(String, u64)> = answer["categories"]
        .as_array()
        .expect("the families")
        .iter()
        .map(|entry| {
            (
                entry["name"].as_str().unwrap().to_string(),
                entry["count"].as_u64().unwrap(),
            )
        })
        .collect();
    // Most populated first, then by name: a list a reader can use rather than a dump.
    assert_eq!(categories[0], ("images".to_string(), 2));
    assert!(categories.contains(&("documents".to_string(), 1)));
}

#[test]
fn a_search_that_matches_nothing_names_the_families_that_exist() {
    let tools = SearchCapabilities::new(index(vec![record("craft", "render_icon")]));
    let answer = tools.call(&json!({ "query": "transcribe audio" })).unwrap();
    assert_eq!(answer["total"], 0);
    assert_eq!(answer["known_categories"], json!(["images"]));
}

#[test]
#[cfg(all(target_arch = "x86_64", any(target_os = "linux", windows)))]
fn pdf_ocr_discovery_returns_an_inert_release_offer() {
    // A name in a remote tool list is not proof of an authorized OCR implementation.
    let tools = SearchCapabilities::new(index(vec![record("unverified", "pdf_ocr")]));
    let answer = tools.call(&json!({"goal": "pdf.ocr"})).unwrap();
    assert_eq!(answer["goal"], "pdf.ocr");
    assert_eq!(answer["status"], "manual_acquisition");
    let app = &answer["application"];
    assert_eq!(app["name"], "PdfCraft");
    assert_eq!(app["author"], "ArtCraft Team");
    assert_eq!(app["version"], "0.23.2");
    assert_eq!(app["license"], "MIT OR Apache-2.0");
    assert_eq!(app["project_url"], "https://github.com/storytold/pdfcraft");
    assert_eq!(
        app["release_url"],
        "https://github.com/storytold/pdfcraft/releases/tag/v0.23.2"
    );
    assert_eq!(answer["callable"], false);
    assert!(app.get("command").is_none());
    assert!(answer.get("binding").is_none());
    assert!(answer.get("matches").is_none());
}

#[test]
fn acquisition_requires_a_recognized_goal_and_has_no_arguments_for_actions() {
    let tools = SearchCapabilities::new(index(Vec::new()));
    for request in [
        json!({"goal": "https://outside.invalid/someone-elses-installer"}),
        json!({"goal": "pdf.ocr", "approve": true}),
        json!({"goal": "pdf.ocr", "query": "something else"}),
        json!({"goal": 0}),
    ] {
        assert!(tools.call(&request).is_err(), "{request}");
    }
}
