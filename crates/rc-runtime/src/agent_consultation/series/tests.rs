use super::*;
use crate::external_sessions::{ExternalClientClaim, ExternalSessionRequest, ExternalTaskType};
use rc_core::agent_tools::AgentToolPermission;
use serde_json::Value;
use std::sync::{Arc, Barrier};
use tempfile::TempDir;

struct Fixture {
    dir: TempDir,
    profile_id: String,
    store: SqliteTaskStore,
    external: ExternalSessionService,
    service: AgentConsultationService,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let profile_id = "series-fixture-profile".to_string();
        let store = SqliteTaskStore::open_for_profile(
            dir.path().join(crate::session_store::SESSION_DATABASE_FILE),
            &profile_id,
        )
        .unwrap();
        let external = ExternalSessionService::new(
            store.clone(),
            dir.path().join("task-evidence"),
            profile_id.clone(),
        )
        .with_observer(true);
        let service = AgentConsultationService::new(store.clone(), external.clone());
        Self {
            dir,
            profile_id,
            store,
            external,
            service,
        }
    }

    fn restart(&self) -> AgentConsultationService {
        let store = SqliteTaskStore::open_for_profile(
            self.dir
                .path()
                .join(crate::session_store::SESSION_DATABASE_FILE),
            &self.profile_id,
        )
        .unwrap();
        let external = ExternalSessionService::new(
            store.clone(),
            self.dir.path().join("task-evidence"),
            self.profile_id.clone(),
        )
        .with_observer(true);
        AgentConsultationService::new(store, external)
    }

    fn approved_session(&self, suffix: &str, at: i64) -> ExternalSessionCredentials {
        let client_id = format!("client-{suffix}");
        let response = self
            .external
            .request_session(
                ExternalSessionRequest {
                    client: ExternalClientClaim {
                        client_id: client_id.clone(),
                        client_instance_id: format!("{client_id}-instance-1"),
                        display_name: format!("Fixture colleague {suffix}"),
                        transport: "stdio_mcp".into(),
                        logical_agent_id: format!("colleague.{suffix}"),
                        serving_provider_id: Some("fixture-provider".into()),
                        serving_model_id: Some("fixture-model".into()),
                    },
                    requested_permissions: vec![AgentToolPermission::ExternalConsultationReceive],
                    requested_task_types: ExternalTaskType::ALL.to_vec(),
                    requested_duration_seconds: Some(86_400),
                    project_ref: None,
                    workspace_ref: None,
                    requested_task_ids: Vec::new(),
                    note: Some("consultation series fixture".into()),
                },
                at,
            )
            .unwrap();
        let credentials = ExternalSessionCredentials {
            session_id: response["session_id"].as_str().unwrap().to_string(),
            client_id: client_id.clone(),
            client_instance_id: format!("{client_id}-instance-1"),
            client_secret: response["client_secret"].as_str().unwrap().to_string(),
        };
        self.external
            .approve_session(&credentials.session_id, "owner", None, at)
            .unwrap();
        credentials
    }

    fn colleague(&self, suffix: &str, at: i64) -> ExternalSessionCredentials {
        self.approved_session(suffix, at)
    }

    fn series_request(
        &self,
        sessions: &[&ExternalSessionCredentials],
        key: &str,
        title: &str,
    ) -> CreateSeriesRequest {
        CreateSeriesRequest {
            initiator_agent_id: "owner".into(),
            title: title.into(),
            question: "Which hypothesis explains the fixture evidence?".into(),
            participant_session_ids: sessions
                .iter()
                .map(|session| session.session_id.clone())
                .collect(),
            owner_participates: false,
            mode: RoundMode::Independent,
            context_refs: vec!["fixture://context/history".into()],
            evidence_refs: vec!["evidence:fixture-doc-1".into()],
            deadline_in_seconds: Some(3_600),
            round_limits: RoundLimits::default(),
            limits: SeriesLimits::default(),
            language: Some("en".into()),
            idempotency_key: key.into(),
        }
    }

    fn create_series(&self, sessions: &[&ExternalSessionCredentials], key: &str, at: i64) -> Value {
        self.service
            .create_series(self.series_request(sessions, key, "Fixture series"), at)
            .unwrap()
    }

    #[allow(clippy::too_many_arguments)]
    fn respond(
        &self,
        session: &ExternalSessionCredentials,
        conversation_id: &str,
        in_reply_to: &str,
        key: &str,
        action: ResponderAction,
        text: &str,
        stance: Option<RoundStance>,
        position: Option<&str>,
        at: i64,
    ) -> Result<Value, ConversationError> {
        self.service.respond(
            session,
            RespondRequest {
                conversation_id: conversation_id.to_string(),
                in_reply_to: in_reply_to.to_string(),
                idempotency_key: key.to_string(),
                action,
                text: text.to_string(),
                correlation_id: None,
                artifact_refs: Vec::new(),
                evidence_refs: Vec::new(),
                language: None,
                round_stance: stance,
                round_position: position.map(str::to_string),
            },
            at,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn answer(
        &self,
        session: &ExternalSessionCredentials,
        conversation_id: &str,
        message_id: &str,
        key: &str,
        position: &str,
        text: &str,
        at: i64,
    ) -> Value {
        self.respond(
            session,
            conversation_id,
            message_id,
            key,
            ResponderAction::Reply,
            text,
            None,
            Some(position),
            at,
        )
        .unwrap()
    }

    fn invitation(
        &self,
        session: &ExternalSessionCredentials,
        needle: &str,
        at: i64,
    ) -> (String, String, String) {
        let inbox = self.service.inbox(session, 50, at).unwrap();
        let messages = inbox["messages"].as_array().unwrap();
        let message = messages
            .iter()
            .find(|message| {
                message["body"]
                    .as_str()
                    .is_some_and(|body| body.contains(needle))
            })
            .unwrap_or_else(|| panic!("invitation containing {needle} not in inbox {inbox}"));
        (
            message["conversation_id"].as_str().unwrap().to_string(),
            message["id"].as_str().unwrap().to_string(),
            message["body"].as_str().unwrap().to_string(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn register_finding(
        &self,
        session: Option<&ExternalSessionCredentials>,
        series_id: &str,
        round_id: &str,
        category: FindingCategory,
        description: &str,
        key: &str,
        at: i64,
    ) -> Result<Value, ConversationError> {
        let request = RegisterFindingRequest {
            origin_round_id: round_id.to_string(),
            category,
            description: description.to_string(),
            evidence_refs: vec!["evidence:fixture".into()],
            related_finding_ids: Vec::new(),
            related_contradictions: Vec::new(),
            idempotency_key: key.to_string(),
        };
        match session {
            Some(session) => self
                .service
                .session_register_finding(session, series_id, request, at),
            None => self.service.owner_register_finding(series_id, request, at),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn review_finding(
        &self,
        session: Option<&ExternalSessionCredentials>,
        series_id: &str,
        round_id: &str,
        finding_id: &str,
        outcome: ReviewOutcome,
        explanation: &str,
        key: &str,
        at: i64,
    ) -> Result<Value, ConversationError> {
        let request = ReviewFindingRequest {
            finding_id: finding_id.to_string(),
            round_id: round_id.to_string(),
            outcome,
            explanation: Some(explanation.to_string()),
            evidence_refs: Vec::new(),
            idempotency_key: key.to_string(),
        };
        match session {
            Some(session) => self
                .service
                .session_review_finding(session, series_id, request, at),
            None => self.service.owner_review_finding(series_id, request, at),
        }
    }
}

fn now() -> i64 {
    1_800_000_000
}

fn finding_id(receipt: &Value) -> String {
    receipt["finding_id"].as_str().unwrap().to_string()
}

#[test]
fn first_round_is_sealed_structured_results_and_snapshot_creation_require_disclosure() {
    let fixture = Fixture::new();
    let at = now();
    let alice = fixture.colleague("alice", at);
    let bob = fixture.colleague("bob", at);
    let carol = fixture.colleague("carol", at);
    let created = fixture.create_series(&[&alice, &bob, &carol], "series-1", at);
    let series_id = created["series_id"].as_str().unwrap().to_string();
    let round1 = created["round_id"].as_str().unwrap().to_string();
    assert_eq!(created["state"], "active");
    assert_eq!(created["duplicate_replay"], false);

    // Each participant receives the same sealed invitation in an ordinary 2E.6 conversation.
    let (alice_conv, alice_msg, alice_body) = fixture.invitation(&alice, &series_id, at + 1);
    let (bob_conv, bob_msg, bob_body) = fixture.invitation(&bob, &series_id, at + 1);
    let (carol_conv, carol_msg, _) = fixture.invitation(&carol, &series_id, at + 1);
    assert!(alice_body.contains("shared knowledge snapshot"));
    assert_eq!(alice_body, bob_body);

    // Structured results are optional and sealed while the round is open.
    let structured = fixture
        .service
        .session_submit_structured_result(
            &alice,
            &series_id,
            StructuredResultRequest {
                round_id: round1.clone(),
                conclusion: Some("Hypothesis X is supported by the ledger.".into()),
                supporting_explanation: Some("Two entries match the dates.".into()),
                findings: vec!["An overlooked margin note".into()],
                evidence_refs: vec!["evidence:ledger-p7".into()],
                contradictions: Vec::new(),
                missing_information: vec!["Original courier receipt".into()],
                alternative_hypotheses: vec!["Hypothesis Y".into()],
                questions: vec!["Who signed the second statement?".into()],
                uncertainty: Some("Moderate".into()),
                idempotency_key: "alice-structured-1".into(),
            },
            at + 2,
        )
        .unwrap();
    assert_eq!(structured["sealed_until_disclosure"], true);
    let replay = fixture
        .service
        .session_submit_structured_result(
            &alice,
            &series_id,
            StructuredResultRequest {
                round_id: round1.clone(),
                conclusion: Some("Hypothesis X is supported by the ledger.".into()),
                supporting_explanation: Some("Two entries match the dates.".into()),
                findings: vec!["An overlooked margin note".into()],
                evidence_refs: vec!["evidence:ledger-p7".into()],
                contradictions: Vec::new(),
                missing_information: vec!["Original courier receipt".into()],
                alternative_hypotheses: vec!["Hypothesis Y".into()],
                questions: vec!["Who signed the second statement?".into()],
                uncertainty: Some("Moderate".into()),
                idempotency_key: "alice-structured-1".into(),
            },
            at + 2,
        )
        .unwrap();
    assert_eq!(replay["duplicate_replay"], true);

    // Owners and peers cannot see other participants' sealed structured results or answers.
    let owner_detail = fixture
        .service
        .owner_series_detail(&series_id, at + 3)
        .unwrap()
        .unwrap();
    let owner_text = serde_json::to_string(&owner_detail).unwrap();
    assert!(!owner_text.contains("Hypothesis X is supported"));
    let peer_view = fixture
        .service
        .session_series_view(&bob, &series_id, at + 3)
        .unwrap();
    assert!(!peer_view.to_string().contains("Hypothesis X is supported"));
    // Findings cannot be registered before disclosure.
    let early = fixture.register_finding(
        Some(&bob),
        &series_id,
        &round1,
        FindingCategory::Observation,
        "Premature finding",
        "too-early",
        at + 3,
    );
    assert_eq!(early.unwrap_err().code(), "round_not_disclosed");
    // Starting the next round while the current one is open is rejected.
    let early_next = fixture.service.start_next_round(
        &series_id,
        "owner",
        StartNextRoundRequest {
            focus: None,
            deadline_in_seconds: None,
            participant_session_ids: None,
            idempotency_key: "too-early-next".into(),
        },
        at + 3,
    );
    assert_eq!(early_next.unwrap_err().code(), "round_still_open");
    assert_eq!(
        fixture
            .service
            .complete_series(&series_id, "owner", None, at + 3)
            .unwrap_err()
            .code(),
        "round_still_open"
    );

    fixture.answer(
        &alice,
        &alice_conv,
        &alice_msg,
        "a1",
        "hypothesis_x",
        "Alice answer",
        at + 4,
    );
    fixture.answer(
        &bob,
        &bob_conv,
        &bob_msg,
        "b1",
        "hypothesis_x",
        "Bob answer",
        at + 4,
    );
    // Carol has not answered yet: missing participation remains visible, not fabricated.
    let detail = fixture
        .service
        .owner_series_detail(&series_id, at + 5)
        .unwrap()
        .unwrap();
    assert_eq!(detail.summary.active_participants, 3);
    assert_eq!(detail.summary.rounds_total, 1);
    assert_eq!(detail.findings.len(), 0);
    assert!(detail.summary.flags.no_new_findings);
    drop(carol_conv);
    drop(carol_msg);
}

#[test]
fn realistic_historical_investigation_preserves_disagreement_and_survives_restart() {
    let fixture = Fixture::new();
    let at = now();
    let alice = fixture.colleague("alice", at);
    let bob = fixture.colleague("bob", at);
    let carol = fixture.colleague("carol", at);
    let created = fixture.create_series(&[&alice, &bob, &carol], "history-series", at);
    let series_id = created["series_id"].as_str().unwrap().to_string();
    let round1 = created["round_id"].as_str().unwrap().to_string();

    // Round 1: independent answers. A and B support X; C finds a timestamp contradiction and
    // proposes Y.
    let (a_conv, a_msg, _) = fixture.invitation(&alice, &series_id, at + 1);
    let (b_conv, b_msg, _) = fixture.invitation(&bob, &series_id, at + 1);
    let (c_conv, c_msg, _) = fixture.invitation(&carol, &series_id, at + 1);
    fixture.answer(
        &alice,
        &a_conv,
        &a_msg,
        "r1-a",
        "hypothesis_x",
        "A: X supported.",
        at + 2,
    );
    fixture.answer(
        &bob,
        &b_conv,
        &b_msg,
        "r1-b",
        "hypothesis_x",
        "B: X supported independently.",
        at + 2,
    );
    fixture.answer(
        &carol,
        &c_conv,
        &c_msg,
        "r1-c",
        "hypothesis_y",
        "C: witness timestamps contradict hypothesis X.",
        at + 2,
    );
    fixture
        .service
        .disclose_series_round(&series_id, &round1, "owner", at + 3)
        .unwrap();

    // C registers the overlooked contradiction; others link observations non-destructively.
    let contradiction = fixture
        .register_finding(
            Some(&carol),
            &series_id,
            &round1,
            FindingCategory::Contradiction,
            "Witness A says 21:15, witness B says 21:40 on the same night; the courier log cannot fit both.",
            "c-contradiction-1",
            at + 4,
        )
        .unwrap();
    let contradiction_id = finding_id(&contradiction);
    let alternative = fixture
        .register_finding(
            Some(&carol),
            &series_id,
            &round1,
            FindingCategory::AlternativeExplanation,
            "Hypothesis Y: the second statement was recorded after midnight.",
            "c-alt-1",
            at + 4,
        )
        .unwrap();
    let alternative_id = finding_id(&alternative);
    let a_observation = fixture
        .register_finding(
            Some(&alice),
            &series_id,
            &round1,
            FindingCategory::Observation,
            "The ledger entry is consistent with either timeline on its own.",
            "a-obs-1",
            at + 4,
        )
        .unwrap();
    let a_observation_id = finding_id(&a_observation);
    // B registers a similar observation with its own wording; deduplication is non-destructive.
    let b_observation = fixture
        .register_finding(
            Some(&bob),
            &series_id,
            &round1,
            FindingCategory::Observation,
            "Ledger alone does not disambiguate the timeline.",
            "b-obs-1",
            at + 4,
        )
        .unwrap();
    let b_observation_id = finding_id(&b_observation);
    fixture
        .service
        .session_relate_finding(
            &bob,
            &series_id,
            RelateFindingRequest {
                from_finding_id: a_observation_id.clone(),
                to_finding_id: b_observation_id.clone(),
                relation: FindingRelationKind::Duplicates,
                idempotency_key: "rel-dup-1".into(),
            },
            at + 5,
        )
        .unwrap();
    fixture
        .service
        .session_relate_finding(
            &alice,
            &series_id,
            RelateFindingRequest {
                from_finding_id: a_observation_id.clone(),
                to_finding_id: contradiction_id.clone(),
                relation: FindingRelationKind::RequiresVerification,
                idempotency_key: "rel-verify-1".into(),
            },
            at + 5,
        )
        .unwrap();

    // Snapshot v1 and round 2: every continuing participant gets the same snapshot and an
    // explicit request to review the newly introduced contradiction.
    let round2_receipt = fixture
        .service
        .start_next_round(
            &series_id,
            "owner",
            StartNextRoundRequest {
                focus: Some("Examine the timestamp contradiction.".into()),
                deadline_in_seconds: Some(3_600),
                participant_session_ids: None,
                idempotency_key: "history-r2".into(),
            },
            at + 6,
        )
        .unwrap();
    assert_eq!(round2_receipt["snapshot_version"], 1);
    let snapshot_id = round2_receipt["snapshot_id"].as_str().unwrap().to_string();
    let round2 = round2_receipt["round_id"].as_str().unwrap().to_string();
    assert!(
        round2_receipt["new_finding_ids"]
            .as_array()
            .unwrap()
            .contains(&Value::String(contradiction_id.clone()))
    );
    for session in [&alice, &bob, &carol] {
        let (_, _, body) = fixture.invitation(session, &round2, at + 7);
        assert!(body.contains(&snapshot_id));
        assert!(body.contains(&contradiction_id));
        assert!(body.contains("Explicit review request"));
    }
    // Snapshot contains round 1 conclusions and findings, but no round-2 responses yet.
    let snapshot = fixture
        .service
        .session_read_snapshot(
            &bob,
            &series_id,
            None,
            Some("findings"),
            Some(&contradiction_id),
            None,
            0,
            10,
            at + 7,
        )
        .unwrap();
    assert_eq!(snapshot["items"].as_array().unwrap().len(), 1);
    assert!(
        snapshot["items"][0]["description"]
            .as_str()
            .unwrap()
            .contains("21:15")
    );
    let reviews_before = fixture
        .review_finding(
            Some(&alice),
            &series_id,
            &round1,
            &contradiction_id,
            ReviewOutcome::RequiresAdditionalEvidence,
            "Need the original courier log.",
            "a-review-contradiction-1",
            at + 8,
        )
        .unwrap();
    assert_eq!(reviews_before["outcome"], "requires_additional_evidence");

    // Round 2 independent answers: A revises to Y, B remains with X but flags missing evidence,
    // C maintains the alternative hypothesis.
    let (a2_conv, a2_msg, _) = fixture.invitation(&alice, &round2, at + 9);
    let (b2_conv, b2_msg, _) = fixture.invitation(&bob, &round2, at + 9);
    let (c2_conv, c2_msg, _) = fixture.invitation(&carol, &round2, at + 9);
    fixture.answer(
        &alice,
        &a2_conv,
        &a2_msg,
        "r2-a",
        "hypothesis_y",
        "A revises: the timestamp contradiction weakens X.",
        at + 10,
    );
    fixture
        .respond(
            &bob,
            &b2_conv,
            &b2_msg,
            "r2-b",
            ResponderAction::Reply,
            "B requests the courier log; X remains B's tentative conclusion.",
            None,
            Some("hypothesis_x"),
            at + 10,
        )
        .unwrap();
    fixture.answer(
        &carol,
        &c2_conv,
        &c2_msg,
        "r2-c",
        "hypothesis_y",
        "C maintains hypothesis Y.",
        at + 10,
    );
    // Before round 2 disclosure, round-2 answers stay sealed even in the series view/summary.
    let sealed_detail = fixture
        .service
        .session_series_view(&carol, &series_id, at + 11)
        .unwrap();
    assert!(!sealed_detail.to_string().contains("A revises"));
    fixture
        .service
        .disclose_series_round(&series_id, &round2, "owner", at + 12)
        .unwrap();

    // Position evolution preserves what changed and which findings influenced it.
    let position = fixture
        .service
        .session_record_position(
            &alice,
            &series_id,
            RecordPositionRequest {
                round_id: round2.clone(),
                evolution: PositionEvolution::Revised,
                previous_position: None,
                current_position: None,
                explanation: Some("Timestamp contradiction changed my view.".into()),
                influencing_finding_ids: vec![contradiction_id.clone()],
                idempotency_key: "a-pos-r2".into(),
            },
            at + 13,
        )
        .unwrap();
    assert_eq!(position["previous_position"], "hypothesis_x");
    assert_eq!(position["current_position"], "hypothesis_y");
    assert_eq!(position["history_preserved"], true);
    fixture
        .service
        .session_record_position(
            &carol,
            &series_id,
            RecordPositionRequest {
                round_id: round2.clone(),
                evolution: PositionEvolution::Maintained,
                previous_position: Some("hypothesis_y".into()),
                current_position: Some("hypothesis_y".into()),
                explanation: Some("No new evidence overturned Y.".into()),
                influencing_finding_ids: vec![alternative_id.clone()],
                idempotency_key: "c-pos-r2".into(),
            },
            at + 13,
        )
        .unwrap();

    // The deterministic summary never fabricates consensus; it preserves uncertainty and the
    // unresolved contradiction.
    let summary = fixture
        .service
        .owner_series_summary(&series_id, at + 14)
        .unwrap()
        .unwrap();
    assert_eq!(summary.rounds_total, 2);
    assert_eq!(summary.findings_active, 4);
    assert!(summary.flags.unresolved_contradiction_remains);
    assert!(summary.flags.additional_evidence_required);
    assert!(summary.flags.stable_disagreement);
    assert!(!summary.flags.unanimous_without_support);
    assert!(
        summary
            .changed_conclusions
            .iter()
            .any(|p| p.participant_id == "colleague.alice")
    );
    assert!(
        summary
            .minority_positions
            .iter()
            .any(|group| group.participants.iter().any(|p| p == "colleague.bob"))
    );
    assert!(
        summary
            .missing_evidence
            .iter()
            .any(|item| item.text.contains("courier"))
    );

    // Restart recovery: a fresh service over the same database sees identical history,
    // original round-1 responses, sealed/current status and immutable snapshot.
    let reopened = fixture.restart();
    let detail = reopened
        .owner_series_detail(&series_id, at + 15)
        .unwrap()
        .unwrap();
    assert_eq!(detail.rounds.len(), 2);
    let round1_detail = reopened
        .owner_round_detail(&round1, at + 15)
        .unwrap()
        .unwrap();
    assert_eq!(round1_detail.responses.len(), 3);
    assert!(
        round1_detail
            .responses
            .iter()
            .any(|response| response.body.contains("C: witness timestamps"))
    );
    assert_eq!(detail.findings.len(), 4);
    assert_eq!(detail.findings[0].revisions.len(), 1);
    assert_eq!(detail.positions.len(), 2);
    assert_eq!(detail.snapshots.len(), 1);
    let snapshot_again = reopened
        .owner_read_snapshot(
            &series_id,
            Some(&snapshot_id),
            Some("overview"),
            None,
            None,
            0,
            10,
            at + 15,
        )
        .unwrap();
    assert_eq!(snapshot_again["immutable"], true);
    assert_eq!(snapshot_again["items"][0]["findings_total"], 4);
    // Completing the series is explicit and leaves the intellectual record intact.
    let completed = reopened
        .complete_series(
            &series_id,
            "owner",
            Some("Open contradiction preserved."),
            at + 16,
        )
        .unwrap();
    assert_eq!(completed["state"], "completed");
    let after = reopened
        .owner_series_detail(&series_id, at + 17)
        .unwrap()
        .unwrap();
    assert_eq!(after.summary.state, SeriesState::Completed);
    assert_eq!(after.findings.len(), 4);
    let events = fixture
        .store
        .database()
        .read(|connection| {
            connection
                .query_row(
                    "SELECT COUNT(*) FROM consultation_series_events",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .map_err(crate::session_store::map_sql_error)
        })
        .unwrap();
    assert!(events >= 8);
}

#[test]
fn findings_preserve_provenance_revisions_relations_and_refuse_author_override() {
    let fixture = Fixture::new();
    let at = now();
    let alice = fixture.colleague("alice", at);
    let bob = fixture.colleague("bob", at);
    let created = fixture.create_series(&[&alice, &bob], "findings-series", at);
    let series_id = created["series_id"].as_str().unwrap().to_string();
    let round1 = created["round_id"].as_str().unwrap().to_string();
    let (a_conv, a_msg, _) = fixture.invitation(&alice, &series_id, at + 1);
    let (b_conv, b_msg, _) = fixture.invitation(&bob, &series_id, at + 1);
    fixture.answer(&alice, &a_conv, &a_msg, "a1", "x", "A answer", at + 2);
    fixture.answer(&bob, &b_conv, &b_msg, "b1", "y", "B answer", at + 2);
    fixture
        .service
        .disclose_series_round(&series_id, &round1, "owner", at + 3)
        .unwrap();

    let finding = fixture
        .register_finding(
            Some(&alice),
            &series_id,
            &round1,
            FindingCategory::Observation,
            "First wording from Alice.",
            "f1",
            at + 4,
        )
        .unwrap();
    let id = finding_id(&finding);
    assert_eq!(finding["origin_participant_id"], "colleague.alice");
    // Idempotent replay and conflict.
    let replay = fixture
        .register_finding(
            Some(&alice),
            &series_id,
            &round1,
            FindingCategory::Observation,
            "First wording from Alice.",
            "f1",
            at + 4,
        )
        .unwrap();
    assert_eq!(replay["duplicate_replay"], true);
    assert_eq!(replay["finding_id"], id);
    let conflict = fixture.register_finding(
        Some(&alice),
        &series_id,
        &round1,
        FindingCategory::Observation,
        "Different wording.",
        "f1",
        at + 4,
    );
    assert_eq!(conflict.unwrap_err().code(), "idempotency_conflict");
    // Only the originating participant may revise; history keeps the original wording.
    let forbidden = fixture
        .service
        .session_revise_finding(
            &bob,
            &series_id,
            ReviseFindingRequest {
                finding_id: id.clone(),
                category: FindingCategory::Observation,
                description: "Bob rewrites Alice.".into(),
                evidence_refs: Vec::new(),
                idempotency_key: "rev-forbidden".into(),
            },
            at + 5,
        )
        .unwrap_err();
    assert_eq!(forbidden.code(), "finding_forbidden");
    let revised = fixture
        .service
        .session_revise_finding(
            &alice,
            &series_id,
            ReviseFindingRequest {
                finding_id: id.clone(),
                category: FindingCategory::Correction,
                description: "Corrected wording with page reference.".into(),
                evidence_refs: vec!["evidence:page-42".into()],
                idempotency_key: "rev-1".into(),
            },
            at + 6,
        )
        .unwrap();
    assert_eq!(revised["revision"], 2);
    let replay_revision = fixture
        .service
        .session_revise_finding(
            &alice,
            &series_id,
            ReviseFindingRequest {
                finding_id: id.clone(),
                category: FindingCategory::Correction,
                description: "Corrected wording with page reference.".into(),
                evidence_refs: vec!["evidence:page-42".into()],
                idempotency_key: "rev-1".into(),
            },
            at + 6,
        )
        .unwrap();
    assert_eq!(replay_revision["duplicate_replay"], true);
    // Related finding/contradiction validation.
    let observation = fixture
        .register_finding(
            Some(&bob),
            &series_id,
            &round1,
            FindingCategory::Observation,
            "Bob observation.",
            "f2",
            at + 7,
        )
        .unwrap();
    let obs_id = finding_id(&observation);
    let bad_relation = fixture.service.session_relate_finding(
        &bob,
        &series_id,
        RelateFindingRequest {
            from_finding_id: obs_id.clone(),
            to_finding_id: id.clone(),
            relation: FindingRelationKind::Supports,
            idempotency_key: "rel-1".into(),
        },
        at + 8,
    );
    // Supports/Extends etc are unrestricted; duplicate relation is idempotent.
    assert!(bad_relation.is_ok());
    let duplicate_relation = fixture.service.session_relate_finding(
        &bob,
        &series_id,
        RelateFindingRequest {
            from_finding_id: obs_id.clone(),
            to_finding_id: id.clone(),
            relation: FindingRelationKind::Supports,
            idempotency_key: "rel-1".into(),
        },
        at + 8,
    );
    assert_eq!(duplicate_relation.unwrap()["duplicate_replay"], true);
    let detail = fixture
        .service
        .owner_series_detail(&series_id, at + 9)
        .unwrap()
        .unwrap();
    let view = detail
        .findings
        .iter()
        .find(|finding| finding.id == id)
        .unwrap();
    assert_eq!(view.revision, 2);
    assert_eq!(view.revisions.len(), 2);
    assert_eq!(view.revisions[0].description, "First wording from Alice.");
    assert_eq!(view.revisions[1].category, FindingCategory::Correction);
    assert_eq!(view.related_finding_ids.len(), 0);
    assert_eq!(view.relations.len(), 1);
    assert_eq!(view.content_trust, "data_only");
    let other = detail
        .findings
        .iter()
        .find(|finding| finding.id == obs_id)
        .unwrap();
    assert_eq!(other.description, "Bob observation.");
    assert_eq!(other.origin_participant_id, "colleague.bob");
}

#[test]
fn review_matrix_distinguishes_silence_inconclusive_declined_and_delivery_failure() {
    let fixture = Fixture::new();
    let at = now();
    let alice = fixture.colleague("alice", at);
    let bob = fixture.colleague("bob", at);
    let carol = fixture.colleague("carol", at);
    let mut request = fixture.series_request(&[&alice, &bob, &carol], "reviews-series", "Reviews");
    request.owner_participates = true;
    let created = fixture.service.create_series(request, at).unwrap();
    let series_id = created["series_id"].as_str().unwrap().to_string();
    let round1 = created["round_id"].as_str().unwrap().to_string();
    for (session, key) in [(&alice, "a1"), (&bob, "b1"), (&carol, "c1")] {
        let (conv, msg, _) = fixture.invitation(session, &series_id, at + 1);
        fixture.answer(session, &conv, &msg, key, "x", "answer", at + 2);
    }
    fixture
        .service
        .owner_submit_structured_result(
            &series_id,
            StructuredResultRequest {
                round_id: round1.clone(),
                conclusion: Some("Owner concludes X.".into()),
                idempotency_key: "owner-structured-1".into(),
                ..StructuredResultRequest::default()
            },
            at + 2,
        )
        .unwrap();
    fixture
        .service
        .disclose_series_round(&series_id, &round1, "owner", at + 3)
        .unwrap();
    let finding = fixture
        .register_finding(
            Some(&alice),
            &series_id,
            &round1,
            FindingCategory::Contradiction,
            "The two logs disagree.",
            "contradiction-1",
            at + 4,
        )
        .unwrap();
    let fid = finding_id(&finding);
    // Round 2 starts with all four continuing participants; each finding is presented to all.
    let round2_receipt = fixture
        .service
        .start_next_round(
            &series_id,
            "owner",
            StartNextRoundRequest {
                focus: None,
                deadline_in_seconds: Some(3_600),
                participant_session_ids: None,
                idempotency_key: "reviews-r2".into(),
            },
            at + 5,
        )
        .unwrap();
    let round2 = round2_receipt["round_id"].as_str().unwrap().to_string();
    // Alice supports, Bob declines to review, Carol stays silent; owner reviews uncertain.
    fixture
        .review_finding(
            Some(&alice),
            &series_id,
            &round2,
            &fid,
            ReviewOutcome::Supports,
            "Confirmed from the archive.",
            "review-a-1",
            at + 6,
        )
        .unwrap();
    fixture
        .review_finding(
            Some(&bob),
            &series_id,
            &round2,
            &fid,
            ReviewOutcome::DeclinedToReview,
            "Out of my scope.",
            "review-b-1",
            at + 6,
        )
        .unwrap();
    fixture
        .review_finding(
            None,
            &series_id,
            &round2,
            &fid,
            ReviewOutcome::Uncertain,
            "Not enough information yet.",
            "review-owner-1",
            at + 6,
        )
        .unwrap();
    fixture
        .service
        .disclose_series_round(&series_id, &round2, "owner", at + 6)
        .unwrap();
    let detail = fixture
        .service
        .owner_series_detail(&series_id, at + 7)
        .unwrap()
        .unwrap();
    let row = detail
        .review_matrix
        .iter()
        .find(|row| row.finding_id == fid)
        .unwrap();
    let alice_cell = row
        .cells
        .iter()
        .find(|cell| cell.participant_id == "colleague.alice")
        .unwrap();
    assert_eq!(alice_cell.presentation_status.as_deref(), Some("presented"));
    assert_eq!(alice_cell.outcome_code, "supports");
    assert!(alice_cell.reviewed);
    let bob_cell = row
        .cells
        .iter()
        .find(|cell| cell.participant_id == "colleague.bob")
        .unwrap();
    assert!(bob_cell.declined);
    assert!(!bob_cell.reviewed);
    let carol_cell = row
        .cells
        .iter()
        .find(|cell| cell.participant_id == "colleague.carol")
        .unwrap();
    assert_eq!(carol_cell.outcome_code, "not_yet_reviewed");
    assert!(carol_cell.not_yet_reviewed);
    assert!(!carol_cell.reviewed);
    let owner_cell = row
        .cells
        .iter()
        .find(|cell| cell.participant_id == "owner")
        .unwrap();
    assert!(owner_cell.inconclusive);
    assert!(owner_cell.reviewed);
    // Silence is never converted into agreement; finding review is incomplete.
    let view = detail.findings.iter().find(|f| f.id == fid).unwrap();
    assert_eq!(view.review_state, "partially_reviewed");
    assert_eq!(detail.summary.findings_incomplete_review, 1);
    assert!(detail.summary.flags.review_coverage_incomplete);
    assert!(detail.summary.flags.unresolved_contradiction_remains);
    // Carol reviews inconclusive; the matrix distinguishes it from support and decline.
    fixture
        .review_finding(
            Some(&carol),
            &series_id,
            &round2,
            &fid,
            ReviewOutcome::UnableToVerify,
            "I cannot verify this.",
            "review-c-1",
            at + 8,
        )
        .unwrap();
    let detail = fixture
        .service
        .owner_series_detail(&series_id, at + 9)
        .unwrap()
        .unwrap();
    let row = detail
        .review_matrix
        .iter()
        .find(|r| r.finding_id == fid)
        .unwrap();
    let carol_cell = row
        .cells
        .iter()
        .find(|c| c.participant_id == "colleague.carol")
        .unwrap();
    assert!(carol_cell.inconclusive);
    assert!(carol_cell.reviewed);
    // Revoking a participant before the next round records a technical delivery failure
    // instead of blocking everyone else.
    fixture
        .service
        .owner_withdraw_series_participant(&series_id, "colleague.bob", at + 10)
        .unwrap();
    fixture
        .external
        .revoke_session(&carol.session_id, "owner", Some("fixture revoke"), at + 10)
        .unwrap();
    let round3_receipt = fixture
        .service
        .start_next_round(
            &series_id,
            "owner",
            StartNextRoundRequest {
                focus: None,
                deadline_in_seconds: Some(3_600),
                participant_session_ids: None,
                idempotency_key: "reviews-r3".into(),
            },
            at + 11,
        )
        .unwrap();
    assert_eq!(round3_receipt["snapshot_version"], 2);
    assert_eq!(
        round3_receipt["delivery_failed"],
        serde_json::json!(["colleague.carol"])
    );
    let detail = fixture
        .service
        .owner_series_detail(&series_id, at + 12)
        .unwrap()
        .unwrap();
    assert!(detail.summary.technical_failures.iter().any(|failure| {
        failure.participant_id == "colleague.carol" && failure.status == "delivery_failed"
    }));
    assert_eq!(detail.summary.withdrawn_participants, 1);
    let revoked = fixture
        .service
        .session_series_view(&carol, &series_id, at + 12)
        .unwrap_err();
    assert_eq!(revoked.code(), "session_revoked");
}

#[test]
fn snapshots_are_immutable_paginated_and_retrievable_by_finding_and_round() {
    let fixture = Fixture::new();
    let at = now();
    let alice = fixture.colleague("alice", at);
    let bob = fixture.colleague("bob", at);
    let mut request = fixture.series_request(&[&alice, &bob], "snapshots-series", "Snapshots");
    request.limits.max_rounds = 2;
    let created = fixture.service.create_series(request, at).unwrap();
    let series_id = created["series_id"].as_str().unwrap().to_string();
    let round1 = created["round_id"].as_str().unwrap().to_string();
    for (session, key, position) in [(&alice, "a1", "x"), (&bob, "b1", "y")] {
        let (conv, msg, _) = fixture.invitation(session, &series_id, at + 1);
        fixture.answer(session, &conv, &msg, key, position, "answer", at + 2);
    }
    fixture
        .service
        .disclose_series_round(&series_id, &round1, "owner", at + 3)
        .unwrap();
    let mut ids = Vec::new();
    for index in 0..3 {
        let finding = fixture
            .register_finding(
                Some(&alice),
                &series_id,
                &round1,
                FindingCategory::Observation,
                &format!("Snapshot finding {index}"),
                &format!("snap-f-{index}"),
                at + 4,
            )
            .unwrap();
        ids.push(finding_id(&finding));
    }
    let round2_receipt = fixture
        .service
        .start_next_round(
            &series_id,
            "owner",
            StartNextRoundRequest {
                focus: None,
                deadline_in_seconds: Some(3_600),
                participant_session_ids: None,
                idempotency_key: "snap-r2".into(),
            },
            at + 5,
        )
        .unwrap();
    let snapshot_id = round2_receipt["snapshot_id"].as_str().unwrap().to_string();
    let round2 = round2_receipt["round_id"].as_str().unwrap().to_string();
    let snapshot = fixture
        .service
        .owner_read_snapshot(
            &series_id,
            Some(&snapshot_id),
            Some("findings"),
            None,
            None,
            0,
            1,
            at + 6,
        )
        .unwrap();
    assert_eq!(snapshot["total"], 3);
    assert_eq!(snapshot["items"].as_array().unwrap().len(), 1);
    assert_eq!(snapshot["next_cursor"], 1);
    let page2 = fixture
        .service
        .session_read_snapshot(
            &bob,
            &series_id,
            Some(&snapshot_id),
            Some("findings"),
            None,
            None,
            1,
            1,
            at + 6,
        )
        .unwrap();
    assert_eq!(page2["items"].as_array().unwrap().len(), 1);
    assert_eq!(page2["next_cursor"], 2);
    assert_ne!(page2["items"][0]["id"], snapshot["items"][0]["id"]);
    let by_finding = fixture
        .service
        .session_read_snapshot(
            &alice,
            &series_id,
            Some(&snapshot_id),
            Some("findings"),
            Some(&ids[1]),
            None,
            0,
            10,
            at + 6,
        )
        .unwrap();
    assert_eq!(by_finding["items"].as_array().unwrap().len(), 1);
    assert_eq!(by_finding["items"][0]["id"], ids[1]);
    let by_round = fixture
        .service
        .owner_read_snapshot(
            &series_id,
            Some(&snapshot_id),
            Some("rounds"),
            None,
            Some(&round1),
            0,
            10,
            at + 6,
        )
        .unwrap();
    assert_eq!(by_round["items"].as_array().unwrap().len(), 1);
    assert_eq!(by_round["items"][0]["round_id"], round1);
    let delta = fixture
        .service
        .owner_read_snapshot(
            &series_id,
            Some(&snapshot_id),
            Some("delta"),
            None,
            None,
            0,
            50,
            at + 6,
        )
        .unwrap();
    let delta_items = delta["items"].as_array().unwrap();
    assert_eq!(
        delta_items
            .iter()
            .filter(|item| item["kind"] == "finding")
            .count(),
        3
    );
    // New findings and a new round's disclosure do not mutate snapshot v1.
    let later_finding = fixture
        .register_finding(
            Some(&bob),
            &series_id,
            &round1,
            FindingCategory::NewEvidence,
            "Added after snapshot v1",
            "snap-f-later",
            at + 7,
        )
        .unwrap();
    let later_id = finding_id(&later_finding);
    let snapshot_after = fixture
        .service
        .owner_read_snapshot(
            &series_id,
            Some(&snapshot_id),
            Some("findings"),
            None,
            None,
            0,
            50,
            at + 8,
        )
        .unwrap();
    assert_eq!(snapshot_after["total"], 3);
    assert!(
        !snapshot_after
            .to_string()
            .contains("Added after snapshot v1")
    );
    let (_, _, body) = fixture.invitation(&alice, &round2, at + 8);
    assert!(body.contains(&snapshot_id));
    assert!(body.contains(&ids[0]));
    // Second round disclosure + next round creates snapshot v2 with the new finding in delta.
    let (a2_conv, a2_msg, _) = fixture.invitation(&alice, &round2, at + 8);
    let (b2_conv, b2_msg, _) = fixture.invitation(&bob, &round2, at + 8);
    fixture.answer(&alice, &a2_conv, &a2_msg, "a2", "x", "A2", at + 9);
    fixture.answer(&bob, &b2_conv, &b2_msg, "b2", "y", "B2", at + 9);
    fixture
        .service
        .disclose_series_round(&series_id, &round2, "owner", at + 10)
        .unwrap();
    let limit_error = fixture
        .service
        .start_next_round(
            &series_id,
            "owner",
            StartNextRoundRequest {
                focus: None,
                deadline_in_seconds: None,
                participant_session_ids: None,
                idempotency_key: "snap-r3".into(),
            },
            at + 11,
        )
        .unwrap_err();
    assert_eq!(limit_error.code(), "series_round_limit_reached");
    let detail = fixture
        .service
        .owner_series_detail(&series_id, at + 11)
        .unwrap()
        .unwrap();
    assert!(detail.summary.flags.round_limit_reached);
    assert_eq!(detail.findings.len(), 4);
    assert!(detail.findings.iter().any(|f| f.id == later_id));
    let unknown_section = fixture
        .service
        .owner_read_snapshot(
            &series_id,
            Some(&snapshot_id),
            Some("nope"),
            None,
            None,
            0,
            10,
            at + 11,
        )
        .unwrap_err();
    assert_eq!(unknown_section.code(), "invalid_arguments");
}

#[test]
fn authorization_boundaries_idempotency_and_invalid_transitions_are_honest() {
    let fixture = Fixture::new();
    let at = now();
    let alice = fixture.colleague("alice", at);
    let bob = fixture.colleague("bob", at);
    let outsider = fixture.colleague("outsider", at);
    let created = fixture.create_series(&[&alice, &bob], "auth-series", at);
    let series_id = created["series_id"].as_str().unwrap().to_string();
    let round1 = created["round_id"].as_str().unwrap().to_string();
    // Duplicate series submission is deterministic; conflicting reuse is rejected.
    let replay = fixture.service.create_series(
        fixture.series_request(&[&alice, &bob], "auth-series", "Fixture series"),
        at,
    );
    assert_eq!(replay.unwrap()["duplicate_replay"], true);
    let conflict = fixture.service.create_series(
        fixture.series_request(&[&alice, &bob], "auth-series", "Different title"),
        at,
    );
    assert_eq!(conflict.unwrap_err().code(), "idempotency_conflict");
    // Non-participants cannot read or write any series surface.
    let outsider_list = fixture
        .service
        .session_list_series(&outsider, 10, at + 1)
        .unwrap();
    assert_eq!(outsider_list["series"].as_array().unwrap().len(), 0);
    assert_eq!(
        fixture
            .service
            .session_series_view(&outsider, &series_id, at + 1)
            .unwrap_err()
            .code(),
        "series_forbidden"
    );
    assert_eq!(
        fixture
            .service
            .session_read_snapshot(&outsider, &series_id, None, None, None, None, 0, 10, at + 1)
            .unwrap_err()
            .code(),
        "series_forbidden"
    );
    assert_eq!(
        fixture
            .register_finding(
                Some(&outsider),
                &series_id,
                &round1,
                FindingCategory::Observation,
                "outsider",
                "outsider-1",
                at + 1,
            )
            .unwrap_err()
            .code(),
        "series_forbidden"
    );
    // Only the owner can run series lifecycle actions.
    let non_owner = fixture.service.start_next_round(
        &series_id,
        "colleague.alice",
        StartNextRoundRequest {
            focus: None,
            deadline_in_seconds: None,
            participant_session_ids: None,
            idempotency_key: "not-owner".into(),
        },
        at + 1,
    );
    assert_eq!(non_owner.unwrap_err().code(), "owner_required");
    assert_eq!(
        fixture
            .service
            .complete_series(&series_id, "colleague.alice", None, at + 1)
            .unwrap_err()
            .code(),
        "owner_required"
    );
    // Owner-only structured result requires owner participation.
    let owner_structured = fixture.service.owner_submit_structured_result(
        &series_id,
        StructuredResultRequest {
            round_id: round1.clone(),
            conclusion: Some("Owner view".into()),
            idempotency_key: "owner-without-membership".into(),
            ..StructuredResultRequest::default()
        },
        at + 1,
    );
    assert_eq!(
        owner_structured.unwrap_err().code(),
        "owner_not_participating"
    );
    // Series listing for a participant is bound to their exact session.
    let list = fixture
        .service
        .session_list_series(&alice, 10, at + 1)
        .unwrap();
    assert_eq!(list["series"].as_array().unwrap().len(), 1);
    assert_eq!(list["series"][0]["series_id"], series_id);
    // Cancel cancels the open round separately and preserves the record.
    let cancelled = fixture
        .service
        .cancel_series(&series_id, "owner", Some("fixture cancel"), at + 2)
        .unwrap();
    assert_eq!(cancelled["state"], "cancelled");
    assert_eq!(cancelled["intellectual_outcome"], Value::Null);
    let round_detail = fixture
        .service
        .owner_round_detail(&round1, at + 2)
        .unwrap()
        .unwrap();
    assert_eq!(round_detail.summary.state, RoundState::Cancelled);
    let terminal_edit = fixture
        .service
        .owner_register_finding(
            &series_id,
            RegisterFindingRequest {
                origin_round_id: round1.clone(),
                category: FindingCategory::Observation,
                description: "after cancel".into(),
                idempotency_key: "after-cancel".into(),
                ..RegisterFindingRequest::default()
            },
            at + 3,
        )
        .unwrap_err();
    assert_eq!(terminal_edit.code(), "series_closed");
    assert_eq!(
        fixture
            .service
            .complete_series(&series_id, "owner", None, at + 3)
            .unwrap_err()
            .code(),
        "series_closed"
    );
}

#[test]
fn concurrent_finding_updates_and_restart_lose_nothing() {
    let fixture = Fixture::new();
    let at = now();
    let alice = fixture.colleague("alice", at);
    let bob = fixture.colleague("bob", at);
    let created = fixture.create_series(&[&alice, &bob], "concurrent-series", at);
    let series_id = created["series_id"].as_str().unwrap().to_string();
    let round1 = created["round_id"].as_str().unwrap().to_string();
    for (session, key, position) in [(&alice, "a1", "x"), (&bob, "b1", "y")] {
        let (conv, msg, _) = fixture.invitation(session, &series_id, at + 1);
        fixture.answer(session, &conv, &msg, key, position, "answer", at + 2);
    }
    fixture
        .service
        .disclose_series_round(&series_id, &round1, "owner", at + 3)
        .unwrap();
    let barrier = Arc::new(Barrier::new(3));
    let mut handles = Vec::new();
    for (index, session) in [alice.clone(), bob.clone()].into_iter().enumerate() {
        let barrier = barrier.clone();
        let store = SqliteTaskStore::open_for_profile(
            fixture
                .dir
                .path()
                .join(crate::session_store::SESSION_DATABASE_FILE),
            &fixture.profile_id,
        )
        .unwrap();
        let external = ExternalSessionService::new(
            store.clone(),
            fixture.dir.path().join("task-evidence"),
            fixture.profile_id.clone(),
        )
        .with_observer(true);
        let service = AgentConsultationService::new(store, external);
        let series_id = series_id.clone();
        let round_id = round1.clone();
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            let request = RegisterFindingRequest {
                origin_round_id: round_id,
                category: FindingCategory::Observation,
                description: format!("Concurrent finding from {index}"),
                idempotency_key: format!("concurrent-{index}"),
                ..RegisterFindingRequest::default()
            };
            service
                .session_register_finding(&session, &series_id, request, at + 4 + index as i64)
                .unwrap()
        }));
    }
    barrier.wait();
    let mut ids = Vec::new();
    for handle in handles {
        let receipt = handle.join().unwrap();
        ids.push(finding_id(&receipt));
    }
    assert_ne!(ids[0], ids[1]);
    let reopened = fixture.restart();
    let detail = reopened
        .owner_series_detail(&series_id, at + 10)
        .unwrap()
        .unwrap();
    assert_eq!(detail.findings.len(), 2);
    assert!(
        detail
            .findings
            .iter()
            .all(|finding| !finding.description.contains("secret"))
    );
    let events = reopened.load_series_events(&series_id).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.kind == SeriesEventKind::FindingRegistered)
            .count(),
        2
    );
}

#[test]
fn position_evolution_history_and_validation_never_rank_participants() {
    let fixture = Fixture::new();
    let at = now();
    let alice = fixture.colleague("alice", at);
    let bob = fixture.colleague("bob", at);
    let created = fixture.create_series(&[&alice, &bob], "positions-series", at);
    let series_id = created["series_id"].as_str().unwrap().to_string();
    let round1 = created["round_id"].as_str().unwrap().to_string();
    for (session, key, position) in [(&alice, "a1", "x"), (&bob, "b1", "y")] {
        let (conv, msg, _) = fixture.invitation(session, &series_id, at + 1);
        fixture.answer(session, &conv, &msg, key, position, "answer", at + 2);
    }
    // Position evolution requires a disclosed round.
    let early = fixture.service.session_record_position(
        &alice,
        &series_id,
        RecordPositionRequest {
            round_id: round1.clone(),
            evolution: PositionEvolution::Maintained,
            previous_position: Some("x".into()),
            current_position: Some("x".into()),
            explanation: None,
            influencing_finding_ids: Vec::new(),
            idempotency_key: "early-pos".into(),
        },
        at + 2,
    );
    assert_eq!(early.unwrap_err().code(), "round_not_disclosed");
    fixture
        .service
        .disclose_series_round(&series_id, &round1, "owner", at + 3)
        .unwrap();
    let finding = fixture
        .register_finding(
            Some(&bob),
            &series_id,
            &round1,
            FindingCategory::NewEvidence,
            "New evidence shifts Alice.",
            "pos-finding-1",
            at + 4,
        )
        .unwrap();
    let finding_id = finding_id(&finding);
    let maintained = fixture
        .service
        .session_record_position(
            &alice,
            &series_id,
            RecordPositionRequest {
                round_id: round1.clone(),
                evolution: PositionEvolution::Maintained,
                previous_position: Some("x".into()),
                current_position: Some("x".into()),
                explanation: Some("Still X after round 1.".into()),
                influencing_finding_ids: Vec::new(),
                idempotency_key: "a-pos-r1".into(),
            },
            at + 5,
        )
        .unwrap();
    assert_eq!(maintained["history_preserved"], true);
    let replay = fixture
        .service
        .session_record_position(
            &alice,
            &series_id,
            RecordPositionRequest {
                round_id: round1.clone(),
                evolution: PositionEvolution::Maintained,
                previous_position: Some("x".into()),
                current_position: Some("x".into()),
                explanation: Some("Still X after round 1.".into()),
                influencing_finding_ids: Vec::new(),
                idempotency_key: "a-pos-r1".into(),
            },
            at + 5,
        )
        .unwrap();
    assert_eq!(replay["duplicate_replay"], true);
    let overwrite = fixture
        .service
        .session_record_position(
            &alice,
            &series_id,
            RecordPositionRequest {
                round_id: round1.clone(),
                evolution: PositionEvolution::Revised,
                previous_position: Some("x".into()),
                current_position: Some("y".into()),
                explanation: Some("Overwrite attempt.".into()),
                influencing_finding_ids: vec![finding_id.clone()],
                idempotency_key: "a-pos-overwrite".into(),
            },
            at + 6,
        )
        .unwrap_err();
    assert_eq!(overwrite.code(), "position_already_recorded");
    let round2_receipt = fixture
        .service
        .start_next_round(
            &series_id,
            "owner",
            StartNextRoundRequest {
                focus: None,
                deadline_in_seconds: Some(3_600),
                participant_session_ids: None,
                idempotency_key: "pos-r2".into(),
            },
            at + 7,
        )
        .unwrap();
    let round2 = round2_receipt["round_id"].as_str().unwrap().to_string();
    let (a2_conv, a2_msg, _) = fixture.invitation(&alice, &round2, at + 8);
    let (b2_conv, b2_msg, _) = fixture.invitation(&bob, &round2, at + 8);
    fixture.answer(
        &alice,
        &a2_conv,
        &a2_msg,
        "a2",
        "y",
        "Alice revises",
        at + 9,
    );
    fixture.answer(&bob, &b2_conv, &b2_msg, "b2", "y", "Bob also Y", at + 9);
    fixture
        .service
        .disclose_series_round(&series_id, &round2, "owner", at + 10)
        .unwrap();
    let revised = fixture
        .service
        .session_record_position(
            &alice,
            &series_id,
            RecordPositionRequest {
                round_id: round2.clone(),
                evolution: PositionEvolution::Revised,
                previous_position: None,
                current_position: None,
                explanation: Some("New evidence shifted me.".into()),
                influencing_finding_ids: vec![finding_id.clone()],
                idempotency_key: "a-pos-r2".into(),
            },
            at + 11,
        )
        .unwrap();
    assert_eq!(revised["previous_position"], "x");
    assert_eq!(revised["current_position"], "y");
    assert_eq!(revised["rankings_introduced"], false);
    let detail = fixture
        .service
        .owner_series_detail(&series_id, at + 12)
        .unwrap()
        .unwrap();
    let alice_positions: Vec<_> = detail
        .positions
        .iter()
        .filter(|p| p.participant_id == "colleague.alice")
        .collect();
    assert_eq!(alice_positions.len(), 2);
    assert_eq!(alice_positions[0].evolution, PositionEvolution::Maintained);
    assert_eq!(alice_positions[1].evolution, PositionEvolution::Revised);
    assert_eq!(detail.summary.changed_conclusions.len(), 1);
    assert!(!detail.summary.flags.positions_unchanged);
    // No ranking or score fields exist in the view API.
    let text = serde_json::to_string(&detail).unwrap();
    assert!(!text.contains("leaderboard"));
    assert!(!text.contains("reputation"));
}

#[test]
fn structured_results_are_optional_and_never_collect_hidden_reasoning() {
    let fixture = Fixture::new();
    let at = now();
    let alice = fixture.colleague("alice", at);
    let bob = fixture.colleague("bob", at);
    let mut request = fixture.series_request(&[&alice, &bob], "structured-series", "Structured");
    request.owner_participates = true;
    let created = fixture.service.create_series(request, at).unwrap();
    let series_id = created["series_id"].as_str().unwrap().to_string();
    let round1 = created["round_id"].as_str().unwrap().to_string();
    let (a_conv, a_msg, _) = fixture.invitation(&alice, &series_id, at + 1);
    let (b_conv, b_msg, _) = fixture.invitation(&bob, &series_id, at + 1);
    // Only a conclusion is provided; every other field is optional.
    let minimal = fixture
        .service
        .session_submit_structured_result(
            &alice,
            &series_id,
            StructuredResultRequest {
                round_id: round1.clone(),
                conclusion: Some("Only a conclusion.".into()),
                idempotency_key: "a-minimal".into(),
                ..StructuredResultRequest::default()
            },
            at + 2,
        )
        .unwrap();
    assert_eq!(minimal["hidden_chain_of_thought_collected"], false);
    assert_eq!(minimal["sealed_until_disclosure"], true);
    // A different structured result for the same round/participant is refused; original stays.
    let second = fixture
        .service
        .session_submit_structured_result(
            &alice,
            &series_id,
            StructuredResultRequest {
                round_id: round1.clone(),
                conclusion: Some("Replacement conclusion.".into()),
                idempotency_key: "a-second".into(),
                ..StructuredResultRequest::default()
            },
            at + 2,
        )
        .unwrap_err();
    assert_eq!(second.code(), "structured_result_exists");
    // Oversized or secret-like content is rejected before storage.
    let too_long = "x".repeat(MAX_SERIES_STRUCTURED_ITEM_CHARS + 1);
    let oversized = fixture
        .service
        .session_submit_structured_result(
            &bob,
            &series_id,
            StructuredResultRequest {
                round_id: round1.clone(),
                findings: vec![too_long],
                idempotency_key: "b-long".into(),
                ..StructuredResultRequest::default()
            },
            at + 2,
        )
        .unwrap_err();
    assert_eq!(oversized.code(), "invalid_arguments");
    let secret = fixture
        .service
        .session_submit_structured_result(
            &bob,
            &series_id,
            StructuredResultRequest {
                round_id: round1.clone(),
                supporting_explanation: Some("api_key=abcdefghijklmnop".into()),
                idempotency_key: "b-secret".into(),
                ..StructuredResultRequest::default()
            },
            at + 2,
        )
        .unwrap_err();
    assert_eq!(secret.code(), "secret_material_rejected");
    // Owner participates as a colleague with a structured result too.
    let owner_result = fixture
        .service
        .owner_submit_structured_result(
            &series_id,
            StructuredResultRequest {
                round_id: round1.clone(),
                conclusion: Some("Owner conclusion.".into()),
                idempotency_key: "owner-structured".into(),
                ..StructuredResultRequest::default()
            },
            at + 2,
        )
        .unwrap();
    assert_eq!(owner_result["sealed_until_disclosure"], true);
    fixture.answer(&alice, &a_conv, &a_msg, "a1", "x", "A answer", at + 3);
    fixture.answer(&bob, &b_conv, &b_msg, "b1", "y", "B answer", at + 3);
    fixture
        .service
        .disclose_series_round(&series_id, &round1, "owner", at + 4)
        .unwrap();
    fixture
        .service
        .start_next_round(
            &series_id,
            "owner",
            StartNextRoundRequest {
                focus: None,
                deadline_in_seconds: Some(3_600),
                participant_session_ids: None,
                idempotency_key: "structured-r2".into(),
            },
            at + 5,
        )
        .unwrap();
    let snapshot = fixture
        .service
        .owner_read_snapshot(
            &series_id,
            None,
            Some("rounds"),
            None,
            Some(&round1),
            0,
            10,
            at + 6,
        )
        .unwrap();
    let round_entry = &snapshot["items"][0];
    let structured = round_entry["structured_results"].as_array().unwrap();
    assert_eq!(structured.len(), 2);
    assert!(
        structured
            .iter()
            .any(|value| value["conclusion"] == "Only a conclusion.")
    );
    // Owner detail exposes no hidden chain-of-thought concept, only explicit shared fields.
    let detail_text = serde_json::to_string(&round_entry).unwrap();
    assert!(!detail_text.contains("chain_of_thought\""));
}

#[test]
fn withdrawal_limits_and_partial_participation_do_not_block_rounds() {
    let fixture = Fixture::new();
    let at = now();
    let alice = fixture.colleague("alice", at);
    let bob = fixture.colleague("bob", at);
    let mut request = fixture.series_request(&[&alice, &bob], "limits-series", "Limits");
    request.deadline_in_seconds = None;
    request.limits.max_findings = 2;
    request.limits.max_findings_per_participant = 1;
    request.limits.max_rounds = 3;
    let created = fixture.service.create_series(request, at).unwrap();
    let series_id = created["series_id"].as_str().unwrap().to_string();
    let round1 = created["round_id"].as_str().unwrap().to_string();
    for (session, key, position) in [(&alice, "a1", "x"), (&bob, "b1", "x")] {
        let (conv, msg, _) = fixture.invitation(session, &series_id, at + 1);
        fixture.answer(session, &conv, &msg, key, position, "answer", at + 2);
    }
    fixture
        .service
        .disclose_series_round(&series_id, &round1, "owner", at + 3)
        .unwrap();
    fixture
        .register_finding(
            Some(&alice),
            &series_id,
            &round1,
            FindingCategory::Observation,
            "Alice one finding.",
            "a-f1",
            at + 4,
        )
        .unwrap();
    let per_participant = fixture
        .register_finding(
            Some(&alice),
            &series_id,
            &round1,
            FindingCategory::Observation,
            "Alice second finding.",
            "a-f2",
            at + 4,
        )
        .unwrap_err();
    assert_eq!(per_participant.code(), "participant_finding_limit_reached");
    fixture
        .register_finding(
            Some(&bob),
            &series_id,
            &round1,
            FindingCategory::Observation,
            "Bob one finding.",
            "b-f1",
            at + 4,
        )
        .unwrap();
    let total_limit = fixture
        .register_finding(
            Some(&bob),
            &series_id,
            &round1,
            FindingCategory::Observation,
            "Bob second finding.",
            "b-f2",
            at + 4,
        )
        .unwrap_err();
    assert_eq!(total_limit.code(), "series_finding_limit_reached");
    // Bob withdraws from the series voluntarily; he can still read disclosed history.
    let withdrawn = fixture
        .service
        .session_withdraw_series(&bob, &series_id, at + 5)
        .unwrap();
    assert_eq!(withdrawn["state"], "withdrawn");
    let replay = fixture
        .service
        .session_withdraw_series(&bob, &series_id, at + 5)
        .unwrap();
    assert_eq!(replay["duplicate_replay"], true);
    assert_eq!(
        fixture
            .register_finding(
                Some(&bob),
                &series_id,
                &round1,
                FindingCategory::Observation,
                "Bob after withdrawal.",
                "b-after",
                at + 5,
            )
            .unwrap_err()
            .code(),
        "participant_withdrawn"
    );
    assert!(
        fixture
            .service
            .session_series_view(&bob, &series_id, at + 5)
            .is_ok()
    );
    let round2_receipt = fixture
        .service
        .start_next_round(
            &series_id,
            "owner",
            StartNextRoundRequest {
                focus: None,
                deadline_in_seconds: Some(3_600),
                participant_session_ids: None,
                idempotency_key: "limits-r2".into(),
            },
            at + 6,
        )
        .unwrap();
    let round2 = round2_receipt["round_id"].as_str().unwrap().to_string();
    // Only Alice was invited to round 2; Bob was not blocked or blocking.
    let participants = round2_receipt["participants"].as_array().unwrap();
    assert_eq!(participants.len(), 1);
    assert_eq!(participants[0]["participant_agent_id"], "colleague.alice");
    let bob_inbox = fixture.service.inbox(&bob, 20, at + 7).unwrap();
    assert!(
        bob_inbox["messages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|message| !message["body"].as_str().unwrap().contains(&round2))
    );
    let detail = fixture
        .service
        .owner_series_detail(&series_id, at + 7)
        .unwrap()
        .unwrap();
    assert_eq!(detail.summary.active_participants, 1);
    assert_eq!(detail.summary.withdrawn_participants, 1);
    // Round 2 expires without disclosure; the series remains active and can still finish.
    let expired = fixture.service.expire_rounds_due(at + 6 + 3_601).unwrap();
    assert_eq!(expired, 1);
    let completed = fixture
        .service
        .complete_series(
            &series_id,
            "owner",
            Some("Expired round preserved."),
            at + 6 + 3_700,
        )
        .unwrap();
    assert_eq!(completed["state"], "completed");
    let detail = fixture
        .service
        .owner_series_detail(&series_id, at + 6 + 3_700)
        .unwrap()
        .unwrap();
    assert_eq!(detail.summary.rounds_total, 2);
    assert_eq!(detail.summary.rounds_completed, 1);
    assert_eq!(detail.findings.len(), 2);
    assert_eq!(detail.summary.state, SeriesState::Completed);
    assert!(
        detail
            .rounds
            .iter()
            .any(|round| round.round_id == round2 && round.summary.state == RoundState::Expired)
    );
}

#[test]
fn summary_flags_unanimous_without_support_and_unresolved_contradiction() {
    let fixture = Fixture::new();
    let at = now();
    let alice = fixture.colleague("alice", at);
    let bob = fixture.colleague("bob", at);
    let created = fixture.create_series(&[&alice, &bob], "flags-series", at);
    let series_id = created["series_id"].as_str().unwrap().to_string();
    let round1 = created["round_id"].as_str().unwrap().to_string();
    for (session, key) in [(&alice, "a1"), (&bob, "b1")] {
        let (conv, msg, _) = fixture.invitation(session, &series_id, at + 1);
        fixture.answer(
            session,
            &conv,
            &msg,
            key,
            "x",
            "Agreed but unsupported",
            at + 2,
        );
    }
    fixture
        .service
        .disclose_series_round(&series_id, &round1, "owner", at + 3)
        .unwrap();
    let summary = fixture
        .service
        .owner_series_summary(&series_id, at + 4)
        .unwrap()
        .unwrap();
    assert_eq!(
        summary.latest_round_suggested_outcome_code.as_deref(),
        Some("converged")
    );
    assert!(summary.flags.unanimous_without_support);
    assert!(summary.flags.no_new_findings);
    assert!(summary.flags.positions_unchanged);
    assert!(!summary.flags.stable_disagreement);
    // Add a contradiction finding and no reviews: the flag stays honest.
    fixture
        .register_finding(
            Some(&alice),
            &series_id,
            &round1,
            FindingCategory::Contradiction,
            "A real unresolved contradiction.",
            "flag-contradiction",
            at + 5,
        )
        .unwrap();
    let summary = fixture
        .service
        .owner_series_summary(&series_id, at + 6)
        .unwrap()
        .unwrap();
    assert!(summary.flags.unresolved_contradiction_remains);
    assert!(summary.flags.review_coverage_incomplete);
    assert_eq!(summary.unresolved_contradictions.len(), 1);
    assert!(summary.deterministic);
    assert!(!summary.model_inference);
    let list = fixture.service.list_owner_series(at + 6).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].series_id, series_id);
}
