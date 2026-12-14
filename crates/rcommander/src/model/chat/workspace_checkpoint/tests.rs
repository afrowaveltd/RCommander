use super::*;
use serde_json::{Value, json};

const ID: &str = "workspace-unit-test";

fn record(version: u32, source: Value, state: &str) -> Value {
    json!({
        "version": version,
        "workspace_id": ID,
        "manifest": "manifest",
        "objective": "Review the checkpoint fixtures",
        "system": "",
        "last_model": "local",
        "cursor": 0,
        "output_tokens": null,
        "state": state,
        "sources": [source]
    })
}

fn source() -> Value {
    json!({
        "relative": "report.odt",
        "size": 8192,
        "fingerprint": "42".repeat(32),
        "encoding": null,
        "changed": false,
        "findings": [{ "start": 0, "end": 2, "text": "Stored finding", "model": "local" }]
    })
}

fn load(data: &Value) -> io::Result<Record> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join(format!("{ID}.json"));
    std::fs::write(&path, serde_json::to_vec(data)?)?;
    Record::load(&path, ID)
}

#[test]
fn legacy_journal_still_counts_and_round_trips_bytes() {
    let data = record(1, source(), "paused");
    let restored = load(&data).expect("a version 1 byte checkpoint is still recoverable");
    assert_eq!(restored.sources[0].confirmed(), 2);
    assert!(!restored.sources[0].complete());
    let saved = serde_json::to_value(restored).unwrap();
    assert_eq!(saved["version"], 1);
    assert_eq!(saved["sources"][0]["size"], 8192);
    assert!(saved["sources"][0].get("measure").is_none());
}

#[test]
fn journal_counts_confirmed_document_units_separately_from_container_size() {
    let mut source = source();
    source["measure"] = json!({
        "kind": "document",
        "layout": { "unit": "sections", "total": 2 }
    });
    let restored = load(&record(2, source, "complete")).unwrap();
    assert_eq!(restored.sources[0].confirmed(), 2);
    assert!(restored.sources[0].complete());
    let saved = serde_json::to_value(restored).unwrap();
    assert_eq!(saved["sources"][0]["size"], 8192);
    assert_eq!(saved["sources"][0]["measure"]["layout"]["unit"], "sections");
}

#[test]
fn journal_rejects_units_outside_layout_and_untyped_document_findings() {
    let mut source = source();
    let mut bad = Vec::new();
    for layout in [
        json!({ "unit": "slides", "total": 1 }),
        json!({ "unit": "bytes", "total": 2 }),
        json!({ "unit": "pages", "total": 0 }),
        Value::Null,
    ] {
        source["measure"] = json!({ "kind": "document", "layout": layout });
        bad.push(record(2, source.clone(), "paused"));
    }
    source["measure"] = json!({ "kind": "document", "layout": { "unit": "sections", "total": 3 } });
    bad.push(record(1, source.clone(), "paused"));
    let mut pending = record(2, source, "interrupted");
    pending["pending"] = json!({ "source": 0, "start": 2, "end": 8192 });
    bad.push(pending);
    for data in bad {
        assert_eq!(
            load(&data).err().unwrap().kind(),
            io::ErrorKind::InvalidData,
            "{data}"
        );
    }
}

/// A cursor is the exact byte of a partially read unit, and it is validated like coverage.
#[test]
fn a_fragment_cursor_is_stored_beside_the_completed_units_and_checked() {
    let mut source = source();
    source["measure"] = json!({
        "kind": "document",
        "layout": { "unit": "sections", "total": 3 }
    });
    source["findings"] = json!([
        { "start": 0, "end": 1, "text": "one", "model": "local" },
        { "start": 1, "end": 2, "text": "two", "model": "local" },
        { "start": 2, "end": 2, "text": "part of three", "model": "local" }
    ]);
    source["cursor"] = json!({ "start": 2, "end": 100, "total": 4000 });
    let restored = load(&record(3, source.clone(), "paused")).expect("a cursor is recoverable");
    assert_eq!(restored.sources[0].confirmed(), 2, "only whole units count");
    assert!(!restored.sources[0].complete());
    let saved = serde_json::to_value(restored).unwrap();
    assert_eq!(saved["version"], 3);
    assert_eq!(saved["sources"][0]["cursor"]["end"], 100);

    // The cursor must describe the unit being read, and that unit must have a partial finding.
    let mut without = source.clone();
    without["findings"] = json!([
        { "start": 0, "end": 1, "text": "one", "model": "local" },
        { "start": 1, "end": 2, "text": "two", "model": "local" }
    ]);
    assert!(load(&record(3, without, "paused")).is_err());
    for cursor in [
        json!({ "start": 2, "end": 2, "total": 4000 }),
        json!({ "start": 2, "end": 5000, "total": 4000 }),
        json!({ "start": 150, "end": 100, "total": 4000 }),
    ] {
        let mut bad = source.clone();
        bad["cursor"] = cursor;
        assert!(load(&record(3, bad, "paused")).is_err());
    }
    // Version 2 promises whole-unit coverage; a cursor needs the version that carries it.
    assert!(load(&record(2, source.clone(), "paused")).is_err());

    // A pending fragment request is an empty span at the confirmed boundary with its flag.
    let mut pending = record(3, source, "paused");
    pending["pending"] = json!({ "source": 0, "start": 2, "end": 2, "fragment": true });
    assert!(load(&pending).is_ok());
}

#[test]
fn an_unopened_document_has_no_claimed_coverage() {
    let mut source = source();
    source["measure"] = json!({ "kind": "document" });
    source["findings"] = json!([]);
    let restored = load(&record(2, source.clone(), "paused")).unwrap();
    assert_eq!(restored.sources[0].confirmed(), 0);
    assert!(!restored.sources[0].complete());
    let mut pending = record(2, source, "interrupted");
    pending["pending"] = json!({ "source": 0, "start": 0, "end": 1 });
    assert!(load(&pending).is_err());
}

#[test]
fn recovery_displays_document_ranges_and_mixed_source_totals_without_byte_labels() {
    let (profile, mut model, _) = super::super::tests::local_tool_model(Vec::new());
    let locales = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
    model.strings = Box::new(crate::i18n::TranslatorStrings::discover(&locales, "en"));
    let mut document = source();
    document["measure"] = json!({
        "kind": "document",
        "layout": { "unit": "sections", "total": 3 }
    });
    let mut data = record(2, document, "interrupted");
    data["pending"] = json!({ "source": 0, "start": 2, "end": 3 });
    let store = Store::open(profile.path(), ID).unwrap();
    let journal = store.path();
    drop(store);
    std::fs::write(&journal, serde_json::to_vec(&data).unwrap()).unwrap();

    let entries = model.workspace_recoveries().unwrap();
    let entry = &entries[0];
    assert!(entry.error.is_none(), "{:?}", entry.error);
    assert_eq!(
        (entry.unit, entry.confirmed, entry.total),
        (AnalysisUnit::Sections, 2, 3)
    );
    assert!(
        entry
            .pending_notice
            .as_deref()
            .unwrap()
            .contains("section 3")
    );
    let inspected = model.inspect_workspace_checkpoint(ID).unwrap();
    assert!(inspected.contains("2 of 3 sections"), "{inspected}");
    assert!(inspected.contains("sections 1–2"), "{inspected}");
    assert!(
        !inspected.contains("bytes") && !inspected.contains("8192"),
        "{inspected}"
    );

    let mut bytes = source();
    bytes["relative"] = json!("notes.txt");
    bytes["size"] = json!(2);
    data["sources"].as_array_mut().unwrap().push(bytes);
    std::fs::write(&journal, serde_json::to_vec(&data).unwrap()).unwrap();
    let mixed = model.workspace_recoveries().unwrap().remove(0);
    assert_eq!(
        (mixed.unit, mixed.confirmed, mixed.total),
        (AnalysisUnit::Sources, 1, 2)
    );
}
