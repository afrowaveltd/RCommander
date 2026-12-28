//! Desktop application integration for durable repair proposals (Milestone 2E.1).
//!
//! The runtime store is the persistent source of truth. This module owns startup recovery,
//! credential-continuity evidence, the durable apply/revert protocol across SQLite and the
//! existing configuration-history boundary, and the bounded owner-facing projections.

use super::Model;
use rc_core::checksum::{Algorithm, hash_bytes};
use rc_core::config::Settings;
use rc_core::config_history::{SettingsHistory, file_digest};
use rc_core::providers::ProviderConnection;
use rc_runtime::agent_provider_tools::{
    AgentProposalState, AgentRepairProposal, ProposalDurability, ProposalProblem,
    ProposalReviewEnvironment, ProposalReviewError, StoredAgentProposal, apply_reviewed_proposal,
};
use rc_runtime::configuration::{ApplyReceipt, ApplyReceiptReference, ConfigError, revision};
use rc_runtime::durable_proposals::{
    ApplyIntent, DurableProposalRecord, DurableProposalState, DurableReceipt,
    DurableRevertReference, PROPOSAL_SCHEMA_VERSION, ProposalDecisionRecord, ProposalQuery,
    ProposalStore, RecoveryCursor, RecoveryPhase, RecoveryRunState, RecoveryState,
    SqliteProposalStore, VerificationStatus,
};
use rc_runtime::durable_tasks::TaskStore;
use rc_runtime::proposal_recovery::{
    RecoveryContext, RecoveryDecision, classify_recovery, classify_unreadable_record,
};
use rc_runtime::session_store::{
    MAX_PAGE_LIMIT, SESSION_DATABASE_FILE, StorageError, StorageFailure, StorageFault,
    profile_identity,
};
use rc_runtime::workplace_view::{
    WorkplaceProposalDetail, WorkplaceProposalFilter, WorkplaceProposalItem, WorkplaceProposalPage,
    WorkplaceProposalService,
};

use std::collections::BTreeMap;

/// Bounded startup recovery page size and per-call page budgets. Startup processes two pages
/// synchronously and the rest from the UI loop, so even thousands of records never block the
/// graphical interface or hold the whole database in memory.
pub const RECOVERY_PAGE_SIZE: usize = 25;
pub const RECOVERY_BOOT_PAGES: usize = 2;
pub const RECOVERY_POLL_PAGES: usize = 4;
const RECOVERED_NOTICE_ID_LIMIT: usize = 500;

/// Read-only recovery progress exposed to the UI, diagnostics and tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProposalRecoveryStatus {
    pub run_id: i64,
    pub state: RecoveryRunState,
    pub phase: RecoveryPhase,
    pub total_eligible: u64,
    pub processed: u64,
    pub superseded: u64,
    pub resumed_after_interruption: bool,
    pub last_error: Option<StorageFailure>,
}

impl ProposalRecoveryStatus {
    pub fn is_complete(&self) -> bool {
        self.state == RecoveryRunState::Completed
    }
}

enum RecoveryStep {
    /// One bounded page was processed; continue from this cursor.
    Page {
        cursor: Option<String>,
        processed: u64,
        superseded: u64,
    },
    /// The current phase has no more pages.
    PhaseComplete,
}

fn read_persisted_settings(path: &std::path::Path) -> (Option<Settings>, Option<String>) {
    match std::fs::read(path) {
        Ok(bytes) => match std::str::from_utf8(&bytes)
            .map_err(|error| error.to_string())
            .and_then(|text| Settings::from_toml(text).map_err(|error| error.to_string()))
        {
            Ok(settings) => (Some(settings), None),
            Err(error) => (None, Some(error)),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (None, None),
        Err(error) => (None, Some(error.to_string())),
    }
}

/// One bounded durable-proposal notice for the Setup Guide / Security surfaces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DurableProposalNotice {
    pub item: WorkplaceProposalItem,
    /// True when this record was loaded from disk during the current application startup.
    pub recovered_from_earlier_session: bool,
}

struct ModelProposalDurability {
    store: std::sync::Arc<SqliteProposalStore>,
}

impl ProposalDurability for ModelProposalDurability {
    fn persist_prepared(
        &self,
        proposal: &AgentRepairProposal,
        now: i64,
    ) -> Result<(), StorageError> {
        let record = DurableProposalRecord::from_proposal(proposal, now)?;
        self.store.insert_prepared(&record)
    }
}

/// Fail-closed sink installed when the profile session database cannot be opened. New repair
/// proposals are withheld instead of becoming non-durable actionable entries; manual Guide and
/// Settings recovery stay available.
struct UnavailableProposalDurability {
    code: String,
}

impl ProposalDurability for UnavailableProposalDurability {
    fn persist_prepared(
        &self,
        _proposal: &AgentRepairProposal,
        _now: i64,
    ) -> Result<(), StorageError> {
        Err(StorageError::Unavailable(self.code.clone()))
    }
}

impl Model {
    /// Open the profile-local session database and recover durable proposals. Failure is
    /// reported without deleting or recreating the database; all manual Guide/Settings recovery
    /// paths remain usable.
    pub(crate) fn initialize_durable_proposals(&mut self) {
        let path = self.config_file(SESSION_DATABASE_FILE);
        let profile_id = profile_identity(&self.config_dir());
        match SqliteProposalStore::open_for_profile(&path, &profile_id) {
            Ok(store) => {
                let store = std::sync::Arc::new(store);
                // The task store shares this open session database. Startup reconciliation only
                // classifies interrupted work; it never replays or executes anything.
                let task_store = store.task_store();
                match task_store.reconcile_startup(now_unix()) {
                    Ok(report) => {
                        if report.tasks_interrupted > 0
                            || report.tasks_marked_interrupted_for_waits > 0
                            || report.waits_observation_unavailable > 0
                        {
                            self.audit().record(
                                "workplace",
                                "tasks:reconcile",
                                "session-database",
                                "profile",
                                rc_core::audit::Verdict::Approved,
                                &format!(
                                    "tasks_interrupted={}; attempts_interrupted={}; \
                                     waits_unavailable={}; waits_interrupted_task={}",
                                    report.tasks_interrupted,
                                    report.attempts_interrupted,
                                    report.waits_observation_unavailable,
                                    report.tasks_marked_interrupted_for_waits
                                ),
                            );
                        }
                        self.durable_task_reconcile_report = Some(report);
                    }
                    Err(error) => {
                        self.durable_recovery_errors.insert(
                            "task-reconcile".into(),
                            StorageFailure {
                                code: error.code().to_string(),
                            },
                        );
                    }
                }
                let wait_service =
                    rc_runtime::task_wait_service::TaskWaitService::with_system_clock(
                        task_store.clone(),
                    );
                self.task_wait_next_due_at = wait_service.store().next_wait_due_at().ok().flatten();
                self.task_wait_worker = Some(
                    crate::model::task_wait_worker::TaskWaitWorker::spawn(wait_service.clone()),
                );
                self.task_wait_service = Some(wait_service);
                self.durable_task_store = Some(task_store);
                self.task_evidence_root = Some(self.config_file("task-evidence"));
                self.durable_proposal_store = Some(store.clone());
                self.agent_proposal_registry
                    .set_durability(Some(std::sync::Arc::new(ModelProposalDurability {
                        store: store.clone(),
                    })));
                self.start_durable_proposal_recovery();
            }
            Err(error) => {
                let failure = error.failure();
                self.agent_proposal_registry
                    .set_durability(Some(std::sync::Arc::new(UnavailableProposalDurability {
                        code: failure.code.clone(),
                    })));
                self.audit().record(
                    "durable-proposals",
                    "storage:open",
                    "session-database",
                    "profile",
                    rc_core::audit::Verdict::Denied,
                    &format!("status=failed; reason={}", failure.code),
                );
                self.workplace.storage_failure = Some(failure.clone());
                self.durable_storage_failure = Some(failure);
            }
        }
    }

    /// Restart-safe, non-secret credential evidence for one connection.
    ///
    /// * No credential required: a stable constant distinguishes "no credential" from any
    ///   credential-bearing connection.
    /// * Encrypted wallet file present and unlocked: SHA-256 of the encrypted wallet bytes and
    ///   the credential slot. This remains stable across restarts only while both are unchanged.
    /// * Wallet file present but locked/unreadable: `None` - continuity cannot be proven.
    /// * In-memory/no-file credential store: a per-process boot nonce is included, so a restart
    ///   never mistakes a reset generation counter for unchanged credentials.
    pub(crate) fn proposal_credential_fingerprint(
        &self,
        connection: &ProviderConnection,
    ) -> Option<String> {
        if !connection.needs_credential() {
            return Some("not_required".to_string());
        }
        let availability = self.credential_availability(connection);
        let slot = connection
            .provider_secret_id()
            .unwrap_or_else(|_| format!("{}:{}", connection.kind.label(), connection.id));
        let basis = match availability {
            rc_runtime::provider_inspection::CredentialAvailability::Configured => {
                if self.secrets_exist() {
                    let digest = file_digest(&self.secrets_file())?;
                    format!("configured|{slot}|{digest}")
                } else {
                    format!("configured|{slot}|memory|{}", self.durable_boot_nonce)
                }
            }
            rc_runtime::provider_inspection::CredentialAvailability::Missing => {
                format!("missing|{slot}")
            }
            rc_runtime::provider_inspection::CredentialAvailability::NotRequired => {
                "not_required".to_string()
            }
            rc_runtime::provider_inspection::CredentialAvailability::Locked
            | rc_runtime::provider_inspection::CredentialAvailability::Unavailable => return None,
        };
        Some(hash_bytes(basis.as_bytes(), Algorithm::Sha256))
    }

    pub(crate) fn proposal_credential_fingerprint_for(
        &self,
        connection_id: &str,
    ) -> Option<String> {
        self.settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| connection.id == connection_id)
            .and_then(|connection| self.proposal_credential_fingerprint(connection))
    }

    /// Test seam: inject one deterministic storage failure into the next durable write.
    #[doc(hidden)]
    pub fn inject_durable_storage_fault_for_test(&self, fault: StorageFault) {
        if let Some(store) = &self.durable_proposal_store {
            store.inject_fault_once(fault);
        }
    }

    /// Test seam: interrupt the durable apply/revert protocol at a named boundary.
    #[doc(hidden)]
    pub fn set_durable_apply_test_interrupt(&mut self, stage: Option<&str>) {
        self.durable_apply_test_interrupt = stage.map(str::to_string);
    }

    pub fn durable_storage_failure(&self) -> Option<&StorageFailure> {
        self.durable_storage_failure.as_ref()
    }

    /// Bounded Workplace read model over the authoritative store.
    pub fn workplace_proposals(
        &self,
        filter: &WorkplaceProposalFilter,
    ) -> Result<WorkplaceProposalPage, StorageFailure> {
        let Some(store) = &self.durable_proposal_store else {
            return Err(self
                .durable_storage_failure
                .clone()
                .unwrap_or(StorageFailure {
                    code: "storage_unavailable".into(),
                }));
        };
        let service = WorkplaceProposalService::new(store.as_ref(), now_unix());
        service.query(filter).map_err(|error| error.failure())
    }

    pub fn workplace_proposal_detail(
        &self,
        id: &str,
    ) -> Result<Option<WorkplaceProposalDetail>, StorageFailure> {
        let Some(store) = &self.durable_proposal_store else {
            return Err(self
                .durable_storage_failure
                .clone()
                .unwrap_or(StorageFailure {
                    code: "storage_unavailable".into(),
                }));
        };
        WorkplaceProposalService::new(store.as_ref(), now_unix())
            .detail(id)
            .map_err(|error| error.failure())
    }

    /// Bounded owner-facing notices, including recovered records whose payload is no longer
    /// readable (those appear as integrity-invalid rows without executing anything).
    pub fn durable_proposal_notices(&self) -> Vec<DurableProposalNotice> {
        let Some(store) = &self.durable_proposal_store else {
            return Vec::new();
        };
        let page = store.query(&ProposalQuery {
            limit: MAX_PAGE_LIMIT,
            ..Default::default()
        });
        let Ok(page) = page else {
            return Vec::new();
        };
        page.summaries
            .iter()
            .map(|summary| DurableProposalNotice {
                item: WorkplaceProposalItem::from_summary(summary),
                recovered_from_earlier_session: self.durable_recovered_ids.contains(&summary.id),
            })
            .collect()
    }

    pub fn durable_proposal_record(&self, id: &str) -> Option<DurableProposalRecord> {
        self.durable_proposal_store
            .as_ref()
            .and_then(|store| store.load(id).ok().flatten())
    }

    /// Map only the recovery classification to the owner-facing problem vocabulary.
    pub(crate) fn durable_recovery_problem(
        &self,
        record: &DurableProposalRecord,
    ) -> Option<ProposalProblem> {
        match record.recovery_state {
            RecoveryState::Valid => None,
            RecoveryState::Expired => Some(ProposalProblem::PermissionExpired),
            RecoveryState::Revoked => match record.recovery_reason.as_deref() {
                Some("permission_out_of_scope") => Some(ProposalProblem::PermissionOutOfScope),
                Some("permission_changed") => Some(ProposalProblem::PermissionChanged),
                _ => Some(ProposalProblem::PermissionRevoked),
            },
            RecoveryState::Superseded => Some(ProposalProblem::ProposalSuperseded),
            RecoveryState::Unsupported => Some(ProposalProblem::ProposalUnsupported),
            RecoveryState::IntegrityInvalid => Some(ProposalProblem::ProposalIntegrityInvalid),
            RecoveryState::Unavailable => match record.recovery_reason.as_deref() {
                Some("credential_unavailable") => Some(ProposalProblem::CredentialUnavailable),
                Some("revert_material_missing") => Some(ProposalProblem::RevertMaterialMissing),
                _ => Some(ProposalProblem::StorageUnavailable),
            },
            RecoveryState::Uncertain => Some(ProposalProblem::ReconciliationRequired),
            RecoveryState::Stale => match record.recovery_reason.as_deref() {
                Some("credential_changed") => Some(ProposalProblem::CredentialChanged),
                Some("connection_missing") => Some(ProposalProblem::ConnectionMissing),
                Some("connection_changed") => Some(ProposalProblem::ConnectionChanged),
                Some("model_missing") => Some(ProposalProblem::ModelMissing),
                Some("model_changed") => Some(ProposalProblem::ModelChanged),
                _ => Some(ProposalProblem::ConfigurationChanged),
            },
        }
    }

    /// Map a durable record's state/recovery classification to the existing owner-facing problem
    /// vocabulary for review/apply actions. `None` means pending/valid and live review may proceed.
    pub(crate) fn durable_record_problem(
        &self,
        record: &DurableProposalRecord,
    ) -> Option<ProposalProblem> {
        if record.schema_version != PROPOSAL_SCHEMA_VERSION {
            return Some(ProposalProblem::ProposalUnsupported);
        }
        // A record that is still awaiting startup revalidation must never become actionable
        // early: while a recovery run is active every eligible record keeps this refusal until
        // the complete run (all pages, all phases) has finished.
        if self.durable_proposal_recovery_in_progress()
            && (matches!(
                record.state,
                DurableProposalState::Applying | DurableProposalState::Reverting
            ) || record.recovery_state == RecoveryState::Uncertain
                || record.recovery_state == RecoveryState::IntegrityInvalid
                || record.state == DurableProposalState::Pending)
        {
            return Some(ProposalProblem::AwaitingRevalidation);
        }
        match record.state {
            DurableProposalState::Rejected => return Some(ProposalProblem::ProposalRejected),
            DurableProposalState::Applied => return Some(ProposalProblem::ProposalAlreadyApplied),
            DurableProposalState::Reverted => return Some(ProposalProblem::ProposalReverted),
            DurableProposalState::Applying
            | DurableProposalState::Reverting
            | DurableProposalState::Uncertain => {
                return Some(ProposalProblem::ReconciliationRequired);
            }
            DurableProposalState::Pending => {}
        }
        self.durable_recovery_problem(record)
    }

    /// Read-only progress of the current/last startup proposal recovery run.
    pub fn durable_proposal_recovery_status(&self) -> Option<&ProposalRecoveryStatus> {
        self.durable_recovery_status.as_ref()
    }

    /// True while the bounded startup recovery run still has pages to process.
    pub fn durable_proposal_recovery_in_progress(&self) -> bool {
        self.durable_recovery_status
            .as_ref()
            .is_some_and(|status| status.state == RecoveryRunState::InProgress)
    }

    /// Begin a complete paginated recovery run. The first bounded page budget runs here; the
    /// remaining pages continue from [`Model::poll_durable_proposal_recovery`] so a large
    /// database never blocks startup or the graphical interface.
    pub(crate) fn start_durable_proposal_recovery(&mut self) {
        let Some(store) = self.durable_proposal_store.clone() else {
            return;
        };
        let now = now_unix();
        let mut resumed_after_interruption = false;
        match store.latest_recovery_run() {
            Ok(Some(run)) if run.state == RecoveryRunState::InProgress => {
                // The previous process exited before finishing its run. Keep the record as
                // interrupted and start a fresh complete run from the beginning so no eligible
                // record is skipped.
                let _ = store.interrupt_recovery_run(run.id, now, Some("application_restarted"));
                resumed_after_interruption = true;
            }
            Ok(_) => {}
            Err(error) => {
                self.durable_recovery_errors
                    .insert("recovery-run".into(), error.failure());
            }
        }
        let run = match store.begin_recovery_run(now, resumed_after_interruption) {
            Ok(run) => run,
            Err(error) => {
                self.durable_storage_failure = Some(error.failure());
                return;
            }
        };
        self.durable_recovery_status = Some(ProposalRecoveryStatus {
            run_id: run.id,
            state: RecoveryRunState::InProgress,
            phase: RecoveryPhase::Revalidate,
            total_eligible: run.total_eligible,
            processed: 0,
            superseded: 0,
            resumed_after_interruption: run.resumed_after_interruption,
            last_error: None,
        });
        self.durable_recovery_cursor = None;
        let _ = self.run_recovery_pages(store.as_ref(), RECOVERY_BOOT_PAGES);
    }

    /// Continue the bounded startup recovery run. Returns true when a page was processed (or the
    /// run finished); the UI schedules another repaint while this returns true. Calling it when
    /// no run is active or a page failed returns false.
    pub fn poll_durable_proposal_recovery(&mut self) -> bool {
        let Some(store) = self.durable_proposal_store.clone() else {
            return false;
        };
        if !self.durable_proposal_recovery_in_progress() {
            return false;
        }
        self.run_recovery_pages(store.as_ref(), RECOVERY_POLL_PAGES)
    }

    fn run_recovery_pages(&mut self, store: &SqliteProposalStore, max_pages: usize) -> bool {
        let mut did_work = false;
        let mut pages_left = max_pages;
        // Empty-phase transitions do not consume the page budget, so small databases finish
        // within one startup call while large ones still stop after a bounded number of pages.
        for _ in 0..(max_pages.saturating_mul(4).saturating_add(8)) {
            let Some(status) = self.durable_recovery_status.clone() else {
                return did_work;
            };
            if status.state != RecoveryRunState::InProgress {
                return did_work;
            }
            let mut consumed_page = false;
            let now = now_unix();
            let step = match status.phase {
                RecoveryPhase::Revalidate => self.recovery_step_revalidate(store, &status, now),
                RecoveryPhase::Supersede => self.recovery_step_supersede(store, &status, now),
                RecoveryPhase::VerifyRevert => {
                    self.recovery_step_verify_revert(store, &status, now)
                }
            };
            let step = match step {
                Ok(step) => step,
                Err(error) => {
                    let failure = error.failure();
                    let _ = store.interrupt_recovery_run(
                        status.run_id,
                        now,
                        Some("recovery_step_failed"),
                    );
                    if let Some(current) = self.durable_recovery_status.as_mut() {
                        current.state = RecoveryRunState::Interrupted;
                        current.last_error = Some(failure.clone());
                    }
                    self.durable_recovery_errors
                        .insert(format!("recovery:{}", status.run_id), failure);
                    return did_work;
                }
            };
            did_work = true;
            match step {
                RecoveryStep::Page {
                    cursor,
                    processed,
                    superseded,
                } => {
                    consumed_page = true;
                    if let Some(current) = self.durable_recovery_status.as_mut() {
                        current.processed = processed;
                        current.superseded = superseded;
                    }
                    self.durable_recovery_cursor = cursor.clone();
                    if let Err(error) = store.update_recovery_run(
                        status.run_id,
                        status.phase,
                        cursor.as_deref(),
                        processed,
                        superseded,
                        now,
                    ) {
                        if let Some(current) = self.durable_recovery_status.as_mut() {
                            current.state = RecoveryRunState::Interrupted;
                            current.last_error = Some(error.failure());
                        }
                        self.durable_recovery_errors
                            .insert(format!("recovery:{}", status.run_id), error.failure());
                        return did_work;
                    }
                }
                RecoveryStep::PhaseComplete => {
                    self.durable_recovery_cursor = None;
                    let next = match status.phase {
                        RecoveryPhase::Revalidate => Some(RecoveryPhase::Supersede),
                        RecoveryPhase::Supersede => Some(RecoveryPhase::VerifyRevert),
                        RecoveryPhase::VerifyRevert => None,
                    };
                    match next {
                        Some(phase) => {
                            if let Some(current) = self.durable_recovery_status.as_mut() {
                                current.phase = phase;
                            }
                            let _ = store.update_recovery_run(
                                status.run_id,
                                phase,
                                None,
                                status.processed,
                                status.superseded,
                                now,
                            );
                        }
                        None => {
                            let _ = store.finish_recovery_run(status.run_id, now);
                            if let Some(current) = self.durable_recovery_status.as_mut() {
                                current.state = RecoveryRunState::Completed;
                            }
                            self.finish_durable_proposal_recovery(store, now);
                        }
                    }
                }
            }
            if consumed_page {
                pages_left = pages_left.saturating_sub(1);
                if pages_left == 0 {
                    return did_work;
                }
            }
        }
        did_work
    }

    /// Phase 1: classify every eligible record against current reality, ignoring supersession so
    /// a newer proposal that fails revalidation can never suppress an older valid one.
    fn recovery_step_revalidate(
        &mut self,
        store: &SqliteProposalStore,
        status: &ProposalRecoveryStatus,
        now: i64,
    ) -> Result<RecoveryStep, StorageError> {
        let cursor = self
            .durable_recovery_cursor
            .as_deref()
            .and_then(RecoveryCursor::parse);
        let page = store.load_recovery_page(cursor.as_ref(), RECOVERY_PAGE_SIZE)?;
        let history = SettingsHistory::in_profile(&self.config_dir());
        let settings_path = self.config_file("settings.toml");
        let persisted_digest = file_digest(&settings_path);
        let (persisted_settings, persisted_error) = read_persisted_settings(&settings_path);
        let definition_dirs = self.provider_definition_dirs();
        let plugin_root = self.plugin_dir();
        let mut errors: Vec<(String, StorageFailure)> = Vec::new();
        let mut recovered: Vec<String> = Vec::new();
        for candidate in &page.candidates {
            match &candidate.record {
                Ok(record) => {
                    let credential_generation =
                        self.proposal_review_generation(&record.connection_id);
                    let credential_fingerprint =
                        self.proposal_credential_fingerprint_for(&record.connection_id);
                    let context = RecoveryContext {
                        settings: &self.settings,
                        definition_dirs: &definition_dirs,
                        plugin_root: &plugin_root,
                        permissions: &self.agent_tool_permissions,
                        credential_generation,
                        credential_fingerprint: credential_fingerprint.as_deref(),
                        now,
                        settings_file: persisted_settings.as_ref(),
                        settings_file_digest: persisted_digest.as_deref(),
                        settings_file_error: persisted_error.as_deref(),
                        history: &history,
                        // Supersession is decided in phase 2 over the survivors, never here.
                        newer_proposal_exists: false,
                    };
                    let decision = classify_recovery(record, &context);
                    if let Err(error) = apply_recovery_decision(store, record, decision, now) {
                        errors.push((record.id.clone(), error.failure()));
                    }
                    self.audit().record(
                        "durable-proposals",
                        "recovery:classify",
                        &record.connection_id,
                        "profile",
                        rc_core::audit::Verdict::Approved,
                        &format!(
                            "proposal={}; state={}; action=classified",
                            sanitize_field(&record.id),
                            record.state.code()
                        ),
                    );
                    recovered.push(record.id.clone());
                    self.hydrate_registry_from_record(record);
                }
                Err(error) => {
                    let (_, reason) = classify_unreadable_record(error.code(), &error.detail());
                    let _ = store.mark_integrity_invalid(&candidate.summary.id, reason, now);
                    self.audit().record(
                        "durable-proposals",
                        "recovery:unreadable",
                        &candidate.summary.connection_id,
                        "profile",
                        rc_core::audit::Verdict::Denied,
                        &format!(
                            "proposal={}; recovery=integrity_invalid; reason={}",
                            sanitize_field(&candidate.summary.id),
                            reason
                        ),
                    );
                    recovered.push(candidate.summary.id.clone());
                }
            }
        }
        for id in recovered {
            self.remember_recovered(&id);
        }
        for (id, failure) in errors {
            self.durable_recovery_errors.insert(id, failure);
        }
        let processed = status.processed + page.candidates.len() as u64;
        if !page.has_more {
            return Ok(RecoveryStep::PhaseComplete);
        }
        Ok(RecoveryStep::Page {
            cursor: page.next_cursor,
            processed,
            superseded: status.superseded,
        })
    }

    /// Phase 2: among the pending/valid survivors, walk newest-first and mark older duplicates in
    /// exactly the same supersession scope as superseded. A record whose newer sibling failed
    /// phase 1 is no longer pending/valid, so it cannot suppress the older valid proposal.
    fn recovery_step_supersede(
        &mut self,
        store: &SqliteProposalStore,
        status: &ProposalRecoveryStatus,
        now: i64,
    ) -> Result<RecoveryStep, StorageError> {
        let page = store
            .load_supersession_page(self.durable_recovery_cursor.as_deref(), RECOVERY_PAGE_SIZE)?;
        let mut superseded = status.superseded;
        for (id, created_at) in &page.entries {
            let Some(record) = store.load(id)? else {
                continue;
            };
            if record.state != DurableProposalState::Pending
                || record.recovery_state != RecoveryState::Valid
            {
                continue;
            }
            let scope = record.supersession_scope();
            if let Some(newer) = store.find_newer_pending_in_scope(&scope, *created_at, id)? {
                let updated = store.update_recovery(
                    id,
                    record.record_revision,
                    RecoveryState::Superseded,
                    Some("superseded_by_newer_proposal"),
                    Some(&format!("newer={}", sanitize_field(&newer))),
                    Some(DurableProposalState::Pending),
                    now,
                )?;
                superseded += 1;
                self.audit().record(
                    "durable-proposals",
                    "recovery:superseded",
                    &record.connection_id,
                    "profile",
                    rc_core::audit::Verdict::Approved,
                    &format!(
                        "proposal={}; newer={}; action=superseded",
                        sanitize_field(&record.id),
                        sanitize_field(&newer)
                    ),
                );
                self.hydrate_registry_from_record(&updated);
            }
        }
        if !page.has_more {
            return Ok(RecoveryStep::PhaseComplete);
        }
        Ok(RecoveryStep::Page {
            cursor: page.next_cursor,
            processed: status.processed,
            superseded,
        })
    }

    /// Phase 3: applied records with durable revert references must still have usable history
    /// material; otherwise disable revert honestly before the owner tries it. Bounded pages, not
    /// only the first 200 applied records.
    fn recovery_step_verify_revert(
        &mut self,
        store: &SqliteProposalStore,
        status: &ProposalRecoveryStatus,
        now: i64,
    ) -> Result<RecoveryStep, StorageError> {
        let history = SettingsHistory::in_profile(&self.config_dir());
        let page = store.query(&ProposalQuery {
            state: Some(DurableProposalState::Applied),
            recovery: Some(RecoveryState::Valid),
            cursor: self.durable_recovery_cursor.clone(),
            limit: RECOVERY_PAGE_SIZE,
            ..Default::default()
        })?;
        let mut recovered: Vec<String> = Vec::new();
        for summary in &page.summaries {
            if summary.state != DurableProposalState::Applied
                || summary.recovery_state != RecoveryState::Valid
                || !summary.receipt_present
            {
                continue;
            }
            let Some(mut record) = store.load(&summary.id)? else {
                continue;
            };
            let Some(revert) = record
                .receipt
                .as_ref()
                .and_then(|receipt| receipt.revert.as_ref())
            else {
                continue;
            };
            let available = history.entries().into_iter().any(|entry| {
                entry.version == revert.history_version
                    && entry.digest == revert.history_digest
                    && history.verify_entry(&entry)
            });
            if available {
                continue;
            }
            let _ = store.update_recovery(
                &record.id,
                record.record_revision,
                RecoveryState::Unavailable,
                Some("revert_material_missing"),
                None,
                Some(DurableProposalState::Applied),
                now,
            );
            if let Ok(Some(updated)) = store.load(&record.id) {
                record = updated;
                recovered.push(record.id.clone());
                self.hydrate_registry_from_record(&record);
            }
        }
        for id in recovered {
            self.remember_recovered(&id);
        }
        if !page.has_more {
            return Ok(RecoveryStep::PhaseComplete);
        }
        Ok(RecoveryStep::Page {
            cursor: page.next_cursor,
            processed: status.processed,
            superseded: status.superseded,
        })
    }

    /// Bounded cache hydration and terminal retention once every page has been examined.
    fn finish_durable_proposal_recovery(&mut self, store: &SqliteProposalStore, now: i64) {
        if let Ok(page) = store.query(&ProposalQuery {
            limit: MAX_PAGE_LIMIT,
            ..Default::default()
        }) {
            for summary in page.summaries {
                self.remember_recovered(&summary.id);
                if !summary.integrity_ok {
                    continue;
                }
                if let Ok(Some(record)) = store.load(&summary.id) {
                    self.hydrate_registry_from_record(&record);
                }
            }
        }
        // Retire only old terminal records; pending, uncertain, applying, reverting and applied
        // records (which may still be revertible) are protected by the retention policy.
        let _ = store.prune_terminal(
            &rc_runtime::durable_proposals::RetentionPolicy::default(),
            now,
        );
    }

    fn remember_recovered(&mut self, id: &str) {
        if self.durable_recovered_ids.len() >= RECOVERED_NOTICE_ID_LIMIT
            && !self.durable_recovered_ids.contains(id)
            && let Some(oldest) = self.durable_recovered_ids.iter().next().cloned()
        {
            self.durable_recovered_ids.remove(&oldest);
        }
        self.durable_recovered_ids.insert(id.to_string());
    }

    fn hydrate_registry_from_record(&self, record: &DurableProposalRecord) -> bool {
        let Some((proposal, state)) = stored_proposal_from_record(record) else {
            return false;
        };
        self.agent_proposal_registry
            .restore(proposal, state, record.updated_at)
    }

    /// Reconstruct the cached owner view from a durable record. Terminal states never become
    /// pending; applying/uncertain/reverting rows surface as pending only so the owner can see
    /// them, while `durable_record_problem` blocks every action with a reconciliation notice.
    pub(crate) fn stored_proposal_for_id(&self, id: &str) -> Option<StoredAgentProposal> {
        if let Some(stored) = self.agent_proposal_registry.get(id) {
            // Prefer durable state when available so cache and source of truth cannot drift.
            if let Some(record) = self.durable_proposal_record(id)
                && let Some((proposal, state)) = stored_proposal_from_record(&record)
            {
                return Some(StoredAgentProposal {
                    proposal,
                    state,
                    updated_at: record.updated_at,
                });
            }
            return Some(stored);
        }
        let record = self.durable_proposal_record(id)?;
        let (proposal, state) = stored_proposal_from_record(&record)?;
        self.agent_proposal_registry
            .restore(proposal.clone(), state.clone(), record.updated_at);
        Some(StoredAgentProposal {
            proposal,
            state,
            updated_at: record.updated_at,
        })
    }

    pub(crate) fn merged_agent_proposals(&self) -> Vec<StoredAgentProposal> {
        let mut by_id: BTreeMap<String, StoredAgentProposal> = BTreeMap::new();
        if let Some(store) = &self.durable_proposal_store
            && let Ok(page) = store.query(&ProposalQuery {
                limit: MAX_PAGE_LIMIT,
                ..Default::default()
            })
        {
            for summary in page.summaries {
                if !summary.integrity_ok {
                    continue;
                }
                if let Ok(Some(record)) = store.load(&summary.id)
                    && let Some((proposal, state)) = stored_proposal_from_record(&record)
                {
                    by_id.insert(
                        record.id.clone(),
                        StoredAgentProposal {
                            proposal,
                            state,
                            updated_at: record.updated_at,
                        },
                    );
                }
            }
        }
        for stored in self.agent_proposal_registry.snapshot() {
            by_id
                .entry(stored.proposal.proposal.id.clone())
                .or_insert(stored);
        }
        let mut proposals: Vec<StoredAgentProposal> = by_id.into_values().collect();
        proposals.sort_by(|left, right| {
            left.proposal
                .binding
                .created_at
                .cmp(&right.proposal.binding.created_at)
                .then_with(|| left.proposal.proposal.id.cmp(&right.proposal.proposal.id))
        });
        proposals
    }

    /// Durable owner-approved apply. Handles action-only proposals transactionally and routes
    /// configuration patches through the cross-boundary intent/publication/receipt protocol.
    pub(crate) fn apply_durable_proposal(
        &mut self,
        proposal: &AgentRepairProposal,
    ) -> Result<Option<ApplyReceipt>, ProposalReviewError> {
        let Some(store) = self.durable_proposal_store.clone() else {
            return Ok(None);
        };
        let record = store
            .load(&proposal.proposal.id)
            .map_err(storage_review_error)?;
        let Some(record) = record else {
            return Err(ProposalReviewError::Invalid(
                ProposalProblem::ProposalUnknown,
            ));
        };
        if let Some(problem) = self.durable_record_problem(&record) {
            return Err(ProposalReviewError::Invalid(problem));
        }
        if let Err(problem) = self.review_agent_repair_proposal(proposal) {
            return Err(ProposalReviewError::Invalid(problem));
        }
        let now = now_unix();
        if proposal.proposal.config_patch.is_none() {
            let decision = ProposalDecisionRecord::new(
                now,
                "approved",
                &format!("owner={}; action_only", self.owner_label()),
            );
            store
                .finish_action_apply(&record.id, record.record_revision, now, &decision)
                .map_err(storage_review_error)?;
            self.agent_proposal_registry
                .mark_applied(&record.id, None, now);
            self.audit_agent_proposal_decision(
                "agent-repair:apply",
                proposal,
                rc_core::audit::Verdict::Approved,
                "action_only_reviewed",
            );
            return Ok(None);
        }
        self.apply_durable_configuration_proposal(store.as_ref(), record, proposal)
    }

    /// Apply one reviewed proposal durably. Returns `Some(receipt)` for configuration patches.
    /// The action-only case is handled by returning an internal marker translated by callers.
    fn apply_durable_configuration_proposal(
        &mut self,
        store: &SqliteProposalStore,
        record: DurableProposalRecord,
        proposal: &AgentRepairProposal,
    ) -> Result<Option<ApplyReceipt>, ProposalReviewError> {
        let now = now_unix();
        let before_file_digest = self.ensure_settings_persisted_for_repair(&record.id)?;
        let definition_dirs = self.provider_definition_dirs();
        let plugin_root = self.plugin_dir();
        let credential_generation = self.proposal_review_generation(&record.connection_id);
        let credential_fingerprint =
            self.proposal_credential_fingerprint_for(&record.connection_id);
        let environment = ProposalReviewEnvironment {
            definition_dirs: &definition_dirs,
            plugin_root: &plugin_root,
            credential_generation,
            credential_fingerprint: credential_fingerprint.as_deref(),
            permissions: &self.agent_tool_permissions,
            now,
        };
        let baseline_revision = revision(&self.settings);
        let mut draft = self.settings.clone();
        let mut receipt = match apply_reviewed_proposal(&mut draft, proposal, &environment) {
            Ok(Some(receipt)) => receipt,
            Ok(None) => {
                return Err(ProposalReviewError::Invalid(
                    ProposalProblem::ProposalChanged,
                ));
            }
            Err(ProposalReviewError::Invalid(problem)) => {
                return Err(ProposalReviewError::Invalid(problem));
            }
            Err(ProposalReviewError::Config(error)) => {
                return Err(ProposalReviewError::Config(error));
            }
            Err(ProposalReviewError::Storage(failure)) => {
                return Err(ProposalReviewError::Storage(failure));
            }
        };
        let expected_after_revision = revision(&draft);
        let expected_after_digest = draft
            .to_toml()
            .map(|text| hash_bytes(text.as_bytes(), Algorithm::Sha256))
            .map_err(|error| {
                ProposalReviewError::Config(ConfigError::Conflict(error.to_string()))
            })?;
        let intent = ApplyIntent {
            attempt_id: format!("apply:{}:{}", record.id, now),
            expected_before_revision: baseline_revision,
            expected_after_revision,
            before_file_digest: Some(before_file_digest.clone()),
            expected_after_file_digest: Some(expected_after_digest.clone()),
            action_only: false,
        };
        let owner = self.owner_label();
        let decision_approve = ProposalDecisionRecord::new(
            now,
            "approved",
            &format!("owner={owner}; attempt={}", intent.attempt_id),
        );
        let applied = match store.claim_apply(
            &record.id,
            record.record_revision,
            &intent,
            Some(&owner),
            "rcommander",
            now,
            &decision_approve,
        ) {
            Ok(record) => record,
            Err(StorageError::Conflict { .. }) => {
                return Err(ProposalReviewError::Invalid(
                    ProposalProblem::ProposalAlreadyApplied,
                ));
            }
            Err(error) => return Err(storage_review_error(error)),
        };
        if self.durable_apply_test_interrupt.as_deref() == Some("after_claim") {
            return Err(ProposalReviewError::Storage(StorageFailure {
                code: "simulated_interruption_after_intent".into(),
            }));
        }
        let path = self.config_file("settings.toml");
        let history = SettingsHistory::in_profile(&self.config_dir());
        let origin = format!("agent-repair.apply:{}", record.id);
        match history.save(
            &path,
            &draft,
            &origin,
            now,
            Some(before_file_digest.as_str()),
        ) {
            Ok(saved) => {
                self.settings = draft;
                if self.durable_apply_test_interrupt.as_deref() == Some("after_publish") {
                    return Err(ProposalReviewError::Storage(StorageFailure {
                        code: "simulated_interruption_after_publish".into(),
                    }));
                }
                let revert_reference = history
                    .entries()
                    .into_iter()
                    .find(|entry| entry.version == saved.backup_version.unwrap_or(0))
                    .filter(|entry| history.verify_entry(entry))
                    .map(|entry| DurableRevertReference {
                        history_version: entry.version,
                        history_digest: entry.digest.clone(),
                        before_settings_revision: baseline_revision,
                        after_settings_revision: expected_after_revision,
                        before_file_digest: Some(before_file_digest.clone()),
                        after_file_digest: Some(saved.digest.clone()),
                    });
                let durable_receipt = DurableReceipt {
                    action_only: false,
                    applied_at: now,
                    before_settings_revision: Some(baseline_revision),
                    after_settings_revision: Some(expected_after_revision),
                    after_file_digest: Some(saved.digest.clone()),
                    revert: revert_reference.clone(),
                    reverted: false,
                    verification: VerificationStatus::Pending,
                };
                let reference = ApplyReceiptReference {
                    history_version: revert_reference.as_ref().map(|r| r.history_version),
                    history_digest: revert_reference.as_ref().map(|r| r.history_digest.clone()),
                    before_file_digest: Some(before_file_digest.clone()),
                    after_file_digest: Some(saved.digest.clone()),
                    before_revision: baseline_revision,
                    after_revision: expected_after_revision,
                };
                receipt = receipt.with_durable_reference(reference);
                let decision_applied = ProposalDecisionRecord::new(
                    now,
                    "applied",
                    "effect=configuration_published; receipt=recorded",
                );
                match store.finish_apply(
                    &record.id,
                    applied.record_revision,
                    &durable_receipt,
                    now,
                    &decision_applied,
                ) {
                    Ok(_) => {}
                    Err(error) => {
                        return Err(ProposalReviewError::Storage(StorageFailure {
                            code: format!("receipt_pending_reconciliation:{}", error.code()),
                        }));
                    }
                }
                self.agent_proposal_registry
                    .mark_applied(&record.id, Some(receipt.clone()), now);
                self.settings_dirty = false;
                let _ = self.reload_quota_ledger();
                self.refresh_chat_context_indicator();
                self.refresh_provider_views_after_change();
                self.audit_agent_proposal_decision(
                    "agent-repair:apply",
                    proposal,
                    rc_core::audit::Verdict::Approved,
                    "applied",
                );
                Ok(Some(receipt))
            }
            Err(error) => {
                // The configuration write may have reached disk before an error (for example a
                // history-prune failure). Inspect actual persisted state, never assuming success
                // or failure from the in-memory return alone.
                let digest_now = file_digest(&path);
                let file_settings = std::fs::read_to_string(&path)
                    .ok()
                    .and_then(|text| Settings::from_toml(&text).ok());
                if let (Some(file_settings), Some(digest)) = (&file_settings, &digest_now)
                    && revision(file_settings) == expected_after_revision
                    && digest == &expected_after_digest
                {
                    self.settings = draft;
                    let revert_reference = history
                        .entries()
                        .into_iter()
                        .find(|entry| {
                            entry.origin == origin
                                && entry.source_digest.as_deref()
                                    == Some(before_file_digest.as_str())
                        })
                        .filter(|entry| history.verify_entry(entry))
                        .map(|entry| DurableRevertReference {
                            history_version: entry.version,
                            history_digest: entry.digest.clone(),
                            before_settings_revision: baseline_revision,
                            after_settings_revision: expected_after_revision,
                            before_file_digest: Some(before_file_digest.clone()),
                            after_file_digest: Some(digest.clone()),
                        });
                    let durable_receipt = DurableReceipt {
                        action_only: false,
                        applied_at: now,
                        before_settings_revision: Some(baseline_revision),
                        after_settings_revision: Some(expected_after_revision),
                        after_file_digest: Some(digest.clone()),
                        revert: revert_reference.clone(),
                        reverted: false,
                        verification: VerificationStatus::Pending,
                    };
                    let decision_applied = ProposalDecisionRecord::new(
                        now,
                        "applied",
                        "effect=confirmed_after_write_error",
                    );
                    if let Err(finish_error) = store.finish_apply(
                        &record.id,
                        applied.record_revision,
                        &durable_receipt,
                        now,
                        &decision_applied,
                    ) {
                        return Err(ProposalReviewError::Storage(StorageFailure {
                            code: format!("receipt_pending_reconciliation:{}", finish_error.code()),
                        }));
                    }
                    let reference = ApplyReceiptReference {
                        history_version: revert_reference.as_ref().map(|r| r.history_version),
                        history_digest: revert_reference.as_ref().map(|r| r.history_digest.clone()),
                        before_file_digest: Some(before_file_digest.clone()),
                        after_file_digest: Some(digest.clone()),
                        before_revision: baseline_revision,
                        after_revision: expected_after_revision,
                    };
                    receipt = receipt.with_durable_reference(reference);
                    self.agent_proposal_registry.mark_applied(
                        &record.id,
                        Some(receipt.clone()),
                        now,
                    );
                    self.settings_dirty = false;
                    let _ = self.reload_quota_ledger();
                    self.refresh_chat_context_indicator();
                    self.refresh_provider_views_after_change();
                    self.audit_agent_proposal_decision(
                        "agent-repair:apply",
                        proposal,
                        rc_core::audit::Verdict::Approved,
                        "applied_reconciled",
                    );
                    return Ok(Some(receipt));
                }
                let before_digest_matches =
                    digest_now.as_deref() == Some(before_file_digest.as_str());
                let before_revision_matches = file_settings
                    .as_ref()
                    .is_some_and(|settings| revision(settings) == baseline_revision);
                if before_digest_matches || before_revision_matches {
                    let _ = store.abort_apply(
                        &record.id,
                        applied.record_revision,
                        DurableProposalState::Pending,
                        RecoveryState::Valid,
                        "apply_not_published",
                        None,
                        now,
                        Some(&ProposalDecisionRecord::new(
                            now,
                            "apply_failed",
                            "effect=not_published",
                        )),
                    );
                    return Err(ProposalReviewError::Config(ConfigError::Conflict(format!(
                        "the configuration could not be saved: {error}"
                    ))));
                }
                let _ = store.abort_apply(
                    &record.id,
                    applied.record_revision,
                    DurableProposalState::Uncertain,
                    RecoveryState::Uncertain,
                    "configuration_changed_during_apply",
                    None,
                    now,
                    Some(&ProposalDecisionRecord::new(
                        now,
                        "apply_failed",
                        "effect=uncertain",
                    )),
                );
                Err(ProposalReviewError::Storage(StorageFailure {
                    code: "configuration_write_failed".into(),
                }))
            }
        }
    }

    /// Persist the current in-memory settings if they differ from the file, so the baseline is
    /// well-defined across the SQLite/config-file boundary before the apply intent is recorded.
    fn ensure_settings_persisted_for_repair(
        &mut self,
        proposal_id: &str,
    ) -> Result<String, ProposalReviewError> {
        let path = self.config_file("settings.toml");
        let history = SettingsHistory::in_profile(&self.config_dir());
        let now = now_unix();
        let existing_digest = file_digest(&path);
        match std::fs::read(&path) {
            Ok(bytes) => {
                let text = std::str::from_utf8(&bytes).map_err(|error| {
                    ProposalReviewError::Config(ConfigError::Conflict(format!(
                        "settings file is not valid text: {error}"
                    )))
                })?;
                let disk_settings = Settings::from_toml(text).map_err(|error| {
                    ProposalReviewError::Config(ConfigError::Conflict(format!(
                        "settings file is not valid: {error}"
                    )))
                })?;
                if revision(&disk_settings) != revision(&self.settings) {
                    if self.settings_dirty {
                        history
                            .save(
                                &path,
                                &self.settings,
                                &format!("settings.before-agent-repair:{proposal_id}"),
                                now,
                                existing_digest.as_deref(),
                            )
                            .map_err(|error| {
                                ProposalReviewError::Config(ConfigError::Conflict(format!(
                                    "settings could not be saved before applying: {error}"
                                )))
                            })?;
                    } else {
                        return Err(ProposalReviewError::Config(ConfigError::Stale));
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                history
                    .initialize_file(&path, &self.settings)
                    .map_err(|error| {
                        ProposalReviewError::Config(ConfigError::Conflict(format!(
                            "settings could not be initialized before applying: {error}"
                        )))
                    })?;
            }
            Err(error) => {
                return Err(ProposalReviewError::Config(ConfigError::Conflict(format!(
                    "settings file could not be read: {error}"
                ))));
            }
        }
        file_digest(&path).ok_or_else(|| {
            ProposalReviewError::Config(ConfigError::Conflict(
                "settings file has no readable baseline digest".into(),
            ))
        })
    }

    pub(crate) fn reject_durable_proposal(&mut self, id: &str) -> Option<bool> {
        let store = self.durable_proposal_store.clone()?;
        let record = match store.load(id) {
            Ok(Some(record)) => record,
            _ => return Some(false),
        };
        let now = now_unix();
        let decision =
            ProposalDecisionRecord::new(now, "rejected", &format!("owner={}", self.owner_label()));
        if store
            .reject(id, record.record_revision, now, &decision)
            .is_err()
        {
            return Some(false);
        }
        if self.agent_proposal_registry.get(id).is_none() {
            self.hydrate_registry_from_record(&record);
        }
        self.agent_proposal_registry.reject(id, now);
        Some(true)
    }

    /// Durable revert: uses the existing in-memory snapshot when available, otherwise the
    /// referenced configuration-history version; verifies current revision/digest before writing
    /// so later owner changes are never silently overwritten.
    pub(crate) fn revert_durable_proposal(
        &mut self,
        id: &str,
    ) -> Result<Option<()>, ProposalReviewError> {
        let Some(store) = self.durable_proposal_store.clone() else {
            return Ok(None);
        };
        let Some(record) = store.load(id).map_err(storage_review_error)? else {
            return Err(ProposalReviewError::Invalid(
                ProposalProblem::ProposalUnknown,
            ));
        };
        if record.state != DurableProposalState::Applied
            && let Some(problem) = self.durable_record_problem(&record)
        {
            return Err(ProposalReviewError::Invalid(problem));
        }
        if let Some(problem) = self.durable_recovery_problem(&record) {
            return Err(ProposalReviewError::Invalid(problem));
        }
        let Some(durable_receipt) = record.receipt.clone() else {
            return Err(ProposalReviewError::Invalid(
                ProposalProblem::ProposalNotReversible,
            ));
        };
        if durable_receipt.action_only {
            return Err(ProposalReviewError::Invalid(
                ProposalProblem::ProposalNotReversible,
            ));
        }
        if durable_receipt.reverted || record.state == DurableProposalState::Reverted {
            return Err(ProposalReviewError::Invalid(
                ProposalProblem::ProposalReverted,
            ));
        }
        let Some(revert) = durable_receipt.revert.clone() else {
            return Err(ProposalReviewError::Invalid(
                ProposalProblem::RevertMaterialMissing,
            ));
        };
        let now = now_unix();
        let history = SettingsHistory::in_profile(&self.config_dir());
        let path = self.config_file("settings.toml");
        let history_entry = history
            .entries()
            .into_iter()
            .find(|entry| entry.version == revert.history_version);
        let history_available = history_entry.as_ref().is_some_and(|entry| {
            entry.digest == revert.history_digest && history.verify_entry(entry)
        });
        if !history_available {
            let _ = store.update_recovery(
                id,
                record.record_revision,
                RecoveryState::Unavailable,
                Some("revert_material_missing"),
                None,
                Some(DurableProposalState::Applied),
                now,
            );
            return Err(ProposalReviewError::Invalid(
                ProposalProblem::RevertMaterialMissing,
            ));
        }
        let file_digest_now = file_digest(&path);
        if revision(&self.settings) != revert.after_settings_revision
            || revert
                .after_file_digest
                .as_deref()
                .is_some_and(|expected| file_digest_now.as_deref() != Some(expected))
        {
            return Err(ProposalReviewError::Config(ConfigError::Stale));
        }
        let stored = self.stored_proposal_for_id(id);
        let mut target = self.settings.clone();
        let mut used_snapshot = false;
        if let Some(mut session_receipt) = stored
            .as_ref()
            .and_then(|stored| stored.state.receipt().cloned())
        {
            if rc_runtime::provider_diagnostics::revert_repair(&mut target, &mut session_receipt)
                .is_ok()
            {
                used_snapshot = true;
            } else {
                target = self.settings.clone();
            }
        }
        if !used_snapshot {
            let (backup, _) = history.load_version(revert.history_version).map_err(|_| {
                ProposalReviewError::Invalid(ProposalProblem::RevertMaterialMissing)
            })?;
            target = backup;
        }
        let target_digest = target
            .to_toml()
            .map(|text| hash_bytes(text.as_bytes(), Algorithm::Sha256))
            .map_err(|error| {
                ProposalReviewError::Config(ConfigError::Conflict(error.to_string()))
            })?;
        if target_digest != revert.history_digest {
            return Err(ProposalReviewError::Invalid(
                ProposalProblem::RevertMaterialMissing,
            ));
        }
        let decision_claim = ProposalDecisionRecord::new(
            now,
            "revert_intent",
            &format!("owner={}", self.owner_label()),
        );
        let reverting = match store.claim_revert(
            id,
            record.record_revision,
            &format!("revert:{id}:{now}"),
            now,
            &decision_claim,
        ) {
            Ok(record) => record,
            Err(StorageError::Conflict { .. }) => {
                return Err(ProposalReviewError::Invalid(
                    ProposalProblem::ProposalReverted,
                ));
            }
            Err(error) => return Err(storage_review_error(error)),
        };
        if self.durable_apply_test_interrupt.as_deref() == Some("revert_after_claim") {
            return Err(ProposalReviewError::Storage(StorageFailure {
                code: "simulated_interruption_after_revert_intent".into(),
            }));
        }
        let after_digest = revert.after_file_digest.clone().or(file_digest_now.clone());
        match history.save(
            &path,
            &target,
            &format!("agent-repair.revert:{id}"),
            now,
            after_digest.as_deref(),
        ) {
            Ok(saved) => {
                self.settings = target;
                if self.durable_apply_test_interrupt.as_deref() == Some("revert_after_publish") {
                    return Err(ProposalReviewError::Storage(StorageFailure {
                        code: "simulated_interruption_after_revert_publish".into(),
                    }));
                }
                let mut updated_receipt = durable_receipt;
                updated_receipt.reverted = true;
                updated_receipt.after_file_digest = Some(saved.digest.clone());
                let decision = ProposalDecisionRecord::new(
                    now,
                    "reverted",
                    "effect=configuration_restored; receipt=recorded",
                );
                store
                    .finish_revert(
                        id,
                        reverting.record_revision,
                        &updated_receipt,
                        now,
                        &decision,
                    )
                    .map_err(|error| {
                        ProposalReviewError::Storage(StorageFailure {
                            code: format!("revert_receipt_pending:{}", error.code()),
                        })
                    })?;
                if stored.is_none()
                    && let Some(record) = store.load(id).ok().flatten()
                {
                    self.hydrate_registry_from_record(&record);
                }
                self.agent_proposal_registry.mark_reverted(id, now);
                self.settings_dirty = false;
                let _ = self.reload_quota_ledger();
                self.refresh_chat_context_indicator();
                self.refresh_provider_views_after_change();
                if let Some(stored) = self.stored_proposal_for_id(id) {
                    self.audit_agent_proposal_decision(
                        "agent-repair:revert",
                        &stored.proposal,
                        rc_core::audit::Verdict::Approved,
                        "reverted",
                    );
                }
                Ok(Some(()))
            }
            Err(error) => {
                let now_digest = file_digest(&path);
                if now_digest == revert.after_file_digest.or(file_digest_now) {
                    let _ = store.abort_revert(
                        id,
                        reverting.record_revision,
                        DurableProposalState::Applied,
                        RecoveryState::Valid,
                        "revert_not_published",
                        None,
                        now,
                    );
                } else {
                    let _ = store.abort_revert(
                        id,
                        reverting.record_revision,
                        DurableProposalState::Applied,
                        RecoveryState::Uncertain,
                        "revert_interrupted_configuration_changed",
                        None,
                        now,
                    );
                }
                Err(ProposalReviewError::Config(ConfigError::Conflict(format!(
                    "the configuration could not be restored: {error}"
                ))))
            }
        }
    }

    pub(crate) fn owner_label(&self) -> String {
        let owner = super::github_connections::profile_owner();
        if owner.trim().is_empty() {
            "owner".into()
        } else {
            owner
        }
    }
}

fn stored_proposal_from_record(
    record: &DurableProposalRecord,
) -> Option<(AgentRepairProposal, AgentProposalState)> {
    let proposal = record.parse_proposal().ok()?;
    let state = match record.state {
        DurableProposalState::Rejected => AgentProposalState::Rejected,
        DurableProposalState::Applied => AgentProposalState::Applied {
            receipt: durable_receipt_for_display(record).map(Box::new),
        },
        DurableProposalState::Reverted => AgentProposalState::Reverted,
        DurableProposalState::Pending
        | DurableProposalState::Applying
        | DurableProposalState::Reverting
        | DurableProposalState::Uncertain => AgentProposalState::Pending,
    };
    Some((proposal, state))
}

fn durable_receipt_for_display(record: &DurableProposalRecord) -> Option<ApplyReceipt> {
    let receipt = record.receipt.as_ref()?;
    if receipt.action_only {
        return None;
    }
    let step_id = record
        .parse_proposal()
        .ok()
        .and_then(|proposal| proposal.proposal.config_patch.map(|patch| patch.step_id))
        .unwrap_or_else(|| "action".into());
    let before = receipt
        .before_settings_revision
        .unwrap_or(record.baseline_revision);
    let after = receipt.after_settings_revision.unwrap_or(before);
    let reference = ApplyReceiptReference {
        history_version: receipt.revert.as_ref().map(|r| r.history_version),
        history_digest: receipt.revert.as_ref().map(|r| r.history_digest.clone()),
        before_file_digest: receipt
            .revert
            .as_ref()
            .and_then(|r| r.before_file_digest.clone()),
        after_file_digest: receipt.after_file_digest.clone(),
        before_revision: before,
        after_revision: after,
    };
    Some(ApplyReceipt::from_persisted(
        record.id.clone(),
        step_id,
        before,
        after,
        receipt.reverted,
        reference,
    ))
}

fn apply_recovery_decision(
    store: &SqliteProposalStore,
    record: &DurableProposalRecord,
    decision: RecoveryDecision,
    now: i64,
) -> Result<(), StorageError> {
    match decision {
        RecoveryDecision::UpdateRecovery {
            state,
            recovery,
            reason,
            detail,
        } => {
            if record.recovery_state == recovery
                && record.recovery_reason == reason
                && record.recovery_detail == detail
                && state.is_none_or(|wanted| wanted == record.state)
            {
                return Ok(());
            }
            store.update_recovery(
                &record.id,
                record.record_revision,
                recovery,
                reason.as_deref(),
                detail.as_deref(),
                state,
                now,
            )?;
            Ok(())
        }
        RecoveryDecision::FinalizeApplied {
            receipt,
            recovery,
            reason,
            detail,
        } => {
            let finished = store.finish_apply(
                &record.id,
                record.record_revision,
                &receipt,
                now,
                &ProposalDecisionRecord::new(
                    now,
                    "recovered",
                    "effect=confirmed_after_interruption; receipt=recorded",
                ),
            )?;
            if finished.recovery_state != recovery || reason.is_some() || detail.is_some() {
                store.update_recovery(
                    &record.id,
                    finished.record_revision,
                    recovery,
                    reason.as_deref(),
                    detail.as_deref(),
                    None,
                    now,
                )?;
            }
            Ok(())
        }
        RecoveryDecision::FinalizeReverted {
            receipt,
            recovery,
            reason,
            detail,
        } => {
            let finished = store.finish_revert(
                &record.id,
                record.record_revision,
                &receipt,
                now,
                &ProposalDecisionRecord::new(
                    now,
                    "recovered",
                    "effect=confirmed_after_revert_interruption; receipt=recorded",
                ),
            )?;
            if finished.recovery_state != recovery || reason.is_some() || detail.is_some() {
                store.update_recovery(
                    &record.id,
                    finished.record_revision,
                    recovery,
                    reason.as_deref(),
                    detail.as_deref(),
                    None,
                    now,
                )?;
            }
            Ok(())
        }
    }
}

fn storage_review_error(error: StorageError) -> ProposalReviewError {
    match error {
        StorageError::Conflict { .. } => ProposalReviewError::Config(ConfigError::Stale),
        error => ProposalReviewError::Storage(error.failure()),
    }
}

fn sanitize_field(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_control() || character == ';' || character == '=' {
                ' '
            } else {
                character
            }
        })
        .collect::<String>()
        .chars()
        .take(120)
        .collect()
}

fn now_unix() -> i64 {
    chrono::Local::now().timestamp()
}
