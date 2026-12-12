//! What the capability index promises.

use super::*;

fn schema(properties: usize) -> String {
    let mut fields = Vec::new();
    for index in 0..properties {
        fields.push(format!("\"argument_{index}\": {{\"type\": \"string\"}}"));
    }
    format!(
        "{{\"type\": \"object\", \"properties\": {{{}}}, \"required\": []}}",
        fields.join(", ")
    )
}

fn record(server: &str, tool: &str) -> CapabilityRecord {
    CapabilityRecord {
        server: server.to_string(),
        tool: tool.to_string(),
        summary: format!("The {tool} tool of {server}"),
        keywords: Vec::new(),
        categories: Vec::new(),
        danger: Danger::ReadOnly,
        trust: ToolTrust::Ask,
        locality: Locality::Local,
        readiness: Readiness::Ready,
        readiness_reason: String::new(),
        revision: format!("rev-{server}-{tool}"),
        configuration: Some(format!("config-{server}")),
        schema: Some(schema(2)),
    }
}

fn ready(server: &str, tool: &str, categories: &[&str]) -> CapabilityRecord {
    CapabilityRecord {
        categories: categories.iter().map(|name| name.to_string()).collect(),
        ..record(server, tool)
    }
}

#[test]
fn an_exact_identity_beats_every_other_kind_of_match() {
    let index = CapabilityIndex::build(vec![
        ready("notes", "read_note", &["documents"]),
        ready("files", "read_note_index", &["documents"]),
        // Its name contains the words of the question, but nothing is an exact identity.
        ready("files", "note_reader", &["documents"]),
        ready("notes", "read_note", &["documents"]),
    ]);
    let page = index
        .search(&CapabilityQuery::new("notes__read_note"))
        .unwrap();
    assert_eq!(page.matches[0].id, "notes__read_note");
    assert_eq!(page.matches[0].reason, MatchReason::ExactId);
    // The same record is not listed twice, whatever order the catalogue came in.
    assert_eq!(
        page.matches
            .iter()
            .filter(|entry| entry.id == "notes__read_note")
            .count(),
        1
    );
}

#[test]
fn the_same_catalogue_and_question_answer_identically_every_time() {
    let mut forwards = Vec::new();
    let mut backwards = Vec::new();
    for index in 0..40 {
        forwards.push(ready("craft", &format!("tool_{index:02}"), &["images"]));
    }
    backwards.extend(forwards.iter().rev().cloned());
    let one = CapabilityIndex::build(forwards);
    let two = CapabilityIndex::build(backwards);
    assert_eq!(one.revision(), two.revision());
    for query in ["tool_1", "images", "", "tool"] {
        assert_eq!(
            one.search(&CapabilityQuery::new(query)).unwrap().wire(),
            two.search(&CapabilityQuery::new(query)).unwrap().wire(),
            "query {query:?} answered differently for the same catalogue"
        );
    }
}

#[test]
fn equally_good_candidates_are_ordered_by_identity() {
    let index = CapabilityIndex::build(vec![
        ready("zeta", "export_png", &["images"]),
        ready("alpha", "export_png", &["images"]),
        ready("middle", "export_png", &["images"]),
    ]);
    let page = index.search(&CapabilityQuery::new("export_png")).unwrap();
    let ids: Vec<&str> = page.matches.iter().map(|entry| entry.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "alpha__export_png",
            "middle__export_png",
            "zeta__export_png"
        ]
    );
    assert!(
        page.matches
            .iter()
            .all(|entry| entry.reason == MatchReason::ExactName)
    );
}

#[test]
fn a_tool_is_found_by_what_it_touches_and_not_only_by_its_name() {
    let mut icon = ready("craft", "make_glyph", &["graphics"]);
    icon.keywords = vec!["icon".to_string(), "svg".to_string()];
    let index = CapabilityIndex::build(vec![
        icon,
        ready("files", "list_directory", &["filesystem"]),
        ready("mail", "send_message", &["network"]),
    ]);
    let page = index.search(&CapabilityQuery::new("svg icon")).unwrap();
    assert_eq!(page.matches[0].id, "craft__make_glyph");
    assert!(matches!(
        page.matches[0].reason,
        MatchReason::Keyword | MatchReason::Summary | MatchReason::Name
    ));
    // A category alone can find it too, and the reason says so.
    let by_category = index.search(&CapabilityQuery::new("filesystem")).unwrap();
    assert_eq!(by_category.matches[0].id, "files__list_directory");
}

#[test]
fn readiness_is_not_authorization() {
    let mut unverified = record("files", "read_text");
    unverified.readiness = Readiness::Unverified;
    unverified.readiness_reason = "the server published a different schema".to_string();
    unverified.schema = None;
    let mut denied = record("mail", "send_message");
    denied.trust = ToolTrust::Deny;
    let mut unreachable = record("craft", "render_icon");
    unreachable.readiness = Readiness::Unreachable;
    unreachable.readiness_reason = "connection refused".to_string();

    let index = CapabilityIndex::build(vec![
        record("files", "read_text"),
        unverified,
        denied,
        unreachable,
    ]);

    // Ready and allowed: binds, carrying the exact revision and schema.
    let bound = index
        .bind("files__read_text", "rev-files-read_text")
        .unwrap();
    assert_eq!(bound.revision, "rev-files-read_text");
    assert_eq!(bound.schema, schema(2));

    // Allowed but not ready: the refusal names readiness, not permission.
    assert_eq!(
        index
            .bind("files__read_text", "rev-files-read_text")
            .unwrap()
            .trust,
        ToolTrust::Ask
    );
    assert_eq!(
        index
            .bind("files__read_text", "rev-files-read_text")
            .unwrap()
            .danger,
        Danger::ReadOnly
    );

    // A record the owner denied is refused as unauthorized even though it is ready.
    assert_eq!(
        index.bind("mail__send_message", "rev-mail-send_message"),
        Err(BindError::NotAuthorized {
            id: "mail__send_message".to_string()
        })
    );
    // And a record that cannot be reached is refused as not ready even if allowed.
    assert_eq!(
        index.bind("craft__render_icon", "rev-craft-render_icon"),
        Err(BindError::NotReady {
            id: "craft__render_icon".to_string(),
            readiness: Readiness::Unreachable,
        })
    );
}

#[test]
fn an_unverified_record_cannot_be_bound_and_says_why() {
    let mut unverified = record("files", "read_text");
    unverified.readiness = Readiness::Unverified;
    unverified.readiness_reason = "never discovered on this machine".to_string();
    unverified.schema = None;
    let index = CapabilityIndex::build(vec![unverified]);
    assert_eq!(
        index.bind("files__read_text", ""),
        Err(BindError::NotReady {
            id: "files__read_text".to_string(),
            readiness: Readiness::Unverified,
        })
    );
    let described = index.describe("files__read_text").unwrap();
    assert_eq!(described.readiness, Readiness::Unverified);
    assert_eq!(
        described.readiness_reason,
        "never discovered on this machine"
    );
    assert!(described.schema.is_none());
}

#[test]
fn a_definition_that_changed_is_refused_rather_than_substituted() {
    let first = CapabilityIndex::build(vec![record("files", "read_text")]);
    let described = first.describe("files__read_text").unwrap();
    let mut changed = record("files", "read_text");
    changed.revision = "rev-files-read_text-2".to_string();
    changed.schema = Some(schema(3));
    let second = CapabilityIndex::build(vec![changed]);
    assert_eq!(
        second.bind("files__read_text", &described.revision),
        Err(BindError::StaleRevision {
            id: "files__read_text".to_string(),
            expected: "rev-files-read_text".to_string(),
            current: "rev-files-read_text-2".to_string(),
        })
    );
    // The old catalogue still binds what it described: nothing is rewritten in place.
    first.bind("files__read_text", &described.revision).unwrap();
}

#[test]
fn an_unknown_identity_is_reported_as_unknown() {
    let index = CapabilityIndex::build(vec![record("files", "read_text")]);
    assert_eq!(
        index.describe("files__missing"),
        Err(SearchError::Unknown {
            id: "files__missing".to_string()
        })
    );
    assert_eq!(
        index.bind("files__missing", "rev"),
        Err(BindError::Unknown {
            id: "files__missing".to_string()
        })
    );
}

#[test]
fn a_denied_tool_is_never_offered_but_can_still_be_asked_about() {
    let mut denied = record("mail", "send_message");
    denied.trust = ToolTrust::Deny;
    let index = CapabilityIndex::build(vec![record("files", "read_text"), denied]);

    let offered = index.search(&CapabilityQuery::new("message")).unwrap();
    assert!(offered.matches.is_empty(), "a denied tool was offered");

    let mut including = CapabilityQuery::new("message");
    including.include_denied = true;
    let all = index.search(&including).unwrap();
    assert_eq!(all.matches.len(), 1);
    assert_eq!(all.matches[0].trust, ToolTrust::Deny);

    // Asking about it by identity still answers, so a person can find out why it is not there.
    assert_eq!(
        index.describe("mail__send_message").unwrap().trust,
        ToolTrust::Deny
    );
}

#[test]
fn paging_walks_the_whole_answer_once_and_then_stops() {
    let mut records = Vec::new();
    for index in 0..25 {
        records.push(ready("craft", &format!("render_{index:02}"), &["images"]));
    }
    let index = CapabilityIndex::build(records);
    let mut query = CapabilityQuery::new("render");
    query.limit = 7;
    let mut seen = Vec::new();
    let mut pages = 0;
    loop {
        let page = index.search(&query).unwrap();
        pages += 1;
        assert!(page.matches.len() <= 7);
        assert_eq!(page.total, 25);
        seen.extend(page.matches.iter().map(|entry| entry.id.clone()));
        match page.next {
            Some(cursor) => query.cursor = Some(cursor),
            None => break,
        }
    }
    assert_eq!(seen.len(), 25);
    let mut unique = seen.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), 25, "a record was returned twice");
    assert_eq!(pages, 4);
}

#[test]
fn a_cursor_from_another_catalogue_is_refused() {
    let index = CapabilityIndex::build(vec![
        ready("craft", "render_one", &["images"]),
        ready("craft", "render_two", &["images"]),
        ready("craft", "render_three", &["images"]),
    ]);
    let mut query = CapabilityQuery::new("render");
    query.limit = 1;
    let page = index.search(&query).unwrap();
    let cursor = page.next.expect("a second page");

    // The catalogue grows: the remembered answer would otherwise silently differ.
    let mut records = index.records().to_vec();
    records.push(ready("craft", "render_four", &["images"]));
    let grown = CapabilityIndex::build(records);
    query.cursor = Some(cursor);
    assert!(matches!(
        grown.search(&query),
        Err(SearchError::StaleCursor { .. })
    ));

    // The unchanged catalogue still accepts its own cursor.
    assert!(index.search(&query).is_ok());
}

#[test]
fn a_page_is_bounded_and_a_long_summary_is_shortened() {
    let mut chatty = record("craft", "describe_everything");
    chatty.summary = "é".repeat(400);
    let index = CapabilityIndex::build(vec![chatty]);
    let page = index
        .search(&CapabilityQuery::new("describe_everything"))
        .unwrap();
    assert_eq!(page.matches.len(), 1);
    assert!(page.matches[0].summary.chars().count() <= MAX_SUMMARY_CHARS);

    let mut greedy = CapabilityQuery::new("");
    greedy.limit = 10_000;
    let page = index.search(&greedy).unwrap();
    assert!(page.matches.len() <= MAX_PAGE);
}

#[test]
fn an_oversized_schema_is_refused_instead_of_truncated() {
    let mut huge = record("craft", "render_huge");
    huge.schema = Some(schema(2_000));
    assert!(huge.schema.as_ref().unwrap().len() > MAX_SCHEMA_BYTES);
    let index = CapabilityIndex::build(vec![huge]);
    let described = index.describe("craft__render_huge").unwrap();
    assert!(described.schema_refused);
    assert!(described.schema.is_none());
    assert!(matches!(
        index.bind("craft__render_huge", "rev-craft-render_huge"),
        Err(BindError::SchemaTooLarge { .. })
    ));
}

#[test]
fn discovery_costs_a_fraction_of_injecting_every_schema() {
    for total in [100usize, 1_000] {
        let mut records = Vec::new();
        for index in 0..total {
            let mut entry = record("craft", &format!("tool_{index:03}"));
            entry.summary = format!("Number {index} of the imaginary catalogue, for measurement");
            entry.schema = Some(schema(24));
            records.push(entry);
        }
        let catalogue = CapabilityIndex::build(records);
        let injected = catalogue.full_schema_bytes();
        let page = catalogue.search(&CapabilityQuery::new("tool_042")).unwrap();
        let discovered = serde_json::to_vec(&page).unwrap().len();
        assert_eq!(page.matches[0].id, "craft__tool_042");
        assert!(
            discovered * 20 < injected,
            "at {total} tools the compact page cost {discovered} bytes against {injected} injected"
        );
        let described = catalogue.describe("craft__tool_042").unwrap();
        let one_schema = described.schema.as_ref().unwrap().len();
        assert!(
            discovered + one_schema < injected,
            "at {total} tools search plus one exact schema cost {} bytes against {injected}",
            discovered + one_schema
        );
    }
}

#[test]
fn searching_changes_nothing() {
    let index = CapabilityIndex::build(vec![
        record("files", "read_text"),
        record("craft", "render_icon"),
    ]);
    let before = index.records().to_vec();
    let revision = index.revision().to_string();
    index.search(&CapabilityQuery::new("read")).unwrap();
    index.describe("files__read_text").unwrap();
    index
        .bind("files__read_text", "rev-files-read_text")
        .unwrap();
    assert_eq!(index.records(), before.as_slice());
    assert_eq!(index.revision(), revision);
}

#[test]
fn categories_count_what_the_catalogue_holds() {
    let index = CapabilityIndex::build(vec![
        ready("craft", "render_icon", &["images", "graphics"]),
        ready("craft", "resize_image", &["images"]),
        ready("files", "list_directory", &["filesystem"]),
    ]);
    let categories = index.categories();
    let counts: Vec<(&str, usize)> = categories
        .iter()
        .map(|entry| (entry.name.as_str(), entry.count))
        .collect();
    assert_eq!(counts, [("filesystem", 1), ("graphics", 1), ("images", 2)]);
}

#[test]
fn a_changed_connection_is_a_different_binding() {
    let first = CapabilityIndex::build(vec![record("craft", "render_icon")]);
    let bound = first
        .bind("craft__render_icon", "rev-craft-render_icon")
        .unwrap();
    assert_eq!(bound.configuration.as_deref(), Some("config-craft"));

    // The same tool, discovered through a different client configuration: the definition text
    // happens to be identical, and that is exactly the case a fingerprint must not miss.
    let mut moved = record("craft", "render_icon");
    moved.configuration = Some("config-craft-over-http".to_string());
    let second = CapabilityIndex::build(vec![moved]);
    assert_ne!(first.revision(), second.revision());
    assert_eq!(
        second
            .bind("craft__render_icon", "rev-craft-render_icon")
            .unwrap()
            .configuration
            .as_deref(),
        Some("config-craft-over-http")
    );
}

#[test]
fn families_are_read_from_a_tools_own_words_and_never_invented() {
    assert_eq!(
        infer_categories(&["write_text_file", "Write a text file to a path."]),
        ["filesystem", "documents"]
    );
    // Families overlap on purpose: an icon is drawn and it is also an image.
    assert_eq!(
        infer_categories(&["render_icon", "Draw an icon"]),
        ["images", "graphics"]
    );
    assert_eq!(infer_categories(&["compile_project"]), ["development"]);
    // Nothing recognisable: no category rather than a guess.
    assert!(infer_categories(&["zxqv"]).is_empty());
    assert!(infer_categories(&[""]).is_empty());
}

#[test]
fn search_words_say_what_the_tool_does_without_repeating_its_name() {
    let words = search_words("render_icon", "Draw an SVG icon at a requested size.");
    assert!(!words.contains(&"render".to_string()));
    assert!(!words.contains(&"icon".to_string()));
    assert!(words.contains(&"svg".to_string()));
    assert!(words.contains(&"size".to_string()));
    // A page of description cannot become a page of keywords.
    let huge = "word ".repeat(4_000);
    assert!(search_words("tool", &huge).len() <= 24);
}
