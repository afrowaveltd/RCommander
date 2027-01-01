//! CORE.UX.1 — interactive planning contracts and agent autonomy within approved scope.
//!
//! The user may give only a general objective or detailed technical requirements. During
//! planning the agent identifies foreseeable dependencies, required tools, resources, permissions
//! and constraints, investigates authorized equivalent alternatives before involving the user,
//! documents important decisions/deviations, and never silently replaces an explicitly required
//! technology (e.g. Rust with Python). A newly required permission or material assignment change
//! checkpoints the affected work and returns it to planning; only affected tasks and their
//! dependants pause while independent work continues. Change records reference the existing ORD.3
//! change-management lifecycle rather than introducing a second one.

use crate::capability_routing::RoutingAuthorization;
use crate::session_store::{StorageError, map_sql_error};
use rc_core::transaction::hash_bytes;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const PLAN_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExperienceLevel {
    Simple,
    Advanced,
    Full,
}

impl ExperienceLevel {
    pub fn code(self) -> &'static str {
        match self {
            Self::Simple => "simple",
            Self::Advanced => "advanced",
            Self::Full => "full",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "simple" => Some(Self::Simple),
            "advanced" => Some(Self::Advanced),
            "full" => Some(Self::Full),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequirementLevel {
    GeneralObjective,
    DetailedRequirements,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConstraintKind {
    Functional,
    Language,
    Performance,
    Hardware,
    Compatibility,
    Cost,
    Maintainability,
    Independence,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanConstraint {
    pub kind: ConstraintKind,
    pub statement: String,
    /// True when the constraint was explicitly required by the user; false when it is a
    /// recommended default the agent may change within the approved scope.
    pub explicitly_required: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanAlternative {
    pub id: String,
    pub description: String,
    /// Language/technology name if this alternative changes the implementation language.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    pub authorized: bool,
    pub preserves_functionality: bool,
    pub preserves_language: bool,
    pub preserves_performance: bool,
    pub preserves_hardware: bool,
    pub preserves_compatibility: bool,
    pub preserves_cost: bool,
    pub preserves_maintainability: bool,
    pub preserves_independence: bool,
}

impl PlanAlternative {
    /// An alternative is acceptable only when it is authorized and preserves every agreed
    /// dimension: functionality, language, performance, hardware, compatibility, cost,
    /// maintainability and independence.
    pub fn is_equivalent(&self) -> bool {
        self.authorized
            && self.preserves_functionality
            && self.preserves_language
            && self.preserves_performance
            && self.preserves_hardware
            && self.preserves_compatibility
            && self.preserves_cost
            && self.preserves_maintainability
            && self.preserves_independence
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanDependency {
    pub id: String,
    pub description: String,
    pub needed_for: String,
    pub available: bool,
    #[serde(default)]
    pub alternatives: Vec<PlanAlternative>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chosen_alternative_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanDecision {
    pub id: String,
    pub summary: String,
    pub rationale: String,
    #[serde(default)]
    pub alternatives_considered: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deviation: Option<String>,
    /// Optional link to an existing ORD.3 change request (`chg:...`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_request_id: Option<String>,
    pub recorded_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentPlanRecord {
    pub schema_version: u32,
    pub id: String,
    pub profile_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_id: Option<String>,
    pub objective: String,
    pub requirement_level: RequirementLevel,
    #[serde(default)]
    pub dependencies: Vec<PlanDependency>,
    #[serde(default)]
    pub tools_required: Vec<String>,
    #[serde(default)]
    pub resources_required: Vec<String>,
    #[serde(default)]
    pub constraints: Vec<PlanConstraint>,
    #[serde(default)]
    pub permissions_required: Vec<String>,
    #[serde(default)]
    pub decisions: Vec<PlanDecision>,
    /// True once the plan returned to the planning step for a new permission or material change.
    #[serde(default)]
    pub awaiting_planning_decision: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_request_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub revision: u64,
    pub record_digest: String,
}

impl AgentPlanRecord {
    fn seal(&mut self) {
        let material = serde_json::json!({
            "id": self.id,
            "profile_id": self.profile_id,
            "order_id": self.order_id,
            "objective": self.objective,
            "requirement_level": self.requirement_level,
            "dependencies": self.dependencies,
            "tools_required": self.tools_required,
            "resources_required": self.resources_required,
            "constraints": self.constraints,
            "permissions_required": self.permissions_required,
            "decisions": self.decisions,
            "awaiting_planning_decision": self.awaiting_planning_decision,
            "checkpoint_reason": self.checkpoint_reason,
            "change_request_id": self.change_request_id,
            "created_at": self.created_at,
            "updated_at": self.updated_at,
            "revision": self.revision,
        });
        self.record_digest = hash_bytes(
            serde_json::to_string(&material)
                .unwrap_or_default()
                .as_bytes(),
        );
    }
    pub fn verify_digest(&self) -> bool {
        let mut clone = self.clone();
        let digest = clone.record_digest.clone();
        clone.seal();
        clone.record_digest == digest
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanningError {
    code: String,
    message: String,
}

impl PlanningError {
    fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
    pub fn code(&self) -> &str {
        &self.code
    }
    pub fn message(&self) -> &str {
        &self.message
    }
}
impl From<StorageError> for PlanningError {
    fn from(error: StorageError) -> Self {
        Self::new(error.code(), error.detail())
    }
}

#[derive(Clone, Debug)]
pub struct PlanDraft {
    pub objective: String,
    pub requirement_level: RequirementLevel,
    pub order_id: Option<String>,
    pub dependencies: Vec<PlanDependency>,
    pub tools_required: Vec<String>,
    pub resources_required: Vec<String>,
    pub constraints: Vec<PlanConstraint>,
    pub permissions_required: Vec<String>,
}

impl PlanDraft {
    /// Build a plan skeleton from either a general objective or detailed requirements, naming the
    /// foreseeable dependency/tool/resource/permission slots explicitly instead of guessing.
    pub fn from_objective(objective: &str, requirement_level: RequirementLevel) -> Self {
        Self {
            objective: objective.trim().to_string(),
            requirement_level,
            order_id: None,
            dependencies: Vec::new(),
            tools_required: Vec::new(),
            resources_required: Vec::new(),
            constraints: Vec::new(),
            permissions_required: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanTaskNode {
    pub task_id: String,
    pub depends_on: Vec<String>,
    pub state: String,
}

/// Pause only the affected tasks and their transitive dependants. Independent tasks are returned
/// unchanged in `independent_tasks` and must continue running.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanChangeCheckpoint {
    pub plan_id: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_request_id: Option<String>,
    pub affected_tasks: Vec<String>,
    pub paused_tasks: Vec<String>,
    pub independent_tasks: Vec<String>,
    pub created_at: i64,
}

pub fn affected_tasks(tasks: &[PlanTaskNode], directly_affected: &[String]) -> BTreeSet<String> {
    let mut by_task: BTreeMap<&str, &PlanTaskNode> = BTreeMap::new();
    for task in tasks {
        by_task.insert(task.task_id.as_str(), task);
    }
    let mut affected: BTreeSet<String> = BTreeSet::new();
    let mut queue: Vec<String> = directly_affected.to_vec();
    while let Some(task_id) = queue.pop() {
        if !affected.insert(task_id.clone()) {
            continue;
        }
        for task in tasks {
            if task.depends_on.iter().any(|parent| parent == &task_id)
                && !affected.contains(&task.task_id)
            {
                queue.push(task.task_id.clone());
            }
        }
    }
    // Only mention tasks that actually exist in the plan; unknown ids are not invented as tasks.
    affected.retain(|task_id| by_task.contains_key(task_id.as_str()));
    affected
}

/// Compute the bounded pause set for a new permission or material assignment change.
pub fn checkpoint_change(
    plan: &AgentPlanRecord,
    tasks: &[PlanTaskNode],
    directly_affected: &[String],
    reason: &str,
    change_request_id: Option<String>,
    now: i64,
) -> PlanChangeCheckpoint {
    let affected = affected_tasks(tasks, directly_affected);
    let independent_tasks: Vec<String> = tasks
        .iter()
        .filter(|task| !affected.contains(&task.task_id))
        .map(|task| task.task_id.clone())
        .collect();
    PlanChangeCheckpoint {
        plan_id: plan.id.clone(),
        reason: reason.trim().to_string(),
        change_request_id,
        affected_tasks: affected.iter().cloned().collect(),
        paused_tasks: affected.iter().cloned().collect(),
        independent_tasks,
        created_at: now,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanTaskStateUpdate {
    pub task_id: String,
    /// `paused` for affected work returning to planning, `unchanged` for independent work.
    pub state: String,
    pub reason: Option<String>,
}

/// Apply a checkpoint decision: affected work stays paused/checkpointed (also when the required
/// permission is denied, because the affected assignment cannot continue), while independent work
/// is explicitly left unchanged and keeps running.
pub fn apply_checkpoint(
    checkpoint: &PlanChangeCheckpoint,
    tasks: &[PlanTaskNode],
    permission_granted: bool,
) -> Vec<PlanTaskStateUpdate> {
    let affected: BTreeSet<&str> = checkpoint
        .affected_tasks
        .iter()
        .map(String::as_str)
        .collect();
    tasks
        .iter()
        .map(|task| {
            if affected.contains(task.task_id.as_str()) {
                PlanTaskStateUpdate {
                    task_id: task.task_id.clone(),
                    state: "paused".into(),
                    reason: Some(if permission_granted {
                        format!("returned_to_planning: {}", checkpoint.reason)
                    } else {
                        format!("permission_denied: {}", checkpoint.reason)
                    }),
                }
            } else {
                PlanTaskStateUpdate {
                    task_id: task.task_id.clone(),
                    state: "unchanged".into(),
                    reason: None,
                }
            }
        })
        .collect()
}

/// The explanation facts stay identical across experience levels: only the amount of technical
/// detail changes. Safety warnings and required actions are always included.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanExplanation {
    pub headline: String,
    pub required_changes: Vec<String>,
    pub safety_warnings: Vec<String>,
    pub technical_details: Vec<String>,
    pub alternatives_note: Option<String>,
}

pub fn adapt_explanation(level: ExperienceLevel, explanation: &PlanExplanation) -> String {
    let mut out = String::new();
    out.push_str(&explanation.headline);
    out.push('\n');
    match level {
        ExperienceLevel::Simple => {
            if !explanation.required_changes.is_empty() {
                out.push_str("What happens: ");
                out.push_str(&explanation.required_changes.join("; "));
                out.push('\n');
            }
        }
        ExperienceLevel::Advanced => {
            for change in &explanation.required_changes {
                out.push_str("- ");
                out.push_str(change);
                out.push('\n');
            }
            if let Some(note) = &explanation.alternatives_note {
                out.push_str("Alternatives: ");
                out.push_str(note);
                out.push('\n');
            }
        }
        ExperienceLevel::Full => {
            for change in &explanation.required_changes {
                out.push_str("- ");
                out.push_str(change);
                out.push('\n');
            }
            if let Some(note) = &explanation.alternatives_note {
                out.push_str("Alternatives considered: ");
                out.push_str(note);
                out.push('\n');
            }
            for detail in &explanation.technical_details {
                out.push_str("* ");
                out.push_str(detail);
                out.push('\n');
            }
        }
    }
    // Safety warnings are mandatory at every level: adapting wording must never weaken quality or
    // hide a consequence.
    for warning in &explanation.safety_warnings {
        out.push_str("Warning: ");
        out.push_str(warning);
        out.push('\n');
    }
    out
}

pub struct AgentPlanningService {
    store: crate::durable_tasks::SqliteTaskStore,
    profile_id: String,
}

impl AgentPlanningService {
    pub fn new(
        store: crate::durable_tasks::SqliteTaskStore,
        profile_id: impl Into<String>,
    ) -> Self {
        Self {
            store,
            profile_id: profile_id.into(),
        }
    }

    fn load_record(&self, id: &str) -> Result<Option<AgentPlanRecord>, PlanningError> {
        let json: Option<String> = self.store.database().read(|conn| {
            conn.query_row(
                "SELECT record_json FROM agent_planning_records WHERE id = ?1 AND profile_id = ?2",
                rusqlite::params![id, self.profile_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sql_error)
        })?;
        match json {
            None => Ok(None),
            Some(json) => serde_json::from_str(&json).map(Some).map_err(|_| {
                PlanningError::new("plan_storage_corrupt", "Planning record is invalid.")
            }),
        }
    }

    fn save_record(&self, record: &mut AgentPlanRecord) -> Result<(), PlanningError> {
        record.revision = record.revision.saturating_add(1);
        record.seal();
        let json = serde_json::to_string(record).map_err(|_| {
            PlanningError::new("plan_storage_error", "Planning serialization failed.")
        })?;
        self.store.database().write(|tx| {
            tx.execute(
                "INSERT INTO agent_planning_records(id, profile_id, order_id, updated_at, record_revision, record_digest, record_json) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7) \
                 ON CONFLICT(id) DO UPDATE SET updated_at = excluded.updated_at, record_revision = excluded.record_revision, record_digest = excluded.record_digest, record_json = excluded.record_json",
                rusqlite::params![
                    record.id,
                    record.profile_id,
                    record.order_id,
                    record.updated_at,
                    record.revision as i64,
                    record.record_digest,
                    json,
                ],
            )
            .map_err(map_sql_error)?;
            Ok(())
        })?;
        Ok(())
    }

    pub fn create_plan(
        &self,
        auth: &RoutingAuthorization,
        draft: PlanDraft,
        now: i64,
    ) -> Result<AgentPlanRecord, PlanningError> {
        if auth.revoked() {
            return Err(PlanningError::new(
                "authorization_revoked",
                "Authorization was revoked; planning was not started.",
            ));
        }
        if draft.objective.trim().is_empty() {
            return Err(PlanningError::new(
                "plan_invalid_arguments",
                "A planning objective is required.",
            ));
        }
        let mut record = AgentPlanRecord {
            schema_version: PLAN_SCHEMA_VERSION,
            id: format!("plan:{}", rc_core::random::random_hex(10)),
            profile_id: self.profile_id.clone(),
            order_id: draft.order_id,
            objective: draft.objective.trim().chars().take(400).collect(),
            requirement_level: draft.requirement_level,
            dependencies: draft.dependencies,
            tools_required: draft.tools_required,
            resources_required: draft.resources_required,
            constraints: draft.constraints,
            permissions_required: draft.permissions_required,
            decisions: Vec::new(),
            awaiting_planning_decision: false,
            checkpoint_reason: None,
            change_request_id: None,
            created_at: now,
            updated_at: now,
            revision: 0,
            record_digest: String::new(),
        };
        self.save_record(&mut record)?;
        Ok(record)
    }

    pub fn load_plan(&self, id: &str) -> Result<Option<AgentPlanRecord>, PlanningError> {
        self.load_record(id)
    }

    pub fn list_plans(&self) -> Result<Vec<AgentPlanRecord>, PlanningError> {
        let rows: Vec<String> = self.store.database().read(|conn| {
            let mut statement = conn
                .prepare(
                    "SELECT record_json FROM agent_planning_records WHERE profile_id = ?1 ORDER BY updated_at DESC, id ASC LIMIT 50",
                )
                .map_err(map_sql_error)?;
            let rows = statement
                .query_map([&self.profile_id], |row| row.get::<_, String>(0))
                .map_err(map_sql_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(map_sql_error)
        })?;
        Ok(rows
            .into_iter()
            .filter_map(|row| serde_json::from_str::<AgentPlanRecord>(&row).ok())
            .collect())
    }

    /// Pick an authorized equivalent alternative for a missing dependency, documenting the
    /// decision. An alternative that changes an explicit language/constraint is refused.
    pub fn choose_alternative(
        &self,
        auth: &RoutingAuthorization,
        plan_id: &str,
        dependency_id: &str,
        alternative_id: &str,
        rationale: &str,
        now: i64,
    ) -> Result<AgentPlanRecord, PlanningError> {
        if auth.revoked() {
            return Err(PlanningError::new(
                "authorization_revoked",
                "Authorization was revoked; no alternative was selected.",
            ));
        }
        let mut plan = self.load_record(plan_id)?.ok_or_else(|| {
            PlanningError::new("plan_not_found", "Planning record was not found.")
        })?;
        let dependency = plan
            .dependencies
            .iter_mut()
            .find(|dependency| dependency.id == dependency_id)
            .ok_or_else(|| {
                PlanningError::new(
                    "plan_dependency_not_found",
                    "Plan dependency was not found.",
                )
            })?;
        let alternative = dependency
            .alternatives
            .iter()
            .find(|alternative| alternative.id == alternative_id)
            .cloned()
            .ok_or_else(|| {
                PlanningError::new(
                    "plan_alternative_not_found",
                    "Plan alternative was not found.",
                )
            })?;
        // Language constraint check: an explicit Rust requirement can never be silently replaced
        // by an alternative in another language.
        if let Some(language) = &alternative.language {
            let required = plan.constraints.iter().find(|constraint| {
                constraint.kind == ConstraintKind::Language && constraint.explicitly_required
            });
            if let Some(required) = required
                && !required
                    .statement
                    .to_ascii_lowercase()
                    .contains(&language.to_ascii_lowercase())
            {
                return Err(PlanningError::new(
                    "required_language_replacement_refused",
                    "An explicitly required language cannot be silently replaced; return to planning with the user.",
                ));
            }
        }
        if !alternative.is_equivalent() {
            return Err(PlanningError::new(
                "alternative_not_equivalent",
                "The alternative does not preserve every agreed requirement (functionality, language, performance, hardware, compatibility, cost, maintainability, independence).",
            ));
        }
        dependency.available = true;
        dependency.chosen_alternative_id = Some(alternative.id.clone());
        let decision_id = format!("dec:{}", rc_core::random::random_hex(8));
        plan.decisions.push(PlanDecision {
            id: decision_id,
            summary: format!(
                "Used alternative {} for dependency {}",
                alternative.id, dependency.id
            ),
            rationale: rationale.trim().chars().take(400).collect(),
            alternatives_considered: dependency
                .alternatives
                .iter()
                .map(|row| row.id.clone())
                .collect(),
            deviation: Some(alternative.description.clone()),
            change_request_id: None,
            recorded_at: now,
        });
        plan.updated_at = now;
        self.save_record(&mut plan)?;
        Ok(plan)
    }

    /// A new permission or material assignment change checkpoints affected work and returns to
    /// the planning step, linking the existing ORD.3 change request when one is supplied.
    #[allow(clippy::too_many_arguments)]
    pub fn checkpoint_for_change(
        &self,
        auth: &RoutingAuthorization,
        plan_id: &str,
        tasks: &[PlanTaskNode],
        directly_affected: &[String],
        reason: &str,
        change_request_id: Option<String>,
        now: i64,
    ) -> Result<(AgentPlanRecord, PlanChangeCheckpoint), PlanningError> {
        if auth.revoked() {
            return Err(PlanningError::new(
                "authorization_revoked",
                "Authorization was revoked; the plan was not changed.",
            ));
        }
        let mut plan = self.load_record(plan_id)?.ok_or_else(|| {
            PlanningError::new("plan_not_found", "Planning record was not found.")
        })?;
        let checkpoint = checkpoint_change(
            &plan,
            tasks,
            directly_affected,
            reason,
            change_request_id.clone(),
            now,
        );
        plan.awaiting_planning_decision = true;
        plan.checkpoint_reason = Some(reason.trim().chars().take(300).collect());
        plan.change_request_id = change_request_id;
        plan.updated_at = now;
        self.save_record(&mut plan)?;
        Ok((plan, checkpoint))
    }
}

#[cfg(test)]
mod tests;
