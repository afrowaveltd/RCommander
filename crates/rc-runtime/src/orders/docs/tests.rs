use super::*;
use crate::durable_tasks::{SqliteTaskStore, TaskState};
use crate::orders::*;
use crate::session_store::{SESSION_DATABASE_FILE, profile_identity};
use std::path::PathBuf;
use std::sync::{Arc, Barrier};
use tempfile::TempDir;

struct Fixture {
    dir: TempDir,
    profile_dir: PathBuf,
    #[allow(dead_code)]
    store: SqliteTaskStore,
    service: OrderService,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let profile_dir = dir.path().join("profile");
        std::fs::create_dir_all(&profile_dir).unwrap();
        let profile_id = profile_identity(&profile_dir);
        let store =
            SqliteTaskStore::open_for_profile(profile_dir.join(SESSION_DATABASE_FILE), &profile_id)
                .unwrap();
        let service = OrderService::new(store.clone(), dir.path().join("orders"));
        Self {
            dir,
            profile_dir,
            store,
            service,
        }
    }

    fn owner(&self) -> OrderActor {
        OrderActor::owner()
    }

    fn external(&self, id: &str) -> OrderActor {
        OrderActor::external(id).unwrap()
    }

    fn reopen(&self) -> OrderService {
        let profile_id = profile_identity(&self.profile_dir);
        let store = SqliteTaskStore::open_for_profile(
            self.profile_dir.join(SESSION_DATABASE_FILE),
            &profile_id,
        )
        .unwrap();
        OrderService::new(store, self.dir.path().join("orders"))
    }

    fn create_order_for(
        &self,
        requester: &str,
        title: &str,
        description: &str,
        assignment: &str,
        criteria: Vec<&str>,
        now: i64,
    ) -> OrderDetail {
        self.service
            .create_order(
                &self.owner(),
                CreateOrderRequest {
                    requester_id: Some(requester.into()),
                    title: title.into(),
                    description: description.into(),
                    assignment: assignment.into(),
                    acceptance_criteria: criteria.into_iter().map(str::to_string).collect(),
                },
                now,
            )
            .unwrap()
    }

    fn create_order(
        &self,
        title: &str,
        description: &str,
        assignment: &str,
        criteria: Vec<&str>,
        now: i64,
    ) -> OrderDetail {
        self.create_order_for(
            "customer.docs",
            title,
            description,
            assignment,
            criteria,
            now,
        )
    }

    fn activate(&self, order_id: &str, now: i64) {
        self.service
            .activate_order(&self.owner(), order_id, now)
            .unwrap();
    }

    fn invite(&self, order_id: &str, principal: &str, role: OrderRole, now: i64) {
        self.service
            .invite_participant(
                &self.owner(),
                order_id,
                InviteParticipantRequest {
                    principal_id: principal.into(),
                    role,
                    capabilities: None,
                },
                now,
            )
            .unwrap();
    }

    fn read(&self, actor: &OrderActor, order_id: &str, key: &str) -> OrderDocumentView {
        self.service
            .read_document(actor, order_id, key, None, 1_800_000_000)
            .unwrap()
    }

    fn revision(&self, actor: &OrderActor, order_id: &str, key: &str) -> u64 {
        self.read(actor, order_id, key)
            .summary
            .artifact_revision
            .unwrap() as u64
    }

    fn db(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.profile_dir.join(SESSION_DATABASE_FILE)).unwrap()
    }

    fn artifact_count(&self, order_id: &str, path: &str) -> i64 {
        self.db()
            .query_row(
                "SELECT COUNT(*) FROM order_artifacts WHERE order_id = ?1 AND path = ?2",
                rusqlite::params![order_id, path],
                |row| row.get(0),
            )
            .unwrap()
    }

    fn event_kinds(&self, order_id: &str) -> Vec<String> {
        self.service
            .events(
                &self.owner(),
                order_id,
                &OrderEventQuery {
                    after_seq: 0,
                    limit: Some(200),
                },
            )
            .unwrap()
            .events
            .into_iter()
            .map(|event| event.kind)
            .collect()
    }

    fn purge_documents(&self, order_id: &str, keys: Option<&[&str]>) {
        let conn = self.db();
        let definitions: Vec<&OrderDocumentDefinition> =
            super::templates::ORDER_DOCUMENT_DEFINITIONS
                .iter()
                .filter(|definition| keys.is_none_or(|list| list.contains(&definition.key)))
                .collect();
        for definition in definitions {
            conn.execute(
                "DELETE FROM order_documents WHERE order_id = ?1 AND doc_key = ?2",
                rusqlite::params![order_id, definition.key],
            )
            .unwrap();
            conn.execute(
                "DELETE FROM order_artifact_revisions WHERE artifact_id IN \
                 (SELECT id FROM order_artifacts WHERE order_id = ?1 AND path = ?2)",
                rusqlite::params![order_id, definition.path],
            )
            .unwrap();
            conn.execute(
                "DELETE FROM order_artifacts WHERE order_id = ?1 AND path = ?2",
                rusqlite::params![order_id, definition.path],
            )
            .unwrap();
            let file = self
                .service
                .drawer_root(order_id)
                .unwrap()
                .join(definition.path);
            let _ = std::fs::remove_file(file);
        }
    }
}

fn doc_by_key<'a>(docs: &'a [OrderDocumentSummary], key: &str) -> &'a OrderDocumentSummary {
    docs.iter().find(|doc| doc.doc_key == key).unwrap()
}

fn tamper_block(content: &str, block_id: &str, new_inner: &str) -> String {
    let block = super::markdown::parse_managed_blocks(content)
        .unwrap()
        .into_iter()
        .find(|block| block.id == block_id)
        .unwrap();
    let mut out = String::new();
    out.push_str(&content[..block.start]);
    out.push_str(&super::markdown::render_managed_block(block_id, new_inner));
    out.push_str(&content[block.end..]);
    out
}

fn remove_block(content: &str, block_id: &str) -> String {
    let block = super::markdown::parse_managed_blocks(content)
        .unwrap()
        .into_iter()
        .find(|block| block.id == block_id)
        .unwrap();
    format!("{}{}", &content[..block.start], &content[block.end..])
}

#[test]
fn first_initialization_creates_essentials_by_variant_without_optional_clutter() {
    let fx = Fixture::new();
    let software = fx.create_order(
        "Fix Rust build",
        "Repair the Rust source code build failure.",
        "Fixing the Rust repository build and add unit tests for the parser.",
        vec!["cargo test passes", "No compiler warnings"],
        1_800_000_000,
    );
    let id = software.order.id.clone();
    let docs = fx.service.list_documents(&fx.owner(), &id).unwrap();
    assert_eq!(docs.len(), 10);
    for key in [
        "assignment",
        "implementation_plan",
        "implementation_status",
        "decisions",
        "issues",
        "development_handoff",
        "test_plan",
    ] {
        let doc = doc_by_key(&docs, key);
        assert_eq!(doc.availability, DocumentAvailability::Available, "{key}");
        assert_eq!(doc.template_version, Some(1), "{key}");
        assert_eq!(
            doc.template_variant,
            Some(DocumentTemplateVariant::Software)
        );
        assert!(doc.editable);
        assert!(doc.essential_for_variant);
        let file = fx.service.drawer_root(&id).unwrap().join(&doc.path);
        assert!(file.exists(), "missing drawer document {file:?}");
        assert_eq!(fx.artifact_count(&id, &doc.path), 1, "{key}");
    }
    for key in ["readme", "change_log", "impact_analysis"] {
        let doc = doc_by_key(&docs, key);
        assert_eq!(doc.availability, DocumentAvailability::NotCreated, "{key}");
        assert_eq!(doc.template_version, None);
        assert!(!doc.essential_for_variant);
    }
    let assignment = fx.read(&fx.owner(), &id, "assignment");
    assert!(assignment.content.contains("Fix Rust build"));
    assert!(
        assignment
            .content
            .contains("Fixing the Rust repository build")
    );
    assert!(assignment.content.contains("cargo test passes"));
    assert!(assignment.content.contains("r1"));
    assert!(
        assignment
            .content
            .contains("<!-- rcommander:managed:begin block=\"assignment\" -->")
    );
    assert!(assignment.content.contains("## Constraints"));
    let plan = fx.read(&fx.owner(), &id, "implementation_plan");
    assert!(plan.content.contains("Architecture and files"));
    assert!(plan.content.contains("Verification gates"));
    assert!(plan.summary.stale_blocks.is_empty());
    assert!(
        fx.service
            .list_artifacts(&fx.owner(), &id)
            .unwrap()
            .is_empty()
    );
    assert!(software.artifacts.is_empty());
    let events = fx.event_kinds(&id);
    assert_eq!(
        events
            .iter()
            .filter(|kind| kind.as_str() == "document_initialized")
            .count(),
        7
    );
    assert!(events.iter().all(|kind| kind != "task_created"));

    let translation = fx.create_order(
        "Translate the handbook",
        "Czech translation of the staff handbook with a glossary.",
        "Translate the handbook into Czech and keep terminology consistent.",
        vec!["Terminology reviewed"],
        1_800_000_010,
    );
    let tid = translation.order.id.clone();
    let tdocs = fx.service.list_documents(&fx.owner(), &tid).unwrap();
    for key in [
        "assignment",
        "implementation_plan",
        "implementation_status",
        "decisions",
        "issues",
        "development_handoff",
    ] {
        assert_eq!(
            doc_by_key(&tdocs, key).availability,
            DocumentAvailability::Available,
            "{key}"
        );
        assert_eq!(
            doc_by_key(&tdocs, key).template_variant,
            Some(DocumentTemplateVariant::Translation)
        );
    }
    assert_eq!(
        doc_by_key(&tdocs, "test_plan").availability,
        DocumentAvailability::NotCreated
    );
    assert_eq!(
        doc_by_key(&tdocs, "test_plan").requirement,
        OrderDocumentRequirement::EssentialForSoftware
    );
    let tplan = fx.read(&fx.owner(), &tid, "implementation_plan");
    assert!(tplan.content.contains("Glossary and terminology"));
    assert!(tplan.content.contains("Translation approach"));
    assert!(!tplan.content.contains("Architecture and files"));
}

#[test]
fn repeated_initialization_is_idempotent_and_preserves_manual_and_user_content() {
    let fx = Fixture::new();
    let order = fx.create_order(
        "Organize community event",
        "Plan a small neighbourhood gathering.",
        "Prepare a schedule and a simple budget.",
        vec![],
        1_800_010_000,
    );
    let id = order.order.id.clone();
    fx.activate(&id, 1_800_010_001);
    let view = fx.read(&fx.owner(), &id, "assignment");
    let rev = view.summary.artifact_revision.unwrap() as u64;
    let edited = format!(
        "{}\n## Participant notes\n\nNever overwrite this handwritten note with `unicode ✓`.\n",
        view.content
    );
    let written = fx
        .service
        .write_document(
            &fx.owner(),
            &id,
            "assignment",
            &edited,
            rev,
            None,
            1_800_010_002,
        )
        .unwrap();
    assert!(
        written
            .content
            .contains("Never overwrite this handwritten note")
    );
    assert_eq!(written.summary.artifact_revision, Some(rev as u32 + 1));
    let record_before = fx
        .service
        .document_record_for_test(&id, "assignment")
        .unwrap()
        .unwrap();
    let events_before = fx.event_kinds(&id).len();
    for ts in [1_800_010_003, 1_800_010_004] {
        fx.service
            .initialize_documents(&fx.owner(), &id, None, ts)
            .unwrap();
    }
    assert_eq!(fx.artifact_count(&id, "Assignment.md"), 1);
    assert_eq!(
        fx.service
            .document_record_for_test(&id, "assignment")
            .unwrap()
            .unwrap()
            .record_revision,
        record_before.record_revision
    );
    assert_eq!(fx.event_kinds(&id).len(), events_before);
    let after = fx.read(&fx.owner(), &id, "assignment");
    assert!(
        after
            .content
            .contains("Never overwrite this handwritten note")
    );
    fx.service
        .write_artifact(
            &fx.owner(),
            &id,
            WriteArtifactRequest {
                path: "notes/my own file.md".into(),
                content: "Participant-created document; leave alone.\n".into(),
                expected_revision: 0,
                summary: None,
            },
            1_800_010_005,
        )
        .unwrap();
    fx.service
        .initialize_documents(&fx.owner(), &id, None, 1_800_010_006)
        .unwrap();
    fx.service
        .sync_documents(&fx.owner(), &id, 1_800_010_007)
        .unwrap();
    let custom = fx
        .service
        .read_artifact(
            &fx.owner(),
            &id,
            "notes/my own file.md",
            None,
            1_800_010_008,
        )
        .unwrap();
    assert_eq!(
        custom.content,
        "Participant-created document; leave alone.\n"
    );
    let artifacts = fx.service.list_artifacts(&fx.owner(), &id).unwrap();
    assert_eq!(artifacts.len(), 1);
    assert_eq!(artifacts[0].path, "notes/my own file.md");
}

#[test]
fn partial_initialization_restart_missing_recovery_and_intentional_removal() {
    let fx = Fixture::new();
    let order = fx.create_order(
        "Organize a small library",
        "Catalogue the books.",
        "Prepare a catalogue and shelves plan.",
        vec![],
        1_800_020_000,
    );
    let id = order.order.id.clone();
    fx.purge_documents(&id, None);
    assert!(
        fx.service
            .list_documents(&fx.owner(), &id)
            .unwrap()
            .iter()
            .all(|doc| doc.availability == DocumentAvailability::NotCreated)
    );
    let partial = fx
        .service
        .initialize_documents_internal(
            &fx.owner(),
            &id,
            Some(DocumentTemplateVariant::General),
            1_800_020_001,
            Some(2),
        )
        .unwrap();
    let available: Vec<&str> = partial
        .iter()
        .filter(|doc| doc.availability == DocumentAvailability::Available)
        .map(|doc| doc.doc_key.as_str())
        .collect();
    assert_eq!(available, vec!["assignment", "implementation_plan"]);
    let first_content = fx.read(&fx.owner(), &id, "assignment").content;
    let first_rev = fx
        .read(&fx.owner(), &id, "assignment")
        .summary
        .artifact_revision;
    let reopened = fx.reopen();
    let completed = reopened
        .initialize_documents(
            &fx.owner(),
            &id,
            Some(DocumentTemplateVariant::General),
            1_800_020_002,
        )
        .unwrap();
    assert_eq!(completed.len(), 10);
    for key in [
        "assignment",
        "implementation_plan",
        "implementation_status",
        "decisions",
        "issues",
        "development_handoff",
    ] {
        assert_eq!(
            doc_by_key(&completed, key).availability,
            DocumentAvailability::Available,
            "{key}"
        );
    }
    let first_after = reopened
        .read_document(&fx.owner(), &id, "assignment", None, 1_800_020_003)
        .unwrap();
    assert_eq!(first_after.content, first_content);
    assert_eq!(first_after.summary.artifact_revision, first_rev);
    assert_eq!(fx.artifact_count(&id, "Assignment.md"), 1);
    let drawer_file = fx.service.drawer_root(&id).unwrap().join("Assignment.md");
    std::fs::remove_file(&drawer_file).unwrap();
    let repaired = fx.read(&fx.owner(), &id, "assignment");
    assert_eq!(repaired.content, first_content);
    assert!(drawer_file.exists());
    // Build an active metadata record whose artifact row/file vanished unexpectedly.
    fx.purge_documents(&id, Some(&["implementation_status"]));
    fx.service
        .initialize_documents(&fx.owner(), &id, None, 1_800_020_004)
        .unwrap();
    let conn = fx.db();
    conn.execute(
        "DELETE FROM order_artifact_revisions WHERE artifact_id IN \
         (SELECT id FROM order_artifacts WHERE order_id = ?1 AND path = 'ImplementationStatus.md')",
        [&id],
    )
    .unwrap();
    conn.execute(
        "DELETE FROM order_artifacts WHERE order_id = ?1 AND path = 'ImplementationStatus.md'",
        [&id],
    )
    .unwrap();
    drop(conn);
    let _ = std::fs::remove_file(
        fx.service
            .drawer_root(&id)
            .unwrap()
            .join("ImplementationStatus.md"),
    );
    let docs = fx.service.list_documents(&fx.owner(), &id).unwrap();
    assert_eq!(
        doc_by_key(&docs, "implementation_status").availability,
        DocumentAvailability::MissingUnexpectedly
    );
    fx.service
        .initialize_documents(&fx.owner(), &id, None, 1_800_020_005)
        .unwrap();
    let status_doc = fx.read(&fx.owner(), &id, "implementation_status");
    assert_eq!(
        status_doc.summary.availability,
        DocumentAvailability::Available
    );
    assert!(status_doc.content.contains("block=\"status\""));
    assert!(
        fx.event_kinds(&id)
            .iter()
            .any(|kind| kind == "document_recovered")
    );
    fx.service
        .create_document(&fx.owner(), &id, "readme", None, 1_800_020_006)
        .unwrap();
    let summary = fx
        .service
        .remove_document(
            &fx.owner(),
            &id,
            "readme",
            Some("Not needed for this small order".into()),
            1_800_020_007,
        )
        .unwrap();
    assert_eq!(
        summary.availability,
        DocumentAvailability::RemovedIntentionally
    );
    fx.service
        .initialize_documents(&fx.owner(), &id, None, 1_800_020_008)
        .unwrap();
    let docs = fx.service.list_documents(&fx.owner(), &id).unwrap();
    assert_eq!(
        doc_by_key(&docs, "readme").availability,
        DocumentAvailability::RemovedIntentionally
    );
    assert_eq!(
        fx.service
            .read_document(&fx.owner(), &id, "readme", None, 1_800_020_009)
            .unwrap_err()
            .code(),
        "order_document_removed"
    );
    fx.service
        .create_document(&fx.owner(), &id, "readme", None, 1_800_020_010)
        .unwrap();
    assert_eq!(fx.artifact_count(&id, "README.md"), 1);
    assert_eq!(
        fx.service
            .remove_document(&fx.owner(), &id, "assignment", None, 1_800_020_011)
            .unwrap_err()
            .code(),
        "order_document_required"
    );
}

#[test]
fn concurrent_initialization_and_concurrent_document_writes_do_not_corrupt_or_lose_changes() {
    let fx = Fixture::new();
    let order = fx.create_order(
        "General office move",
        "Move the small office.",
        "Coordinate packing and moving.",
        vec![],
        1_800_030_000,
    );
    let id = order.order.id.clone();
    fx.purge_documents(&id, None);
    // Sample the existing event baseline before workers start; sampling while concurrent
    // initialization is already writing makes the expected count depend on scheduling.
    let initialized_before = fx
        .event_kinds(&id)
        .iter()
        .filter(|kind| matches!(kind.as_str(), "document_initialized" | "document_adopted"))
        .count();
    let barrier = Arc::new(Barrier::new(2));
    let mut handles = Vec::new();
    for index in 0..2 {
        let service = fx.service.clone();
        let barrier = barrier.clone();
        let owner = fx.owner();
        let order_id = id.clone();
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            service.initialize_documents(
                &owner,
                &order_id,
                Some(DocumentTemplateVariant::General),
                1_800_030_001 + index,
            )
        }));
    }
    for handle in handles {
        assert!(handle.join().unwrap().is_ok());
    }
    let docs = fx.service.list_documents(&fx.owner(), &id).unwrap();
    for key in [
        "assignment",
        "implementation_plan",
        "implementation_status",
        "decisions",
        "issues",
        "development_handoff",
    ] {
        assert_eq!(
            doc_by_key(&docs, key).availability,
            DocumentAvailability::Available,
            "{key}"
        );
        assert_eq!(fx.artifact_count(&id, &doc_by_key(&docs, key).path), 1);
    }
    assert_eq!(
        fx.event_kinds(&id)
            .iter()
            .filter(|kind| matches!(kind.as_str(), "document_initialized" | "document_adopted"))
            .count(),
        initialized_before + 6,
        "concurrent initialization may emit document_initialized or document_adopted per document; count every legitimate kind"
    );
    let barrier = Arc::new(Barrier::new(2));
    let mut handles = Vec::new();
    for index in 0..2 {
        let service = fx.service.clone();
        let barrier = barrier.clone();
        let owner = fx.owner();
        let order_id = id.clone();
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            service.create_document(
                &owner,
                &order_id,
                "readme",
                Some(DocumentTemplateVariant::General),
                1_800_030_010 + index,
            )
        }));
    }
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(fx.artifact_count(&id, "README.md"), 1);
    assert_eq!(
        fx.service
            .list_documents(&fx.owner(), &id)
            .unwrap()
            .iter()
            .filter(|doc| doc.doc_key == "readme"
                && doc.availability == DocumentAvailability::Available)
            .count(),
        1
    );
    fx.activate(&id, 1_800_030_020);
    let view = fx.read(&fx.owner(), &id, "assignment");
    let rev = view.summary.artifact_revision.unwrap() as u64;
    let content_a = format!("{}\nEdit from participant A.\n", view.content);
    let content_b = format!("{}\nEdit from participant B.\n", view.content);
    let barrier = Arc::new(Barrier::new(2));
    let mut handles = Vec::new();
    for (index, content) in [(0, content_a.clone()), (1, content_b.clone())] {
        let service = fx.service.clone();
        let barrier = barrier.clone();
        let owner = fx.owner();
        let order_id = id.clone();
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            service.write_document(
                &owner,
                &order_id,
                "assignment",
                &content,
                rev,
                Some("concurrent edit".into()),
                1_800_030_021 + index,
            )
        }));
    }
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    let loser = results.iter().find(|result| result.is_err()).unwrap();
    assert_eq!(
        loser.as_ref().unwrap_err().code(),
        "order_artifact_conflict"
    );
    let final_view = fx.read(&fx.owner(), &id, "assignment");
    assert_eq!(
        final_view.content.contains("Edit from participant A."),
        results[0].is_ok()
    );
    assert_eq!(
        final_view.content.contains("Edit from participant B."),
        results[1].is_ok()
    );
    assert!(
        !final_view
            .content
            .contains("Edit from participant A.\nEdit from participant B.")
    );
}

#[test]
fn structured_state_syncs_into_managed_blocks_and_keeps_editable_sections() {
    let fx = Fixture::new();
    let order = fx.create_order(
        "Implement Rust importer",
        "Import legacy records into the new storage.",
        "Implement the Rust importer, parser tests and evidence.",
        vec!["All parser tests pass"],
        1_800_040_000,
    );
    let id = order.order.id.clone();
    fx.activate(&id, 1_800_040_001);
    let worker = fx.external("agent.docs.worker");
    fx.invite(&id, "agent.docs.worker", OrderRole::Worker, 1_800_040_002);
    let status = fx.read(&fx.owner(), &id, "implementation_status");
    let rev = status.summary.artifact_revision.unwrap() as u64;
    let edited = format!(
        "{}\n## Progress notes\n\nKEEP_THIS_EDITABLE_NOTE\n",
        status.content
    );
    fx.service
        .write_document(
            &fx.owner(),
            &id,
            "implementation_status",
            &edited,
            rev,
            None,
            1_800_040_003,
        )
        .unwrap();
    let decision = fx
        .service
        .add_decision(
            &worker,
            &id,
            AddDecisionRequest {
                title: "Keep the legacy identifier".into(),
                body: "Retain the old identifier as a stable external key.".into(),
                alternatives: Some("Re-number all records".into()),
                unresolved: Some("Storage lead wants a second opinion".into()),
            },
            1_800_040_004,
        )
        .unwrap();
    let decisions = fx.read(&fx.owner(), &id, "decisions");
    assert!(decisions.content.contains(&decision.id));
    assert!(decisions.content.contains("Keep the legacy identifier"));
    assert!(decisions.content.contains("Re-number all records"));
    assert!(
        decisions
            .content
            .contains("Storage lead wants a second opinion")
    );
    let question = fx
        .service
        .add_issue(
            &worker,
            &id,
            AddIssueRequest {
                kind: OrderIssueKind::Question,
                title: "Which date format is canonical?".into(),
                body: "Records contain both ISO and local dates.".into(),
                what_attempted: Some("Compared ten sample rows".into()),
                prevents_progress: None,
                evidence: Some("artifact:notes/samples.txt".into()),
                assistance_needed: Some("Requester confirmation".into()),
                alternatives: Some("Parse both formats with a flag".into()),
                owner_id: Some("customer.docs".into()),
            },
            1_800_040_005,
        )
        .unwrap();
    let blocker = fx
        .service
        .add_issue(
            &worker,
            &id,
            AddIssueRequest {
                kind: OrderIssueKind::Blocker,
                title: "Legacy archive is unreadable".into(),
                body: "The supplied archive fails checksum validation.".into(),
                what_attempted: Some("Tried two extraction tools".into()),
                prevents_progress: Some("Cannot inspect remaining records".into()),
                evidence: Some("artifact:evidence/archive-check.txt".into()),
                assistance_needed: Some("Fresh copy of the archive from the requester".into()),
                alternatives: Some("Proceed with the partial sample".into()),
                owner_id: None,
            },
            1_800_040_006,
        )
        .unwrap();
    let issues_doc = fx.read(&fx.owner(), &id, "issues");
    assert!(issues_doc.content.contains(&question.id));
    assert!(issues_doc.content.contains(&blocker.id));
    assert!(issues_doc.content.contains("What was attempted"));
    assert!(
        issues_doc
            .content
            .contains("Cannot inspect remaining records")
    );
    assert!(issues_doc.content.contains("Alternative approaches"));
    let detail = fx.service.get_order(&fx.owner(), &id).unwrap();
    assert_eq!(detail.order.state, OrderState::Active);
    assert!(detail.order.outcome.is_none());
    assert!(
        fx.event_kinds(&id)
            .iter()
            .any(|kind| kind == "blocker_reported")
    );
    let answered = fx
        .service
        .set_issue_status(
            &fx.owner(),
            &id,
            &question.id,
            1,
            OrderIssueStatus::Answered,
            Some("ISO-8601 UTC is canonical".into()),
            1_800_040_007,
        )
        .unwrap();
    assert_eq!(answered.status, OrderIssueStatus::Answered);
    let closed = fx
        .service
        .set_issue_status(
            &fx.owner(),
            &id,
            &question.id,
            answered.record_revision,
            OrderIssueStatus::Closed,
            Some("No further discussion needed".into()),
            1_800_040_008,
        )
        .unwrap();
    assert_eq!(closed.status, OrderIssueStatus::Closed);
    assert_eq!(
        fx.service
            .set_issue_status(
                &fx.owner(),
                &id,
                &question.id,
                closed.record_revision,
                OrderIssueStatus::Resolved,
                Some("no".into()),
                1_800_040_009
            )
            .unwrap_err()
            .code(),
        "order_issue_invalid_transition"
    );
    let resolved = fx
        .service
        .set_issue_status(
            &fx.owner(),
            &id,
            &blocker.id,
            1,
            OrderIssueStatus::Resolved,
            Some("Requester supplied a readable archive".into()),
            1_800_040_010,
        )
        .unwrap();
    assert_eq!(resolved.status, OrderIssueStatus::Resolved);
    let list = fx.service.list_issues(&fx.owner(), &id).unwrap();
    assert_eq!(list.open_questions, 0);
    assert_eq!(list.open_blockers, 0);
    let issues_doc = fx.read(&fx.owner(), &id, "issues");
    assert!(issues_doc.content.contains("ISO-8601 UTC is canonical"));
    assert!(
        issues_doc
            .content
            .contains("Requester supplied a readable archive")
    );
    let task = fx
        .service
        .submit_task(
            &worker,
            &id,
            SubmitTaskRequest {
                title: "Parser implementation".into(),
                objective: "Implement parser and record tests.".into(),
                task_type: None,
                domain: None,
                responsible_worker_id: None,
                parent_task_id: None,
            },
            1_800_040_011,
        )
        .unwrap();
    let task_id = task.task.as_ref().unwrap().id.clone();
    let ready = fx
        .service
        .transition_task(
            &worker,
            &id,
            &task_id,
            1,
            TaskState::Ready,
            None,
            1_800_040_012,
        )
        .unwrap();
    let running = fx
        .service
        .transition_task(
            &worker,
            &id,
            &task_id,
            ready.task.as_ref().unwrap().record_revision,
            TaskState::Running,
            None,
            1_800_040_013,
        )
        .unwrap();
    let evidence = fx
        .service
        .record_task_evidence(
            &worker,
            &id,
            &task_id,
            RecordTaskEvidenceRequest {
                kind: "test_output".into(),
                label: "Parser regression suite".into(),
                summary: Some("48 parser tests passed".into()),
                location_ref: Some("artifact:evidence/parser-tests.txt".into()),
                digest: Some("sha256:fixture".into()),
                size_bytes: Some(2048),
            },
            1_800_040_014,
        )
        .unwrap();
    let completed = fx
        .service
        .transition_task(
            &worker,
            &id,
            &task_id,
            running.task.as_ref().unwrap().record_revision,
            TaskState::Failed,
            Some("parser experiment failed on one fixture".into()),
            1_800_040_015,
        )
        .unwrap();
    assert_eq!(completed.task.as_ref().unwrap().state, TaskState::Failed);
    let doc_before_evidence = fx.read(&fx.owner(), &id, "implementation_status");
    assert!(doc_before_evidence.content.contains(&task_id));
    let status_doc = fx.read(&fx.owner(), &id, "implementation_status");
    assert!(status_doc.content.contains("KEEP_THIS_EDITABLE_NOTE"));
    assert!(status_doc.content.contains(&evidence.evidence.id));
    assert!(status_doc.content.contains("48 parser tests passed"));
    let test_plan = fx.read(&fx.owner(), &id, "test_plan");
    assert!(test_plan.content.contains(&evidence.evidence.id));
    assert!(test_plan.content.contains("Parser regression suite"));
    fx.service
        .create_document(&fx.owner(), &id, "change_log", None, 1_800_040_016)
        .unwrap();
    let change = fx
        .service
        .request_assignment_change(
            &worker,
            &id,
            AssignmentChangeRequest {
                title: "Importer with archive support".into(),
                description: "Extend scope with archive support.".into(),
                assignment: "Implement importer plus archive reader.".into(),
                reason: "Requester supplied archive format".into(),
                acceptance_criteria: Some(vec!["Archive reader tests pass".into()]),
            },
            1_800_040_017,
        )
        .unwrap();
    let accepted = fx
        .service
        .accept_assignment_change(
            &fx.owner(),
            &id,
            &change.id,
            Some(
                fx.service
                    .get_order(&fx.owner(), &id)
                    .unwrap()
                    .order
                    .record_revision,
            ),
            1_800_040_018,
        )
        .unwrap();
    assert_eq!(accepted.order.current_assignment_revision, 2);
    let assignment = fx.read(&fx.owner(), &id, "assignment");
    assert!(assignment.content.contains("Importer with archive support"));
    assert!(assignment.content.contains("Archive reader tests pass"));
    assert!(assignment.content.contains("Original assignment (r1)"));
    let change_log = fx.read(&fx.owner(), &id, "change_log");
    assert!(change_log.content.contains("r2"));
    assert!(change_log.content.contains(&change.id));
    assert!(
        change_log
            .content
            .contains("Requester supplied archive format")
    );
    let checkpoint = fx
        .service
        .checkpoint(
            &worker,
            &id,
            "Checkpoint before replacement".into(),
            Some("Resume archive reader tests".into()),
            1_800_040_019,
        )
        .unwrap();
    let handoff_doc = fx.read(&fx.owner(), &id, "development_handoff");
    assert!(handoff_doc.content.contains(&checkpoint.id));
    assert!(handoff_doc.content.contains("Resume archive reader tests"));
    assert!(handoff_doc.content.contains("`failed` 1"));
    let report = fx
        .service
        .sync_documents(&fx.owner(), &id, 1_800_040_020)
        .unwrap();
    assert_eq!(report.changed_documents, 0);
    assert_eq!(report.total_open_conflicts, 0);
    let decisions_after = fx.read(&fx.owner(), &id, "decisions");
    assert!(decisions_after.summary.stale_blocks.is_empty());
}

#[test]
fn external_managed_edit_conflict_reconciliation_keep_manual_and_template_upgrade() {
    let fx = Fixture::new();
    let order = fx.create_order(
        "Build a Rust CLI",
        "Create a small command line tool.",
        "Implement the Rust CLI and tests.",
        vec!["CLI tests pass"],
        1_800_050_000,
    );
    let id = order.order.id.clone();
    fx.activate(&id, 1_800_050_001);
    let view = fx.read(&fx.owner(), &id, "assignment");
    let rev = view.summary.artifact_revision.unwrap() as u64;
    let with_note = format!(
        "{}\n## Notes\n\nEditable participant note survives.\n",
        view.content
    );
    fx.service
        .write_document(
            &fx.owner(),
            &id,
            "assignment",
            &with_note,
            rev,
            None,
            1_800_050_002,
        )
        .unwrap();
    let view = fx.read(&fx.owner(), &id, "assignment");
    let tampered = tamper_block(
        &view.content,
        "assignment",
        "MANUAL EDIT INSIDE MANAGED BLOCK\n",
    );
    fx.service
        .write_artifact(
            &fx.owner(),
            &id,
            WriteArtifactRequest {
                path: "Assignment.md".into(),
                content: tampered,
                expected_revision: view.summary.artifact_revision.unwrap() as u64,
                summary: Some("external editor edit".into()),
            },
            1_800_050_003,
        )
        .unwrap();
    let before_sync = fx.read(&fx.owner(), &id, "assignment");
    assert!(
        before_sync
            .content
            .contains("MANUAL EDIT INSIDE MANAGED BLOCK")
    );
    assert!(
        before_sync
            .content
            .contains("Editable participant note survives.")
    );
    let sync = fx
        .service
        .sync_document(&fx.owner(), &id, "assignment", 1_800_050_004)
        .unwrap();
    assert!(!sync.changed);
    assert_eq!(sync.open_conflicts, 1);
    assert!(sync.preserved_blocks.contains(&"assignment".to_string()));
    assert!(
        fx.event_kinds(&id)
            .iter()
            .any(|kind| kind == "document_sync_conflict")
    );
    let conflicted = fx.read(&fx.owner(), &id, "assignment");
    assert_eq!(conflicted.conflicts.len(), 1);
    assert!(
        conflicted
            .content
            .contains("MANUAL EDIT INSIDE MANAGED BLOCK")
    );
    assert!(
        conflicted
            .content
            .contains("Editable participant note survives.")
    );
    let conflict_id = conflicted.conflicts[0].id.clone();
    let resolved = fx
        .service
        .resolve_document_conflict(
            &fx.owner(),
            &id,
            "assignment",
            &conflict_id,
            DocumentConflictResolution::AcceptGenerated,
            1_800_050_005,
        )
        .unwrap();
    assert!(
        resolved
            .conflicts
            .iter()
            .find(|conflict| conflict.id == conflict_id)
            .unwrap()
            .resolved
    );
    assert!(resolved.content.contains("Build a Rust CLI"));
    assert!(resolved.content.contains("## Reconciled manual notes"));
    assert!(
        resolved
            .content
            .contains("MANUAL EDIT INSIDE MANAGED BLOCK")
    );
    assert!(
        resolved
            .content
            .contains("Editable participant note survives.")
    );
    assert_eq!(resolved.summary.open_conflicts, 0);
    let clean = fx
        .service
        .sync_document(&fx.owner(), &id, "assignment", 1_800_050_006)
        .unwrap();
    assert_eq!(clean.open_conflicts, 0);
    assert!(!clean.changed);

    let view = fx.read(&fx.owner(), &id, "assignment");
    let tampered = tamper_block(&view.content, "assignment", "MANUAL OVERRIDE KEPT\n");
    fx.service
        .write_artifact(
            &fx.owner(),
            &id,
            WriteArtifactRequest {
                path: "Assignment.md".into(),
                content: tampered,
                expected_revision: view.summary.artifact_revision.unwrap() as u64,
                summary: Some("second external edit".into()),
            },
            1_800_050_007,
        )
        .unwrap();
    let sync = fx
        .service
        .sync_document(&fx.owner(), &id, "assignment", 1_800_050_008)
        .unwrap();
    assert_eq!(sync.open_conflicts, 1);
    let view = fx.read(&fx.owner(), &id, "assignment");
    let conflict_id = view
        .conflicts
        .iter()
        .find(|conflict| !conflict.resolved)
        .unwrap()
        .id
        .clone();
    let kept = fx
        .service
        .resolve_document_conflict(
            &fx.owner(),
            &id,
            "assignment",
            &conflict_id,
            DocumentConflictResolution::KeepManual,
            1_800_050_009,
        )
        .unwrap();
    assert!(kept.content.contains("MANUAL OVERRIDE KEPT"));
    assert!(
        kept.summary
            .overridden_blocks
            .contains(&"assignment".to_string())
    );
    let sync = fx
        .service
        .sync_document(&fx.owner(), &id, "assignment", 1_800_050_010)
        .unwrap();
    assert_eq!(sync.open_conflicts, 0);
    assert!(sync.preserved_blocks.contains(&"assignment".to_string()));
    assert!(
        fx.read(&fx.owner(), &id, "assignment")
            .content
            .contains("MANUAL OVERRIDE KEPT")
    );
    let current_rev = fx.revision(&fx.owner(), &id, "assignment");
    let reset = fx
        .service
        .reset_document_block(
            &fx.owner(),
            &id,
            "assignment",
            "assignment",
            current_rev,
            1_800_050_011,
        )
        .unwrap();
    assert!(!reset.content.contains("MANUAL OVERRIDE KEPT"));
    assert!(reset.content.contains("Build a Rust CLI"));
    assert!(reset.summary.overridden_blocks.is_empty());

    let view = fx.read(&fx.owner(), &id, "assignment");
    let external_editable = format!("{}\nEXTERNAL_EDITABLE_NOTE\n", view.content);
    fx.service
        .write_artifact(
            &fx.owner(),
            &id,
            WriteArtifactRequest {
                path: "Assignment.md".into(),
                content: external_editable,
                expected_revision: view.summary.artifact_revision.unwrap() as u64,
                summary: Some("editable-only external edit".into()),
            },
            1_800_050_012,
        )
        .unwrap();
    fx.service
        .pause_order(
            &fx.owner(),
            &id,
            Some("Waiting for review".into()),
            1_800_050_013,
        )
        .unwrap();
    let paused_doc = fx.read(&fx.owner(), &id, "assignment");
    assert!(paused_doc.content.contains("EXTERNAL_EDITABLE_NOTE"));
    assert!(paused_doc.content.contains("Operational state:** `paused`"));
    assert_eq!(paused_doc.summary.open_conflicts, 0);
    fx.service
        .resume_order(&fx.owner(), &id, None, 1_800_050_014)
        .unwrap();

    let status = fx.read(&fx.owner(), &id, "implementation_status");
    let rev = status.summary.artifact_revision.unwrap() as u64;
    let with_custom = format!("{}\nCUSTOM_TEMPLATE_NOTE\n", status.content);
    fx.service
        .write_artifact(
            &fx.owner(),
            &id,
            WriteArtifactRequest {
                path: "ImplementationStatus.md".into(),
                content: with_custom,
                expected_revision: rev,
                summary: Some("custom template note".into()),
            },
            1_800_050_014,
        )
        .unwrap();
    let status = fx.read(&fx.owner(), &id, "implementation_status");
    let without_results = remove_block(&status.content, "results");
    fx.service
        .write_artifact(
            &fx.owner(),
            &id,
            WriteArtifactRequest {
                path: "ImplementationStatus.md".into(),
                content: without_results,
                expected_revision: status.summary.artifact_revision.unwrap() as u64,
                summary: Some("old template without results block".into()),
            },
            1_800_050_015,
        )
        .unwrap();
    fx.service
        .force_template_version_for_test(&id, "implementation_status", 0)
        .unwrap();
    let old = fx.read(&fx.owner(), &id, "implementation_status");
    assert_eq!(old.summary.template_version, Some(0));
    assert!(old.summary.template_update_available);
    assert!(old.content.contains("CUSTOM_TEMPLATE_NOTE"));
    let upgrade_rev = old.summary.artifact_revision.unwrap() as u64;
    let failed_sync = fx
        .service
        .sync_document(&fx.owner(), &id, "implementation_status", 1_800_050_016)
        .unwrap_err();
    assert_eq!(failed_sync.code(), "order_document_markers_invalid");
    let upgraded = fx
        .service
        .upgrade_document_template(
            &fx.owner(),
            &id,
            "implementation_status",
            upgrade_rev,
            1_800_050_017,
        )
        .unwrap();
    assert_eq!(upgraded.summary.template_version, Some(1));
    assert!(!upgraded.summary.template_update_available);
    assert!(upgraded.content.contains("CUSTOM_TEMPLATE_NOTE"));
    assert!(upgraded.content.contains("block=\"results\""));
    assert!(upgraded.content.contains("template=\"1\""));
    assert!(!upgraded.content.contains("template=\"0\""));
}

#[test]
fn permissions_cross_order_unicode_rtl_large_documents_and_no_inference() {
    let fx = Fixture::new();
    let translation = fx.create_order(
        "Překlad příručky — ترجمة الدليل",
        "Czech and Arabic translation with RTL text.",
        "Translate the handbook into Czech and Arabic; preserve Unicode.",
        vec!["Terminology reviewed"],
        1_800_060_000,
    );
    let a_id = translation.order.id.clone();
    let other = fx.create_order_for(
        "customer.beta",
        "Other customer's secret Rust project",
        "OTHER_CUSTOMER_SECRET_DESCRIPTION",
        "Secret other customer assignment.",
        vec![],
        1_800_060_001,
    );
    let b_id = other.order.id.clone();
    fx.activate(&a_id, 1_800_060_002);
    fx.activate(&b_id, 1_800_060_003);
    let owner = fx.owner();
    let worker = fx.external("agent.docs.worker");
    let observer = fx.external("observer.docs");
    let outsider = fx.external("customer.other");
    fx.invite(&a_id, "agent.docs.worker", OrderRole::Worker, 1_800_060_004);
    fx.invite(&a_id, "observer.docs", OrderRole::Observer, 1_800_060_005);
    let observer_docs = fx.service.list_documents(&observer, &a_id).unwrap();
    assert_eq!(observer_docs.len(), 10);
    assert!(observer_docs.iter().all(|doc| !doc.editable));
    assert!(
        fx.service
            .read_document(&observer, &a_id, "assignment", None, 1_800_060_006)
            .is_ok()
    );
    assert!(
        fx.service
            .document_handover_brief(&observer, &a_id, None, 1_800_060_006)
            .is_ok()
    );
    assert!(fx.service.list_issues(&observer, &a_id).is_ok());
    let rev = fx.revision(&owner, &a_id, "assignment");
    let view = fx.read(&owner, &a_id, "assignment");
    assert_eq!(
        fx.service
            .write_document(
                &observer,
                &a_id,
                "assignment",
                &view.content,
                rev,
                None,
                1_800_060_007
            )
            .unwrap_err()
            .code(),
        "order_capability_denied"
    );
    assert_eq!(
        fx.service
            .create_document(&observer, &a_id, "readme", None, 1_800_060_007)
            .unwrap_err()
            .code(),
        "order_capability_denied"
    );
    assert_eq!(
        fx.service
            .sync_document(&observer, &a_id, "assignment", 1_800_060_007)
            .unwrap_err()
            .code(),
        "order_capability_denied"
    );
    assert_eq!(
        fx.service
            .add_issue(
                &observer,
                &a_id,
                AddIssueRequest {
                    kind: OrderIssueKind::Question,
                    title: "Q".into(),
                    body: "Q".into(),
                    what_attempted: None,
                    prevents_progress: None,
                    evidence: None,
                    assistance_needed: None,
                    alternatives: None,
                    owner_id: None,
                },
                1_800_060_007
            )
            .unwrap_err()
            .code(),
        "order_capability_denied"
    );
    for result in [
        fx.service.list_documents(&outsider, &a_id).map(|_| ()),
        fx.service
            .read_document(&outsider, &a_id, "assignment", None, 1_800_060_008)
            .map(|_| ()),
        fx.service.list_issues(&outsider, &b_id).map(|_| ()),
        fx.service.list_documents(&outsider, &b_id).map(|_| ()),
        fx.service
            .document_handover_brief(&outsider, &a_id, None, 1_800_060_008)
            .map(|_| ()),
    ] {
        let error = result.unwrap_err();
        assert_eq!(error.code(), "order_not_found");
        assert!(!error.message().contains("Překlad"));
        assert!(!error.message().contains("OTHER_CUSTOMER"));
    }
    assert!(
        fx.service
            .read_document(&worker, &a_id, "assignment", None, 1_800_060_009)
            .is_ok()
    );
    assert_eq!(
        fx.service
            .read_document(&worker, &b_id, "assignment", None, 1_800_060_009)
            .unwrap_err()
            .code(),
        "order_not_found"
    );
    assert_eq!(
        fx.service
            .list_documents(&worker, &b_id)
            .unwrap_err()
            .code(),
        "order_not_found"
    );
    let view = fx.read(&worker, &a_id, "assignment");
    let unicode = format!(
        "{}\n## Poznámky\n\nČeský text — العربية ترجمة — 中文 — 😀\n",
        view.content
    );
    let written = fx
        .service
        .write_document(
            &worker,
            &a_id,
            "assignment",
            &unicode,
            view.summary.artifact_revision.unwrap() as u64,
            None,
            1_800_060_010,
        )
        .unwrap();
    assert!(
        written
            .content
            .contains("Český text — العربية ترجمة — 中文 — 😀")
    );
    let sync = fx
        .service
        .sync_document(&worker, &a_id, "assignment", 1_800_060_011)
        .unwrap();
    assert_eq!(sync.open_conflicts, 0);
    assert!(
        fx.read(&owner, &a_id, "assignment")
            .content
            .contains("العربية")
    );
    fx.service
        .write_artifact(
            &worker,
            &a_id,
            WriteArtifactRequest {
                path: "poznámky/شرح.md".into(),
                content: "محتوى عربي مع إيموجي 😀\n".into(),
                expected_revision: 0,
                summary: None,
            },
            1_800_060_012,
        )
        .unwrap();
    let artifacts = fx.service.list_artifacts(&owner, &a_id).unwrap();
    assert!(
        artifacts
            .iter()
            .any(|artifact| artifact.path == "poznámky/شرح.md")
    );
    assert!(
        fx.service
            .read_artifact(&owner, &a_id, "poznámky/شرح.md", None, 1_800_060_013)
            .unwrap()
            .content
            .contains("محتوى عربي")
    );
    let export = fx
        .service
        .export_order(&owner, &a_id, 1_800_060_014)
        .unwrap();
    let export_text = serde_json::to_string(&export).unwrap();
    assert!(export_text.contains("Překlad příručky — ترجمة الدليل"));
    assert!(export_text.contains("العربية"));
    assert!(!export_text.contains("OTHER_CUSTOMER_SECRET_DESCRIPTION"));
    assert!(!export_text.contains("Secret other customer assignment"));
    fx.service
        .create_document(&owner, &a_id, "impact_analysis", None, 1_800_060_015)
        .unwrap();
    let impact = fx.read(&owner, &a_id, "impact_analysis");
    let mut large = impact.content;
    large.push_str("\n## Large participant appendix\n\n");
    large.push_str(&"x".repeat(180_000));
    large.push('\n');
    let written = fx
        .service
        .write_document(
            &owner,
            &a_id,
            "impact_analysis",
            &large,
            impact.summary.artifact_revision.unwrap() as u64,
            None,
            1_800_060_016,
        )
        .unwrap();
    assert!(written.content.len() > 180_000);
    let docs = fx.service.list_documents(&owner, &a_id).unwrap();
    let docs_json = serde_json::to_string(&docs).unwrap();
    assert!(docs_json.len() < 50_000);
    assert!(!docs_json.contains("xxxxxx"));
    let section = fx
        .service
        .read_document(
            &owner,
            &a_id,
            "impact_analysis",
            Some("revision_context"),
            1_800_060_017,
        )
        .unwrap();
    assert_eq!(section.section.as_deref(), Some("revision_context"));
    assert!(section.content.len() < MAX_DOCUMENT_SECTION_BYTES);
    let brief = fx
        .service
        .document_handover_brief(&owner, &a_id, None, 1_800_060_018)
        .unwrap();
    assert!(brief.content.len() <= DEFAULT_HANDOVER_BRIEF_BYTES + 300);
    let before_oversize = fx
        .read(&owner, &a_id, "impact_analysis")
        .summary
        .artifact_revision;
    let oversized = "y".repeat(600_000);
    let error = fx
        .service
        .write_document(
            &owner,
            &a_id,
            "impact_analysis",
            &oversized,
            fx.revision(&owner, &a_id, "impact_analysis"),
            None,
            1_800_060_019,
        )
        .unwrap_err();
    assert_eq!(error.code(), "order_invalid_arguments");
    assert_eq!(
        fx.read(&owner, &a_id, "impact_analysis")
            .summary
            .artifact_revision,
        before_oversize
    );
    let detail = fx.service.get_order(&owner, &a_id).unwrap();
    assert!(detail.tasks.is_empty());
    let events = fx.event_kinds(&a_id);
    assert!(!events.iter().any(|kind| {
        kind.contains("inference") || kind.contains("model") || kind == "task_created"
    }));
    assert!(
        !events
            .iter()
            .any(|kind| kind == "order_completed" || kind == "order_cancelled")
    );
}

#[test]
fn handover_continuity_restart_export_and_issue_validation() {
    let fx = Fixture::new();
    let order = fx.create_order(
        "Migrate documentation",
        "Move documents to the new folder structure.",
        "Migrate all docs and record verification evidence.",
        vec!["Link check passes"],
        1_800_070_000,
    );
    let id = order.order.id.clone();
    fx.activate(&id, 1_800_070_001);
    let worker = fx.external("agent.docs.worker");
    let replacement = fx.external("agent.docs.replacement");
    fx.invite(&id, "agent.docs.worker", OrderRole::Worker, 1_800_070_002);
    fx.invite(
        &id,
        "agent.docs.replacement",
        OrderRole::Worker,
        1_800_070_003,
    );
    let task = fx
        .service
        .submit_task(
            &worker,
            &id,
            SubmitTaskRequest {
                title: "Move files".into(),
                objective: "Migrate and verify all links.".into(),
                task_type: None,
                domain: None,
                responsible_worker_id: Some("agent.docs.worker".into()),
                parent_task_id: None,
            },
            1_800_070_004,
        )
        .unwrap();
    let task_id = task.task.as_ref().unwrap().id.clone();
    let ready = fx
        .service
        .transition_task(
            &worker,
            &id,
            &task_id,
            1,
            TaskState::Ready,
            None,
            1_800_070_005,
        )
        .unwrap();
    let running = fx
        .service
        .transition_task(
            &worker,
            &id,
            &task_id,
            ready.task.as_ref().unwrap().record_revision,
            TaskState::Running,
            None,
            1_800_070_006,
        )
        .unwrap();
    fx.service
        .record_task_evidence(
            &worker,
            &id,
            &task_id,
            RecordTaskEvidenceRequest {
                kind: "test_output".into(),
                label: "Link checker".into(),
                summary: Some("All links valid".into()),
                location_ref: Some("artifact:evidence/links.txt".into()),
                digest: None,
                size_bytes: None,
            },
            1_800_070_008,
        )
        .unwrap();
    fx.service
        .transition_task(
            &worker,
            &id,
            &task_id,
            running.task.as_ref().unwrap().record_revision,
            TaskState::Failed,
            Some("link checker fixture failed".into()),
            1_800_070_007,
        )
        .unwrap();
    fx.service
        .write_artifact(
            &worker,
            &id,
            WriteArtifactRequest {
                path: "evidence/links.txt".into(),
                content: "all links valid\n".into(),
                expected_revision: 0,
                summary: Some("link evidence".into()),
            },
            1_800_070_009,
        )
        .unwrap();
    let handoff = fx
        .service
        .handoff(
            &worker,
            &id,
            "agent.docs.replacement",
            "Worker shift ended; drawer is ready".into(),
            Some("Run final export review".into()),
            1_800_070_010,
        )
        .unwrap();
    let doc = fx.read(&worker, &id, "development_handoff");
    let rev = doc.summary.artifact_revision.unwrap() as u64;
    let edited = format!(
        "{}\n## Handover notes\n\nHANDOVER_EDITABLE_NOTE\n",
        doc.content
    );
    fx.service
        .write_document(
            &worker,
            &id,
            "development_handoff",
            &edited,
            rev,
            None,
            1_800_070_011,
        )
        .unwrap();
    let question = fx
        .service
        .add_issue(
            &worker,
            &id,
            AddIssueRequest {
                kind: OrderIssueKind::Question,
                title: "Should old redirects stay?".into(),
                body: "Some external pages still link to old paths.".into(),
                what_attempted: None,
                prevents_progress: None,
                evidence: None,
                assistance_needed: Some("Requester decision".into()),
                alternatives: None,
                owner_id: Some("customer.docs".into()),
            },
            1_800_070_012,
        )
        .unwrap();
    fx.service
        .remove_participant(&fx.owner(), &id, "agent.docs.worker", 1_800_070_013)
        .unwrap();
    assert_eq!(
        fx.service
            .read_document(&worker, &id, "development_handoff", None, 1_800_070_014)
            .unwrap_err()
            .code(),
        "order_not_found"
    );
    let handover = fx
        .service
        .read_document(
            &replacement,
            &id,
            "development_handoff",
            None,
            1_800_070_015,
        )
        .unwrap();
    assert!(handover.content.contains(&handoff.id));
    assert!(
        handover
            .content
            .contains("Worker shift ended; drawer is ready")
    );
    assert!(handover.content.contains("Run final export review"));
    assert!(handover.content.contains("evidence/links.txt"));
    assert!(handover.content.contains("HANDOVER_EDITABLE_NOTE"));
    let section = fx
        .service
        .read_document(
            &replacement,
            &id,
            "development_handoff",
            Some("handoff"),
            1_800_070_015,
        )
        .unwrap();
    assert!(
        section
            .content
            .contains("Worker shift ended; drawer is ready")
    );
    assert!(section.content.len() < MAX_DOCUMENT_SECTION_BYTES);
    let brief = fx
        .service
        .document_handover_brief(&replacement, &id, Some(2_000), 1_800_070_016)
        .unwrap();
    assert!(brief.content.len() <= 2_300);
    assert!(brief.content.contains(&handoff.id));
    assert!(brief.content.contains("Run final export review"));
    assert!(brief.content.contains("evidence/links.txt"));
    let all_docs = fx.service.list_documents(&replacement, &id).unwrap();
    assert_eq!(all_docs.len(), 10);
    let record_before = fx
        .service
        .document_record_for_test(&id, "development_handoff")
        .unwrap()
        .unwrap();
    let reopened = fx.reopen();
    let docs_after = reopened.list_documents(&replacement, &id).unwrap();
    assert_eq!(docs_after.len(), 10);
    assert_eq!(
        doc_by_key(&docs_after, "development_handoff").artifact_revision,
        doc_by_key(&all_docs, "development_handoff").artifact_revision
    );
    let handover_after = reopened
        .read_document(
            &replacement,
            &id,
            "development_handoff",
            None,
            1_800_070_017,
        )
        .unwrap();
    assert!(handover_after.content.contains("HANDOVER_EDITABLE_NOTE"));
    assert!(handover_after.content.contains(&handoff.id));
    let record_after = reopened
        .document_record_for_test(&id, "development_handoff")
        .unwrap()
        .unwrap();
    assert_eq!(record_after.id, record_before.id);
    assert_eq!(
        record_after.last_synced_revision,
        record_before.last_synced_revision
    );
    assert_eq!(
        handover_after.summary.artifact_revision,
        Some(record_after.last_synced_revision)
    );
    let detail_after = reopened.get_order(&replacement, &id).unwrap();
    assert_eq!(detail_after.order.id, id);
    assert_eq!(detail_after.order.requester_id, "customer.docs");
    assert!(
        detail_after
            .participants
            .iter()
            .any(|p| p.principal_id == "agent.docs.replacement"
                && p.state == ParticipantState::Active)
    );
    assert!(
        !detail_after
            .participants
            .iter()
            .any(|p| p.principal_id == "agent.docs.worker" && p.state == ParticipantState::Active)
    );
    let export = reopened
        .export_order(&replacement, &id, 1_800_070_018)
        .unwrap();
    assert_eq!(export.documents.len(), 10);
    let assignment_export = export
        .documents
        .iter()
        .find(|doc| doc.summary.doc_key == "assignment")
        .unwrap();
    assert_eq!(assignment_export.summary.template_version, Some(1));
    assert!(
        assignment_export
            .content
            .as_deref()
            .unwrap()
            .contains("Migrate documentation")
    );
    let handoff_export = export
        .documents
        .iter()
        .find(|doc| doc.summary.doc_key == "development_handoff")
        .unwrap();
    assert!(
        handoff_export
            .content
            .as_deref()
            .unwrap()
            .contains("HANDOVER_EDITABLE_NOTE")
    );
    assert!(
        export
            .issues
            .iter()
            .any(|issue| issue.id == question.id && issue.status == OrderIssueStatus::Open)
    );
    let stale = fx
        .service
        .set_issue_status(
            &replacement,
            &id,
            &question.id,
            99,
            OrderIssueStatus::Answered,
            Some("answer".into()),
            1_800_070_019,
        )
        .unwrap_err();
    assert_eq!(stale.code(), "order_issue_conflict");
    let no_note = fx
        .service
        .set_issue_status(
            &replacement,
            &id,
            &question.id,
            1,
            OrderIssueStatus::Answered,
            None,
            1_800_070_020,
        )
        .unwrap_err();
    assert_eq!(no_note.code(), "order_invalid_arguments");
    let answered = fx
        .service
        .set_issue_status(
            &replacement,
            &id,
            &question.id,
            1,
            OrderIssueStatus::Answered,
            Some("Keep redirects for six months".into()),
            1_800_070_021,
        )
        .unwrap();
    let closed = fx
        .service
        .set_issue_status(
            &replacement,
            &id,
            &question.id,
            answered.record_revision,
            OrderIssueStatus::Closed,
            Some("Agreed".into()),
            1_800_070_022,
        )
        .unwrap();
    assert_eq!(
        fx.service
            .update_issue(
                &replacement,
                &id,
                &question.id,
                closed.record_revision,
                UpdateIssueRequest {
                    body: Some("edited".into()),
                    ..UpdateIssueRequest::default()
                },
                1_800_070_023
            )
            .unwrap_err()
            .code(),
        "order_issue_closed"
    );
    let reopened_issue = fx
        .service
        .set_issue_status(
            &replacement,
            &id,
            &question.id,
            closed.record_revision,
            OrderIssueStatus::Open,
            Some("Reopened".into()),
            1_800_070_024,
        )
        .unwrap();
    assert_eq!(reopened_issue.status, OrderIssueStatus::Open);
    assert!(reopened_issue.resolved_at.is_none());
}

#[test]
fn interrupted_sync_after_artifact_commit_heals_without_false_conflict() {
    let fx = Fixture::new();
    let order = fx.create_order(
        "Build a Rust recovery fixture",
        "Exercise interrupted document synchronization.",
        "Implement the Rust source code and tests.",
        vec!["Tests pass"],
        1_800_080_000,
    );
    let id = order.order.id.clone();
    fx.activate(&id, 1_800_080_001);
    let status = fx.read(&fx.owner(), &id, "implementation_status");
    let rev = status.summary.artifact_revision.unwrap() as u64;
    let with_note = format!("{}\nCRASH_HEAL_EDITABLE_NOTE\n", status.content);
    fx.service
        .write_document(
            &fx.owner(),
            &id,
            "implementation_status",
            &with_note,
            rev,
            None,
            1_800_080_002,
        )
        .unwrap();
    let record_before = fx
        .service
        .document_record_for_test(&id, "implementation_status")
        .unwrap()
        .unwrap();
    // Pausing triggers an automatic synchronization: artifact AND metadata advance.
    fx.service
        .pause_order(
            &fx.owner(),
            &id,
            Some("paused for crash fixture".into()),
            1_800_080_003,
        )
        .unwrap();
    let synced = fx.read(&fx.owner(), &id, "implementation_status");
    assert!(synced.content.contains("CRASH_HEAL_EDITABLE_NOTE"));
    assert!(synced.content.contains("Operational state:** `paused`"));
    assert_eq!(synced.summary.open_conflicts, 0);
    // Simulate a crash after the artifact commit but before the metadata update by restoring the
    // previous sealed metadata record while the artifact already contains the generated content.
    fx.service
        .overwrite_document_record_for_test(record_before.clone())
        .unwrap();
    let outcome = fx
        .service
        .sync_document(&fx.owner(), &id, "implementation_status", 1_800_080_004)
        .unwrap();
    assert_eq!(outcome.open_conflicts, 0);
    assert!(!outcome.changed);
    let healed = fx.read(&fx.owner(), &id, "implementation_status");
    assert!(healed.content.contains("CRASH_HEAL_EDITABLE_NOTE"));
    assert!(healed.content.contains("Operational state:** `paused`"));
    assert!(
        healed.summary.stale_blocks.is_empty(),
        "{:?}",
        healed.summary
    );
    assert_eq!(healed.summary.open_conflicts, 0);
    let healed_record = fx
        .service
        .document_record_for_test(&id, "implementation_status")
        .unwrap()
        .unwrap();
    assert_ne!(
        healed_record.blocks.get("status").unwrap().generated_sha256,
        record_before.blocks.get("status").unwrap().generated_sha256
    );
    let again = fx
        .service
        .sync_document(&fx.owner(), &id, "implementation_status", 1_800_080_005)
        .unwrap();
    assert!(!again.changed);
    assert_eq!(again.open_conflicts, 0);
}
