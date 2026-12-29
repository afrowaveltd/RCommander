use super::*;
use crate::durable_tasks::{TaskQuery, TaskStore};
use crate::external_sessions::{ExternalClientClaim, ExternalSessionRequest, ExternalTaskType};
use crate::task_events::ContinuationEventQuery;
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
        let profile_id = "round-fixture-profile".to_string();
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

    fn approved_session(
        &self,
        client_id: &str,
        agent: &str,
        permissions: &[AgentToolPermission],
        at: i64,
    ) -> ExternalSessionCredentials {
        let response = self
            .external
            .request_session(
                ExternalSessionRequest {
                    client: ExternalClientClaim {
                        client_id: client_id.to_string(),
                        client_instance_id: format!("{client_id}-instance-1"),
                        display_name: format!("Fixture colleague {client_id}"),
                        transport: "stdio_mcp".into(),
                        logical_agent_id: agent.to_string(),
                        serving_provider_id: Some("fixture-provider".into()),
                        serving_model_id: Some("fixture-model".into()),
                    },
                    requested_permissions: permissions.to_vec(),
                    requested_task_types: ExternalTaskType::ALL.to_vec(),
                    requested_duration_seconds: Some(86_400),
                    project_ref: None,
                    workspace_ref: None,
                    requested_task_ids: Vec::new(),
                    note: Some("consultation round fixture".into()),
                },
                at,
            )
            .unwrap();
        let credentials = ExternalSessionCredentials {
            session_id: response["session_id"].as_str().unwrap().to_string(),
            client_id: client_id.to_string(),
            client_instance_id: format!("{client_id}-instance-1"),
            client_secret: response["client_secret"].as_str().unwrap().to_string(),
        };
        self.external
            .approve_session(&credentials.session_id, "owner", None, at)
            .unwrap();
        credentials
    }

    fn colleague(&self, suffix: &str, at: i64) -> ExternalSessionCredentials {
        self.approved_session(
            &format!("client-{suffix}"),
            &format!("colleague.{suffix}"),
            &[AgentToolPermission::ExternalConsultationReceive],
            at,
        )
    }

    fn round_request(
        &self,
        sessions: &[&ExternalSessionCredentials],
        key: &str,
        title: &str,
    ) -> CreateRoundRequest {
        CreateRoundRequest {
            initiator_agent_id: "owner".into(),
            title: title.into(),
            question: format!("Should the fixture use option A? ({title})"),
            participant_session_ids: sessions
                .iter()
                .map(|session| session.session_id.clone())
                .collect(),
            owner_participates: false,
            mode: RoundMode::Independent,
            context_refs: vec!["fixture://context/one".into()],
            evidence_refs: vec!["evidence:fixture-1".into()],
            deadline_in_seconds: Some(3_600),
            limits: RoundLimits::default(),
            language: Some("en".into()),
            idempotency_key: key.into(),
        }
    }

    fn create_round(&self, sessions: &[&ExternalSessionCredentials], key: &str, at: i64) -> Value {
        self.service
            .create_round(self.round_request(sessions, key, "Fixture round"), at)
            .unwrap()
    }

    fn participant(receipt: &Value, agent: &str) -> (String, String) {
        let participants = receipt["participants"].as_array().unwrap();
        let entry = participants
            .iter()
            .find(|entry| entry["participant_agent_id"] == agent)
            .unwrap_or_else(|| panic!("participant {agent} missing in {receipt}"));
        (
            entry["conversation_id"].as_str().unwrap().to_string(),
            entry["invitation_message_id"].as_str().unwrap().to_string(),
        )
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

    fn invite_and_deliver(
        &self,
        session: &ExternalSessionCredentials,
        _conversation_id: &str,
        message_id: &str,
        at: i64,
    ) -> String {
        let inbox = self.service.inbox(session, 50, at).unwrap();
        let messages = inbox["messages"].as_array().unwrap();
        let message = messages
            .iter()
            .find(|message| message["id"] == message_id)
            .unwrap_or_else(|| panic!("invitation {message_id} not in inbox {inbox}"));
        assert_eq!(message["content_trust"], "data_only");
        message["body"].as_str().unwrap().to_string()
    }
}

fn now() -> i64 {
    1_800_000_000
}

fn round_detail_json(detail: &RoundDetail) -> String {
    serde_json::to_string(detail).unwrap()
}

#[test]
fn three_independent_participants_are_sealed_until_disclosure_and_disagreement_preserved() {
    let fixture = Fixture::new();
    let at = now();
    let alice = fixture.colleague("alice", at);
    let bob = fixture.colleague("bob", at);
    let carol = fixture.colleague("carol", at);
    let receipt = fixture.create_round(&[&alice, &bob, &carol], "round-1", at);
    assert_eq!(receipt["ok"], true);
    assert_eq!(receipt["state"], "open");
    assert_eq!(receipt["mode"], "independent");
    assert_eq!(receipt["automatic_inference"], false);
    assert_eq!(receipt["participants"].as_array().unwrap().len(), 3);
    let round_id = receipt["round_id"].as_str().unwrap().to_string();

    let (a_conv, a_msg) = Fixture::participant(&receipt, "colleague.alice");
    let (b_conv, b_msg) = Fixture::participant(&receipt, "colleague.bob");
    let (c_conv, c_msg) = Fixture::participant(&receipt, "colleague.carol");

    let a_body = fixture.invite_and_deliver(&alice, &a_conv, &a_msg, at + 1);
    let b_body = fixture.invite_and_deliver(&bob, &b_conv, &b_msg, at + 1);
    let c_body = fixture.invite_and_deliver(&carol, &c_conv, &c_msg, at + 1);
    for body in [&a_body, &b_body, &c_body] {
        assert!(body.contains("Should the fixture use option A?"));
        assert!(body.contains("stays sealed") || body.contains("sealed"));
    }

    // Explicit voluntary acceptance is supported and does not count as an answer.
    fixture
        .respond(
            &alice,
            &a_conv,
            &a_msg,
            "accept-alice",
            ResponderAction::Accept,
            "",
            None,
            None,
            at + 2,
        )
        .unwrap();
    fixture.answer(
        &alice,
        &a_conv,
        &a_msg,
        "answer-alice",
        "use_wal",
        "Use WAL for the ledger.",
        at + 3,
    );
    fixture.answer(
        &bob,
        &b_conv,
        &b_msg,
        "answer-bob",
        "rollback_journal",
        "Keep the rollback journal.",
        at + 4,
    );
    fixture.answer(
        &carol,
        &c_conv,
        &c_msg,
        "answer-carol",
        "defer_decision",
        "Decide after measurements.",
        at + 5,
    );

    // Before the disclosure point, each participant sees only their own response.
    for (session, own_position, forbidden) in [
        (&alice, "use_wal", ["rollback_journal", "defer_decision"]),
        (&bob, "rollback_journal", ["use_wal", "defer_decision"]),
        (&carol, "defer_decision", ["use_wal", "rollback_journal"]),
    ] {
        let view = fixture
            .service
            .round_view_for_session(session, &round_id, at + 6)
            .unwrap();
        let detail: RoundDetail =
            serde_json::from_value(view["round"].clone()).expect("round detail json");
        assert!(detail.responses_sealed);
        assert_eq!(detail.responses.len(), 1);
        assert_eq!(detail.responses[0].position.as_deref(), Some(own_position));
        assert!(detail.analysis.is_none());
        assert!(detail.discussion.is_empty());
        assert_eq!(detail.participants.len(), 1);
        assert_eq!(detail.summary.participants_total, 3);
        let serialized = round_detail_json(&detail);
        for secret in forbidden {
            assert!(
                !serialized.contains(secret),
                "sealed position leaked: {secret}"
            );
        }
    }

    // The owner view also stays sealed until disclosure: no bodies, positions or analysis.
    let owner_detail = fixture
        .service
        .owner_round_detail(&round_id, at + 6)
        .unwrap()
        .unwrap();
    assert!(owner_detail.responses_sealed);
    assert_eq!(owner_detail.responses.len(), 0);
    assert_eq!(owner_detail.sealed_response_count, 3);
    assert!(owner_detail.analysis.is_none());
    let serialized_owner = round_detail_json(&owner_detail);
    for secret in ["use_wal", "rollback_journal", "defer_decision", "Use WAL"] {
        assert!(
            !serialized_owner.contains(secret),
            "owner pre-disclosure view leaked {secret}"
        );
    }

    // Owner summary still exposes participation state without response content.
    let summaries = fixture.service.list_owner_rounds(at + 6).unwrap();
    assert_eq!(summaries.len(), 1);
    assert!(summaries[0].responses_sealed);
    assert_eq!(summaries[0].responses_submitted, 3);
    assert_eq!(summaries[0].needs_owner_reasons, vec!["ready_to_disclose"]);

    // Only the owner or initiator may disclose.
    let forbidden = fixture
        .service
        .disclose_round(&round_id, "colleague.alice", at + 7)
        .unwrap_err();
    assert_eq!(forbidden.code(), "round_forbidden");

    let disclosed = fixture
        .service
        .disclose_round(&round_id, "owner", at + 8)
        .unwrap();
    assert_eq!(disclosed["state"], "disclosed");
    assert_eq!(disclosed["responses_disclosed"], true);

    // After disclosure all participants see every response and the deterministic summary.
    let view = fixture
        .service
        .round_view_for_session(&alice, &round_id, at + 9)
        .unwrap();
    let detail: RoundDetail = serde_json::from_value(view["round"].clone()).unwrap();
    assert!(!detail.responses_sealed);
    assert_eq!(detail.responses.len(), 3);
    assert_eq!(detail.participants.len(), 3);
    let analysis = detail.analysis.as_ref().expect("analysis after disclosure");
    assert!(analysis.deterministic);
    assert!(!analysis.model_inference);
    assert_eq!(analysis.answered, 3);
    assert_eq!(analysis.positions.len(), 3);
    assert_eq!(
        analysis.suggested_outcome,
        Some(RoundOutcome::Unresolved),
        "three distinct opinions are unresolved, not converged"
    );
    assert_eq!(analysis.positions.len(), 3);
    let grouped: std::collections::BTreeSet<String> = analysis
        .positions
        .iter()
        .flat_map(|group| group.participants.clone())
        .collect();
    assert_eq!(grouped.len(), 3, "all three opinions are preserved");
    assert_eq!(detail.responses[0].content_trust, "data_only");

    // Agreement cannot be manufactured by closing the round.
    let converged = fixture
        .service
        .close_round(&round_id, "owner", RoundOutcome::Converged, None, at + 10)
        .unwrap_err();
    assert_eq!(converged.code(), "outcome_contradicts_record");

    let closed = fixture
        .service
        .close_round(
            &round_id,
            "owner",
            RoundOutcome::PartialDisagreement,
            Some("three different positions; no shared conclusion"),
            at + 11,
        )
        .unwrap();
    assert_eq!(closed["state"], "closed");
    assert_eq!(closed["outcome"], "partial_disagreement");
    assert_eq!(closed["agreement_manufactured"], false);
    assert_eq!(
        closed["deterministic_analysis"]["suggested_outcome"],
        "unresolved"
    );

    // All original opinions and the disagreement remain visible after close.
    let closed_detail = fixture
        .service
        .owner_round_detail(&round_id, at + 12)
        .unwrap()
        .unwrap();
    assert_eq!(closed_detail.responses.len(), 3);
    assert_eq!(
        closed_detail.summary.outcome,
        Some(RoundOutcome::PartialDisagreement)
    );
    assert_eq!(
        closed_detail.analysis.as_ref().unwrap().answered,
        3,
        "minority opinions are preserved"
    );
    let again = fixture
        .service
        .close_round(&round_id, "owner", RoundOutcome::Unresolved, None, at + 13)
        .unwrap_err();
    assert_eq!(again.code(), "round_closed");
}

#[test]
fn premature_disclosure_is_blocked_across_all_participant_paths() {
    let fixture = Fixture::new();
    let at = now();
    let alice = fixture.colleague("alice", at);
    let bob = fixture.colleague("bob", at);
    let outsider = fixture.colleague("outsider", at);
    let receipt = fixture.create_round(&[&alice, &bob], "round-2", at);
    let round_id = receipt["round_id"].as_str().unwrap().to_string();
    let (a_conv, a_msg) = Fixture::participant(&receipt, "colleague.alice");
    let (b_conv, b_msg) = Fixture::participant(&receipt, "colleague.bob");
    fixture.invite_and_deliver(&alice, &a_conv, &a_msg, at + 1);
    fixture.invite_and_deliver(&bob, &b_conv, &b_msg, at + 1);
    fixture.answer(
        &alice,
        &a_conv,
        &a_msg,
        "a-answer",
        "secret_position_alice",
        "Alice secret reasoning body.",
        at + 2,
    );

    // Bob cannot read Alice's response via his own round view.
    let bob_view = fixture
        .service
        .round_view_for_session(&bob, &round_id, at + 3)
        .unwrap();
    let serialized = bob_view.to_string();
    assert!(!serialized.contains("secret_position_alice"));
    assert!(!serialized.contains("Alice secret reasoning body"));

    // Bob cannot read Alice's conversation or respond into it.
    let hijack = fixture
        .respond(
            &bob,
            &a_conv,
            &a_msg,
            "bob-hijack",
            ResponderAction::Reply,
            "Hijacked.",
            None,
            Some("hijack"),
            at + 3,
        )
        .unwrap_err();
    assert_eq!(hijack.code(), "message_out_of_scope");

    // An outsider session is rejected on every round path.
    let outsider_view = fixture
        .service
        .round_view_for_session(&outsider, &round_id, at + 3)
        .unwrap_err();
    assert_eq!(outsider_view.code(), "round_forbidden");
    let outsider_post = fixture
        .service
        .post_session_round_message(
            &outsider,
            &round_id,
            RoundMessageRequest {
                kind: RoundMessageKind::Clarify,
                text: "Let me in.".into(),
                in_reply_to: None,
                evidence_refs: Vec::new(),
                position: None,
                stance: None,
                idempotency_key: "outsider-1".into(),
            },
            at + 3,
        )
        .unwrap_err();
    assert_eq!(outsider_post.code(), "round_forbidden");
    let outsider_list = fixture
        .service
        .list_session_rounds(&outsider, 10, at + 3)
        .unwrap();
    assert!(outsider_list["rounds"].as_array().unwrap().is_empty());
    let owner_detail = fixture
        .service
        .owner_round_detail(&round_id, at + 3)
        .unwrap()
        .unwrap();
    assert!(!round_detail_json(&owner_detail).contains("secret_position_alice"));

    // An unauthenticated/revoked session is refused before any round data is returned.
    fixture
        .external
        .revoke_session(&alice.session_id, "owner", Some("test"), at + 4)
        .unwrap();
    let revoked_view = fixture
        .service
        .round_view_for_session(&alice, &round_id, at + 5)
        .unwrap_err();
    assert_eq!(revoked_view.code(), "session_revoked");

    // Continuation events for Bob (delivery/ack) carry no opinion text.
    let events = fixture
        .store
        .list_continuation_events(&ContinuationEventQuery {
            recipient: Some("colleague.bob".into()),
            limit: 50,
            ..Default::default()
        })
        .unwrap();
    let event_text = serde_json::to_string(&events).unwrap_or_default();
    assert!(!event_text.contains("secret_position_alice"));
    assert!(!event_text.contains("Alice secret reasoning body"));
}

#[test]
fn duplicate_submissions_and_idempotency_are_deterministic() {
    let fixture = Fixture::new();
    let at = now();
    let alice = fixture.colleague("alice", at);
    let bob = fixture.colleague("bob", at);
    let request = fixture.round_request(&[&alice, &bob], "round-dup", "Duplicate round");
    let receipt = fixture.service.create_round(request.clone(), at).unwrap();
    let round_id = receipt["round_id"].as_str().unwrap().to_string();
    // Same key + same content replays the same durable round.
    let replay = fixture
        .service
        .create_round(request.clone(), at + 1)
        .unwrap();
    assert_eq!(replay["duplicate_replay"], true);
    assert_eq!(replay["round_id"], round_id);
    // Same key + different content conflicts.
    let mut different = request.clone();
    different.question = "Different question?".into();
    let conflict = fixture.service.create_round(different, at + 1).unwrap_err();
    assert_eq!(conflict.code(), "idempotency_conflict");

    let (a_conv, a_msg) = Fixture::participant(&receipt, "colleague.alice");
    fixture.invite_and_deliver(&alice, &a_conv, &a_msg, at + 2);
    fixture
        .respond(
            &alice,
            &a_conv,
            &a_msg,
            "accept-1",
            ResponderAction::Accept,
            "",
            None,
            None,
            at + 3,
        )
        .unwrap();
    let accept_replay = fixture
        .respond(
            &alice,
            &a_conv,
            &a_msg,
            "accept-1",
            ResponderAction::Accept,
            "",
            None,
            None,
            at + 4,
        )
        .unwrap();
    assert_eq!(accept_replay["duplicate_replay"], true);
    let accept_again = fixture
        .respond(
            &alice,
            &a_conv,
            &a_msg,
            "accept-2",
            ResponderAction::Accept,
            "",
            None,
            None,
            at + 4,
        )
        .unwrap_err();
    assert_eq!(accept_again.code(), "duplicate_response");

    let answer = fixture
        .respond(
            &alice,
            &a_conv,
            &a_msg,
            "answer-1",
            ResponderAction::Reply,
            "Answer with position.",
            Some(RoundStance::Answer),
            Some("position_a"),
            at + 5,
        )
        .unwrap();
    let answer_id = answer["message_id"].as_str().unwrap().to_string();
    let answer_replay = fixture
        .respond(
            &alice,
            &a_conv,
            &a_msg,
            "answer-1",
            ResponderAction::Reply,
            "Answer with position.",
            Some(RoundStance::Answer),
            Some("position_a"),
            at + 6,
        )
        .unwrap();
    assert_eq!(answer_replay["duplicate_replay"], true);
    let answer_conflict = fixture
        .respond(
            &alice,
            &a_conv,
            &a_msg,
            "answer-1",
            ResponderAction::Reply,
            "Different text.",
            Some(RoundStance::Answer),
            Some("position_a"),
            at + 6,
        )
        .unwrap_err();
    assert_eq!(answer_conflict.code(), "idempotency_conflict");
    let stance_conflict = fixture
        .respond(
            &alice,
            &a_conv,
            &a_msg,
            "answer-1",
            ResponderAction::Reply,
            "Answer with position.",
            Some(RoundStance::Uncertain),
            None,
            at + 6,
        )
        .unwrap_err();
    assert_eq!(stance_conflict.code(), "idempotency_conflict");
    let second_answer = fixture
        .respond(
            &alice,
            &a_conv,
            &a_msg,
            "answer-2",
            ResponderAction::Reply,
            "Second answer.",
            None,
            Some("position_b"),
            at + 6,
        )
        .unwrap_err();
    assert_eq!(second_answer.code(), "conversation_closed");

    fixture
        .service
        .disclose_round(&round_id, "owner", at + 7)
        .unwrap();
    let revision = fixture
        .service
        .post_session_round_message(
            &alice,
            &round_id,
            RoundMessageRequest {
                kind: RoundMessageKind::Revision,
                text: "Revised reasoning.".into(),
                in_reply_to: None,
                evidence_refs: vec!["evidence:revision".into()],
                position: Some("position_b".into()),
                stance: Some(RoundStance::Answer),
                idempotency_key: "rev-1".into(),
            },
            at + 8,
        )
        .unwrap();
    assert_eq!(revision["kind"], "revision");
    let revision_replay = fixture
        .service
        .post_session_round_message(
            &alice,
            &round_id,
            RoundMessageRequest {
                kind: RoundMessageKind::Revision,
                text: "Revised reasoning.".into(),
                in_reply_to: None,
                evidence_refs: vec!["evidence:revision".into()],
                position: Some("position_b".into()),
                stance: Some(RoundStance::Answer),
                idempotency_key: "rev-1".into(),
            },
            at + 8,
        )
        .unwrap();
    assert_eq!(revision_replay["duplicate_replay"], true);
    let revision_conflict = fixture
        .service
        .post_session_round_message(
            &alice,
            &round_id,
            RoundMessageRequest {
                kind: RoundMessageKind::Revision,
                text: "Other reasoning.".into(),
                in_reply_to: None,
                evidence_refs: Vec::new(),
                position: Some("position_b".into()),
                stance: Some(RoundStance::Answer),
                idempotency_key: "rev-1".into(),
            },
            at + 8,
        )
        .unwrap_err();
    assert_eq!(revision_conflict.code(), "idempotency_conflict");
    let duplicate_revision = fixture
        .service
        .post_session_round_message(
            &alice,
            &round_id,
            RoundMessageRequest {
                kind: RoundMessageKind::Revision,
                text: "Revised reasoning.".into(),
                in_reply_to: None,
                evidence_refs: vec!["evidence:revision".into()],
                position: Some("position_b".into()),
                stance: Some(RoundStance::Answer),
                idempotency_key: "rev-2".into(),
            },
            at + 8,
        )
        .unwrap_err();
    assert_eq!(duplicate_revision.code(), "duplicate_message");
    let detail = fixture
        .service
        .owner_round_detail(&round_id, at + 9)
        .unwrap()
        .unwrap();
    assert_eq!(
        detail.responses.len(),
        2,
        "original and revision are preserved"
    );
    assert_eq!(detail.responses[0].id, answer_id);
    assert_eq!(detail.responses[0].revision, 1);
    assert_eq!(detail.responses[1].revision, 2);
    assert_eq!(
        detail.responses[1].supersedes.as_deref(),
        Some(answer_id.as_str())
    );
    assert_eq!(
        detail.analysis.as_ref().unwrap().latest_responses[0]
            .position
            .as_deref(),
        Some("position_b")
    );
}

#[test]
fn declined_deferred_uncertain_insufficient_and_withdrawn_are_legitimate_outcomes() {
    let fixture = Fixture::new();
    let at = now();
    let p1 = fixture.colleague("p1", at);
    let p2 = fixture.colleague("p2", at);
    let p3 = fixture.colleague("p3", at);
    let p4 = fixture.colleague("p4", at);
    let p5 = fixture.colleague("p5", at);
    let receipt = fixture.create_round(&[&p1, &p2, &p3, &p4, &p5], "round-legit", at);
    let round_id = receipt["round_id"].as_str().unwrap().to_string();
    let participants: Vec<(ExternalSessionCredentials, String, String)> = [
        ("colleague.p1", &p1),
        ("colleague.p2", &p2),
        ("colleague.p3", &p3),
        ("colleague.p4", &p4),
        ("colleague.p5", &p5),
    ]
    .into_iter()
    .map(|(agent, session)| {
        let (conv, msg) = Fixture::participant(&receipt, agent);
        fixture.invite_and_deliver(session, &conv, &msg, at + 1);
        (session.clone(), conv, msg)
    })
    .collect();

    // p1 declines; no failure penalty or hidden scheduling state is created.
    let decline = fixture
        .respond(
            &participants[0].0,
            &participants[0].1,
            &participants[0].2,
            "decline-1",
            ResponderAction::Decline,
            "I cannot take part this time.",
            None,
            None,
            at + 2,
        )
        .unwrap();
    assert_eq!(decline["state"], "declined");
    let after_decline = fixture
        .respond(
            &participants[0].0,
            &participants[0].1,
            &participants[0].2,
            "decline-2",
            ResponderAction::Reply,
            "Actually joining.",
            None,
            Some("late"),
            at + 3,
        )
        .unwrap_err();
    assert_eq!(after_decline.code(), "participant_declined");

    // p2 defers; the round stays open and is never blocked by the deferral.
    let defer = fixture
        .respond(
            &participants[1].0,
            &participants[1].1,
            &participants[1].2,
            "defer-1",
            ResponderAction::Defer,
            "Not sure yet.",
            None,
            None,
            at + 2,
        )
        .unwrap();
    assert_eq!(defer["state"], "deferred");

    // p3 expresses uncertainty; p4 explains insufficient information (empty text allowed).
    let uncertain = fixture
        .respond(
            &participants[2].0,
            &participants[2].1,
            &participants[2].2,
            "uncertain-1",
            ResponderAction::Reply,
            "I am not confident enough to pick a position.",
            Some(RoundStance::Uncertain),
            None,
            at + 2,
        )
        .unwrap();
    assert_eq!(uncertain["state"], "answered");
    let insufficient = fixture
        .respond(
            &participants[3].0,
            &participants[3].1,
            &participants[3].2,
            "insufficient-1",
            ResponderAction::Reply,
            "",
            Some(RoundStance::InsufficientInfo),
            None,
            at + 2,
        )
        .unwrap();
    assert_eq!(insufficient["state"], "answered");

    // p5 answers, then withdraws before disclosure; the original answer is preserved.
    fixture.answer(
        &participants[4].0,
        &participants[4].1,
        &participants[4].2,
        "p5-answer",
        "option_a",
        "I would use option A.",
        at + 2,
    );
    let withdraw = fixture
        .respond(
            &participants[4].0,
            &participants[4].1,
            &participants[4].2,
            "p5-withdraw",
            ResponderAction::Withdraw,
            "Withdrawing before disclosure.",
            None,
            None,
            at + 3,
        )
        .unwrap();
    assert_eq!(withdraw["state"], "answered");
    let after_withdraw = fixture
        .respond(
            &participants[4].0,
            &participants[4].1,
            &participants[4].2,
            "p5-reply-2",
            ResponderAction::Reply,
            "Trying again.",
            None,
            Some("option_b"),
            at + 4,
        )
        .unwrap_err();
    assert_eq!(after_withdraw.code(), "participant_withdrawn");

    let before = fixture
        .service
        .owner_round_detail(&round_id, at + 4)
        .unwrap()
        .unwrap();
    assert!(before.responses_sealed);
    assert!(before.analysis.is_none());

    fixture
        .service
        .disclose_round(&round_id, "owner", at + 5)
        .unwrap();
    let detail = fixture
        .service
        .owner_round_detail(&round_id, at + 6)
        .unwrap()
        .unwrap();
    let by_id: std::collections::BTreeMap<_, _> = detail
        .participants
        .iter()
        .map(|participant| (participant.participant_agent_id.as_str(), participant.state))
        .collect();
    assert_eq!(by_id["colleague.p1"], RoundParticipantState::Declined);
    assert_eq!(by_id["colleague.p2"], RoundParticipantState::Deferred);
    assert_eq!(by_id["colleague.p3"], RoundParticipantState::Uncertain);
    assert_eq!(
        by_id["colleague.p4"],
        RoundParticipantState::InsufficientInfo
    );
    assert_eq!(by_id["colleague.p5"], RoundParticipantState::Withdrawn);
    let analysis = detail.analysis.as_ref().unwrap();
    assert_eq!(analysis.answered, 0);
    assert_eq!(analysis.uncertain, 1);
    assert_eq!(analysis.insufficient_info, 1);
    assert_eq!(analysis.declined, 1);
    assert_eq!(analysis.deferred, 1);
    assert_eq!(analysis.withdrawn, 1);
    assert_eq!(analysis.not_responded, 0);
    assert_eq!(
        analysis.suggested_outcome,
        Some(RoundOutcome::InsufficientEvidence)
    );
    // The withdrawn participant's preserved original response is still in the record.
    assert!(
        detail
            .responses
            .iter()
            .any(|response| response.participant_agent_id == "colleague.p5"
                && response.body == "I would use option A.")
    );
    let closed = fixture
        .service
        .close_round(
            &round_id,
            "owner",
            RoundOutcome::InsufficientEvidence,
            Some("no substantive peer position available"),
            at + 7,
        )
        .unwrap();
    assert_eq!(closed["outcome"], "insufficient_evidence");
    // Close cancels any still-pending conversations/tasks without penalty claims.
    let p2_conversation = fixture
        .service
        .owner_detail(&participants[1].1, at + 7)
        .unwrap()
        .unwrap();
    assert!(p2_conversation.conversation.state.is_terminal());
}

#[test]
fn owner_participates_as_colleague_and_agreement_validation_is_honest() {
    let fixture = Fixture::new();
    let at = now();
    let alice = fixture.colleague("alice", at);
    let bob = fixture.colleague("bob", at);
    let mut request = fixture.round_request(&[&alice, &bob], "round-owner", "Owner opinion round");
    request.owner_participates = true;
    let receipt = fixture.service.create_round(request, at).unwrap();
    let round_id = receipt["round_id"].as_str().unwrap().to_string();
    assert!(
        receipt["participants"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["participant_agent_id"] == "owner")
    );

    let (a_conv, a_msg) = Fixture::participant(&receipt, "colleague.alice");
    let (b_conv, b_msg) = Fixture::participant(&receipt, "colleague.bob");
    fixture.invite_and_deliver(&alice, &a_conv, &a_msg, at + 1);
    fixture.invite_and_deliver(&bob, &b_conv, &b_msg, at + 1);

    let owner_opinion = fixture
        .service
        .submit_owner_round_response(
            &round_id,
            "owner",
            RoundSubmitRequest {
                stance: RoundStance::Answer,
                position: Some("use_wal".into()),
                text: "I also prefer WAL.".into(),
                evidence_refs: vec!["evidence:owner-1".into()],
                idempotency_key: "owner-op-1".into(),
            },
            at + 2,
        )
        .unwrap();
    assert_eq!(owner_opinion["sealed_until_disclosure"], true);
    let owner_replay = fixture
        .service
        .submit_owner_round_response(
            &round_id,
            "owner",
            RoundSubmitRequest {
                stance: RoundStance::Answer,
                position: Some("use_wal".into()),
                text: "I also prefer WAL.".into(),
                evidence_refs: vec!["evidence:owner-1".into()],
                idempotency_key: "owner-op-1".into(),
            },
            at + 2,
        )
        .unwrap();
    assert_eq!(owner_replay["duplicate_replay"], true);
    let owner_duplicate = fixture
        .service
        .submit_owner_round_response(
            &round_id,
            "owner",
            RoundSubmitRequest {
                stance: RoundStance::Answer,
                position: Some("use_wal".into()),
                text: "Second opinion.".into(),
                evidence_refs: Vec::new(),
                idempotency_key: "owner-op-2".into(),
            },
            at + 2,
        )
        .unwrap_err();
    assert_eq!(owner_duplicate.code(), "duplicate_response");

    // The owner's opinion is sealed from participants until disclosure.
    let alice_sealed = fixture
        .service
        .round_view_for_session(&alice, &round_id, at + 3)
        .unwrap();
    assert!(!alice_sealed.to_string().contains("I also prefer WAL."));
    let alice_detail: RoundDetail = serde_json::from_value(alice_sealed["round"].clone()).unwrap();
    assert_eq!(alice_detail.responses.len(), 0);

    // Owner opinion is visible to the owner in their own sealed view.
    let owner_detail = fixture
        .service
        .owner_round_detail(&round_id, at + 3)
        .unwrap()
        .unwrap();
    assert_eq!(owner_detail.responses.len(), 1);
    assert_eq!(owner_detail.responses[0].participant_agent_id, "owner");
    assert_eq!(owner_detail.responses[0].kind, RoundActorKind::Owner);
    assert!(!owner_detail.can_owner_opinion);

    fixture.answer(
        &alice,
        &a_conv,
        &a_msg,
        "a-answer",
        "use_wal",
        "Alice agrees with WAL.",
        at + 4,
    );
    fixture.answer(
        &bob,
        &b_conv,
        &b_msg,
        "b-answer",
        "use_wal",
        "Bob agrees with WAL.",
        at + 5,
    );
    let disclosed = fixture
        .service
        .disclose_round(&round_id, "owner", at + 6)
        .unwrap();
    assert_eq!(disclosed["state"], "disclosed");
    let detail = fixture
        .service
        .owner_round_detail(&round_id, at + 7)
        .unwrap()
        .unwrap();
    let analysis = detail.analysis.as_ref().unwrap();
    assert_eq!(analysis.answered, 3);
    assert_eq!(analysis.positions.len(), 1);
    assert_eq!(analysis.positions[0].position.as_deref(), Some("use_wal"));
    assert_eq!(analysis.suggested_outcome, Some(RoundOutcome::Converged));
    assert_eq!(detail.discussion.len(), 0);

    // A post-disclosure disagreement blocks declaring convergence until addressed.
    let bob_response_id = detail
        .responses
        .iter()
        .find(|response| response.participant_agent_id == "colleague.bob")
        .unwrap()
        .id
        .clone();
    fixture
        .service
        .post_session_round_message(
            &bob,
            &round_id,
            RoundMessageRequest {
                kind: RoundMessageKind::Disagree,
                text: "On reflection the WAL trade-off worries me.".into(),
                in_reply_to: Some(bob_response_id.clone()),
                evidence_refs: Vec::new(),
                position: None,
                stance: None,
                idempotency_key: "bob-disagree".into(),
            },
            at + 8,
        )
        .unwrap();
    let blocked = fixture
        .service
        .close_round(&round_id, "owner", RoundOutcome::Converged, None, at + 9)
        .unwrap_err();
    assert_eq!(blocked.code(), "outcome_contradicts_record");
    let after_objection = fixture
        .service
        .owner_round_detail(&round_id, at + 9)
        .unwrap()
        .unwrap();
    assert_eq!(
        after_objection
            .analysis
            .as_ref()
            .unwrap()
            .unresolved_objections
            .len(),
        1
    );
    assert_eq!(
        after_objection.analysis.as_ref().unwrap().suggested_outcome,
        Some(RoundOutcome::PartialDisagreement)
    );

    // Bob revises the conclusion; original and revision remain retrievable.
    fixture
        .service
        .post_session_round_message(
            &bob,
            &round_id,
            RoundMessageRequest {
                kind: RoundMessageKind::Revision,
                text: "After discussion I prefer the rollback journal.".into(),
                in_reply_to: None,
                evidence_refs: vec!["evidence:bob-revised".into()],
                position: Some("rollback_journal".into()),
                stance: Some(RoundStance::Answer),
                idempotency_key: "bob-revise".into(),
            },
            at + 10,
        )
        .unwrap();
    let after_revision = fixture
        .service
        .owner_round_detail(&round_id, at + 11)
        .unwrap()
        .unwrap();
    let bob_entries: Vec<_> = after_revision
        .responses
        .iter()
        .filter(|response| response.participant_agent_id == "colleague.bob")
        .collect();
    assert_eq!(bob_entries.len(), 2);
    assert_eq!(bob_entries[0].revision, 1);
    assert_eq!(bob_entries[0].position.as_deref(), Some("use_wal"));
    assert_eq!(bob_entries[1].revision, 2);
    assert_eq!(bob_entries[1].position.as_deref(), Some("rollback_journal"));
    let analysis = after_revision.analysis.as_ref().unwrap();
    assert_eq!(analysis.positions.len(), 2);
    assert_eq!(
        analysis.suggested_outcome,
        Some(RoundOutcome::PartialDisagreement)
    );
    assert_eq!(analysis.minority_positions.len(), 1);
    assert_eq!(
        analysis.minority_positions[0].position.as_deref(),
        Some("rollback_journal")
    );
    let closed = fixture
        .service
        .close_round(
            &round_id,
            "owner",
            RoundOutcome::PartialDisagreement,
            Some("discussion produced a substantive minority position"),
            at + 12,
        )
        .unwrap();
    assert_eq!(closed["outcome"], "partial_disagreement");

    // Owner can also revise their own opinion after disclosure; revision chain kept.
    fixture
        .service
        .post_owner_round_message(
            &round_id,
            "owner",
            RoundMessageRequest {
                kind: RoundMessageKind::Revision,
                text: "Revised owner view.".into(),
                in_reply_to: None,
                evidence_refs: Vec::new(),
                position: Some("use_wal".into()),
                stance: Some(RoundStance::Answer),
                idempotency_key: "owner-rev".into(),
            },
            at + 12,
        )
        .unwrap_err(); // closed round refuses messages
    assert!(
        fixture
            .service
            .owner_round_detail(&round_id, at + 12)
            .unwrap()
            .is_some()
    );
}

#[test]
fn revoked_missing_and_deadline_expired_rounds_do_not_block_others_or_merge_outcomes() {
    let fixture = Fixture::new();
    let at = now();
    let alice = fixture.colleague("alice", at);
    let bob = fixture.colleague("bob", at);
    let carol = fixture.colleague("carol", at);

    // A revoked session cannot be added to a new round.
    let revoked_early = fixture.colleague("revoked", at);
    fixture
        .external
        .revoke_session(&revoked_early.session_id, "owner", Some("test"), at + 1)
        .unwrap();
    let mut bad_request = fixture.round_request(&[&alice, &revoked_early], "round-bad", "Bad");
    bad_request.idempotency_key = "round-bad".into();
    let refused = fixture
        .service
        .create_round(bad_request, at + 1)
        .unwrap_err();
    assert_eq!(refused.code(), "recipient_unavailable");

    let receipt = fixture.create_round(&[&alice, &bob, &carol], "round-unavailable", at);
    let round_id = receipt["round_id"].as_str().unwrap().to_string();
    let (a_conv, a_msg) = Fixture::participant(&receipt, "colleague.alice");
    let (b_conv, b_msg) = Fixture::participant(&receipt, "colleague.bob");
    let (c_conv, c_msg) = Fixture::participant(&receipt, "colleague.carol");
    fixture.invite_and_deliver(&alice, &a_conv, &a_msg, at + 1);
    fixture.invite_and_deliver(&carol, &c_conv, &c_msg, at + 1);
    fixture.answer(
        &alice,
        &a_conv,
        &a_msg,
        "a-answer",
        "option_a",
        "Alice answers.",
        at + 2,
    );

    // Bob is revoked during the active round; Carol never responds (missing).
    fixture
        .external
        .revoke_session(&bob.session_id, "owner", Some("test"), at + 3)
        .unwrap();
    let bob_view = fixture
        .service
        .round_view_for_session(&bob, &round_id, at + 4)
        .unwrap_err();
    assert_eq!(bob_view.code(), "session_revoked");
    let bob_respond = fixture
        .respond(
            &bob,
            &b_conv,
            &b_msg,
            "b-late",
            ResponderAction::Reply,
            "Late answer.",
            None,
            Some("option_b"),
            at + 4,
        )
        .unwrap_err();
    assert_eq!(bob_respond.code(), "session_revoked");

    // The round still discloses and closes; records for every participant remain.
    fixture
        .service
        .disclose_round(&round_id, "owner", at + 5)
        .unwrap();
    let detail = fixture
        .service
        .owner_round_detail(&round_id, at + 6)
        .unwrap()
        .unwrap();
    let bob_entry = detail
        .participants
        .iter()
        .find(|entry| entry.participant_agent_id == "colleague.bob")
        .unwrap();
    assert!(bob_entry.unavailable);
    assert_eq!(bob_entry.session_state.as_deref(), Some("revoked"));
    let carol_entry = detail
        .participants
        .iter()
        .find(|entry| entry.participant_agent_id == "colleague.carol")
        .unwrap();
    assert_eq!(carol_entry.state, RoundParticipantState::Invited);
    let analysis = detail.analysis.as_ref().unwrap();
    assert_eq!(analysis.answered, 1);
    assert_eq!(analysis.not_responded, 2);
    assert_eq!(
        analysis.suggested_outcome,
        Some(RoundOutcome::InsufficientEvidence)
    );
    let closed = fixture
        .service
        .close_round(
            &round_id,
            "owner",
            RoundOutcome::InsufficientEvidence,
            Some("only one colleague answered"),
            at + 7,
        )
        .unwrap();
    assert_eq!(closed["outcome"], "insufficient_evidence");

    // Deadline expiry is a separate lifecycle state with no intellectual outcome.
    let deadline_receipt = fixture.create_round(&[&alice, &carol], "round-deadline", at + 10);
    let deadline_round = deadline_receipt["round_id"].as_str().unwrap().to_string();
    let (da_conv, da_msg) = Fixture::participant(&deadline_receipt, "colleague.alice");
    let (dc_conv, dc_msg) = Fixture::participant(&deadline_receipt, "colleague.carol");
    fixture.invite_and_deliver(&alice, &da_conv, &da_msg, at + 10);
    fixture.invite_and_deliver(&carol, &dc_conv, &dc_msg, at + 10);
    fixture.answer(
        &alice,
        &da_conv,
        &da_msg,
        "da-answer",
        "option_a",
        "Answered before the deadline.",
        at + 11,
    );
    let expired_count = fixture.service.expire_rounds_due(at + 10 + 3_601).unwrap();
    assert_eq!(expired_count, 1);
    let expired = fixture
        .service
        .owner_round_detail(&deadline_round, at + 3_700)
        .unwrap()
        .unwrap();
    assert_eq!(expired.summary.state, RoundState::Expired);
    assert_eq!(expired.summary.outcome, None);
    assert_eq!(expired.cancel_reason, None);
    let late = fixture
        .respond(
            &carol,
            &dc_conv,
            &dc_msg,
            "late-answer",
            ResponderAction::Reply,
            "Too late.",
            None,
            Some("option_b"),
            at + 3_700,
        )
        .unwrap_err();
    assert_eq!(late.code(), "round_expired");
    let close_expired = fixture
        .service
        .close_round(
            &deadline_round,
            "owner",
            RoundOutcome::InsufficientEvidence,
            None,
            at + 3_700,
        )
        .unwrap_err();
    assert_eq!(close_expired.code(), "round_closed");
    // Responses collected before expiry are preserved for the owner.
    assert!(
        expired
            .responses
            .iter()
            .any(|response| response.body == "Answered before the deadline.")
    );
}

#[test]
fn concurrent_responses_and_restart_recovery_lose_nothing() {
    let fixture = Fixture::new();
    let at = now();
    let alice = fixture.colleague("alice", at);
    let bob = fixture.colleague("bob", at);
    let carol = fixture.colleague("carol", at);
    let receipt = fixture.create_round(&[&alice, &bob, &carol], "round-concurrent", at);
    let round_id = receipt["round_id"].as_str().unwrap().to_string();
    let (a_conv, a_msg) = Fixture::participant(&receipt, "colleague.alice");
    let (b_conv, b_msg) = Fixture::participant(&receipt, "colleague.bob");
    let (c_conv, c_msg) = Fixture::participant(&receipt, "colleague.carol");
    fixture.invite_and_deliver(&alice, &a_conv, &a_msg, at + 1);
    fixture.invite_and_deliver(&bob, &b_conv, &b_msg, at + 1);
    fixture.invite_and_deliver(&carol, &c_conv, &c_msg, at + 1);

    let barrier = Arc::new(Barrier::new(3));
    let mut handles = Vec::new();
    for (session, conv, msg, position, body) in [
        (&alice, &a_conv, &a_msg, "pos_a", "Alice concurrent answer."),
        (&bob, &b_conv, &b_msg, "pos_b", "Bob concurrent answer."),
        (&carol, &c_conv, &c_msg, "pos_c", "Carol concurrent answer."),
    ] {
        let path = fixture
            .dir
            .path()
            .join(crate::session_store::SESSION_DATABASE_FILE);
        let evidence_root = fixture.dir.path().join("task-evidence");
        let profile_id = fixture.profile_id.clone();
        let session = session.clone();
        let conv = conv.clone();
        let msg = msg.clone();
        let barrier = barrier.clone();
        handles.push(std::thread::spawn(move || {
            let store = SqliteTaskStore::open_for_profile(path, &profile_id).unwrap();
            let external =
                ExternalSessionService::new(store.clone(), evidence_root, profile_id.clone());
            let service = AgentConsultationService::new(store, external);
            barrier.wait();
            service
                .respond(
                    &session,
                    RespondRequest {
                        conversation_id: conv,
                        in_reply_to: msg,
                        idempotency_key: format!("concurrent-{position}"),
                        action: ResponderAction::Reply,
                        text: body.to_string(),
                        correlation_id: None,
                        artifact_refs: Vec::new(),
                        evidence_refs: Vec::new(),
                        language: None,
                        round_stance: None,
                        round_position: Some(position.to_string()),
                    },
                    at + 2,
                )
                .unwrap();
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }

    // Reopen the database from disk (restart) with a fresh service instance.
    let reopened_store = SqliteTaskStore::open_for_profile(
        fixture
            .dir
            .path()
            .join(crate::session_store::SESSION_DATABASE_FILE),
        &fixture.profile_id,
    )
    .unwrap();
    let reopened_external = ExternalSessionService::new(
        reopened_store.clone(),
        fixture.dir.path().join("task-evidence"),
        fixture.profile_id.clone(),
    );
    let reopened = AgentConsultationService::new(reopened_store, reopened_external);
    let detail = reopened
        .owner_round_detail(&round_id, at + 3)
        .unwrap()
        .unwrap();
    assert_eq!(detail.summary.state, RoundState::Open);
    assert!(detail.responses_sealed);
    assert_eq!(detail.participants.len(), 3);
    let view = reopened
        .round_view_for_session(&alice, &round_id, at + 3)
        .unwrap();
    let alice_detail: RoundDetail = serde_json::from_value(view["round"].clone()).unwrap();
    assert_eq!(alice_detail.responses.len(), 1);
    assert_eq!(alice_detail.responses[0].position.as_deref(), Some("pos_a"));
    reopened.disclose_round(&round_id, "owner", at + 4).unwrap();
    let disclosed = reopened
        .owner_round_detail(&round_id, at + 5)
        .unwrap()
        .unwrap();
    assert_eq!(disclosed.responses.len(), 3);
    let analysis = disclosed.analysis.as_ref().unwrap();
    assert_eq!(analysis.answered, 3);
    assert_eq!(analysis.positions.len(), 3);
    assert_eq!(analysis.suggested_outcome, Some(RoundOutcome::Unresolved));
    let closed = reopened
        .close_round(
            &round_id,
            "owner",
            RoundOutcome::Unresolved,
            Some("three distinct positions"),
            at + 6,
        )
        .unwrap();
    assert_eq!(closed["outcome"], "unresolved");
}

#[test]
fn discussion_is_bounded_deduplicated_targeted_and_never_auto_replies() {
    let fixture = Fixture::new();
    let at = now();
    let alice = fixture.colleague("alice", at);
    let bob = fixture.colleague("bob", at);
    let mut request = fixture.round_request(&[&alice, &bob], "round-discussion", "Discussion");
    request.limits = RoundLimits {
        max_discussion_messages: 2,
        max_revisions_per_participant: 1,
    };
    let receipt = fixture.service.create_round(request, at).unwrap();
    let round_id = receipt["round_id"].as_str().unwrap().to_string();
    let (a_conv, a_msg) = Fixture::participant(&receipt, "colleague.alice");
    let (b_conv, b_msg) = Fixture::participant(&receipt, "colleague.bob");
    fixture.invite_and_deliver(&alice, &a_conv, &a_msg, at + 1);
    fixture.invite_and_deliver(&bob, &b_conv, &b_msg, at + 1);
    let a_answer = fixture.answer(
        &alice,
        &a_conv,
        &a_msg,
        "a-answer",
        "option_a",
        "Alice answer.",
        at + 2,
    );
    let a_answer_id = a_answer["message_id"].as_str().unwrap().to_string();
    let b_answer = fixture.answer(
        &bob,
        &b_conv,
        &b_msg,
        "b-answer",
        "option_a",
        "Bob answer.",
        at + 2,
    );
    let b_answer_id = b_answer["message_id"].as_str().unwrap().to_string();

    // Discussion and revision are refused before disclosure.
    let early = fixture
        .service
        .post_session_round_message(
            &alice,
            &round_id,
            RoundMessageRequest {
                kind: RoundMessageKind::Clarify,
                text: "Question?".into(),
                in_reply_to: None,
                evidence_refs: Vec::new(),
                position: None,
                stance: None,
                idempotency_key: "early-1".into(),
            },
            at + 3,
        )
        .unwrap_err();
    assert_eq!(early.code(), "round_not_disclosed");
    let early_revision = fixture
        .service
        .post_session_round_message(
            &alice,
            &round_id,
            RoundMessageRequest {
                kind: RoundMessageKind::Revision,
                text: "Early revision.".into(),
                in_reply_to: None,
                evidence_refs: Vec::new(),
                position: Some("option_b".into()),
                stance: Some(RoundStance::Answer),
                idempotency_key: "early-rev".into(),
            },
            at + 3,
        )
        .unwrap_err();
    assert_eq!(early_revision.code(), "round_not_disclosed");

    fixture
        .service
        .disclose_round(&round_id, "owner", at + 4)
        .unwrap();
    let task_count_before = fixture
        .store
        .list_tasks(&TaskQuery {
            state: None,
            responsible_agent_id: None,
            parent_task_id: None,
            cursor: None,
            limit: 100,
        })
        .unwrap()
        .tasks
        .len();

    let clarify = fixture
        .service
        .post_session_round_message(
            &alice,
            &round_id,
            RoundMessageRequest {
                kind: RoundMessageKind::Clarify,
                text: "Does option A cover crash recovery?".into(),
                in_reply_to: Some(b_answer_id.clone()),
                evidence_refs: Vec::new(),
                position: None,
                stance: None,
                idempotency_key: "disc-1".into(),
            },
            at + 5,
        )
        .unwrap();
    let clarify_id = clarify["message_id"].as_str().unwrap().to_string();
    assert_eq!(clarify["automatic_reply_generated"], false);
    assert_eq!(clarify["automatic_inference"], false);
    let duplicate = fixture
        .service
        .post_session_round_message(
            &alice,
            &round_id,
            RoundMessageRequest {
                kind: RoundMessageKind::Clarify,
                text: "Does option A cover crash recovery?".into(),
                in_reply_to: Some(b_answer_id.clone()),
                evidence_refs: Vec::new(),
                position: None,
                stance: None,
                idempotency_key: "disc-1-dup".into(),
            },
            at + 6,
        )
        .unwrap_err();
    assert_eq!(duplicate.code(), "duplicate_message");

    // Targets must exist in this round and must be earlier messages.
    let stale = fixture
        .service
        .post_session_round_message(
            &alice,
            &round_id,
            RoundMessageRequest {
                kind: RoundMessageKind::Agree,
                text: "Agree.".into(),
                in_reply_to: Some("rmsg:not-a-real-id".into()),
                evidence_refs: Vec::new(),
                position: None,
                stance: None,
                idempotency_key: "disc-stale".into(),
            },
            at + 6,
        )
        .unwrap_err();
    assert_eq!(stale.code(), "stale_reference");
    let missing_target = fixture
        .service
        .post_session_round_message(
            &alice,
            &round_id,
            RoundMessageRequest {
                kind: RoundMessageKind::Agree,
                text: "Agree.".into(),
                in_reply_to: None,
                evidence_refs: Vec::new(),
                position: None,
                stance: None,
                idempotency_key: "disc-missing".into(),
            },
            at + 6,
        )
        .unwrap_err();
    assert_eq!(missing_target.code(), "invalid_arguments");
    let self_cycle = fixture
        .service
        .post_session_round_message(
            &alice,
            &round_id,
            RoundMessageRequest {
                kind: RoundMessageKind::ClarifyReply,
                text: "Self reference.".into(),
                in_reply_to: Some(clarify_id.clone()),
                evidence_refs: Vec::new(),
                position: None,
                stance: None,
                idempotency_key: "disc-2".into(),
            },
            at + 6,
        )
        .unwrap();
    assert_eq!(self_cycle["kind"], "clarify_reply");

    // Budget is a ceiling: the third explicit discussion message is refused.
    let budget = fixture
        .service
        .post_session_round_message(
            &bob,
            &round_id,
            RoundMessageRequest {
                kind: RoundMessageKind::Evidence,
                text: "Additional evidence.".into(),
                in_reply_to: Some(a_answer_id.clone()),
                evidence_refs: vec!["evidence:bob-1".into()],
                position: None,
                stance: None,
                idempotency_key: "disc-3".into(),
            },
            at + 7,
        )
        .unwrap_err();
    assert_eq!(budget.code(), "budget_exhausted");

    // Revision budget: one revision allowed; the second is refused.
    fixture
        .service
        .post_session_round_message(
            &bob,
            &round_id,
            RoundMessageRequest {
                kind: RoundMessageKind::Revision,
                text: "Bob revises.".into(),
                in_reply_to: None,
                evidence_refs: Vec::new(),
                position: Some("option_b".into()),
                stance: Some(RoundStance::Answer),
                idempotency_key: "bob-rev-1".into(),
            },
            at + 8,
        )
        .unwrap();
    let revision_budget = fixture
        .service
        .post_session_round_message(
            &bob,
            &round_id,
            RoundMessageRequest {
                kind: RoundMessageKind::Revision,
                text: "Bob revises twice.".into(),
                in_reply_to: None,
                evidence_refs: Vec::new(),
                position: Some("option_c".into()),
                stance: Some(RoundStance::Answer),
                idempotency_key: "bob-rev-2".into(),
            },
            at + 9,
        )
        .unwrap_err();
    assert_eq!(revision_budget.code(), "revision_budget_exhausted");

    // Reading, inbox polling and acknowledging never generate replies or tasks.
    let _ = fixture
        .service
        .owner_round_detail(&round_id, at + 10)
        .unwrap();
    let _ = fixture.service.list_owner_rounds(at + 10).unwrap();
    let inbox = fixture.service.inbox(&alice, 50, at + 10).unwrap();
    assert!(inbox["messages"].as_array().unwrap().is_empty());
    let task_count_after = fixture
        .store
        .list_tasks(&TaskQuery {
            state: None,
            responsible_agent_id: None,
            parent_task_id: None,
            cursor: None,
            limit: 100,
        })
        .unwrap()
        .tasks
        .len();
    assert_eq!(task_count_before, task_count_after);
    let detail = fixture
        .service
        .owner_round_detail(&round_id, at + 11)
        .unwrap()
        .unwrap();
    assert_eq!(detail.discussion.len(), 2);
    assert!(
        detail
            .discussion
            .iter()
            .any(|message| message.id == clarify_id && message.kind == RoundMessageKind::Clarify)
    );
    assert_eq!(
        detail.analysis.as_ref().unwrap().suggested_outcome,
        Some(RoundOutcome::Unresolved),
        "a 1-1 split with no majority is unresolved rather than convergence"
    );
    let closed = fixture
        .service
        .close_round(
            &round_id,
            "owner",
            RoundOutcome::PartialDisagreement,
            None,
            at + 12,
        )
        .unwrap();
    assert_eq!(closed["outcome"], "partial_disagreement");
    let after_close = fixture
        .service
        .post_session_round_message(
            &alice,
            &round_id,
            RoundMessageRequest {
                kind: RoundMessageKind::Clarify,
                text: "After close?".into(),
                in_reply_to: None,
                evidence_refs: Vec::new(),
                position: None,
                stance: None,
                idempotency_key: "after-close".into(),
            },
            at + 13,
        )
        .unwrap_err();
    assert_eq!(after_close.code(), "round_closed");
}

#[test]
fn limits_validation_and_zero_inference_accounting_are_honest() {
    let fixture = Fixture::new();
    let at = now();
    let alice = fixture.colleague("alice", at);
    let bob = fixture.colleague("bob", at);
    let task_query = TaskQuery {
        state: None,
        responsible_agent_id: None,
        parent_task_id: None,
        cursor: None,
        limit: 100,
    };
    assert_eq!(
        fixture.store.list_tasks(&task_query).unwrap().tasks.len(),
        0
    );

    let receipt = fixture.create_round(&[&alice, &bob], "round-limits", at);
    let round_id = receipt["round_id"].as_str().unwrap().to_string();
    let tasks = fixture.store.list_tasks(&task_query).unwrap().tasks;
    assert_eq!(
        tasks.len(),
        4,
        "one request + one reply task per participant"
    );
    for task in &tasks {
        assert!(
            task.task_type == "consultation_request" || task.task_type == "consultation",
            "unexpected task type {}",
            task.task_type
        );
    }
    // No memory/chronicle artefact and no work-request conversation is created.
    let entries: Vec<String> = std::fs::read_dir(fixture.dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert!(entries.iter().all(|name| {
        let lower = name.to_ascii_lowercase();
        !lower.contains("memory") && !lower.contains("chronicle")
    }));
    let conversations = fixture.service.list_owner_views(at + 1).unwrap();
    assert_eq!(conversations.len(), 2);
    assert!(
        conversations
            .iter()
            .all(|conversation| conversation.kind == ConversationKind::Consultation)
    );

    // Repeated observation and waiting do not create tasks, messages or inference.
    for offset in 0..5 {
        let _ = fixture
            .service
            .owner_round_detail(&round_id, at + offset)
            .unwrap();
        let _ = fixture.service.list_owner_rounds(at + offset).unwrap();
        let _ = fixture.service.expire_rounds_due(at + offset).unwrap();
        let _ = fixture.service.inbox(&alice, 20, at + offset).unwrap();
        let _ = fixture.service.inbox(&bob, 20, at + offset).unwrap();
    }
    assert_eq!(
        fixture.store.list_tasks(&task_query).unwrap().tasks.len(),
        4,
        "zero-inference observation adds no tasks"
    );

    // Resource/participation limits and secret/oversize validation.
    let mut too_many = fixture.round_request(&[&alice, &bob], "round-too-many", "Too many");
    let mut sessions: Vec<ExternalSessionCredentials> = Vec::new();
    for index in 0..13 {
        sessions.push(fixture.colleague(&format!("extra-{index}"), at));
    }
    let refs: Vec<&ExternalSessionCredentials> = sessions.iter().collect();
    too_many.participant_session_ids = refs
        .iter()
        .map(|session| session.session_id.clone())
        .collect();
    let too_many_err = fixture.service.create_round(too_many, at).unwrap_err();
    assert_eq!(too_many_err.code(), "invalid_arguments");

    let mut many_refs = fixture.round_request(&[&alice], "round-refs", "Refs");
    many_refs.context_refs = (0..9).map(|index| format!("context:{index}")).collect();
    let refs_err = fixture.service.create_round(many_refs, at).unwrap_err();
    assert_eq!(refs_err.code(), "invalid_arguments");

    let mut secret = fixture.round_request(&[&alice], "round-secret", "Secret");
    secret.question = "Use token=ghp_1234567890abcdefghijklmnopqrstuvwxyz please".into();
    let secret_err = fixture.service.create_round(secret, at).unwrap_err();
    assert_eq!(secret_err.code(), "secret_material_rejected");

    let mut long_question = fixture.round_request(&[&alice], "round-long", "Long");
    long_question.question = "x".repeat(MAX_ROUND_QUESTION_CHARS + 1);
    let long_err = fixture.service.create_round(long_question, at).unwrap_err();
    assert_eq!(long_err.code(), "invalid_arguments");

    let mut short_deadline = fixture.round_request(&[&alice], "round-short", "Short");
    short_deadline.deadline_in_seconds = Some(10);
    let deadline_err = fixture
        .service
        .create_round(short_deadline, at)
        .unwrap_err();
    assert_eq!(deadline_err.code(), "invalid_expiry");

    let mut zero_discussion = fixture.round_request(&[&alice], "round-zero", "Zero");
    zero_discussion.limits.max_discussion_messages = 0;
    let limit_err = fixture
        .service
        .create_round(zero_discussion, at)
        .unwrap_err();
    assert_eq!(limit_err.code(), "invalid_arguments");

    let duplicate_session = fixture
        .service
        .create_round(
            fixture.round_request(&[&alice, &alice], "round-dup-part", "Dup"),
            at,
        )
        .unwrap_err();
    assert_eq!(duplicate_session.code(), "duplicate_participant");

    let same_agent = fixture.approved_session(
        "client-alice-2",
        "colleague.alice",
        &[AgentToolPermission::ExternalConsultationReceive],
        at,
    );
    let duplicate_agent = fixture
        .service
        .create_round(
            fixture.round_request(&[&alice, &same_agent], "round-dup-agent", "Dup"),
            at,
        )
        .unwrap_err();
    assert_eq!(duplicate_agent.code(), "duplicate_participant");

    // Participant answer validation: position only for substantive answers, size/secret bounds.
    let (a_conv, a_msg) = Fixture::participant(&receipt, "colleague.alice");
    fixture.invite_and_deliver(&alice, &a_conv, &a_msg, at + 1);
    let uncertain_position = fixture
        .respond(
            &alice,
            &a_conv,
            &a_msg,
            "bad-1",
            ResponderAction::Reply,
            "Unsure.",
            Some(RoundStance::Uncertain),
            Some("not_allowed"),
            at + 2,
        )
        .unwrap_err();
    assert_eq!(uncertain_position.code(), "invalid_arguments");
    let oversized = fixture
        .respond(
            &alice,
            &a_conv,
            &a_msg,
            "bad-2",
            ResponderAction::Reply,
            &"y".repeat(MAX_ROUND_MESSAGE_BYTES + 1),
            Some(RoundStance::Answer),
            Some("pos"),
            at + 2,
        )
        .unwrap_err();
    assert_eq!(oversized.code(), "payload_too_large");
    let secret_answer = fixture
        .respond(
            &alice,
            &a_conv,
            &a_msg,
            "bad-3",
            ResponderAction::Reply,
            "token=ghp_1234567890abcdefghijklmnopqrstuvwxyz",
            Some(RoundStance::Answer),
            Some("pos"),
            at + 2,
        )
        .unwrap_err();
    assert_eq!(secret_answer.code(), "secret_material_rejected");
    let long_position = fixture
        .respond(
            &alice,
            &a_conv,
            &a_msg,
            "bad-4",
            ResponderAction::Reply,
            "Fine.",
            Some(RoundStance::Answer),
            Some(&"p".repeat(MAX_ROUND_POSITION_CHARS + 1)),
            at + 2,
        )
        .unwrap_err();
    assert_eq!(long_position.code(), "invalid_arguments");
}

#[test]
fn open_mode_shares_responses_while_independent_mode_stays_sealed() {
    let fixture = Fixture::new();
    let at = now();
    let alice = fixture.colleague("alice", at);
    let bob = fixture.colleague("bob", at);
    let mut request = fixture.round_request(&[&alice, &bob], "round-open", "Open round");
    request.mode = RoundMode::Open;
    let receipt = fixture.service.create_round(request, at).unwrap();
    assert_eq!(receipt["mode"], "open");
    let round_id = receipt["round_id"].as_str().unwrap().to_string();
    let (a_conv, a_msg) = Fixture::participant(&receipt, "colleague.alice");
    let (b_conv, b_msg) = Fixture::participant(&receipt, "colleague.bob");
    fixture.invite_and_deliver(&alice, &a_conv, &a_msg, at + 1);
    fixture.invite_and_deliver(&bob, &b_conv, &b_msg, at + 1);
    fixture.answer(
        &alice,
        &a_conv,
        &a_msg,
        "a-answer",
        "option_a",
        "Alice visible answer.",
        at + 2,
    );
    let bob_view = fixture
        .service
        .round_view_for_session(&bob, &round_id, at + 3)
        .unwrap();
    let detail: RoundDetail = serde_json::from_value(bob_view["round"].clone()).unwrap();
    assert!(!detail.responses_sealed);
    assert_eq!(detail.responses.len(), 1);
    assert_eq!(detail.responses[0].body, "Alice visible answer.");
    assert!(
        detail.analysis.is_none(),
        "analysis waits for disclosure point"
    );
}

#[test]
fn session_listing_is_bound_to_the_exact_session() {
    let fixture = Fixture::new();
    let at = now();
    let alice = fixture.colleague("alice", at);
    let bob = fixture.colleague("bob", at);
    let receipt = fixture.create_round(&[&alice], "round-list", at);
    let round_id = receipt["round_id"].as_str().unwrap().to_string();
    let listing = fixture
        .service
        .list_session_rounds(&alice, 10, at + 1)
        .unwrap();
    let rounds = listing["rounds"].as_array().unwrap();
    assert_eq!(rounds.len(), 1);
    assert_eq!(rounds[0]["round_id"], round_id);
    assert_eq!(rounds[0]["state"], "open");
    assert_eq!(rounds[0]["responses_sealed"], true);

    let bob_listing = fixture
        .service
        .list_session_rounds(&bob, 10, at + 1)
        .unwrap();
    assert!(bob_listing["rounds"].as_array().unwrap().is_empty());
    let forbidden = fixture
        .service
        .round_view_for_session(&bob, &round_id, at + 1)
        .unwrap_err();
    assert_eq!(forbidden.code(), "round_forbidden");

    // A second session for the same logical agent is not bound to the invitation.
    let alice_other = fixture.approved_session(
        "client-alice-other",
        "colleague.alice",
        &[AgentToolPermission::ExternalConsultationReceive],
        at,
    );
    let other_view = fixture
        .service
        .round_view_for_session(&alice_other, &round_id, at + 1)
        .unwrap_err();
    assert_eq!(other_view.code(), "round_forbidden");
}

#[test]
fn cancel_is_separate_from_intellectual_outcome_and_preserves_records() {
    let fixture = Fixture::new();
    let at = now();
    let alice = fixture.colleague("alice", at);
    let bob = fixture.colleague("bob", at);
    let receipt = fixture.create_round(&[&alice, &bob], "round-cancel", at);
    let round_id = receipt["round_id"].as_str().unwrap().to_string();
    let (a_conv, a_msg) = Fixture::participant(&receipt, "colleague.alice");
    let (b_conv, b_msg) = Fixture::participant(&receipt, "colleague.bob");
    fixture.invite_and_deliver(&alice, &a_conv, &a_msg, at + 1);
    fixture.invite_and_deliver(&bob, &b_conv, &b_msg, at + 1);
    fixture.answer(
        &alice,
        &a_conv,
        &a_msg,
        "a-answer",
        "option_a",
        "Alice answered before cancellation.",
        at + 2,
    );

    let forbidden = fixture
        .service
        .cancel_round(&round_id, "colleague.alice", Some("nope"), at + 3)
        .unwrap_err();
    assert_eq!(forbidden.code(), "round_forbidden");

    let cancelled = fixture
        .service
        .cancel_round(&round_id, "owner", Some("owner stopped the round"), at + 4)
        .unwrap();
    assert_eq!(cancelled["state"], "cancelled");
    assert_eq!(cancelled["outcome"], Value::Null);
    assert_eq!(cancelled["cancellation_is_not_disagreement"], true);

    // A participant cannot see other responses merely because the round was cancelled;
    // the owner still sees preserved records for audit.
    let bob_view = fixture
        .service
        .round_view_for_session(&bob, &round_id, at + 5)
        .unwrap();
    let bob_detail: RoundDetail = serde_json::from_value(bob_view["round"].clone()).unwrap();
    assert_eq!(bob_detail.summary.state, RoundState::Cancelled);
    assert!(bob_detail.responses_sealed);
    assert_eq!(bob_detail.responses.len(), 0);
    let owner_detail = fixture
        .service
        .owner_round_detail(&round_id, at + 5)
        .unwrap()
        .unwrap();
    assert_eq!(owner_detail.summary.outcome, None);
    assert_eq!(
        owner_detail.cancel_reason.as_deref(),
        Some("owner stopped the round")
    );
    assert!(
        owner_detail
            .responses
            .iter()
            .any(|response| response.body == "Alice answered before cancellation.")
    );
    assert!(
        owner_detail
            .owner_notes
            .contains(&"cancelled_is_not_disagreement".to_string())
    );

    let late = fixture
        .respond(
            &bob,
            &b_conv,
            &b_msg,
            "b-late",
            ResponderAction::Reply,
            "Late.",
            None,
            Some("option_b"),
            at + 5,
        )
        .unwrap_err();
    assert_eq!(late.code(), "round_cancelled");
    let close = fixture
        .service
        .close_round(&round_id, "owner", RoundOutcome::Unresolved, None, at + 6)
        .unwrap_err();
    assert_eq!(close.code(), "round_closed");
}
