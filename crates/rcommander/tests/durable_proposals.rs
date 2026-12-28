//! Milestone 2E.1 acceptance tests: durable proposal storage, restart recovery, crash consistency,
//! durable receipts/revert, security boundaries and the read-only Workplace contracts.
//!
//! These tests use temporary profiles, on-disk SQLite databases and actual reconstruction of the
//! application model. No network, paid provider, owner profile or model download is used.

use rc_core::agent_tools::{AgentToolGrant, AgentToolPermission, SETUP_ASSISTANT_AGENT_ID};
use rc_core::config::Settings;
use rc_core::config_history::{SettingsHistory, file_digest};
use rc_core::location::Location;
use rc_core::model_catalog::{Capability, ModelProfile};
use rc_core::providers::{ProviderConnection, ProviderKind};
use rc_runtime::agent_provider_tools::{
    AgentProposalState, ProposalBinding, ProposalProblem, ProposalReviewError, ProviderAgentTool,
    connection_binding_fingerprint, grant_scope_fingerprint,
};
use rc_runtime::configuration::{ConfigPatch, ConfigValue, revision};
use rc_runtime::durable_proposals::{
    DurableProposalRecord, DurableProposalState, ProposalQuery, ProposalStore, RecoveryState,
    SqliteProposalStore, VerificationStatus,
};
use rc_runtime::provider_diagnostics::{RepairKind, RepairProposal};
use rc_runtime::provider_setup::GuideActionKind;
use rc_runtime::session_store::{
    SESSION_DATABASE_FILE, StorageError, StorageFault, test_only_read_proposal_json,
    test_only_replace_proposal_json, test_only_set_schema_version,
};
use rc_runtime::workplace_view::{WorkplaceOwnerAction, WorkplaceProposalFilter};
use rcommander::i18n::TranslatorStrings;
use rcommander::model::Model;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;

const GRANT_ID: &str = "test-repair-grant";

fn base_settings() -> Settings {
    // A fixed expiry keeps the configuration revision stable across child and parent processes
    // even when they start on different wall-clock seconds (the grant only needs to be valid).
    let now = 4_102_444_800;
    let mut settings = Settings {
        language: "en".into(),
        ..Settings::default()
    };
    settings.agent.model_catalog.connections = vec![
        ProviderConnection {
            id: "ollama-broken".into(),
            kind: ProviderKind::Ollama,
            base_url: "not a valid url".into(),
            ..ProviderConnection::default()
        },
        ProviderConnection {
            id: "needs-key".into(),
            kind: ProviderKind::OpenAiCompatible,
            base_url: "https://example.invalid/v1".into(),
            requires_auth: Some(true),
            manual_models: vec!["small".into()],
            ..ProviderConnection::default()
        },
    ];
    settings.agent.model_catalog.models = vec![ModelProfile {
        id: "target:broken".into(),
        connection_id: "ollama-broken".into(),
        model_id: "broken".into(),
        enabled: true,
        capabilities: [Capability::Text].into_iter().collect(),
        ..ModelProfile::default()
    }];
    let mut grant = AgentToolGrant::new(
        GRANT_ID,
        "test repair proposal grant",
        &[AgentToolPermission::ProviderRepairPropose],
    )
    .any_connection()
    .agent("chat");
    grant.expires = Some(now + 7200);
    settings.agent.agent_tool_grants = vec![grant];
    settings
}

fn boot(profile: &Path, settings: Settings) -> Model {
    let workspace = profile.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let locale_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
    let strings = TranslatorStrings::discover(&locale_dir, &settings.language.clone());
    Model::boot_in_profile(
        profile,
        settings,
        Box::new(strings),
        Location::local(&workspace),
        Location::local(&workspace),
    )
}

fn propose_fix(
    model: &Model,
) -> (
    String,
    rc_runtime::agent_provider_tools::AgentRepairProposal,
) {
    let response = model.call_provider_agent_tool(
        ProviderAgentTool::ProposeRepair,
        &json!({"connection": "ollama-broken", "kind": "fix_endpoint"}),
    );
    assert_eq!(response["status"], "ok", "{response}");
    let id = response["data"]["proposals"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|row| row["kind"] == "fix_endpoint")
                .and_then(|row| row["id"].as_str())
        })
        .unwrap_or_else(|| {
            panic!(
                "prepared proposal missing from response: {response}; stored: {:?}",
                model.agent_repair_proposals()
            )
        })
        .to_string();
    let stored = model
        .agent_repair_proposal(&id)
        .unwrap_or_else(|| panic!("missing prepared proposal {id}"));
    (id, stored.proposal)
}

fn manual_record(
    settings: &Settings,
    id: &str,
    connection_id: &str,
    kind: RepairKind,
    credential_fingerprint: Option<String>,
    created_at: i64,
) -> DurableProposalRecord {
    let connection = settings
        .agent
        .model_catalog
        .connections
        .iter()
        .find(|connection| connection.id == connection_id)
        .expect("fixture connection");
    let grant = settings
        .agent
        .agent_tool_grants
        .iter()
        .find(|grant| grant.id == GRANT_ID)
        .expect("fixture grant");
    let baseline = revision(settings);
    let config_patch = match kind {
        RepairKind::FixEndpoint => Some(ConfigPatch {
            step_id: "ai.connection.url".into(),
            target: Some(connection_id.into()),
            value: ConfigValue::text("http://127.0.0.1:11434"),
        }),
        _ => None,
    };
    let proposal = rc_runtime::agent_provider_tools::AgentRepairProposal {
        proposal: RepairProposal {
            id: id.into(),
            kind,
            connection_id: connection_id.into(),
            model_id: None,
            problem_key: "guide.repair.endpoint.problem".into(),
            evidence: vec![],
            assumptions: vec![],
            affected_settings: vec!["ai.connection.url".into()],
            expected_outcome_key: "guide.repair.endpoint.expected".into(),
            required_permission: rc_runtime::provider_diagnostics::RepairPermission::OwnerApproval,
            reversible: config_patch.is_some(),
            verify_step: "test_connection".into(),
            baseline_revision: baseline,
            config_patch,
            action: match kind {
                RepairKind::OpenWallet => GuideActionKind::OpenWallet,
                _ => GuideActionKind::TestConnection,
            },
        },
        binding: ProposalBinding {
            connection_id: connection_id.into(),
            connection_fingerprint: connection_binding_fingerprint(connection, None),
            model_id: None,
            model_fingerprint: None,
            credential_generation: 0,
            credential_fingerprint,
            permission: AgentToolPermission::ProviderRepairPropose,
            grant_id: grant.id.clone(),
            grant_fingerprint: grant_scope_fingerprint(grant),
            agent_id: "chat".into(),
            serving_model_id: "local:test".into(),
            definition_digest: None,
            baseline_revision: baseline,
            created_at,
        },
    };
    DurableProposalRecord::from_proposal(&proposal, created_at).unwrap()
}

/// A, B: fresh database initialization, explicit version, reopen preserving records.
#[test]
fn fresh_sqlite_initializes_schema_and_reopens_existing_database() {
    let profile = tempfile::tempdir().unwrap();
    let db_path = profile.path().join(SESSION_DATABASE_FILE);
    let model = boot(profile.path(), base_settings());
    assert_eq!(
        model
            .durable_proposal_store
            .as_ref()
            .unwrap()
            .schema_version()
            .unwrap(),
        rc_runtime::session_store::SESSION_SCHEMA_VERSION
    );
    assert!(db_path.is_file());
    let (id, _) = propose_fix(&model);
    drop(model);
    let reopened = boot(profile.path(), base_settings());
    assert_eq!(
        reopened
            .durable_proposal_store
            .as_ref()
            .unwrap()
            .schema_version()
            .unwrap(),
        rc_runtime::session_store::SESSION_SCHEMA_VERSION
    );
    assert_eq!(
        reopened.agent_repair_proposal(&id).unwrap().state,
        AgentProposalState::Pending
    );
}

/// C: a newer unsupported schema is refused without modifying the file; manual paths still work.
#[test]
fn unsupported_future_schema_is_refused_and_manual_guidance_remains_available() {
    let profile = tempfile::tempdir().unwrap();
    let db_path = profile.path().join(SESSION_DATABASE_FILE);
    let model = boot(profile.path(), base_settings());
    let (id, _) = propose_fix(&model);
    drop(model);
    test_only_set_schema_version(&db_path, 99).unwrap();
    let reopened = boot(profile.path(), base_settings());
    assert_eq!(
        reopened.durable_storage_failure().unwrap().code,
        "schema_unsupported"
    );
    assert!(reopened.durable_proposal_store.is_none());
    // The database file is not deleted or recreated.
    assert!(db_path.is_file());
    assert_eq!(
        SqliteProposalStore::open_or_create(&db_path)
            .err()
            .unwrap()
            .code(),
        "schema_unsupported"
    );
    // Manual Guide remains usable and repair preparation is withheld fail-closed.
    let _ = reopened.provider_guide_tree();
    let response = reopened.call_provider_agent_tool(
        ProviderAgentTool::ProposeRepair,
        &json!({"connection": "ollama-broken"}),
    );
    assert_eq!(response["reason_code"], "storage_unavailable", "{response}");
    assert!(reopened.agent_repair_proposals().is_empty());
    // Restoring the supported version leaves the original record available again.
    test_only_set_schema_version(&db_path, rc_runtime::session_store::SESSION_SCHEMA_VERSION)
        .unwrap();
    let restored = boot(profile.path(), base_settings());
    assert_eq!(
        restored.agent_repair_proposal(&id).unwrap().state,
        AgentProposalState::Pending
    );
}

/// D, Z: pending proposal survives complete runtime reconstruction and stays valid.
#[test]
fn pending_proposal_survives_runtime_reconstruction() {
    let profile = tempfile::tempdir().unwrap();
    let settings = base_settings();
    let model = boot(profile.path(), settings.clone());
    let (id, proposal) = propose_fix(&model);
    assert_eq!(model.review_agent_repair_proposal(&proposal), Ok(()));
    drop(model);

    let reopened = boot(profile.path(), settings);
    let stored = reopened
        .agent_repair_proposal(&id)
        .expect("recovered proposal");
    assert_eq!(stored.state, AgentProposalState::Pending);
    assert_eq!(stored.proposal, proposal);
    assert_eq!(reopened.review_agent_repair_proposal(&proposal), Ok(()));
    let notices = reopened.durable_proposal_notices();
    assert!(
        notices.iter().any(|notice| {
            notice.item.id == id
                && notice.recovered_from_earlier_session
                && notice.item.required_owner_action == WorkplaceOwnerAction::ReviewDecision
        }),
        "{notices:?}"
    );
}

/// E: a rejected proposal remains rejected across restart and cannot become pending again.
#[test]
fn rejected_proposal_stays_rejected_after_restart() {
    let profile = tempfile::tempdir().unwrap();
    let settings = base_settings();
    let mut model = boot(profile.path(), settings.clone());
    let (id, _) = propose_fix(&model);
    assert!(model.reject_agent_repair_proposal(&id));
    let before = revision(&model.settings);
    drop(model);

    let mut reopened = boot(profile.path(), settings);
    assert_eq!(
        reopened.agent_repair_proposal(&id).unwrap().state,
        AgentProposalState::Rejected
    );
    assert!(matches!(
        reopened.approve_agent_repair_proposal(&id),
        Err(ProposalReviewError::Invalid(
            ProposalProblem::ProposalRejected
        ))
    ));
    assert_eq!(revision(&reopened.settings), before);
    // A fresh preparation uses an independent identifier.
    let (fresh, _) = propose_fix(&reopened);
    assert_ne!(fresh, id);
}

/// F, Q, R, Z: applied proposal cannot apply twice; durable revert works after restart; later
/// owner changes prevent a stale revert.
#[test]
fn durable_receipt_apply_revert_and_stale_revert_across_restarts() {
    let profile = tempfile::tempdir().unwrap();
    let settings = base_settings();
    let mut model = boot(profile.path(), settings.clone());
    let (id, _) = propose_fix(&model);
    let before_settings = model.settings.clone();
    let before_revision = revision(&before_settings);
    let receipt = model
        .approve_agent_repair_proposal(&id)
        .expect("apply")
        .expect("configuration receipt");
    assert_eq!(receipt.step_id, "ai.connection.url");
    assert!(receipt.durable.is_some());
    let after_settings = model.settings.clone();
    assert_ne!(revision(&after_settings), before_revision);
    drop(model);

    // Applied record survives restart with a durable receipt and verification-pending status.
    let mut reopened = boot(profile.path(), after_settings.clone());
    let stored = reopened.agent_repair_proposal(&id).unwrap();
    assert!(matches!(stored.state, AgentProposalState::Applied { .. }));
    let durable = reopened.durable_proposal_record(&id).unwrap();
    assert!(durable.roles.requesting_agent_id.is_none());
    assert_eq!(durable.roles.preparing_agent_id, "chat");
    assert!(durable.roles.serving_model_id.is_empty());
    assert!(durable.roles.approving_owner.is_some());
    assert_eq!(
        durable.roles.executing_runtime.as_deref(),
        Some("rcommander")
    );
    assert!(durable.receipt.as_ref().unwrap().revert.is_some());
    assert!(matches!(
        reopened.approve_agent_repair_proposal(&id),
        Err(ProposalReviewError::Invalid(
            ProposalProblem::ProposalAlreadyApplied
        ))
    ));
    let notice = reopened
        .durable_proposal_notices()
        .into_iter()
        .find(|notice| notice.item.id == id)
        .unwrap();
    assert!(notice.recovered_from_earlier_session);
    assert!(notice.item.revert_available);
    assert_eq!(notice.item.verification_status, VerificationStatus::Pending);

    // Later owner change after restart blocks stale revert and preserves the change.
    let mut owner_changed = after_settings.clone();
    owner_changed.language = "cs".into();
    let settings_path = profile.path().join("settings.toml");
    let history = SettingsHistory::in_profile(profile.path());
    history
        .save(
            &settings_path,
            &owner_changed,
            "test.owner-change",
            chrono::Local::now().timestamp(),
            file_digest(&settings_path).as_deref(),
        )
        .unwrap();
    let mut changed_model = boot(profile.path(), owner_changed.clone());
    assert!(matches!(
        changed_model.revert_agent_repair_proposal(&id),
        Err(ProposalReviewError::Config(
            rc_runtime::configuration::ConfigError::Stale
        ))
    ));
    assert_eq!(changed_model.settings, owner_changed);
    drop(changed_model);

    // Restore the applied owner state on disk so the durable revert can be exercised.
    history
        .save(
            &settings_path,
            &after_settings,
            "test.owner-restore",
            chrono::Local::now().timestamp(),
            file_digest(&settings_path).as_deref(),
        )
        .unwrap();
    reopened = boot(profile.path(), after_settings);
    reopened.revert_agent_repair_proposal(&id).unwrap();
    assert_eq!(reopened.settings, before_settings);
    assert_eq!(
        reopened.agent_repair_proposal(&id).unwrap().state,
        AgentProposalState::Reverted
    );
    drop(reopened);

    let final_model = boot(profile.path(), before_settings);
    assert_eq!(
        final_model.agent_repair_proposal(&id).unwrap().state,
        AgentProposalState::Reverted
    );
    assert!(matches!(
        final_model.durable_proposal_record(&id).unwrap().state,
        DurableProposalState::Reverted
    ));
}

/// G: repeated preparation remains unique across restarts.
#[test]
fn repeated_preparation_produces_independent_ids_across_restarts() {
    let profile = tempfile::tempdir().unwrap();
    let settings = base_settings();
    let mut model = boot(profile.path(), settings.clone());
    let (first, _) = propose_fix(&model);
    assert!(model.reject_agent_repair_proposal(&first));
    drop(model);

    let reopened = boot(profile.path(), settings);
    let (second, _) = propose_fix(&reopened);
    assert_ne!(second, first);
    assert_eq!(
        reopened.durable_proposal_record(&first).unwrap().state,
        DurableProposalState::Rejected
    );
    assert_eq!(
        reopened.durable_proposal_record(&second).unwrap().state,
        DurableProposalState::Pending
    );
}

/// H: changed configuration invalidates a pending proposal during recovery.
#[test]
fn changed_settings_invalidate_pending_proposal() {
    let profile = tempfile::tempdir().unwrap();
    let settings = base_settings();
    let model = boot(profile.path(), settings.clone());
    let (id, proposal) = propose_fix(&model);
    drop(model);

    let mut changed = settings;
    changed.language = "cs".into();
    let mut reopened = boot(profile.path(), changed.clone());
    let record = reopened.durable_proposal_record(&id).unwrap();
    assert_eq!(record.recovery_state, RecoveryState::Stale);
    assert_eq!(record.state, DurableProposalState::Pending);
    assert!(matches!(
        reopened.review_agent_repair_proposal(&proposal),
        Err(ProposalProblem::ConfigurationChanged)
    ));
    let before = revision(&reopened.settings);
    assert!(matches!(
        reopened.approve_agent_repair_proposal(&id),
        Err(ProposalReviewError::Invalid(
            ProposalProblem::ConfigurationChanged
        ))
    ));
    assert_eq!(revision(&reopened.settings), before);
    let notice = reopened
        .durable_proposal_notices()
        .into_iter()
        .find(|notice| notice.item.id == id)
        .unwrap();
    assert!(notice.item.recovery_state.is_invalidated());
    assert_eq!(
        notice.item.required_owner_action,
        WorkplaceOwnerAction::FreshDiagnosis
    );
}

/// I: removed or changed connection invalidates the proposal.
#[test]
fn removed_or_changed_connection_invalidates_proposal() {
    for change_connection in [false, true] {
        let profile = tempfile::tempdir().unwrap();
        let settings = base_settings();
        let model = boot(profile.path(), settings.clone());
        let (id, proposal) = propose_fix(&model);
        drop(model);
        let mut changed = settings;
        if change_connection {
            changed
                .agent
                .model_catalog
                .connections
                .iter_mut()
                .find(|connection| connection.id == "ollama-broken")
                .unwrap()
                .base_url = "http://127.0.0.1:19999".into();
        } else {
            changed
                .agent
                .model_catalog
                .connections
                .retain(|connection| connection.id != "ollama-broken");
        }
        let reopened = boot(profile.path(), changed);
        let record = reopened.durable_proposal_record(&id).unwrap();
        assert_eq!(record.recovery_state, RecoveryState::Stale);
        assert!(matches!(
            reopened.review_agent_repair_proposal(&proposal),
            Err(ProposalProblem::ConnectionMissing | ProposalProblem::ConnectionChanged)
        ));
    }
}

/// J: changed/unverifiable credentials are handled safely, including locked wallet evidence.
#[test]
fn changed_or_unverifiable_credentials_block_recovery() {
    // Changed credential fingerprint: record was prepared under a different credential binding.
    let profile = tempfile::tempdir().unwrap();
    let settings = base_settings();
    let record = manual_record(
        &settings,
        "repair:credential~1",
        "needs-key",
        RepairKind::OpenWallet,
        Some("old-credential-fingerprint".into()),
        chrono::Local::now().timestamp(),
    );
    let store =
        SqliteProposalStore::open_or_create(profile.path().join(SESSION_DATABASE_FILE)).unwrap();
    store.insert_prepared(&record).unwrap();
    drop(store);
    let reopened = boot(profile.path(), settings.clone());
    let stored = reopened
        .durable_proposal_record("repair:credential~1")
        .unwrap();
    assert_eq!(stored.recovery_state, RecoveryState::Stale);
    assert_eq!(
        stored.recovery_reason.as_deref(),
        Some("credential_changed")
    );

    // Locked wallet file: continuity cannot be proven; proposal is unavailable, not actionable.
    let locked_profile = tempfile::tempdir().unwrap();
    std::fs::write(
        locked_profile.path().join("secrets.enc"),
        b"locked-wallet-fixture",
    )
    .unwrap();
    let store =
        SqliteProposalStore::open_or_create(locked_profile.path().join(SESSION_DATABASE_FILE))
            .unwrap();
    let record = manual_record(
        &settings,
        "repair:credential~2",
        "needs-key",
        RepairKind::OpenWallet,
        Some("configured-with-wallet".into()),
        chrono::Local::now().timestamp(),
    );
    store.insert_prepared(&record).unwrap();
    drop(store);
    let reopened = boot(locked_profile.path(), settings);
    let stored = reopened
        .durable_proposal_record("repair:credential~2")
        .unwrap();
    assert_eq!(stored.recovery_state, RecoveryState::Unavailable);
    assert_eq!(
        stored.recovery_reason.as_deref(),
        Some("credential_unavailable")
    );
    let proposal = stored.parse_proposal().unwrap();
    assert_eq!(
        reopened.review_agent_repair_proposal(&proposal),
        Err(ProposalProblem::CredentialUnavailable)
    );
}

/// K: expired, revoked or replaced grants cannot authorize recovery.
#[test]
fn expired_revoked_or_replaced_grant_blocks_recovery() {
    for mode in ["expired", "revoked", "replaced"] {
        let profile = tempfile::tempdir().unwrap();
        let settings = base_settings();
        let model = boot(profile.path(), settings.clone());
        let (id, proposal) = propose_fix(&model);
        drop(model);
        let mut changed = settings;
        let now = chrono::Local::now().timestamp();
        match mode {
            "expired" => {
                changed.agent.agent_tool_grants[0].expires = Some(now - 10);
            }
            "revoked" => {
                changed.agent.agent_tool_grants[0].revoked = true;
            }
            "replaced" => {
                let mut replacement = AgentToolGrant::new(
                    "replacement-grant",
                    "replacement",
                    &[AgentToolPermission::ProviderRepairPropose],
                )
                .any_connection()
                .any_agent();
                replacement.expires = Some(now + 3600);
                changed.agent.agent_tool_grants = vec![replacement];
            }
            _ => unreachable!(),
        }
        let mut reopened = boot(profile.path(), changed);
        let record = reopened.durable_proposal_record(&id).unwrap();
        if mode == "expired" {
            assert_eq!(record.recovery_state, RecoveryState::Expired);
        } else {
            assert_eq!(record.recovery_state, RecoveryState::Revoked);
        }
        let result = reopened.approve_agent_repair_proposal(&id);
        assert!(
            matches!(
                result,
                Err(ProposalReviewError::Invalid(
                    ProposalProblem::PermissionExpired | ProposalProblem::PermissionRevoked
                ))
            ),
            "{mode}: {result:?}"
        );
        let _ = proposal;
    }
}

/// L: profiles and logical agents are isolated.
#[test]
fn profiles_and_agents_are_isolated() {
    let first_profile = tempfile::tempdir().unwrap();
    let second_profile = tempfile::tempdir().unwrap();
    let settings = base_settings();
    let model = boot(first_profile.path(), settings.clone());
    let (id, _) = propose_fix(&model);
    drop(model);

    // Another profile has its own database and sees nothing.
    let other = boot(second_profile.path(), settings.clone());
    assert!(other.agent_repair_proposal(&id).is_none());
    assert!(other.durable_proposal_notices().is_empty());
    drop(other);

    // A proposal bound to another agent identity is not authorized by chat's grant.
    let mut scoped = settings;
    scoped.agent.agent_tool_grants[0].agents = vec![SETUP_ASSISTANT_AGENT_ID.into()];
    scoped.agent.agent_tool_grants[0].allow_any_agent = false;
    let record = manual_record(
        &scoped,
        "repair:agent-isolation~1",
        "ollama-broken",
        RepairKind::FixEndpoint,
        Some("not_required".into()),
        chrono::Local::now().timestamp(),
    );
    let third_profile = tempfile::tempdir().unwrap();
    let store =
        SqliteProposalStore::open_or_create(third_profile.path().join(SESSION_DATABASE_FILE))
            .unwrap();
    store.insert_prepared(&record).unwrap();
    drop(store);
    // The stored binding names the assistant, while only a grant for the assistant exists; the
    // chat agent cannot approve it. Recovery also validates it as the assistant.
    let reopened = boot(third_profile.path(), scoped);
    let record = reopened
        .durable_proposal_record("repair:agent-isolation~1")
        .unwrap();
    assert_ne!(record.recovery_state, RecoveryState::Valid);
}

/// L: a database copied from another profile is refused intact instead of exposing records.
#[test]
fn copied_database_is_refused_by_profile_identity() {
    let first_profile = tempfile::tempdir().unwrap();
    let second_profile = tempfile::tempdir().unwrap();
    let settings = base_settings();
    let model = boot(first_profile.path(), settings.clone());
    let (id, _) = propose_fix(&model);
    drop(model);
    for suffix in [
        "session.sqlite3",
        "session.sqlite3-wal",
        "session.sqlite3-shm",
    ] {
        let source = first_profile.path().join(suffix);
        if source.exists() {
            std::fs::copy(&source, second_profile.path().join(suffix)).unwrap();
        }
    }
    let refused = boot(second_profile.path(), settings.clone());
    assert_eq!(
        refused.durable_storage_failure().unwrap().code,
        "profile_mismatch"
    );
    assert!(refused.durable_proposal_store.is_none());
    assert!(refused.durable_proposal_notices().is_empty());
    assert!(refused.agent_repair_proposal(&id).is_none());
    let _ = refused.provider_guide_tree();
    // The original profile still opens with its record intact.
    let original = boot(first_profile.path(), settings);
    assert_eq!(
        original.agent_repair_proposal(&id).unwrap().state,
        AgentProposalState::Pending
    );
}

/// M, P: crash after durable intent and before publication never replays automatically.
#[test]
fn crash_before_configuration_publication_never_replays_automatically() {
    let profile = tempfile::tempdir().unwrap();
    let settings = base_settings();
    let mut model = boot(profile.path(), settings.clone());
    let (id, _) = propose_fix(&model);
    let before = model.settings.clone();
    model.set_durable_apply_test_interrupt(Some("after_claim"));
    let result = model.approve_agent_repair_proposal(&id);
    assert!(
        matches!(result, Err(ProposalReviewError::Storage(_))),
        "{result:?}"
    );
    assert_eq!(model.settings, before);
    drop(model);

    let mut reopened = boot(profile.path(), settings);
    let record = reopened.durable_proposal_record(&id).unwrap();
    assert_eq!(record.state, DurableProposalState::Uncertain);
    assert_eq!(record.recovery_state, RecoveryState::Uncertain);
    assert_eq!(
        record.recovery_reason.as_deref(),
        Some("interrupted_before_publish")
    );
    assert_eq!(reopened.settings, before);
    assert_eq!(
        reopened.approve_agent_repair_proposal(&id),
        Err(ProposalReviewError::Invalid(
            ProposalProblem::ReconciliationRequired
        ))
    );
    let notice = reopened
        .durable_proposal_notices()
        .into_iter()
        .find(|notice| notice.item.id == id)
        .unwrap();
    assert!(notice.item.requires_reconciliation);
    assert_eq!(
        notice.item.required_owner_action,
        WorkplaceOwnerAction::Reconcile
    );
}

/// N, O: configuration published without durable receipt is reconciled after restart without
/// replaying the operation.
#[test]
fn published_configuration_without_receipt_is_reconciled_after_restart() {
    let profile = tempfile::tempdir().unwrap();
    let settings = base_settings();
    let mut model = boot(profile.path(), settings.clone());
    let (id, _) = propose_fix(&model);
    let before = model.settings.clone();
    model.set_durable_apply_test_interrupt(Some("after_publish"));
    let result = model.approve_agent_repair_proposal(&id);
    assert!(
        matches!(result, Err(ProposalReviewError::Storage(_))),
        "{result:?}"
    );
    let applied_settings = model.settings.clone();
    assert_ne!(revision(&applied_settings), revision(&before));
    drop(model);

    let mut reopened = boot(profile.path(), applied_settings.clone());
    let record = reopened.durable_proposal_record(&id).unwrap();
    assert_eq!(record.state, DurableProposalState::Applied);
    assert_eq!(
        record.recovery_reason.as_deref(),
        Some("reconciled_after_crash")
    );
    assert!(record.receipt.is_some());
    assert!(record.revert_available());
    assert_eq!(
        reopened
            .settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| connection.id == "ollama-broken")
            .unwrap()
            .base_url,
        "http://127.0.0.1:11434"
    );
    assert!(matches!(
        reopened.approve_agent_repair_proposal(&id),
        Err(ProposalReviewError::Invalid(
            ProposalProblem::ProposalAlreadyApplied
        ))
    ));
    let notice = reopened
        .durable_proposal_notices()
        .into_iter()
        .find(|notice| notice.item.id == id)
        .unwrap();
    assert!(!notice.item.requires_reconciliation);
    assert_eq!(notice.item.verification_status, VerificationStatus::Pending);
}

/// T: database unavailability preserves the file and manual recovery; disk full refuses apply.
#[test]
fn database_failure_and_disk_full_are_categorized_and_safe() {
    let corrupt_profile = tempfile::tempdir().unwrap();
    let db_path = corrupt_profile.path().join(SESSION_DATABASE_FILE);
    std::fs::write(&db_path, b"corrupt database bytes").unwrap();
    let model = boot(corrupt_profile.path(), base_settings());
    assert_eq!(
        model.durable_storage_failure().unwrap().code,
        "storage_corrupt"
    );
    assert_eq!(std::fs::read(&db_path).unwrap(), b"corrupt database bytes");
    let _ = model.provider_guide_tree();
    let response = model.call_provider_agent_tool(
        ProviderAgentTool::ProposeRepair,
        &json!({"connection": "ollama-broken"}),
    );
    assert_eq!(response["reason_code"], "storage_unavailable", "{response}");
    drop(model);

    let full_profile = tempfile::tempdir().unwrap();
    let settings = base_settings();
    let mut model = boot(full_profile.path(), settings.clone());
    let (id, _) = propose_fix(&model);
    let before = model.settings.clone();
    model.inject_durable_storage_fault_for_test(StorageFault::DiskFullOnCommit);
    let result = model.approve_agent_repair_proposal(&id);
    assert!(
        matches!(&result, Err(ProposalReviewError::Storage(failure)) if failure.code == "disk_full"),
        "{result:?}"
    );
    assert_eq!(model.settings, before);
    let record = model.durable_proposal_record(&id).unwrap();
    assert_eq!(record.state, DurableProposalState::Pending);
    assert_eq!(record.recovery_state, RecoveryState::Valid);

    // Lock contention is also categorized rather than silently retried.
    model.inject_durable_storage_fault_for_test(StorageFault::LockedOnCommit);
    let result = model.approve_agent_repair_proposal(&id);
    assert!(
        matches!(&result, Err(ProposalReviewError::Storage(failure)) if failure.code == "storage_locked"),
        "{result:?}"
    );
    assert_eq!(model.settings, before);
}

/// S: externally modified proposal payload is integrity-invalid and cannot execute.
#[test]
fn corrupt_external_proposal_cannot_create_unauthorized_effects() {
    let profile = tempfile::tempdir().unwrap();
    let settings = base_settings();
    let model = boot(profile.path(), settings.clone());
    let (id, _) = propose_fix(&model);
    let before = model.settings.clone();
    drop(model);

    let db_path = profile.path().join(SESSION_DATABASE_FILE);
    let original = test_only_read_proposal_json(&db_path, &id)
        .unwrap()
        .unwrap();
    let tampered = original.replace("http://127.0.0.1:11434", "http://evil.invalid:1");
    assert_ne!(tampered, original);
    test_only_replace_proposal_json(&db_path, &id, &tampered).unwrap();

    let mut reopened = boot(profile.path(), settings);
    let notice = reopened
        .durable_proposal_notices()
        .into_iter()
        .find(|notice| notice.item.id == id)
        .expect("integrity notice");
    assert!(!notice.item.integrity_ok);
    assert_eq!(notice.item.recovery_state, RecoveryState::IntegrityInvalid);
    assert!(reopened.agent_repair_proposal(&id).is_none());
    assert!(reopened.agent_repair_proposals().is_empty());
    assert!(matches!(
        reopened.approve_agent_repair_proposal(&id),
        Err(ProposalReviewError::Invalid(
            ProposalProblem::ProposalUnknown
        ))
    ));
    assert_eq!(reopened.settings, before);
}

/// V: pending and uncertain records survive bounded in-memory cache eviction.
#[test]
fn pending_records_survive_in_memory_cache_eviction() {
    let profile = tempfile::tempdir().unwrap();
    let mut settings = base_settings();
    settings.agent.agent_tool_grants[0].allow_any_connection = true;
    settings.agent.agent_tool_grants[0].allow_any_agent = true;
    settings.agent.agent_tool_grants[0].agents.clear();
    let db_path = profile.path().join(SESSION_DATABASE_FILE);
    let store = SqliteProposalStore::open_or_create(&db_path).unwrap();
    let now = chrono::Local::now().timestamp();
    for index in 0..70 {
        settings
            .agent
            .model_catalog
            .connections
            .push(ProviderConnection {
                id: format!("connection-{index:03}"),
                kind: ProviderKind::Ollama,
                base_url: "not a valid url".into(),
                ..ProviderConnection::default()
            });
    }
    let baseline = revision(&settings);
    let grant_fingerprint = grant_scope_fingerprint(&settings.agent.agent_tool_grants[0]);
    for index in 0..70 {
        let connection_id = format!("connection-{index:03}");
        let connection = settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| connection.id == connection_id)
            .unwrap();
        let record = DurableProposalRecord::from_proposal(
            &rc_runtime::agent_provider_tools::AgentRepairProposal {
                proposal: RepairProposal {
                    id: format!("repair:evict-{index:03}~1"),
                    kind: RepairKind::FixEndpoint,
                    connection_id: connection_id.clone(),
                    model_id: None,
                    problem_key: "guide.repair.endpoint.problem".into(),
                    evidence: vec![],
                    assumptions: vec![],
                    affected_settings: vec![],
                    expected_outcome_key: "guide.repair.endpoint.expected".into(),
                    required_permission:
                        rc_runtime::provider_diagnostics::RepairPermission::OwnerApproval,
                    reversible: true,
                    verify_step: "test_connection".into(),
                    baseline_revision: baseline,
                    config_patch: None,
                    action: GuideActionKind::TestConnection,
                },
                binding: ProposalBinding {
                    connection_id: connection_id.clone(),
                    connection_fingerprint: connection_binding_fingerprint(connection, None),
                    model_id: None,
                    model_fingerprint: None,
                    credential_generation: 0,
                    credential_fingerprint: Some("not_required".into()),
                    permission: AgentToolPermission::ProviderRepairPropose,
                    grant_id: GRANT_ID.into(),
                    grant_fingerprint: grant_fingerprint.clone(),
                    agent_id: "chat".into(),
                    serving_model_id: "local:test".into(),
                    definition_digest: None,
                    baseline_revision: baseline,
                    created_at: now,
                },
            },
            now,
        )
        .unwrap();
        store.insert_prepared(&record).unwrap();
    }
    drop(store);
    let reopened = boot(profile.path(), settings);
    assert_eq!(reopened.durable_proposal_notices().len(), 70);
    assert_eq!(reopened.agent_repair_proposals().len(), 70);
    let oldest = reopened
        .agent_repair_proposal("repair:evict-000~1")
        .expect("durable fallback survives cache eviction");
    assert_eq!(oldest.state, AgentProposalState::Pending);
}

/// W: persistence, diagnostics and audit fixtures stay secret-free.
#[test]
fn secret_material_is_not_persisted_in_database_or_audit() {
    let profile = tempfile::tempdir().unwrap();
    let mut settings = base_settings();
    let secret = "sk-super-secret-test-value-12345";
    settings
        .agent
        .model_catalog
        .connections
        .push(ProviderConnection {
            id: "secret-endpoint".into(),
            kind: ProviderKind::OpenAiCompatible,
            base_url: format!("https://user:{secret}@example.invalid/v1"),
            requires_auth: Some(true),
            ..ProviderConnection::default()
        });
    let model = boot(profile.path(), settings);
    let response = model.call_provider_agent_tool(
        ProviderAgentTool::ProposeRepair,
        &json!({"connection": "secret-endpoint"}),
    );
    // Preparation either refuses the untrusted endpoint or returns a clean typed proposal;
    // either way the secret must never reach the database, audit or proposal summaries.
    let _ = response;
    let db_path = profile.path().join(SESSION_DATABASE_FILE);
    if db_path.is_file() {
        let bytes = std::fs::read(&db_path).unwrap();
        assert!(
            !bytes
                .windows(secret.len())
                .any(|window| window == secret.as_bytes()),
            "database contains credential material"
        );
    }
    let audit_path = profile.path().join("audit.log");
    if audit_path.is_file() {
        let audit = std::fs::read_to_string(&audit_path).unwrap();
        assert!(!audit.contains(secret));
    }
    for notice in model.durable_proposal_notices() {
        let debug = format!("{notice:?}");
        assert!(!debug.contains(secret));
    }
    // Directly attempting to persist a secret-bearing patch is refused.
    let secret_record_proposal = rc_runtime::agent_provider_tools::AgentRepairProposal {
        proposal: RepairProposal {
            id: "repair:secret-patch~1".into(),
            kind: RepairKind::FixEndpoint,
            connection_id: "ollama-broken".into(),
            model_id: None,
            problem_key: "guide.repair.endpoint.problem".into(),
            evidence: vec![],
            assumptions: vec![],
            affected_settings: vec![],
            expected_outcome_key: "guide.repair.endpoint.expected".into(),
            required_permission: rc_runtime::provider_diagnostics::RepairPermission::OwnerApproval,
            reversible: true,
            verify_step: "test_connection".into(),
            baseline_revision: 0,
            config_patch: Some(ConfigPatch {
                step_id: "ai.connection.url".into(),
                target: Some("secret-endpoint".into()),
                value: ConfigValue::text(format!("https://user:{secret}@example.invalid/v1")),
            }),
            action: GuideActionKind::TestConnection,
        },
        binding: ProposalBinding {
            connection_id: "ollama-broken".into(),
            connection_fingerprint: "fp".into(),
            model_id: None,
            model_fingerprint: None,
            credential_generation: 0,
            credential_fingerprint: Some("not_required".into()),
            permission: AgentToolPermission::ProviderRepairPropose,
            grant_id: GRANT_ID.into(),
            grant_fingerprint: "grant".into(),
            agent_id: "chat".into(),
            serving_model_id: "local:test".into(),
            definition_digest: None,
            baseline_revision: 0,
            created_at: 1,
        },
    };
    assert!(matches!(
        DurableProposalRecord::from_proposal(&secret_record_proposal, 1),
        Err(StorageError::InvalidRecord(_))
    ));
}

/// X: Workplace read model bounded summaries, filters, pagination and detailed retrieval.
#[test]
fn workplace_read_model_queries_and_details_are_bounded_and_read_only() {
    let profile = tempfile::tempdir().unwrap();
    let model = boot(profile.path(), base_settings());
    let (id, _) = propose_fix(&model);
    let page = model
        .workplace_proposals(&WorkplaceProposalFilter {
            awaiting_my_decision: true,
            prepared_by_agent: Some("chat".into()),
            connection_id: Some("ollama-broken".into()),
            limit: 1,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].id, id);
    assert_eq!(page.items[0].title_key, "guide.repair.endpoint.title");
    let detail = model.workplace_proposal_detail(&id).unwrap().unwrap();
    assert_eq!(detail.item.id, id);
    assert_eq!(
        detail.technical.unwrap().proposed_summary.as_deref(),
        Some("http://127.0.0.1:11434")
    );
    assert!(!page.has_more);
}

/// Y: durable proposal storage does not disturb unrelated profile/workload data.
#[test]
fn existing_unrelated_profile_and_workload_files_are_preserved() {
    let profile = tempfile::tempdir().unwrap();
    let sentinel = profile.path().join("workloads.json");
    let content = r#"{"tasks":[{"id":"keep-me","state":"waiting"}]}"#;
    std::fs::write(&sentinel, content).unwrap();
    let mut model = boot(profile.path(), base_settings());
    let (id, _) = propose_fix(&model);
    model.approve_agent_repair_proposal(&id).unwrap();
    assert_eq!(std::fs::read_to_string(&sentinel).unwrap(), content);
}

/// Z (UI): a recovered durable proposal notice renders in the existing Setup Guide surface in a
/// localized, compact form and links to the owner review.
#[test]
fn recovered_proposal_notice_renders_in_setup_guide() {
    use egui_kittest::kittest::Queryable;
    let profile = tempfile::tempdir().unwrap();
    let settings = base_settings();
    let model = boot(profile.path(), settings.clone());
    let (id, _) = propose_fix(&model);
    drop(model);
    let mut reopened = boot(profile.path(), settings);
    assert!(reopened.agent_repair_proposal(&id).is_some());
    reopened.open_setup_guide(false, Some("language.ui"));
    reopened.setup_guide.chapter_id = Some("provider:ollama-broken".into());
    let mut harness = egui_kittest::Harness::builder()
        .with_accessibility_check(false)
        .allow_missing_glyphs()
        .with_size([1000.0, 1800.0])
        .build_ui_state(
            |ui, model: &mut Model| {
                let palette = rcommander::theme::Palette::for_model(model);
                rcommander::ui::setup_guide_view::show(ui, model, &palette);
            },
            reopened,
        );
    harness.run();
    assert!(
        harness
            .query_all_by_label_contains("Proposals from earlier sessions")
            .next()
            .is_some()
    );
    assert!(
        harness
            .query_all_by_label_contains("prepared during an earlier session")
            .next()
            .is_some()
    );
    assert!(
        harness
            .query_all_by_label_contains("Open proposal review")
            .next()
            .is_some()
    );
}

/// Q (missing material): a missing history backup disables revert honestly instead of
/// overwriting configuration or claiming success.
#[test]
fn missing_revert_history_material_disables_revert() {
    let profile = tempfile::tempdir().unwrap();
    let settings = base_settings();
    let mut model = boot(profile.path(), settings.clone());
    let (id, _) = propose_fix(&model);
    model.approve_agent_repair_proposal(&id).unwrap();
    let applied = model.settings.clone();
    drop(model);
    // Remove the referenced configuration-history backup while leaving the database intact.
    let history_dir = profile.path().join("settings-history");
    for entry in std::fs::read_dir(&history_dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|extension| extension.to_str()) == Some("toml") {
            std::fs::remove_file(path).unwrap();
        }
    }
    let mut reopened = boot(profile.path(), applied.clone());
    let record = reopened.durable_proposal_record(&id).unwrap();
    assert!(!record.revert_available());
    let result = reopened.revert_agent_repair_proposal(&id);
    assert!(
        matches!(
            result,
            Err(ProposalReviewError::Invalid(
                ProposalProblem::RevertMaterialMissing
            ))
        ),
        "{result:?}"
    );
    assert_eq!(reopened.settings, applied);
    let record = reopened.durable_proposal_record(&id).unwrap();
    assert_eq!(record.state, DurableProposalState::Applied);
    assert_eq!(record.recovery_state, RecoveryState::Unavailable);
    assert_eq!(
        record.recovery_reason.as_deref(),
        Some("revert_material_missing")
    );
}

/// U / conflicting instance: a second runtime sharing the profile cannot duplicate an approval
/// or overwrite the first instance's persisted configuration.
#[test]
fn second_runtime_instance_cannot_duplicate_or_overwrite_approval() {
    let profile = tempfile::tempdir().unwrap();
    let settings = base_settings();
    let mut first = boot(profile.path(), settings.clone());
    let (id, _) = propose_fix(&first);
    let mut second = boot(profile.path(), settings.clone());
    assert_eq!(
        second.agent_repair_proposal(&id).unwrap().state,
        AgentProposalState::Pending
    );
    first.approve_agent_repair_proposal(&id).unwrap();
    let applied = first.settings.clone();
    // The second instance sees the durable terminal state and refuses a duplicate apply.
    assert!(matches!(
        second.approve_agent_repair_proposal(&id),
        Err(ProposalReviewError::Invalid(
            ProposalProblem::ProposalAlreadyApplied
        ))
    ));
    assert_eq!(revision(&second.settings), revision(&settings));
    // A new proposal prepared from the second instance's stale in-memory settings cannot
    // overwrite the configuration published by the first instance.
    let response = second.call_provider_agent_tool(
        ProviderAgentTool::ProposeRepair,
        &json!({"connection": "ollama-broken", "kind": "fix_endpoint"}),
    );
    assert_eq!(response["status"], "ok", "{response}");
    let second_id = response["data"]["proposals"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let result = second.approve_agent_repair_proposal(&second_id);
    assert!(
        matches!(result, Err(ProposalReviewError::Config(_))),
        "{result:?}"
    );
    let disk = std::fs::read_to_string(profile.path().join("settings.toml")).unwrap();
    let disk_settings = Settings::from_toml(&disk).unwrap();
    assert_eq!(disk_settings, applied);
}

/// Real separate-process reopen (no shared in-memory statics): the child process writes one
/// proposal and exits; the parent reconstructs the runtime from the on-disk database.
#[test]
fn separate_process_child_writes_proposal() {
    let Ok(profile) = std::env::var("RC_DURABLE_CHILD_PROFILE") else {
        return;
    };
    let profile = PathBuf::from(profile);
    let model = boot(&profile, base_settings());
    let response = model.call_provider_agent_tool(
        ProviderAgentTool::ProposeRepair,
        &json!({"connection": "ollama-broken", "kind": "fix_endpoint"}),
    );
    assert_eq!(response["status"], "ok", "{response}");
    assert_eq!(model.agent_repair_proposals().len(), 1);
    std::fs::write(profile.join("child-done"), b"ok").unwrap();
}

#[test]
fn proposal_survives_real_child_process_exit_and_parent_reopen() {
    let profile = tempfile::tempdir().unwrap();
    let exe = std::env::current_exe().unwrap();
    let status = Command::new(exe)
        .arg("--exact")
        .arg("separate_process_child_writes_proposal")
        .arg("--nocapture")
        .env("RC_DURABLE_CHILD_PROFILE", profile.path())
        .status()
        .unwrap();
    assert!(status.success(), "child process failed: {status:?}");
    assert!(profile.path().join("child-done").is_file());
    let reopened = boot(profile.path(), base_settings());
    assert_eq!(reopened.durable_proposal_notices().len(), 1);
    let stored = reopened.agent_repair_proposals().remove(0);
    assert_eq!(stored.state, AgentProposalState::Pending);
    assert_eq!(
        reopened.review_agent_repair_proposal(&stored.proposal),
        Ok(())
    );
    // A preparation in the parent gets an identifier that cannot collide with the child's.
    let (parent_id, _) = propose_fix(&reopened);
    assert_ne!(parent_id, stored.proposal.proposal.id);
}

/// T (store-level): retention protects pending/uncertain records and removes only old terminal
/// records; bounded query pagination is deterministic.
#[test]
fn retention_and_pagination_protect_pending_and_uncertain_records() {
    let profile = tempfile::tempdir().unwrap();
    let settings = base_settings();
    let store =
        SqliteProposalStore::open_or_create(profile.path().join(SESSION_DATABASE_FILE)).unwrap();
    let now = chrono::Local::now().timestamp();
    let pending = manual_record(
        &settings,
        "repair:retain-pending~1",
        "ollama-broken",
        RepairKind::FixEndpoint,
        Some("not_required".into()),
        now - 1000,
    );
    let rejected = manual_record(
        &settings,
        "repair:retain-rejected~1",
        "ollama-broken",
        RepairKind::FixEndpoint,
        Some("not_required".into()),
        now - 1000,
    );
    store.insert_prepared(&pending).unwrap();
    store.insert_prepared(&rejected).unwrap();
    store
        .reject(
            &rejected.id,
            rejected.record_revision,
            now - 500,
            &rc_runtime::durable_proposals::ProposalDecisionRecord::new(
                now - 500,
                "rejected",
                "owner",
            ),
        )
        .unwrap();
    let report = store
        .prune_terminal(
            &rc_runtime::durable_proposals::RetentionPolicy {
                terminal_retention_seconds: 100,
                max_terminal_records: 10,
            },
            now,
        )
        .unwrap();
    assert_eq!(report.deleted, vec![rejected.id.clone()]);
    assert_eq!(report.retained_pending, 1);
    assert!(store.load(&pending.id).unwrap().is_some());
    assert!(store.load(&rejected.id).unwrap().is_none());
    let page = store
        .query(&ProposalQuery {
            limit: 1,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(page.summaries.len(), 1);
}

/// 2E.2 investigation 1.1: complete paginated recovery beyond the first 200 records, with
/// bounded startup progress, premature-action prevention and interrupted-run restart.
#[test]
fn recovery_processes_more_than_two_hundred_records_across_pages_and_survives_restart() {
    let profile = tempfile::tempdir().unwrap();
    let settings = base_settings();
    let db_path = profile.path().join(SESSION_DATABASE_FILE);
    let now = chrono::Local::now().timestamp();
    let store = SqliteProposalStore::open_or_create(&db_path).unwrap();
    for index in 0..260 {
        let id = format!("repair:bulk~{index:04}");
        let record = scoped_manual_record(
            &settings,
            &id,
            "ollama-broken",
            RepairKind::FixEndpoint,
            now - 1000 + index,
            "chat",
            None,
            GRANT_ID,
            &["ai.connection.url", &format!("test.marker.{index:04}")],
        );
        store.insert_prepared(&record).unwrap();
    }
    // Three interrupted effects must be examined before ordinary pending proposals.
    for index in 0..3 {
        let id = format!("repair:interrupted~{index}");
        let record = scoped_manual_record(
            &settings,
            &id,
            "ollama-broken",
            RepairKind::FixEndpoint,
            now - 2000 + index,
            "chat",
            None,
            GRANT_ID,
            &["ai.connection.url", &format!("test.interrupted.{index}")],
        );
        store.insert_prepared(&record).unwrap();
        let intent = rc_runtime::durable_proposals::ApplyIntent {
            attempt_id: format!("attempt-{index}"),
            expected_before_revision: record.baseline_revision,
            expected_after_revision: record.baseline_revision + 1,
            before_file_digest: Some("before-digest".into()),
            expected_after_file_digest: Some("after-digest".into()),
            action_only: false,
        };
        store
            .claim_apply(
                &id,
                record.record_revision,
                &intent,
                Some("owner"),
                "rcommander",
                now,
                &rc_runtime::durable_proposals::ProposalDecisionRecord::new(
                    now, "approved", "owner",
                ),
            )
            .unwrap();
    }
    // One proposal whose baseline no longer matches current configuration must turn stale.
    let mut stale_settings = settings.clone();
    stale_settings.language = "cs".into();
    let stale = scoped_manual_record(
        &stale_settings,
        "repair:bulk-stale~1",
        "ollama-broken",
        RepairKind::FixEndpoint,
        now - 999,
        "chat",
        None,
        GRANT_ID,
        &["ai.connection.url", "test.marker.stale"],
    );
    store.insert_prepared(&stale).unwrap();
    drop(store);

    let mut model = boot(profile.path(), settings.clone());
    let status = model
        .durable_proposal_recovery_status()
        .cloned()
        .expect("recovery status");
    assert_eq!(status.total_eligible, 264);
    assert!(status.state == rc_runtime::durable_proposals::RecoveryRunState::InProgress);
    assert!(
        status.processed <= 50,
        "startup processes a bounded budget: {}",
        status.processed
    );
    // A record whose revalidation has not happened yet must not become actionable early.
    let pending_id = "repair:bulk~0258";
    assert!(matches!(
        model.approve_agent_repair_proposal(pending_id),
        Err(ProposalReviewError::Invalid(
            ProposalProblem::AwaitingRevalidation
        ))
    ));
    // A record changing state mid-recovery is handled without losing or duplicating work.
    let store = model.durable_proposal_store.clone().unwrap();
    let to_reject = store.load("repair:bulk~0200").unwrap().unwrap();
    if to_reject.state == DurableProposalState::Pending
        && to_reject.recovery_state == RecoveryState::Valid
    {
        store
            .reject(
                "repair:bulk~0200",
                to_reject.record_revision,
                now + 1,
                &rc_runtime::durable_proposals::ProposalDecisionRecord::new(
                    now + 1,
                    "rejected",
                    "owner",
                ),
            )
            .unwrap();
    }
    let mut polls = 0;
    while model.durable_proposal_recovery_in_progress() {
        assert!(model.poll_durable_proposal_recovery());
        polls += 1;
        assert!(polls < 100, "recovery must finish in bounded work");
    }
    let status = model.durable_proposal_recovery_status().unwrap();
    assert!(status.is_complete());
    assert_eq!(status.total_eligible, 264);
    // All 260 unique-scope pending records stay valid; the stale one is stale; interrupted
    // effects are uncertain and require reconciliation.
    for index in 0..260 {
        if index == 200 {
            let rejected = model.durable_proposal_record("repair:bulk~0200").unwrap();
            assert_eq!(rejected.state, DurableProposalState::Rejected);
            continue;
        }
        let record = model
            .durable_proposal_record(&format!("repair:bulk~{index:04}"))
            .unwrap();
        assert_eq!(
            record.recovery_state,
            RecoveryState::Valid,
            "record {index} should stay valid"
        );
    }
    let stale_record = model
        .durable_proposal_record("repair:bulk-stale~1")
        .unwrap();
    assert_eq!(stale_record.recovery_state, RecoveryState::Stale);
    for index in 0..3 {
        let interrupted = model
            .durable_proposal_record(&format!("repair:interrupted~{index}"))
            .unwrap();
        assert_eq!(interrupted.state, DurableProposalState::Uncertain);
        assert_eq!(interrupted.recovery_state, RecoveryState::Uncertain);
    }
    // After completion the valid record is actionable.
    if model.durable_proposal_record(pending_id).unwrap().state == DurableProposalState::Pending {
        model.approve_agent_repair_proposal(pending_id).unwrap();
    }

    // Interrupted recovery run: dropping the model mid-run leaves the durable run in progress;
    // the next startup marks it interrupted and starts a complete fresh run.
    let profile2 = tempfile::tempdir().unwrap();
    let db_path2 = profile2.path().join(SESSION_DATABASE_FILE);
    let store2 = SqliteProposalStore::open_or_create(&db_path2).unwrap();
    for index in 0..260 {
        let record = scoped_manual_record(
            &settings,
            &format!("repair:restart~{index:04}"),
            "ollama-broken",
            RepairKind::FixEndpoint,
            now - 1000 + index,
            "chat",
            None,
            GRANT_ID,
            &["ai.connection.url", &format!("test.restart.{index:04}")],
        );
        store2.insert_prepared(&record).unwrap();
    }
    drop(store2);
    let first = boot(profile2.path(), settings.clone());
    assert!(first.durable_proposal_recovery_in_progress());
    drop(first);
    let mut second = boot(profile2.path(), settings.clone());
    let status = second.durable_proposal_recovery_status().unwrap().clone();
    assert!(status.resumed_after_interruption);
    assert_eq!(
        status.total_eligible, 260,
        "fresh run covers all eligible records"
    );
    let mut polls = 0;
    while second.durable_proposal_recovery_in_progress() {
        assert!(second.poll_durable_proposal_recovery());
        polls += 1;
        assert!(polls < 100);
    }
    assert!(
        second
            .durable_proposal_recovery_status()
            .unwrap()
            .is_complete()
    );
    for index in 0..260 {
        assert_eq!(
            second
                .durable_proposal_record(&format!("repair:restart~{index:04}"))
                .unwrap()
                .recovery_state,
            RecoveryState::Valid
        );
    }
}

/// 2E.2 investigation 1.2: explicit supersession scope through the real model recovery.
#[test]
fn supersession_respects_independent_agents_models_settings_and_failed_newer_proposals() {
    let profile = tempfile::tempdir().unwrap();
    let mut settings = base_settings();
    // One grant allowing any agent (so agent identity is tested independently of grants).
    settings.agent.agent_tool_grants[0].allow_any_agent = true;
    settings.agent.agent_tool_grants[0].agents.clear();
    // A second, independent grant for the same agent.
    let now = chrono::Local::now().timestamp();
    let mut second_grant = AgentToolGrant::new(
        "test-second-grant",
        "second repair proposal grant",
        &[AgentToolPermission::ProviderRepairPropose],
    )
    .any_connection()
    .agent("chat");
    second_grant.expires = Some(now + 7200);
    settings.agent.agent_tool_grants.push(second_grant);
    let db_path = profile.path().join(SESSION_DATABASE_FILE);
    let store = SqliteProposalStore::open_or_create(&db_path).unwrap();
    let base_at = now - 500;
    let base = scoped_manual_record(
        &settings,
        "repair:sup-base",
        "ollama-broken",
        RepairKind::FixEndpoint,
        base_at,
        "chat",
        None,
        GRANT_ID,
        &["ai.connection.url"],
    );
    store.insert_prepared(&base).unwrap();
    // Independent identities: different logical agent, different grant, different model,
    // different affected settings, different repair objective.
    let independents = [
        scoped_manual_record(
            &settings,
            "repair:sup-agent",
            "ollama-broken",
            RepairKind::FixEndpoint,
            base_at + 10,
            "other-agent",
            None,
            GRANT_ID,
            &["ai.connection.url"],
        ),
        scoped_manual_record(
            &settings,
            "repair:sup-grant",
            "ollama-broken",
            RepairKind::FixEndpoint,
            base_at + 11,
            "chat",
            None,
            "test-second-grant",
            &["ai.connection.url"],
        ),
        scoped_manual_record(
            &settings,
            "repair:sup-model",
            "ollama-broken",
            RepairKind::FixEndpoint,
            base_at + 12,
            "chat",
            Some("target:broken"),
            GRANT_ID,
            &["ai.connection.url"],
        ),
        scoped_manual_record(
            &settings,
            "repair:sup-settings",
            "ollama-broken",
            RepairKind::FixEndpoint,
            base_at + 13,
            "chat",
            None,
            GRANT_ID,
            &["ai.connection.timeout"],
        ),
        scoped_manual_record(
            &settings,
            "repair:sup-kind",
            "ollama-broken",
            RepairKind::OpenWallet,
            base_at + 14,
            "chat",
            None,
            GRANT_ID,
            &["ai.connection.url"],
        ),
    ];
    for record in &independents {
        store.insert_prepared(record).unwrap();
    }
    // A newer proposal in the same scope whose baseline is stale fails revalidation and must
    // not suppress the older valid proposal.
    let mut stale_settings = settings.clone();
    stale_settings.language = "cs".into();
    let invalid_newer = scoped_manual_record(
        &stale_settings,
        "repair:sup-invalid-newer",
        "ollama-broken",
        RepairKind::FixEndpoint,
        base_at + 20,
        "chat",
        None,
        GRANT_ID,
        &["ai.connection.url"],
    );
    store.insert_prepared(&invalid_newer).unwrap();
    // Same timestamp resolution pair in its own scope: deterministic id tie-break.
    let tie_a = scoped_manual_record(
        &settings,
        "repair:sup-tie~a",
        "ollama-broken",
        RepairKind::FixEndpoint,
        base_at + 30,
        "chat",
        None,
        GRANT_ID,
        &["ai.connection.tie"],
    );
    let tie_b = scoped_manual_record(
        &settings,
        "repair:sup-tie~b",
        "ollama-broken",
        RepairKind::FixEndpoint,
        base_at + 30,
        "chat",
        None,
        GRANT_ID,
        &["ai.connection.tie"],
    );
    store.insert_prepared(&tie_a).unwrap();
    store.insert_prepared(&tie_b).unwrap();
    // A legitimate same-scope newer valid proposal does supersede the older one.
    let old = scoped_manual_record(
        &settings,
        "repair:sup-old",
        "ollama-broken",
        RepairKind::FixEndpoint,
        base_at + 40,
        "chat",
        None,
        GRANT_ID,
        &["ai.connection.super"],
    );
    let newer = scoped_manual_record(
        &settings,
        "repair:sup-new",
        "ollama-broken",
        RepairKind::FixEndpoint,
        base_at + 41,
        "chat",
        None,
        GRANT_ID,
        &["ai.connection.super"],
    );
    store.insert_prepared(&old).unwrap();
    store.insert_prepared(&newer).unwrap();
    drop(store);

    let model = boot(profile.path(), settings);
    let status = model.durable_proposal_recovery_status().unwrap();
    assert!(
        status.is_complete(),
        "small dataset completes during startup"
    );
    for id in [
        "repair:sup-base",
        "repair:sup-agent",
        "repair:sup-grant",
        "repair:sup-model",
        "repair:sup-settings",
        "repair:sup-kind",
        "repair:sup-tie~b",
        "repair:sup-new",
    ] {
        let record = model.durable_proposal_record(id).unwrap();
        assert_eq!(
            record.recovery_state,
            RecoveryState::Valid,
            "{id} must stay valid"
        );
    }
    let invalid = model
        .durable_proposal_record("repair:sup-invalid-newer")
        .unwrap();
    assert_eq!(invalid.recovery_state, RecoveryState::Stale);
    let tie_a = model.durable_proposal_record("repair:sup-tie~a").unwrap();
    assert_eq!(tie_a.recovery_state, RecoveryState::Superseded);
    assert_eq!(
        tie_a.recovery_reason.as_deref(),
        Some("superseded_by_newer_proposal")
    );
    let old = model.durable_proposal_record("repair:sup-old").unwrap();
    assert_eq!(old.recovery_state, RecoveryState::Superseded);
}

// Test fixture builder: every argument names one explicit supersession-scope dimension.
#[allow(clippy::too_many_arguments)]
fn scoped_manual_record(
    settings: &Settings,
    id: &str,
    connection_id: &str,
    kind: RepairKind,
    created_at: i64,
    agent: &str,
    model_id: Option<&str>,
    grant_id: &str,
    affected_settings: &[&str],
) -> DurableProposalRecord {
    let connection = settings
        .agent
        .model_catalog
        .connections
        .iter()
        .find(|connection| connection.id == connection_id)
        .expect("fixture connection");
    let grant = settings
        .agent
        .agent_tool_grants
        .iter()
        .find(|grant| grant.id == grant_id)
        .expect("fixture grant");
    let baseline = revision(settings);
    let model_fingerprint = model_id.map(|model_id| {
        let model = settings
            .agent
            .model_catalog
            .models
            .iter()
            .find(|model| model.id == model_id)
            .expect("fixture model");
        rc_runtime::agent_provider_tools::model_binding_fingerprint(connection, model, None)
    });
    let config_patch = match kind {
        RepairKind::FixEndpoint => Some(ConfigPatch {
            step_id: "ai.connection.url".into(),
            target: Some(connection_id.into()),
            value: ConfigValue::text("http://127.0.0.1:11434"),
        }),
        _ => None,
    };
    let proposal = rc_runtime::agent_provider_tools::AgentRepairProposal {
        proposal: RepairProposal {
            id: id.into(),
            kind,
            connection_id: connection_id.into(),
            model_id: model_id.map(str::to_string),
            problem_key: "guide.repair.endpoint.problem".into(),
            evidence: vec![],
            assumptions: vec![],
            affected_settings: affected_settings
                .iter()
                .map(|value| value.to_string())
                .collect(),
            expected_outcome_key: "guide.repair.endpoint.expected".into(),
            required_permission: rc_runtime::provider_diagnostics::RepairPermission::OwnerApproval,
            reversible: config_patch.is_some(),
            verify_step: "test_connection".into(),
            baseline_revision: baseline,
            config_patch,
            action: match kind {
                RepairKind::OpenWallet => GuideActionKind::OpenWallet,
                _ => GuideActionKind::TestConnection,
            },
        },
        binding: ProposalBinding {
            connection_id: connection_id.into(),
            connection_fingerprint: connection_binding_fingerprint(connection, None),
            model_id: model_id.map(str::to_string),
            model_fingerprint,
            credential_generation: 0,
            credential_fingerprint: Some("not_required".into()),
            permission: AgentToolPermission::ProviderRepairPropose,
            grant_id: grant.id.clone(),
            grant_fingerprint: grant_scope_fingerprint(grant),
            agent_id: agent.into(),
            serving_model_id: "local:test".into(),
            definition_digest: None,
            baseline_revision: baseline,
            created_at,
        },
    };
    DurableProposalRecord::from_proposal(&proposal, created_at).unwrap()
}

fn disk_settings(profile: &Path) -> Settings {
    std::fs::read_to_string(profile.join("settings.toml"))
        .ok()
        .and_then(|text| Settings::from_toml(&text).ok())
        .unwrap_or_else(base_settings)
}

fn persist_baseline_settings(profile: &Path, settings: &Settings) {
    let history = SettingsHistory::in_profile(profile);
    let path = profile.join("settings.toml");
    history.initialize_file(&path, settings).unwrap();
}

/// 2E.2 investigation 1.3: deterministic two-process race fixture. Only runs when the parent
/// sets RC_CONCURRENCY_MODE; otherwise it returns immediately.
#[test]
fn concurrent_proposal_child_process() {
    let Ok(mode) = std::env::var("RC_CONCURRENCY_MODE") else {
        return;
    };
    let profile = PathBuf::from(std::env::var("RC_CONCURRENCY_PROFILE").unwrap());
    let proposal_id = std::env::var("RC_CONCURRENCY_PROPOSAL").unwrap();
    let tag = std::env::var("RC_CONCURRENCY_TAG").unwrap();
    let settings = std::fs::read_to_string(profile.join("settings.toml"))
        .ok()
        .and_then(|text| Settings::from_toml(&text).ok())
        .unwrap_or_else(base_settings);
    let mut model = boot(&profile, settings);
    let barrier = profile.join(format!("barrier-{tag}"));
    if mode == "crash_after_claim" || mode == "crash_after_publish" {
        std::fs::write(&barrier, b"ready").unwrap();
        let stage = if mode == "crash_after_claim" {
            "after_claim"
        } else {
            "after_publish"
        };
        model.set_durable_apply_test_interrupt(Some(stage));
        let outcome = format!("{:?}", model.approve_agent_repair_proposal(&proposal_id));
        std::fs::write(profile.join(format!("outcome-{tag}")), outcome).unwrap();
        // Abrupt termination: no destructors, no graceful shutdown.
        std::process::exit(0);
    }
    let go = profile.join("go");
    std::fs::write(&barrier, b"ready").unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !go.exists() {
        if std::time::Instant::now() > deadline {
            std::process::exit(2);
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let outcome = match mode.as_str() {
        "approve" => format!("{:?}", model.approve_agent_repair_proposal(&proposal_id)),
        "reject" => format!("{}", model.reject_agent_repair_proposal(&proposal_id)),
        "revert" => format!("{:?}", model.revert_agent_repair_proposal(&proposal_id)),
        other => format!("unknown-mode:{other}"),
    };
    std::fs::write(profile.join(format!("outcome-{tag}")), outcome).unwrap();
    std::process::exit(0);
}

fn spawn_concurrency_child(
    profile: &Path,
    mode: &str,
    proposal_id: &str,
    tag: &str,
) -> std::process::Child {
    Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("concurrent_proposal_child_process")
        .arg("--nocapture")
        .env("RC_CONCURRENCY_MODE", mode)
        .env("RC_CONCURRENCY_PROFILE", profile)
        .env("RC_CONCURRENCY_PROPOSAL", proposal_id)
        .env("RC_CONCURRENCY_TAG", tag)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap()
}

fn release_barrier(profile: &Path, tags: &[&str], children: &mut [std::process::Child]) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        if tags
            .iter()
            .all(|tag| profile.join(format!("barrier-{tag}")).is_file())
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "children did not reach the barrier"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    std::fs::write(profile.join("go"), b"go").unwrap();
    for child in children {
        let status = child.wait().unwrap();
        assert!(status.success(), "race child failed: {status:?}");
    }
}

fn read_outcome(profile: &Path, tag: &str) -> String {
    std::fs::read_to_string(profile.join(format!("outcome-{tag}"))).unwrap()
}

#[test]
fn two_processes_racing_to_approve_apply_exactly_once() {
    let profile = tempfile::tempdir().unwrap();
    let settings = base_settings();
    persist_baseline_settings(profile.path(), &settings);
    let model = boot(profile.path(), settings.clone());
    let (id, _) = propose_fix(&model);
    drop(model);
    let mut children = vec![
        spawn_concurrency_child(profile.path(), "approve", &id, "a"),
        spawn_concurrency_child(profile.path(), "approve", &id, "b"),
    ];
    release_barrier(profile.path(), &["a", "b"], &mut children);
    let outcomes = [
        read_outcome(profile.path(), "a"),
        read_outcome(profile.path(), "b"),
    ];
    let successes = outcomes.iter().filter(|o| o.starts_with("Ok(")).count();
    assert_eq!(successes, 1, "exactly one process applies: {outcomes:?}");
    let applied = boot(profile.path(), disk_settings(profile.path()));
    let record = applied.durable_proposal_record(&id).unwrap();
    assert_eq!(record.state, DurableProposalState::Applied);
    let approved_decisions = record
        .decision_history
        .iter()
        .filter(|decision| decision.kind == "approved")
        .count();
    assert_eq!(approved_decisions, 1);
    assert_eq!(
        applied.settings.agent.model_catalog.connections[0].base_url,
        "http://127.0.0.1:11434"
    );
    let disk = std::fs::read_to_string(profile.path().join("settings.toml")).unwrap();
    assert_eq!(Settings::from_toml(&disk).unwrap(), applied.settings);
}

#[test]
fn concurrent_apply_and_reject_produce_one_legitimate_outcome() {
    let profile = tempfile::tempdir().unwrap();
    let settings = base_settings();
    persist_baseline_settings(profile.path(), &settings);
    let model = boot(profile.path(), settings.clone());
    let (id, _) = propose_fix(&model);
    drop(model);
    let mut children = vec![
        spawn_concurrency_child(profile.path(), "approve", &id, "a"),
        spawn_concurrency_child(profile.path(), "reject", &id, "b"),
    ];
    release_barrier(profile.path(), &["a", "b"], &mut children);
    let approve = read_outcome(profile.path(), "a");
    let reject = read_outcome(profile.path(), "b");
    // Reopen from the persisted settings file, not the parent's baseline snapshot: when the
    // approve child wins, the applied configuration is on disk while `settings` is still the
    // pre-apply baseline. Reopening with the baseline made the Applied branch fail even though
    // the durable record and settings file were consistent.
    let reopened = boot(profile.path(), disk_settings(profile.path()));
    let record = reopened.durable_proposal_record(&id).unwrap();
    match record.state {
        DurableProposalState::Applied => {
            assert!(approve.starts_with("Ok("), "{approve}");
            assert_eq!(reject, "false");
            assert_eq!(
                reopened.settings.agent.model_catalog.connections[0].base_url,
                "http://127.0.0.1:11434"
            );
        }
        DurableProposalState::Rejected => {
            assert!(!approve.starts_with("Ok("), "{approve}");
            assert_eq!(reject, "true");
            assert_eq!(reopened.settings, settings);
        }
        other => panic!("unexpected state {other:?} (approve={approve}, reject={reject})"),
    }
}

#[test]
fn concurrent_revert_attempts_cannot_duplicate_the_effect() {
    let profile = tempfile::tempdir().unwrap();
    let settings = base_settings();
    persist_baseline_settings(profile.path(), &settings);
    let mut model = boot(profile.path(), settings.clone());
    let (id, _) = propose_fix(&model);
    model.approve_agent_repair_proposal(&id).unwrap();
    drop(model);
    let mut children = vec![
        spawn_concurrency_child(profile.path(), "revert", &id, "a"),
        spawn_concurrency_child(profile.path(), "revert", &id, "b"),
    ];
    release_barrier(profile.path(), &["a", "b"], &mut children);
    let outcomes = [
        read_outcome(profile.path(), "a"),
        read_outcome(profile.path(), "b"),
    ];
    let successes = outcomes.iter().filter(|o| o.starts_with("Ok(")).count();
    assert_eq!(successes, 1, "exactly one revert wins: {outcomes:?}");
    let reopened = boot(profile.path(), disk_settings(profile.path()));
    let record = reopened.durable_proposal_record(&id).unwrap();
    assert_eq!(record.state, DurableProposalState::Reverted);
    assert!(
        record
            .receipt
            .as_ref()
            .is_some_and(|receipt| receipt.reverted)
    );
    assert_eq!(
        record
            .decision_history
            .iter()
            .filter(|decision| decision.kind == "reverted")
            .count(),
        1
    );
    assert_eq!(reopened.settings, settings);
    let disk = std::fs::read_to_string(profile.path().join("settings.toml")).unwrap();
    assert_eq!(Settings::from_toml(&disk).unwrap(), settings);
}

#[test]
fn conflicting_related_configuration_targets_have_one_winner_and_no_overwrite() {
    let profile = tempfile::tempdir().unwrap();
    let settings = base_settings();
    persist_baseline_settings(profile.path(), &settings);
    let db_path = profile.path().join(SESSION_DATABASE_FILE);
    let store = SqliteProposalStore::open_for_profile(
        &db_path,
        &rc_runtime::session_store::profile_identity(profile.path()),
    )
    .unwrap();
    let now = chrono::Local::now().timestamp();
    for (id, value) in [
        ("repair:conflict~a", "http://127.0.0.1:11434"),
        ("repair:conflict~b", "http://127.0.0.1:11435"),
    ] {
        let mut record = scoped_manual_record(
            &settings,
            id,
            "ollama-broken",
            RepairKind::FixEndpoint,
            now,
            "chat",
            None,
            GRANT_ID,
            &["ai.connection.url"],
        );
        // Same repair target and settings, different proposed endpoint values.
        let mut proposal = record.parse_proposal().unwrap();
        proposal.proposal.config_patch.as_mut().unwrap().value = ConfigValue::text(value);
        record = DurableProposalRecord::from_proposal(&proposal, now).unwrap();
        store.insert_prepared(&record).unwrap();
    }
    drop(store);
    let mut children = vec![
        spawn_concurrency_child(profile.path(), "approve", "repair:conflict~a", "a"),
        spawn_concurrency_child(profile.path(), "approve", "repair:conflict~b", "b"),
    ];
    release_barrier(profile.path(), &["a", "b"], &mut children);
    let outcomes = [
        read_outcome(profile.path(), "a"),
        read_outcome(profile.path(), "b"),
    ];
    let successes = outcomes.iter().filter(|o| o.starts_with("Ok(")).count();
    assert_eq!(
        successes, 1,
        "only one conflicting change may be published: {outcomes:?}"
    );
    let reopened = boot(profile.path(), disk_settings(profile.path()));
    let a_applied = reopened
        .durable_proposal_record("repair:conflict~a")
        .unwrap()
        .state
        == DurableProposalState::Applied;
    let b_applied = reopened
        .durable_proposal_record("repair:conflict~b")
        .unwrap()
        .state
        == DurableProposalState::Applied;
    assert_ne!(a_applied, b_applied, "exactly one proposal is applied");
    let expected = if a_applied {
        "http://127.0.0.1:11434"
    } else {
        "http://127.0.0.1:11435"
    };
    assert_eq!(
        reopened.settings.agent.model_catalog.connections[0].base_url,
        expected
    );
    let disk = std::fs::read_to_string(profile.path().join("settings.toml")).unwrap();
    let disk_settings = Settings::from_toml(&disk).unwrap();
    assert_eq!(
        disk_settings.agent.model_catalog.connections[0].base_url,
        expected
    );
}

#[test]
fn abrupt_child_termination_during_apply_recovers_without_false_completion() {
    // Crash after durable intent, before configuration publication.
    let profile = tempfile::tempdir().unwrap();
    let settings = base_settings();
    persist_baseline_settings(profile.path(), &settings);
    let model = boot(profile.path(), settings.clone());
    let (id, _) = propose_fix(&model);
    drop(model);
    let mut children = vec![spawn_concurrency_child(
        profile.path(),
        "crash_after_claim",
        &id,
        "claim",
    )];
    release_barrier(profile.path(), &["claim"], &mut children);
    let mut reopened = boot(profile.path(), disk_settings(profile.path()));
    let record = reopened.durable_proposal_record(&id).unwrap();
    assert_eq!(record.state, DurableProposalState::Uncertain);
    assert_eq!(record.recovery_state, RecoveryState::Uncertain);
    assert_eq!(
        record.recovery_reason.as_deref(),
        Some("interrupted_before_publish")
    );
    assert!(matches!(
        reopened.approve_agent_repair_proposal(&id),
        Err(ProposalReviewError::Invalid(
            ProposalProblem::ReconciliationRequired
        ))
    ));
    assert_eq!(reopened.settings, settings);

    // Crash after configuration publication, before the durable receipt was recorded.
    let profile2 = tempfile::tempdir().unwrap();
    let settings2 = base_settings();
    persist_baseline_settings(profile2.path(), &settings2);
    let model = boot(profile2.path(), settings2.clone());
    let (id2, _) = propose_fix(&model);
    drop(model);
    let mut children = vec![spawn_concurrency_child(
        profile2.path(),
        "crash_after_publish",
        &id2,
        "publish",
    )];
    release_barrier(profile2.path(), &["publish"], &mut children);
    let mut reopened = boot(profile2.path(), disk_settings(profile2.path()));
    let record = reopened.durable_proposal_record(&id2).unwrap();
    assert_eq!(record.state, DurableProposalState::Applied);
    assert_eq!(record.recovery_state, RecoveryState::Valid);
    assert_eq!(
        record.recovery_reason.as_deref(),
        Some("reconciled_after_crash")
    );
    assert!(record.receipt.is_some());
    assert_eq!(
        reopened.settings.agent.model_catalog.connections[0].base_url,
        "http://127.0.0.1:11434"
    );
    // The reconciled effect is never replayed.
    assert!(matches!(
        reopened.approve_agent_repair_proposal(&id2),
        Err(ProposalReviewError::Invalid(
            ProposalProblem::ProposalAlreadyApplied
        ))
    ));
}
