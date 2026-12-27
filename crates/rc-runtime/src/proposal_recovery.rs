//! Deterministic startup recovery classification for durable proposals (Milestone 2E.1).
//!
//! The classifier is pure: it reads the stored record, current settings, the persisted settings
//! file evidence and the existing bounded configuration history, and returns what the owner UI
//! and store should do. It never writes configuration and never automatically executes a
//! proposal. The model applies the returned decision transactionally through `ProposalStore`.

use crate::agent_provider_tools::{ProposalProblem, ProposalReviewEnvironment, review_proposal};
use crate::configuration;
use crate::durable_proposals::{
    DurableProposalRecord, DurableProposalState, DurableReceipt, DurableRevertReference,
    RecoveryState, VerificationStatus,
};
use rc_core::agent_tools::AgentToolPermissions;
use rc_core::config::Settings;
use rc_core::config_history::SettingsHistory;

/// Everything recovery may inspect. Constructed per record so the credential fingerprint is for
/// the record's exact connection. `settings_file` is the parsed file on disk (not merely the
/// in-memory copy); `None` when the file is missing or unreadable.
pub struct RecoveryContext<'a> {
    pub settings: &'a Settings,
    pub definition_dirs: &'a [std::path::PathBuf],
    pub plugin_root: &'a std::path::Path,
    pub permissions: &'a AgentToolPermissions,
    pub credential_generation: u64,
    pub credential_fingerprint: Option<&'a str>,
    pub now: i64,
    pub settings_file: Option<&'a Settings>,
    pub settings_file_digest: Option<&'a str>,
    pub settings_file_error: Option<&'a str>,
    pub history: &'a SettingsHistory,
    /// True when a newer durable proposal exists for the same connection and repair kind.
    pub newer_proposal_exists: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecoveryDecision {
    /// Keep the lifecycle state; update only recovery fields (or leave valid).
    UpdateRecovery {
        state: Option<DurableProposalState>,
        recovery: RecoveryState,
        reason: Option<String>,
        detail: Option<String>,
    },
    /// Applying intent found and the published configuration matches its expected after state:
    /// finalize the receipt without replaying anything.
    FinalizeApplied {
        receipt: DurableReceipt,
        recovery: RecoveryState,
        reason: Option<String>,
        detail: Option<String>,
    },
    /// Reverting intent found and the original configuration was restored: finalize revert.
    FinalizeReverted {
        receipt: DurableReceipt,
        recovery: RecoveryState,
        reason: Option<String>,
        detail: Option<String>,
    },
}

/// Map a live review refusal to a precise durable recovery classification.
pub fn recovery_for_problem(
    problem: ProposalProblem,
    newer_proposal_exists: bool,
) -> (RecoveryState, &'static str) {
    match problem {
        ProposalProblem::PermissionExpired => (RecoveryState::Expired, "permission_expired"),
        ProposalProblem::PermissionRevoked => (RecoveryState::Revoked, "permission_revoked"),
        ProposalProblem::PermissionOutOfScope => {
            (RecoveryState::Revoked, "permission_out_of_scope")
        }
        ProposalProblem::PermissionChanged => (RecoveryState::Revoked, "permission_changed"),
        ProposalProblem::CredentialUnavailable => {
            (RecoveryState::Unavailable, "credential_unavailable")
        }
        ProposalProblem::CredentialChanged => (RecoveryState::Stale, "credential_changed"),
        ProposalProblem::ConnectionMissing => (RecoveryState::Stale, "connection_missing"),
        ProposalProblem::ConnectionChanged => (RecoveryState::Stale, "connection_changed"),
        ProposalProblem::ModelMissing => (RecoveryState::Stale, "model_missing"),
        ProposalProblem::ModelChanged => (RecoveryState::Stale, "model_changed"),
        ProposalProblem::ConfigurationChanged => {
            if newer_proposal_exists {
                (RecoveryState::Superseded, "superseded_by_newer_proposal")
            } else {
                (RecoveryState::Stale, "configuration_changed")
            }
        }
        ProposalProblem::ProposalUnsupported => {
            (RecoveryState::Unsupported, "proposal_unsupported")
        }
        ProposalProblem::ProposalIntegrityInvalid => {
            (RecoveryState::IntegrityInvalid, "integrity_check_failed")
        }
        ProposalProblem::ProposalSuperseded => {
            (RecoveryState::Superseded, "superseded_by_newer_proposal")
        }
        ProposalProblem::ReconciliationRequired => {
            (RecoveryState::Uncertain, "reconciliation_required")
        }
        ProposalProblem::StorageUnavailable => (RecoveryState::Unavailable, "storage_unavailable"),
        ProposalProblem::AwaitingRevalidation => {
            (RecoveryState::Unavailable, "awaiting_revalidation")
        }
        ProposalProblem::RevertMaterialMissing => {
            (RecoveryState::Unavailable, "revert_material_missing")
        }
        ProposalProblem::ProposalUnknown
        | ProposalProblem::ProposalRejected
        | ProposalProblem::ProposalAlreadyApplied
        | ProposalProblem::ProposalReverted
        | ProposalProblem::ProposalChanged
        | ProposalProblem::ProposalNotReversible => {
            (RecoveryState::Stale, "proposal_no_longer_valid")
        }
    }
}

/// Classify a durable record during startup recovery.
pub fn classify_recovery(
    record: &DurableProposalRecord,
    context: &RecoveryContext<'_>,
) -> RecoveryDecision {
    match record.state {
        DurableProposalState::Pending => classify_pending(record, context),
        DurableProposalState::Applying => classify_applying(record, context),
        DurableProposalState::Reverting => classify_reverting(record, context),
        DurableProposalState::Uncertain => RecoveryDecision::UpdateRecovery {
            state: None,
            recovery: if record.recovery_state == RecoveryState::Valid {
                RecoveryState::Uncertain
            } else {
                record.recovery_state
            },
            reason: record
                .recovery_reason
                .clone()
                .or_else(|| Some("reconciliation_required".into())),
            detail: None,
        },
        DurableProposalState::Rejected
        | DurableProposalState::Applied
        | DurableProposalState::Reverted => RecoveryDecision::UpdateRecovery {
            state: None,
            recovery: record.recovery_state,
            reason: record.recovery_reason.clone(),
            detail: None,
        },
    }
}

fn classify_pending(
    record: &DurableProposalRecord,
    context: &RecoveryContext<'_>,
) -> RecoveryDecision {
    // Invalid or uncertain classifications are sticky: recovery never silently makes a
    // previously invalidated record actionable again merely because configuration changed back.
    if !record.recovery_state.is_valid() {
        return RecoveryDecision::UpdateRecovery {
            state: Some(record.state),
            recovery: record.recovery_state,
            reason: record.recovery_reason.clone(),
            detail: record.recovery_detail.clone(),
        };
    }
    let Ok(proposal) = record.parse_proposal() else {
        return RecoveryDecision::UpdateRecovery {
            state: Some(record.state),
            recovery: RecoveryState::IntegrityInvalid,
            reason: Some("proposal_invalid".into()),
            detail: None,
        };
    };
    if context.newer_proposal_exists {
        return RecoveryDecision::UpdateRecovery {
            state: Some(record.state),
            recovery: RecoveryState::Superseded,
            reason: Some("superseded_by_newer_proposal".into()),
            detail: None,
        };
    }
    let environment = ProposalReviewEnvironment {
        definition_dirs: context.definition_dirs,
        plugin_root: context.plugin_root,
        credential_generation: context.credential_generation,
        credential_fingerprint: context.credential_fingerprint,
        permissions: context.permissions,
        now: context.now,
    };
    match review_proposal(context.settings, &proposal, &environment) {
        Ok(()) => RecoveryDecision::UpdateRecovery {
            state: Some(record.state),
            recovery: RecoveryState::Valid,
            reason: None,
            detail: None,
        },
        Err(problem) => {
            let (recovery, reason) = recovery_for_problem(problem, context.newer_proposal_exists);
            RecoveryDecision::UpdateRecovery {
                state: Some(record.state),
                recovery,
                reason: Some(reason.to_string()),
                detail: Some(problem.code().to_string()),
            }
        }
    }
}

fn classify_applying(
    record: &DurableProposalRecord,
    context: &RecoveryContext<'_>,
) -> RecoveryDecision {
    let Some(intent) = &record.apply_intent else {
        return recover_abort_apply(
            DurableProposalState::Uncertain,
            RecoveryState::Uncertain,
            "missing_apply_intent",
        );
    };
    if intent.action_only {
        return recover_abort_apply(
            DurableProposalState::Uncertain,
            RecoveryState::Uncertain,
            "action_only_intent_interrupted",
        );
    }
    let Some(file_settings) = context.settings_file else {
        let reason = if context.settings_file_error.is_some() {
            "settings_file_unreadable"
        } else {
            "settings_file_missing"
        };
        return recover_abort_apply(
            DurableProposalState::Uncertain,
            RecoveryState::Uncertain,
            reason,
        );
    };
    let file_revision = configuration::revision(file_settings);
    let after_digest_matches = intent
        .expected_after_file_digest
        .as_deref()
        .is_none_or(|expected| context.settings_file_digest == Some(expected));
    if file_revision == intent.expected_after_revision && after_digest_matches {
        let history_entry = find_apply_history(record, intent, context.history);
        let revert = history_entry.map(|entry| DurableRevertReference {
            history_version: entry.version,
            history_digest: entry.digest.clone(),
            before_settings_revision: intent.expected_before_revision,
            after_settings_revision: intent.expected_after_revision,
            before_file_digest: intent.before_file_digest.clone(),
            after_file_digest: context.settings_file_digest.map(str::to_string),
        });
        let (recovery, reason) = if revert.is_some() {
            (RecoveryState::Valid, Some("reconciled_after_crash".into()))
        } else {
            (RecoveryState::Valid, Some("revert_material_missing".into()))
        };
        return RecoveryDecision::FinalizeApplied {
            receipt: DurableReceipt {
                action_only: false,
                applied_at: context.now,
                before_settings_revision: Some(intent.expected_before_revision),
                after_settings_revision: Some(intent.expected_after_revision),
                after_file_digest: context.settings_file_digest.map(str::to_string),
                revert,
                reverted: false,
                verification: VerificationStatus::Pending,
            },
            recovery,
            reason,
            detail: None,
        };
    }
    let before_digest_matches = intent
        .before_file_digest
        .as_deref()
        .is_none_or(|expected| context.settings_file_digest == Some(expected));
    if file_revision == intent.expected_before_revision && before_digest_matches {
        // The configuration never reached durable publication. Do not replay the approved
        // intent on restart; classify as uncertain so the owner explicitly starts fresh.
        return recover_abort_apply(
            DurableProposalState::Uncertain,
            RecoveryState::Uncertain,
            "interrupted_before_publish",
        );
    }
    recover_abort_apply(
        DurableProposalState::Uncertain,
        RecoveryState::Uncertain,
        "configuration_changed_during_apply",
    )
}

fn recover_abort_apply(
    state: DurableProposalState,
    recovery: RecoveryState,
    reason: &'static str,
) -> RecoveryDecision {
    RecoveryDecision::UpdateRecovery {
        state: Some(state),
        recovery,
        reason: Some(reason.to_string()),
        detail: None,
    }
}

fn classify_reverting(
    record: &DurableProposalRecord,
    context: &RecoveryContext<'_>,
) -> RecoveryDecision {
    let Some(receipt) = record.receipt.as_ref() else {
        return RecoveryDecision::UpdateRecovery {
            state: Some(DurableProposalState::Uncertain),
            recovery: RecoveryState::Uncertain,
            reason: Some("missing_receipt".into()),
            detail: None,
        };
    };
    let Some(revert) = receipt.revert.as_ref() else {
        return RecoveryDecision::UpdateRecovery {
            state: Some(DurableProposalState::Applied),
            recovery: RecoveryState::Uncertain,
            reason: Some("revert_material_missing".into()),
            detail: None,
        };
    };
    let Some(file_settings) = context.settings_file else {
        return RecoveryDecision::UpdateRecovery {
            state: Some(DurableProposalState::Applied),
            recovery: RecoveryState::Uncertain,
            reason: Some("settings_file_missing".into()),
            detail: None,
        };
    };
    let file_revision = configuration::revision(file_settings);
    let history_ok = context
        .history
        .entries()
        .into_iter()
        .find(|entry| entry.version == revert.history_version)
        .filter(|entry| entry.digest == revert.history_digest)
        .is_some_and(|entry| context.history.verify_entry(&entry));
    if history_ok
        && file_revision == revert.before_settings_revision
        && context.settings_file_digest == Some(revert.history_digest.as_str())
    {
        let mut updated = receipt.clone();
        updated.reverted = true;
        return RecoveryDecision::FinalizeReverted {
            receipt: updated,
            recovery: RecoveryState::Valid,
            reason: Some("reconciled_revert_after_crash".into()),
            detail: None,
        };
    }
    let after_digest_matches = revert
        .after_file_digest
        .as_deref()
        .is_none_or(|expected| context.settings_file_digest == Some(expected));
    if file_revision == revert.after_settings_revision && after_digest_matches {
        return RecoveryDecision::UpdateRecovery {
            state: Some(DurableProposalState::Applied),
            recovery: RecoveryState::Valid,
            reason: Some("revert_not_published".into()),
            detail: None,
        };
    }
    RecoveryDecision::UpdateRecovery {
        state: Some(DurableProposalState::Applied),
        recovery: RecoveryState::Uncertain,
        reason: Some("revert_interrupted_configuration_changed".into()),
        detail: None,
    }
}

fn find_apply_history(
    record: &DurableProposalRecord,
    intent: &crate::durable_proposals::ApplyIntent,
    history: &SettingsHistory,
) -> Option<rc_core::config_history::HistoryEntry> {
    let expected_origin = format!("agent-repair.apply:{}", record.id);
    history
        .entries()
        .into_iter()
        .filter(|entry| entry.origin == expected_origin)
        .filter(|entry| entry.source_digest == intent.before_file_digest)
        .max_by_key(|entry| entry.version)
        .filter(|entry| history.verify_entry(entry))
}

/// Classify an unreadable/tampered durable payload for safe reporting.
pub fn classify_unreadable_record(error_code: &str, detail: &str) -> (RecoveryState, &'static str) {
    if error_code == "invalid_record"
        && (detail.contains("unsupported proposal record schema")
            || detail.contains("repair kind is not supported")
            || detail.contains("configuration step is not supported")
            || detail.contains("proposal payload is not valid JSON"))
    {
        if detail.contains("unsupported proposal record schema") {
            (RecoveryState::Unsupported, "unsupported_proposal_schema")
        } else {
            (RecoveryState::Unsupported, "proposal_unsupported")
        }
    } else if error_code == "invalid_record" {
        (RecoveryState::IntegrityInvalid, "integrity_check_failed")
    } else {
        (RecoveryState::IntegrityInvalid, "proposal_unreadable")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_provider_tools::{
        AgentRepairProposal, ProposalBinding, connection_binding_fingerprint,
        grant_scope_fingerprint,
    };
    use crate::configuration::{ConfigPatch, ConfigValue};
    use crate::durable_proposals::{
        ApplyIntent, DurableProposalRecord, DurableProposalState, RecoveryState,
    };
    use crate::provider_diagnostics::{RepairKind, RepairProposal};
    use crate::provider_setup::GuideActionKind;
    use rc_core::agent_tools::{
        AgentToolGrant, AgentToolPermission, AgentToolPermissions, SETUP_ASSISTANT_AGENT_ID,
    };
    use rc_core::config::Settings;
    use rc_core::providers::{ProviderConnection, ProviderKind};

    const NOW: i64 = 1_700_000_000;

    fn settings_with_connection() -> Settings {
        let mut settings = Settings::default();
        settings
            .agent
            .model_catalog
            .connections
            .push(ProviderConnection {
                id: "ollama-broken".into(),
                kind: ProviderKind::Ollama,
                base_url: "http://127.0.0.1:9".into(),
                ..ProviderConnection::default()
            });
        settings
    }

    fn proposal(settings: &Settings, now: i64) -> AgentRepairProposal {
        let baseline = configuration::revision(settings);
        let connection_fingerprint =
            connection_binding_fingerprint(&settings.agent.model_catalog.connections[0], None);
        let mut grant = AgentToolGrant::new(
            "agent-tool-test",
            "test",
            &[AgentToolPermission::ProviderRepairPropose],
        );
        grant.connections = vec!["ollama-broken".into()];
        grant.allow_any_agent = false;
        grant.agents = vec![SETUP_ASSISTANT_AGENT_ID.into()];
        grant.expires = Some(now + 3600);
        AgentRepairProposal {
            proposal: RepairProposal {
                id: "repair:test~1".into(),
                kind: RepairKind::FixEndpoint,
                connection_id: "ollama-broken".into(),
                model_id: None,
                problem_key: "guide.repair.endpoint.problem".into(),
                evidence: vec![],
                assumptions: vec![],
                affected_settings: vec!["ai.connection.url".into()],
                expected_outcome_key: "guide.repair.endpoint.expected".into(),
                required_permission: crate::provider_diagnostics::RepairPermission::OwnerApproval,
                reversible: true,
                verify_step: "test_connection".into(),
                baseline_revision: baseline,
                config_patch: Some(ConfigPatch {
                    step_id: "ai.connection.url".into(),
                    target: Some("ollama-broken".into()),
                    value: ConfigValue::text("http://127.0.0.1:11434"),
                }),
                action: GuideActionKind::TestConnection,
            },
            binding: ProposalBinding {
                connection_id: "ollama-broken".into(),
                connection_fingerprint,
                model_id: None,
                model_fingerprint: None,
                credential_generation: 0,
                credential_fingerprint: Some("not_required".into()),
                permission: AgentToolPermission::ProviderRepairPropose,
                grant_id: "agent-tool-test".into(),
                grant_fingerprint: grant_scope_fingerprint(&grant),
                agent_id: SETUP_ASSISTANT_AGENT_ID.into(),
                serving_model_id: "local".into(),
                definition_digest: None,
                baseline_revision: baseline,
                created_at: now,
            },
        }
    }

    fn record_with_grant(proposal: &AgentRepairProposal, now: i64) -> DurableProposalRecord {
        DurableProposalRecord::from_proposal(proposal, now).unwrap()
    }

    fn permissions(proposal: &AgentRepairProposal, now: i64) -> AgentToolPermissions {
        let mut grant = AgentToolGrant::new(
            "agent-tool-test",
            "test",
            &[AgentToolPermission::ProviderRepairPropose],
        );
        grant.connections = vec!["ollama-broken".into()];
        grant.allow_any_agent = false;
        grant.agents = vec![SETUP_ASSISTANT_AGENT_ID.into()];
        grant.expires = Some(now + 3600);
        let _ = proposal;
        AgentToolPermissions::from_grants(vec![grant])
    }

    fn context<'a>(
        settings: &'a Settings,
        permissions: &'a AgentToolPermissions,
        history: &'a SettingsHistory,
        now: i64,
    ) -> RecoveryContext<'a> {
        RecoveryContext {
            settings,
            definition_dirs: &[],
            plugin_root: std::path::Path::new("."),
            permissions,
            credential_generation: 0,
            credential_fingerprint: Some("not_required"),
            now,
            settings_file: Some(settings),
            settings_file_digest: Some("digest"),
            settings_file_error: None,
            history,
            newer_proposal_exists: false,
        }
    }

    #[test]
    fn pending_record_revalidates_valid_or_stale() {
        let dir = tempfile::tempdir().unwrap();
        let history = SettingsHistory::in_profile(dir.path());
        let settings = settings_with_connection();
        let proposal = proposal(&settings, NOW);
        let record = record_with_grant(&proposal, NOW);
        let permissions = permissions(&proposal, NOW);
        let ctx = context(&settings, &permissions, &history, NOW);
        match classify_recovery(&record, &ctx) {
            RecoveryDecision::UpdateRecovery {
                recovery: RecoveryState::Valid,
                reason: None,
                ..
            } => {}
            other => panic!("expected valid, got {other:?}"),
        }
        let mut changed = settings.clone();
        changed
            .agent
            .model_catalog
            .connections
            .push(Default::default());
        let ctx = context(&changed, &permissions, &history, NOW);
        match classify_recovery(&record, &ctx) {
            RecoveryDecision::UpdateRecovery {
                recovery, reason, ..
            } => {
                assert!(matches!(
                    recovery,
                    RecoveryState::Stale | RecoveryState::Revoked
                ));
                assert!(reason.is_some());
            }
            other => panic!("expected stale/revoked, got {other:?}"),
        }
    }

    #[test]
    fn applying_record_reconciles_only_when_published_configuration_matches_intent() {
        let dir = tempfile::tempdir().unwrap();
        let history = SettingsHistory::in_profile(dir.path());
        let settings = settings_with_connection();
        let proposal = proposal(&settings, NOW);
        let mut record = record_with_grant(&proposal, NOW);
        record.state = DurableProposalState::Applying;
        record.apply_intent = Some(ApplyIntent {
            attempt_id: "a1".into(),
            expected_before_revision: record.baseline_revision,
            expected_after_revision: 42,
            before_file_digest: Some("before".into()),
            expected_after_file_digest: Some("after".into()),
            action_only: false,
        });
        let permissions = permissions(&proposal, NOW);
        let mut ctx = context(&settings, &permissions, &history, NOW);
        ctx.settings_file_digest = Some("after");
        ctx.settings_file = Some(&settings);
        // The fixture settings revision is not 42, so this is an uncertain interruption.
        match classify_recovery(&record, &ctx) {
            RecoveryDecision::UpdateRecovery { recovery, .. } => {
                assert_eq!(recovery, RecoveryState::Uncertain);
            }
            other => panic!("expected uncertain, got {other:?}"),
        }
        // Now match the expected after revision; no history entry exists, so it finalizes with
        // an honest revert-material-missing warning and never replays.
        let mut after = settings.clone();
        ctx.settings_file = Some(&after);
        let after_revision = configuration::revision(&after);
        record
            .apply_intent
            .as_mut()
            .unwrap()
            .expected_after_revision = after_revision;
        record
            .apply_intent
            .as_mut()
            .unwrap()
            .expected_after_file_digest = Some("after".into());
        match classify_recovery(&record, &ctx) {
            RecoveryDecision::FinalizeApplied {
                receipt,
                recovery,
                reason,
                ..
            } => {
                assert!(receipt.revert.is_none());
                assert_eq!(recovery, RecoveryState::Valid);
                assert_eq!(reason.as_deref(), Some("revert_material_missing"));
                assert!(!receipt.action_only);
            }
            other => panic!("expected finalized applied, got {other:?}"),
        }
        let _ = &mut after;
    }
}
