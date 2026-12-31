//! ORD.2 structured questions and blockers.
//!
//! Questions and blockers are durable, attributed contributions, not failures or misconduct. They
//! are authoritative structured records projected into `Issues.md`; reporting a blocker never
//! cancels or pauses an order by itself. All content is order data only.

use super::*;

pub const ORDER_ISSUE_SCHEMA_VERSION: u32 = 1;
pub const MAX_ISSUE_TITLE_CHARS: usize = 160;
pub const MAX_ISSUE_TEXT_BYTES: usize = 8 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderIssueKind {
    Question,
    Blocker,
}

impl OrderIssueKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::Question => "question",
            Self::Blocker => "blocker",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "question" => Self::Question,
            "blocker" => Self::Blocker,
            _ => return None,
        })
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Question => "Question",
            Self::Blocker => "Blocker",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderIssueStatus {
    Open,
    Answered,
    Resolved,
    Closed,
}

impl OrderIssueStatus {
    pub fn code(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Answered => "answered",
            Self::Resolved => "resolved",
            Self::Closed => "closed",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "open" => Self::Open,
            "answered" => Self::Answered,
            "resolved" => Self::Resolved,
            "closed" | "closed_as_not_needed" => Self::Closed,
            _ => return None,
        })
    }
    pub fn is_open(self) -> bool {
        self == Self::Open
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderIssue {
    pub schema_version: u32,
    pub id: String,
    pub order_id: String,
    pub kind: OrderIssueKind,
    pub status: OrderIssueStatus,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub what_attempted: Option<String>,
    #[serde(default)]
    pub prevents_progress: Option<String>,
    #[serde(default)]
    pub evidence: Option<String>,
    #[serde(default)]
    pub assistance_needed: Option<String>,
    #[serde(default)]
    pub alternatives: Option<String>,
    #[serde(default)]
    pub owner_id: Option<String>,
    pub created_by: String,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub resolution_note: Option<String>,
    #[serde(default)]
    pub closure_note: Option<String>,
    #[serde(default)]
    pub resolved_by: Option<String>,
    #[serde(default)]
    pub resolved_at: Option<i64>,
    pub record_revision: u64,
    pub record_digest: String,
}

impl OrderIssue {
    pub fn seal(&mut self) {
        self.record_digest = compute_digest(self);
    }
    pub fn verify_digest(&self) -> bool {
        !self.record_digest.is_empty() && self.record_digest == compute_digest(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddIssueRequest {
    pub kind: OrderIssueKind,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub what_attempted: Option<String>,
    #[serde(default)]
    pub prevents_progress: Option<String>,
    #[serde(default)]
    pub evidence: Option<String>,
    #[serde(default)]
    pub assistance_needed: Option<String>,
    #[serde(default)]
    pub alternatives: Option<String>,
    #[serde(default)]
    pub owner_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateIssueRequest {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub what_attempted: Option<String>,
    #[serde(default)]
    pub prevents_progress: Option<String>,
    #[serde(default)]
    pub evidence: Option<String>,
    #[serde(default)]
    pub assistance_needed: Option<String>,
    #[serde(default)]
    pub alternatives: Option<String>,
    #[serde(default)]
    pub owner_id: Option<String>,
    /// When true, clears `owner_id` (unassigned). Ignored when `owner_id` is supplied.
    #[serde(default)]
    pub clear_owner: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderIssueList {
    pub order_id: String,
    pub issues: Vec<OrderIssue>,
    pub open_questions: usize,
    pub open_blockers: usize,
    pub content_trust: String,
}

fn optional_text(label: &str, value: &Option<String>, max: usize) -> Result<(), OrderError> {
    if let Some(text) = value {
        validate_text(label, text, max)?;
    }
    Ok(())
}

fn parse_issue(json: &str) -> Result<OrderIssue, OrderError> {
    let issue: OrderIssue =
        serde_json::from_str(json).map_err(|_| corrupt("Order issue JSON is invalid."))?;
    if issue.schema_version > ORDER_ISSUE_SCHEMA_VERSION || !issue.verify_digest() {
        return Err(corrupt("Order issue failed its integrity check."));
    }
    Ok(issue)
}

fn load_issue_tx(
    tx: &Transaction<'_>,
    order_id: &str,
    issue_id: &str,
) -> Result<Option<OrderIssue>, OrderError> {
    let json: Option<String> = tx
        .query_row(
            "SELECT record_json FROM order_issues WHERE order_id = ?1 AND id = ?2",
            params![order_id, issue_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| OrderError::from(map_sql_error(error)))?;
    json.map(|json| parse_issue(&json)).transpose()
}

pub(crate) fn load_issues_conn(
    conn: &rusqlite::Connection,
    order_id: &str,
) -> Result<Vec<OrderIssue>, OrderError> {
    let mut statement = conn
        .prepare(
            "SELECT record_json FROM order_issues WHERE order_id = ?1 \
             ORDER BY CASE kind WHEN 'blocker' THEN 0 ELSE 1 END, \
             CASE status WHEN 'open' THEN 0 ELSE 1 END, created_at ASC, id ASC",
        )
        .map_err(|error| OrderError::from(map_sql_error(error)))?;
    let rows = statement
        .query_map([order_id], |row| row.get::<_, String>(0))
        .map_err(|error| OrderError::from(map_sql_error(error)))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| OrderError::from(map_sql_error(error)))?;
    rows.iter().map(|json| parse_issue(json)).collect()
}

fn insert_issue_tx(tx: &Transaction<'_>, issue: &OrderIssue) -> Result<(), OrderError> {
    let json = serde_json::to_string(issue).map_err(|_| corrupt("serialize order issue"))?;
    tx.execute(
        "INSERT INTO order_issues(id, order_id, kind, status, title, owner_id, created_at, \
         updated_at, resolved_at, record_revision, record_digest, record_json) \
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
        params![
            issue.id,
            issue.order_id,
            issue.kind.code(),
            issue.status.code(),
            issue.title,
            issue.owner_id,
            issue.created_at,
            issue.updated_at,
            issue.resolved_at,
            issue.record_revision as i64,
            issue.record_digest,
            json,
        ],
    )
    .map_err(|error| OrderError::from(map_sql_error(error)))?;
    Ok(())
}

fn update_issue_tx(tx: &Transaction<'_>, issue: &OrderIssue) -> Result<(), OrderError> {
    let json = serde_json::to_string(issue).map_err(|_| corrupt("serialize order issue"))?;
    tx.execute(
        "UPDATE order_issues SET kind = ?1, status = ?2, title = ?3, owner_id = ?4, \
         updated_at = ?5, resolved_at = ?6, record_revision = ?7, record_digest = ?8, \
         record_json = ?9 WHERE id = ?10 AND order_id = ?11",
        params![
            issue.kind.code(),
            issue.status.code(),
            issue.title,
            issue.owner_id,
            issue.updated_at,
            issue.resolved_at,
            issue.record_revision as i64,
            issue.record_digest,
            json,
            issue.id,
            issue.order_id,
        ],
    )
    .map_err(|error| OrderError::from(map_sql_error(error)))?;
    Ok(())
}

impl OrderService {
    fn validate_issue_owner_tx(
        &self,
        tx: &Transaction<'_>,
        order_id: &str,
        owner_id: Option<&str>,
    ) -> Result<Option<String>, OrderError> {
        let Some(owner) = owner_id else {
            return Ok(None);
        };
        validate_principal(owner)?;
        let participant = load_participant_tx(tx, order_id, owner)?;
        match participant {
            Some(participant) if participant.state == ParticipantState::Active => {
                Ok(Some(owner.to_string()))
            }
            _ => Err(OrderError::new(
                "order_participant_not_available",
                "An issue owner must be an active order participant.",
            )),
        }
    }

    pub fn add_issue(
        &self,
        actor: &OrderActor,
        order_id: &str,
        request: AddIssueRequest,
        now: i64,
    ) -> Result<OrderIssue, OrderError> {
        validate_required("issue title", &request.title, MAX_ISSUE_TITLE_CHARS * 4)?;
        if request.title.chars().count() > MAX_ISSUE_TITLE_CHARS {
            return Err(invalid(format!(
                "Issue title must be at most {MAX_ISSUE_TITLE_CHARS} characters."
            )));
        }
        validate_required("issue body", &request.body, MAX_ISSUE_TEXT_BYTES)?;
        optional_text(
            "what was attempted",
            &request.what_attempted,
            MAX_ISSUE_TEXT_BYTES,
        )?;
        optional_text(
            "what prevents progress",
            &request.prevents_progress,
            MAX_ISSUE_TEXT_BYTES,
        )?;
        optional_text("evidence", &request.evidence, MAX_ISSUE_TEXT_BYTES)?;
        optional_text(
            "assistance needed",
            &request.assistance_needed,
            MAX_ISSUE_TEXT_BYTES,
        )?;
        optional_text("alternatives", &request.alternatives, MAX_ISSUE_TEXT_BYTES)?;
        let mut created = None;
        self.with_write(|tx| {
            let (order, _) = self.authorize_tx(tx, actor, order_id, OrderCapability::Comment)?;
            if order.state == OrderState::Cancelled {
                return Err(OrderError::new(
                    "order_not_active",
                    "Questions and blockers are not accepted on a cancelled order.",
                ));
            }
            let owner = self.validate_issue_owner_tx(tx, order_id, request.owner_id.as_deref())?;
            let mut issue = OrderIssue {
                schema_version: ORDER_ISSUE_SCHEMA_VERSION,
                id: new_id("ois"),
                order_id: order_id.to_string(),
                kind: request.kind,
                status: OrderIssueStatus::Open,
                title: request.title.trim().to_string(),
                body: request.body.trim().to_string(),
                what_attempted: request.what_attempted.clone(),
                prevents_progress: request.prevents_progress.clone(),
                evidence: request.evidence.clone(),
                assistance_needed: request.assistance_needed.clone(),
                alternatives: request.alternatives.clone(),
                owner_id: owner.clone(),
                created_by: actor.principal_id().to_string(),
                created_at: now,
                updated_at: now,
                resolution_note: None,
                closure_note: None,
                resolved_by: None,
                resolved_at: None,
                record_revision: 1,
                record_digest: String::new(),
            };
            issue.seal();
            insert_issue_tx(tx, &issue)?;
            let event_kind = match issue.kind {
                OrderIssueKind::Question => "question_reported",
                OrderIssueKind::Blocker => "blocker_reported",
            };
            append_event_tx(
                tx,
                &order,
                actor,
                event_kind,
                &bounded(&format!("{}: {}", issue.kind.label(), issue.title), 200),
                serde_json::json!({
                    "issue_id": issue.id,
                    "kind": issue.kind.code(),
                    "title": issue.title,
                    "owner_id": owner,
                    "blocker_does_not_cancel_order": issue.kind == OrderIssueKind::Blocker,
                }),
                None,
                None,
                None,
                now,
            )?;
            created = Some(issue);
            Ok(())
        })?;
        self.sync_documents_best_effort(actor, order_id, now);
        Ok(created.expect("issue created"))
    }

    pub fn update_issue(
        &self,
        actor: &OrderActor,
        order_id: &str,
        issue_id: &str,
        expected_revision: u64,
        request: UpdateIssueRequest,
        now: i64,
    ) -> Result<OrderIssue, OrderError> {
        if let Some(title) = &request.title {
            validate_required("issue title", title, MAX_ISSUE_TITLE_CHARS * 4)?;
            if title.chars().count() > MAX_ISSUE_TITLE_CHARS {
                return Err(invalid("Issue title is too long."));
            }
        }
        if let Some(body) = &request.body {
            validate_required("issue body", body, MAX_ISSUE_TEXT_BYTES)?;
        }
        optional_text(
            "what was attempted",
            &request.what_attempted,
            MAX_ISSUE_TEXT_BYTES,
        )?;
        optional_text(
            "what prevents progress",
            &request.prevents_progress,
            MAX_ISSUE_TEXT_BYTES,
        )?;
        optional_text("evidence", &request.evidence, MAX_ISSUE_TEXT_BYTES)?;
        optional_text(
            "assistance needed",
            &request.assistance_needed,
            MAX_ISSUE_TEXT_BYTES,
        )?;
        optional_text("alternatives", &request.alternatives, MAX_ISSUE_TEXT_BYTES)?;
        let mut updated = None;
        self.with_write(|tx| {
            let (order, _) = self.authorize_tx(tx, actor, order_id, OrderCapability::Comment)?;
            let mut issue = load_issue_tx(tx, order_id, issue_id)?.ok_or_else(|| {
                OrderError::new(
                    "order_issue_not_found",
                    "The question or blocker was not found.",
                )
            })?;
            if expected_revision != issue.record_revision {
                return Err(OrderError::new(
                    "order_issue_conflict",
                    "The question or blocker changed; reload before updating.",
                ));
            }
            if issue.status == OrderIssueStatus::Closed {
                return Err(OrderError::new(
                    "order_issue_closed",
                    "A closed question or blocker cannot be edited; reopen it first.",
                ));
            }
            if let Some(title) = &request.title {
                issue.title = title.trim().to_string();
            }
            if let Some(body) = &request.body {
                issue.body = body.trim().to_string();
            }
            if let Some(value) = &request.what_attempted {
                issue.what_attempted = Some(value.clone());
            }
            if let Some(value) = &request.prevents_progress {
                issue.prevents_progress = Some(value.clone());
            }
            if let Some(value) = &request.evidence {
                issue.evidence = Some(value.clone());
            }
            if let Some(value) = &request.assistance_needed {
                issue.assistance_needed = Some(value.clone());
            }
            if let Some(value) = &request.alternatives {
                issue.alternatives = Some(value.clone());
            }
            if request.clear_owner {
                issue.owner_id = None;
            } else if let Some(owner) = request.owner_id.as_deref() {
                issue.owner_id = self.validate_issue_owner_tx(tx, order_id, Some(owner))?;
            }
            issue.updated_at = now;
            issue.record_revision = issue.record_revision.saturating_add(1);
            issue.seal();
            update_issue_tx(tx, &issue)?;
            append_event_tx(
                tx,
                &order,
                actor,
                "issue_updated",
                &bounded(
                    &format!("{} updated: {}", issue.kind.label(), issue.title),
                    200,
                ),
                serde_json::json!({
                    "issue_id": issue.id,
                    "kind": issue.kind.code(),
                    "title": issue.title,
                    "owner_id": issue.owner_id,
                }),
                None,
                None,
                None,
                now,
            )?;
            updated = Some(issue);
            Ok(())
        })?;
        self.sync_documents_best_effort(actor, order_id, now);
        Ok(updated.expect("issue updated"))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn set_issue_status(
        &self,
        actor: &OrderActor,
        order_id: &str,
        issue_id: &str,
        expected_revision: u64,
        status: OrderIssueStatus,
        note: Option<String>,
        now: i64,
    ) -> Result<OrderIssue, OrderError> {
        if let Some(note) = &note {
            validate_text("resolution note", note, MAX_ISSUE_TEXT_BYTES)?;
        }
        let mut updated = None;
        self.with_write(|tx| {
            let (order, _) = self.authorize_tx(tx, actor, order_id, OrderCapability::Comment)?;
            let mut issue = load_issue_tx(tx, order_id, issue_id)?.ok_or_else(|| {
                OrderError::new("order_issue_not_found", "The question or blocker was not found.")
            })?;
            if expected_revision != issue.record_revision {
                return Err(OrderError::new(
                    "order_issue_conflict",
                    "The question or blocker changed; reload before changing its status.",
                ));
            }
            let allowed = match (issue.kind, issue.status, status) {
                (_, _, OrderIssueStatus::Open) => true,
                (OrderIssueKind::Question, OrderIssueStatus::Open, OrderIssueStatus::Answered) => true,
                (OrderIssueKind::Question, OrderIssueStatus::Answered, OrderIssueStatus::Closed) => true,
                (OrderIssueKind::Question, OrderIssueStatus::Open, OrderIssueStatus::Closed) => true,
                (OrderIssueKind::Blocker, OrderIssueStatus::Open, OrderIssueStatus::Resolved) => true,
                (OrderIssueKind::Blocker, OrderIssueStatus::Open, OrderIssueStatus::Closed) => true,
                (OrderIssueKind::Blocker, OrderIssueStatus::Resolved, OrderIssueStatus::Closed) => true,
                (OrderIssueKind::Blocker, _, OrderIssueStatus::Resolved) if issue.status == OrderIssueStatus::Closed => false,
                (OrderIssueKind::Question, _, OrderIssueStatus::Answered) if issue.status == OrderIssueStatus::Closed => false,
                (OrderIssueKind::Blocker, _, OrderIssueStatus::Answered) => false,
                (OrderIssueKind::Question, _, OrderIssueStatus::Resolved) => false,
                _ => false,
            };
            if !allowed {
                return Err(OrderError::new(
                    "order_issue_invalid_transition",
                    format!(
                        "A {} cannot move from `{}` to `{}`.",
                        issue.kind.code(),
                        issue.status.code(),
                        status.code()
                    ),
                ));
            }
            let effective_note = note
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty());
            if matches!(
                status,
                OrderIssueStatus::Answered | OrderIssueStatus::Resolved | OrderIssueStatus::Closed
            ) && effective_note.is_none()
            {
                return Err(invalid(
                    "An answer, resolution or closing rationale is required so the history remains understandable.",
                ));
            }
            let previous = issue.status;
            issue.status = status;
            if let Some(note) = effective_note {
                match status {
                    OrderIssueStatus::Answered | OrderIssueStatus::Resolved => {
                        issue.resolution_note = Some(note.to_string());
                    }
                    OrderIssueStatus::Closed => {
                        issue.closure_note = Some(note.to_string());
                    }
                    OrderIssueStatus::Open => {}
                }
            }
            if status == OrderIssueStatus::Open {
                issue.resolved_by = None;
                issue.resolved_at = None;
            } else {
                issue.resolved_by = Some(actor.principal_id().to_string());
                issue.resolved_at = Some(now);
            }
            issue.updated_at = now;
            issue.record_revision = issue.record_revision.saturating_add(1);
            issue.seal();
            update_issue_tx(tx, &issue)?;
            let event_kind = match (issue.kind, status) {
                (OrderIssueKind::Question, OrderIssueStatus::Answered) => "question_answered",
                (OrderIssueKind::Blocker, OrderIssueStatus::Resolved) => "blocker_resolved",
                (_, OrderIssueStatus::Closed) => "issue_closed",
                _ => "issue_reopened",
            };
            append_event_tx(
                tx,
                &order,
                actor,
                event_kind,
                &bounded(
                    &format!(
                        "{} {} (`{}` -> `{}`): {}",
                        issue.kind.label(),
                        issue.id,
                        previous.code(),
                        issue.status.code(),
                        issue.title
                    ),
                    200,
                ),
                serde_json::json!({
                    "issue_id": issue.id,
                    "kind": issue.kind.code(),
                    "from_status": previous.code(),
                    "to_status": issue.status.code(),
                    "title": issue.title,
                    "resolution_note": issue.resolution_note,
                    "order_state_unchanged": order.state.code(),
                }),
                None,
                None,
                None,
                now,
            )?;
            updated = Some(issue);
            Ok(())
        })?;
        self.sync_documents_best_effort(actor, order_id, now);
        Ok(updated.expect("issue status updated"))
    }

    pub fn list_issues(
        &self,
        actor: &OrderActor,
        order_id: &str,
    ) -> Result<OrderIssueList, OrderError> {
        self.with_read(|conn| {
            self.authorize_conn(conn, actor, order_id, OrderCapability::View)?;
            let issues = load_issues_conn(conn, order_id)?;
            let open_questions = issues
                .iter()
                .filter(|issue| issue.kind == OrderIssueKind::Question && issue.status.is_open())
                .count();
            let open_blockers = issues
                .iter()
                .filter(|issue| issue.kind == OrderIssueKind::Blocker && issue.status.is_open())
                .count();
            Ok(OrderIssueList {
                order_id: order_id.to_string(),
                issues,
                open_questions,
                open_blockers,
                content_trust: ORDER_CONTENT_TRUST.to_string(),
            })
        })
    }
}
