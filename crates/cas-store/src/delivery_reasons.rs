use std::path::Path;

use chrono::{DateTime, Utc};
use rusqlite::{Connection, params};

use cas_types::WorkerDeliveryState;

use crate::Result;
use crate::error::StoreError;

pub const DELIVERY_REASON_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS delivery_reasons (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id TEXT NOT NULL,
    reason TEXT NOT NULL CHECK (length(reason) > 0),
    detail TEXT,
    actor TEXT NOT NULL,
    at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_delivery_reasons_task ON delivery_reasons(task_id, id);
CREATE TRIGGER IF NOT EXISTS delivery_reasons_append_only_update
BEFORE UPDATE ON delivery_reasons
BEGIN SELECT RAISE(ABORT, 'delivery reasons are append-only'); END;
CREATE TRIGGER IF NOT EXISTS delivery_reasons_append_only_delete
BEFORE DELETE ON delivery_reasons
BEGIN SELECT RAISE(ABORT, 'delivery reasons are append-only'); END;
"#;

/// What a delivery is waiting on from the moment of a row until the next one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryReason {
    Parked,
    CandidatePreparing,
    VerifierQueued,
    VerifierRunning,
    VerifierRejected,
    AwaitingMergeOwner,
    Held(String),
    CiPending,
    CiRed,
    CiGreen,
    QaWalkRequired,
    QaWalkReceived,
    MergeRetryArmed,
    MergeAuthorized,
    Merged,
    CloseReady,
    Landed,
    Returned(String),
}

/// cas-38c3: the hold a merge records while it queues behind another merge of
/// its target (`held:target_lock`).
pub const TARGET_LOCK_QUEUED: &str = "target_lock";

impl DeliveryReason {
    pub fn held(gate_code: &str) -> Self {
        Self::Held(gate_code.to_string())
    }

    /// Only a merge attempt of the delivery records this reason: queued on
    /// the target lock, admitted on green CI, authorized, merged or landed.
    pub fn is_merge_attempt(&self) -> bool {
        match self {
            Self::Held(gate) => gate == TARGET_LOCK_QUEUED,
            Self::CiGreen | Self::MergeAuthorized | Self::Merged | Self::Landed => true,
            _ => false,
        }
    }

    /// The stable machine code stored in the row.
    pub fn code(&self) -> String {
        match self {
            Self::Parked => "parked".into(),
            Self::CandidatePreparing => "candidate_preparing".into(),
            Self::VerifierQueued => "verifier_queued".into(),
            Self::VerifierRunning => "verifier_running".into(),
            Self::VerifierRejected => "verifier_rejected".into(),
            Self::AwaitingMergeOwner => "awaiting_merge_owner".into(),
            Self::Held(gate) => format!("held:{gate}"),
            Self::CiPending => "ci_pending".into(),
            Self::CiRed => "ci_red".into(),
            Self::CiGreen => "ci_green".into(),
            Self::QaWalkRequired => "qa_walk_required".into(),
            Self::QaWalkReceived => "qa_walk_received".into(),
            Self::MergeRetryArmed => "merge_retry_armed".into(),
            Self::MergeAuthorized => "merge_authorized".into(),
            Self::Merged => "merged".into(),
            Self::CloseReady => "close_ready".into(),
            Self::Landed => "landed".into(),
            Self::Returned(state) => format!("returned:{state}"),
        }
    }

    /// The reason a stored code names, or `None` for an unnamed one: an empty
    /// code, an unknown code, or `held:` / `returned:` with nothing after it.
    pub fn parse(code: &str) -> Option<Self> {
        let tail = |rest: &str| {
            (!rest.is_empty()
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')))
            .then(|| rest.to_string())
        };
        if let Some(rest) = code.strip_prefix("held:") {
            return tail(rest).map(Self::Held);
        }
        if let Some(rest) = code.strip_prefix("returned:") {
            return tail(rest).map(Self::Returned);
        }
        Some(match code {
            "parked" => Self::Parked,
            "candidate_preparing" => Self::CandidatePreparing,
            "verifier_queued" => Self::VerifierQueued,
            "verifier_running" => Self::VerifierRunning,
            "verifier_rejected" => Self::VerifierRejected,
            "awaiting_merge_owner" => Self::AwaitingMergeOwner,
            "ci_pending" => Self::CiPending,
            "ci_red" => Self::CiRed,
            "ci_green" => Self::CiGreen,
            "qa_walk_required" => Self::QaWalkRequired,
            "qa_walk_received" => Self::QaWalkReceived,
            "merge_retry_armed" => Self::MergeRetryArmed,
            "merge_authorized" => Self::MergeAuthorized,
            "merged" => Self::Merged,
            "close_ready" => Self::CloseReady,
            "landed" => Self::Landed,
            _ => return None,
        })
    }

    fn ends_wait(&self) -> bool {
        matches!(self, Self::Landed | Self::Returned(_))
    }
}

fn reason_for_state(state: WorkerDeliveryState) -> DeliveryReason {
    use WorkerDeliveryState as State;
    match state {
        State::AwaitingVerification => DeliveryReason::VerifierQueued,
        State::AwaitingMerge => DeliveryReason::AwaitingMergeOwner,
        State::MergeAuthorized => DeliveryReason::MergeAuthorized,
        State::Merged => DeliveryReason::Merged,
        State::CloseReady => DeliveryReason::CloseReady,
        State::Delivered => DeliveryReason::Landed,
        State::VerificationFailed
        | State::ChangesRequested
        | State::Conflict
        | State::Stale
        | State::RepoMismatch
        | State::TipChanged => DeliveryReason::Returned(state.to_string()),
    }
}

/// Append one reason row. An unnamed reason is refused. A row identical to
/// the task's latest one is skipped, so a poll that sees the same CI state
/// again adds nothing; a second `landed` or `returned:*` in a row never
/// adds one either. Returns whether a row was written.
pub fn record_delivery_reason_with_conn(
    conn: &Connection,
    task_id: &str,
    reason: &DeliveryReason,
    detail: Option<&str>,
    actor: &str,
    at: DateTime<Utc>,
) -> Result<bool> {
    let code = reason.code();
    if task_id.trim().is_empty() || DeliveryReason::parse(&code).is_none() {
        return Err(StoreError::Parse(format!(
            "delivery reason `{code}` for task `{task_id}` is unnamed"
        )));
    }
    conn.execute_batch(DELIVERY_REASON_SCHEMA)?;
    let repeated: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM (
             SELECT reason, detail FROM delivery_reasons
             WHERE task_id = ?1 ORDER BY id DESC LIMIT 1)
         WHERE reason = ?2 AND (detail IS ?3 OR ?4))",
        params![task_id, code, detail, reason.ends_wait()],
        |row| row.get(0),
    )?;
    if repeated {
        return Ok(false);
    }
    insert_reason(conn, task_id, &code, detail, actor, at)?;
    Ok(true)
}

pub(crate) fn record_delivery_event_reason(
    conn: &Connection,
    task_id: &str,
    event_id: &str,
    state: WorkerDeliveryState,
    actor: &str,
    at: DateTime<Utc>,
) -> Result<()> {
    conn.execute_batch(DELIVERY_REASON_SCHEMA)?;
    insert_reason(conn, task_id, &reason_for_state(state).code(), Some(event_id), actor, at)
}

fn insert_reason(
    conn: &Connection,
    task_id: &str,
    code: &str,
    detail: Option<&str>,
    actor: &str,
    at: DateTime<Utc>,
) -> Result<()> {
    conn.execute(
        "INSERT INTO delivery_reasons (task_id, reason, detail, actor, at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![task_id, code, detail, actor, at.to_rfc3339()],
    )?;
    Ok(())
}

/// For a site whose own work must not fail because the timeline could not be
/// written: a failure is logged, never raised.
pub fn note_delivery_reason_with_conn(
    conn: &Connection,
    task_id: &str,
    reason: &DeliveryReason,
    detail: Option<&str>,
    actor: &str,
) {
    if let Err(error) =
        record_delivery_reason_with_conn(conn, task_id, reason, detail, actor, Utc::now())
    {
        tracing::warn!(%error, task = task_id, "delivery reason not recorded");
    }
}

/// [`note_delivery_reason_with_conn`] on the project's own database.
pub fn note_delivery_reason(
    root: &Path,
    task_id: &str,
    reason: &DeliveryReason,
    detail: Option<&str>,
    actor: &str,
) {
    match open(root) {
        Ok(conn) => note_delivery_reason_with_conn(&conn, task_id, reason, detail, actor),
        Err(error) => tracing::warn!(%error, task = task_id, "delivery reason not recorded"),
    }
}

fn open(root: &Path) -> Result<Connection> {
    let conn = Connection::open(root.join("cas.db"))?;
    crate::shared_db::install_busy_handler(&conn)?;
    conn.execute_batch(DELIVERY_REASON_SCHEMA)?;
    Ok(conn)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryReasonRow {
    pub task_id: String,
    pub reason: String,
    pub detail: Option<String>,
    pub actor: String,
    pub at: DateTime<Utc>,
}

fn rows_from(
    conn: &Connection,
    sql: &str,
    args: impl rusqlite::Params,
) -> Result<Vec<DeliveryReasonRow>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(args, |row| {
        let at: String = row.get(4)?;
        Ok(DeliveryReasonRow {
            task_id: row.get(0)?,
            reason: row.get(1)?,
            detail: row.get(2)?,
            actor: row.get(3)?,
            at: DateTime::parse_from_rfc3339(&at)
                .map(|at| at.with_timezone(&Utc))
                .map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        4,
                        rusqlite::types::Type::Text,
                        Box::new(error),
                    )
                })?,
        })
    })?;
    rows.collect::<std::result::Result<Vec<_>, _>>()
        .map_err(Into::into)
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        params![name],
        |row| row.get(0),
    )?)
}

/// One task's reasons, oldest first. A read: it installs nothing, and a
/// database that predates the table has none.
pub fn delivery_reasons_for_task(root: &Path, task_id: &str) -> Result<Vec<DeliveryReasonRow>> {
    let conn = Connection::open(root.join("cas.db"))?;
    crate::shared_db::install_busy_handler(&conn)?;
    if !table_exists(&conn, "delivery_reasons")? {
        return Ok(Vec::new());
    }
    rows_from(
        &conn,
        "SELECT task_id, reason, detail, actor, at FROM delivery_reasons
         WHERE task_id = ?1 ORDER BY id",
        params![task_id],
    )
}

/// Reasons in the reporting window, including the previous reason per task
/// and transitions at the closing boundary.
pub fn delivery_reasons_in_window(
    conn: &Connection,
    since: DateTime<Utc>,
    until: DateTime<Utc>,
) -> Result<Vec<DeliveryReasonRow>> {
    if !table_exists(conn, "delivery_reasons")? {
        return Ok(Vec::new());
    }
    rows_from(
        conn,
        "SELECT task_id, reason, detail, actor, at FROM delivery_reasons
         WHERE julianday(at) BETWEEN julianday(?1) AND julianday(?2)
            OR id IN (SELECT MAX(id) FROM delivery_reasons
                      WHERE julianday(at) < julianday(?1) GROUP BY task_id)
         ORDER BY task_id, id",
        params![since.to_rfc3339(), until.to_rfc3339()],
    )
}

/// The minutes one reason held a delivery. `to` is `None` while it still does.
#[derive(Debug, Clone, PartialEq)]
pub struct ReasonSpan {
    pub task_id: String,
    pub reason: String,
    pub from: DateTime<Utc>,
    pub to: Option<DateTime<Utc>>,
}

impl ReasonSpan {
    pub fn minutes(&self) -> Option<f64> {
        self.to
            .map(|to| (to - self.from).num_milliseconds().max(0) as f64 / 60_000.0)
    }
}

/// Each row's reason holds the delivery until the same task's next row. Rows
/// must be grouped by task and oldest first, as the readers return them.
pub fn reason_spans(rows: &[DeliveryReasonRow]) -> Vec<ReasonSpan> {
    rows.iter()
        .enumerate()
        .filter(|(_, row)| !DeliveryReason::parse(&row.reason).is_some_and(|r| r.ends_wait()))
        .map(|(index, row)| ReasonSpan {
            task_id: row.task_id.clone(),
            reason: row.reason.clone(),
            from: row.at,
            to: rows
                .get(index + 1)
                .filter(|next| next.task_id == row.task_id)
                .map(|next| next.at),
        })
        .collect()
}

/// `parked 0.0m > verifier_queued 3.2m > awaiting_merge_owner 26.5m > landed`:
/// the latest cycles of one task's timeline, each reason with its minutes.
pub fn format_delivery_timeline(rows: &[DeliveryReasonRow]) -> String {
    const SHOWN: usize = 12;
    let spans = reason_spans(rows);
    let mut parts: Vec<String> = rows
        .iter()
        .map(|row| {
            match spans
                .iter()
                .find(|span| span.from == row.at && span.reason == row.reason)
            {
                Some(span) => match span.minutes() {
                    Some(minutes) => format!("{} {minutes:.1}m", row.reason),
                    None => format!("{} (open)", row.reason),
                },
                None => row.reason.clone(),
            }
        })
        .collect();
    let hidden = parts.len().saturating_sub(SHOWN);
    parts.drain(..hidden);
    let timeline = parts.join(" > ");
    if hidden > 0 {
        format!("... > {timeline}")
    } else {
        timeline
    }
}

/// Worker-delivery transitions in `[since, until)` with no reason row for the
/// exact event. Older rows used the transaction, state and shared write stamp
/// before the event ID was recorded.
pub fn unnamed_delivery_transitions(
    conn: &Connection,
    since: DateTime<Utc>,
    until: DateTime<Utc>,
) -> Result<usize> {
    if !table_exists(conn, "worker_delivery_events")? {
        return Ok(0);
    }
    let sql = if table_exists(conn, "delivery_reasons")? {
        "SELECT COUNT(*) FROM worker_delivery_events e
         JOIN worker_delivery_transactions t ON t.id = e.transaction_id
         WHERE julianday(e.created_at) >= julianday(?1) AND julianday(e.created_at) < julianday(?2)
           AND NOT EXISTS (
             SELECT 1 FROM delivery_reasons r WHERE r.task_id = t.task_id
               AND (r.detail = e.id OR (r.at = e.created_at AND r.detail IN (
                   t.id || ' ' || e.state,
                   CASE
                     WHEN e.state = 'stale' AND e.detail LIKE 'proof scope corrected: %'
                       THEN t.id || ' proof scope corrected'
                     WHEN e.state = 'changes_requested' THEN t.id || ' changes requested'
                   END))))"
    } else {
        "SELECT COUNT(*) FROM worker_delivery_events e
         WHERE julianday(e.created_at) >= julianday(?1) AND julianday(e.created_at) < julianday(?2)"
    };
    let count: i64 = conn.query_row(
        sql,
        params![since.to_rfc3339(), until.to_rfc3339()],
        |row| row.get(0),
    )?;
    Ok(count as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delivery_store::{
        build_worker_completion_receipt, create_worker_delivery, transition_worker_delivery,
    };
    use cas_types::WorkerCompletionReceiptInput;
    use chrono::Duration;
    use tempfile::TempDir;

    fn receipt_input() -> WorkerCompletionReceiptInput {
        WorkerCompletionReceiptInput {
            task_id: "cas-timeline".into(),
            worker_agent_id: "worker-session".into(),
            repo_selector: "remote:github.com/org/repo".into(),
            source_branch: "factory/worker".into(),
            commit_sha: "a".repeat(40),
            merge_base_sha: "b".repeat(40),
            target_branch: "main".into(),
            target_sha: "c".repeat(40),
            proof_reference: "proof:workspace-1".into(),
            scope_summary: "bounded delivery change".into(),
            artifact_path: None,
        }
    }

    fn step(
        root: &Path,
        transaction: &str,
        from: WorkerDeliveryState,
        to: WorkerDeliveryState,
    ) {
        transition_worker_delivery(
            root,
            transaction,
            &[from],
            to,
            "supervisor-session",
            Some("supervisor-session"),
            None,
            None,
            None,
        )
        .unwrap();
    }

    fn codes(rows: &[DeliveryReasonRow]) -> Vec<&str> {
        rows.iter().map(|row| row.reason.as_str()).collect()
    }

    #[test]
    fn a_delivery_from_park_to_landed_has_no_unnamed_transition() {
        use WorkerDeliveryState as State;
        let root = TempDir::new().unwrap();
        let receipt = build_worker_completion_receipt(&receipt_input(), "worker", Utc::now());
        let transaction =
            create_worker_delivery(root.path(), &receipt, State::AwaitingVerification, "worker-session")
                .unwrap();
        let conn = open(root.path()).unwrap();
        for (reason, detail) in [
            (DeliveryReason::held("G-178"), "gate run in flight"),
            (DeliveryReason::MergeRetryArmed, "gate hold"),
            (DeliveryReason::CiPending, "lane CI"),
            (DeliveryReason::CiGreen, "lane CI"),
        ] {
            record_delivery_reason_with_conn(
                &conn, "cas-timeline", &reason, Some(detail), "supervisor-session", Utc::now(),
            )
            .unwrap();
        }
        step(root.path(), &transaction.id, State::AwaitingVerification, State::AwaitingMerge);
        step(root.path(), &transaction.id, State::AwaitingMerge, State::MergeAuthorized);
        step(root.path(), &transaction.id, State::MergeAuthorized, State::Merged);
        step(root.path(), &transaction.id, State::Merged, State::CloseReady);
        step(root.path(), &transaction.id, State::CloseReady, State::Delivered);

        let rows = delivery_reasons_for_task(root.path(), "cas-timeline").unwrap();
        assert_eq!(
            codes(&rows),
            [
                "parked", "verifier_queued", "held:G-178", "merge_retry_armed", "ci_pending",
                "ci_green", "awaiting_merge_owner", "merge_authorized", "merged", "close_ready",
                "landed",
            ]
        );
        let window = (Utc::now() - Duration::hours(1), Utc::now() + Duration::hours(1));
        assert_eq!(unnamed_delivery_transitions(&conn, window.0, window.1).unwrap(), 0);

        let spans = reason_spans(&rows);
        assert_eq!(spans.len(), rows.len() - 1);
        assert!(spans.iter().all(|span| span.to.is_some()));
        assert!(format_delivery_timeline(&rows).ends_with(" > landed"));
    }

    #[test]
    fn a_transition_that_skips_the_reason_is_counted_unnamed() {
        let root = TempDir::new().unwrap();
        let receipt = build_worker_completion_receipt(&receipt_input(), "worker", Utc::now());
        let transaction = create_worker_delivery(
            root.path(), &receipt, WorkerDeliveryState::AwaitingVerification, "worker-session",
        )
        .unwrap();
        let conn = open(root.path()).unwrap();
        let window = (Utc::now() - Duration::hours(1), Utc::now() + Duration::hours(1));
        assert_eq!(unnamed_delivery_transitions(&conn, window.0, window.1).unwrap(), 0);
        conn.execute(
            "INSERT INTO worker_delivery_events (id, transaction_id, state, actor_agent_id, detail, created_at)
             VALUES ('wde-unnamed', ?1, 'awaiting_merge', 'supervisor-session', NULL, ?2)",
            params![transaction.id, (transaction.created_at + Duration::seconds(30)).to_rfc3339()],
        )
        .unwrap();
        assert_eq!(unnamed_delivery_transitions(&conn, window.0, window.1).unwrap(), 1);
    }

    #[test]
    fn an_unnamed_reason_is_refused() {
        let root = TempDir::new().unwrap();
        let conn = open(root.path()).unwrap();
        for reason in [DeliveryReason::Held(String::new()), DeliveryReason::Returned("a b".into())] {
            assert!(
                record_delivery_reason_with_conn(&conn, "cas-x", &reason, None, "a", Utc::now()).is_err()
            );
        }
        assert!(
            record_delivery_reason_with_conn(&conn, "", &DeliveryReason::Parked, None, "a", Utc::now()).is_err()
        );
        assert!(DeliveryReason::parse("").is_none());
        assert!(DeliveryReason::parse("stuck").is_none());
        let now = Utc::now();
        assert!(delivery_reasons_in_window(&conn, now - Duration::hours(1), now).unwrap().is_empty());
    }

    #[test]
    fn spans_name_every_minute_and_repeated_polls_add_nothing() {
        let root = TempDir::new().unwrap();
        let conn = open(root.path()).unwrap();
        let start = Utc::now() - Duration::minutes(40);
        let at = |minutes: i64| start + Duration::minutes(minutes);
        for (minutes, reason, detail) in [
            (0, DeliveryReason::Parked, "t1"),
            (1, DeliveryReason::CiPending, "sha"),
            (3, DeliveryReason::CiPending, "sha"),
            (30, DeliveryReason::CiGreen, "sha"),
            (31, DeliveryReason::Landed, "m1"),
        ] {
            record_delivery_reason_with_conn(&conn, "cas-a", &reason, Some(detail), "a", at(minutes)).unwrap();
        }
        let rows = delivery_reasons_in_window(&conn, at(-1), at(32)).unwrap();
        assert_eq!(codes(&rows), ["parked", "ci_pending", "ci_green", "landed"]);
        let minutes: Vec<_> = reason_spans(&rows).iter().map(|s| (s.reason.clone(), s.minutes())).collect();
        assert_eq!(
            minutes,
            [
                ("parked".to_string(), Some(1.0)),
                ("ci_pending".to_string(), Some(29.0)),
                ("ci_green".to_string(), Some(1.0)),
            ]
        );
    }
}
