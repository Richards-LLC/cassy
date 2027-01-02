//! Atomic outbox repair and scoped revalidation of retained dependency edges.
use crate::cloud::sync_queue::queue_ops::{insert_task_upsert_if_absent, upsert_queue_row};
use crate::cloud::{EntityType, SyncOperation, SyncQueue};
use crate::error::CasError;
use crate::types::Task;
use rusqlite::{OptionalExtension, params};

// Only these explicit safety decisions are intentional parks. Unknown verdicts
// and registration conflicts remain failures, so reporting cannot hide them.
pub(super) const INTENTIONAL_PARK: &str = "COALESCE(last_outcome = 'parked' AND last_reason IN ('unattributed_origin', 'dependency_endpoint_unavailable', 'dependency_endpoint_deleted', 'dependency_endpoint_moved', 'dependency_endpoint_foreign'), 0)";

/// These verdicts can recover only after a fresh scoped inventory and local
/// ownership check. Unknown/permanent server refusals keep their explicit retry.
pub fn dependency_repair_reason(reason: &str) -> bool {
    matches!(reason, "orphan_dependency" | "dependency_endpoint_unavailable"
        | "dependency_endpoint_deleted" | "dependency_endpoint_moved"
        | "dependency_endpoint_foreign")
}

/// SQL predicate over a `sync_queue AS q` row: a dependency edge whose
/// endpoint task still has a pending row in the same scope (cas-9b5d). Push
/// selection leaves these edges out so they cannot fill a batch.
pub(super) const EDGE_AWAITS_PENDING_ENDPOINT: &str = "(q.entity_type = 'task_dependency'
    AND EXISTS (SELECT 1 FROM sync_queue AS endpoint
        WHERE endpoint.entity_type = 'task'
          AND endpoint.team_id = COALESCE(q.team_id, '')
          AND endpoint.retry_count < ?1
          AND endpoint.entity_id IN (
              CASE WHEN json_valid(q.payload) THEN json_extract(q.payload, '$.from_id') END,
              CASE WHEN json_valid(q.payload) THEN json_extract(q.payload, '$.to_id') END)))";

impl SyncQueue {
    pub fn park_intentionally(
        &self,
        id: i64,
        reason: &str,
        max_retries: i32,
    ) -> Result<(), CasError> {
        self.park_intentionally_with_error(id, reason, reason, max_retries)
    }

    /// [`Self::park_intentionally`] with a fuller diagnostic than the bare
    /// reason, so reason-scoped retries can also match the cause it names.
    pub fn park_intentionally_with_error(
        &self,
        id: i64,
        reason: &str,
        error: &str,
        max_retries: i32,
    ) -> Result<(), CasError> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE sync_queue SET last_outcome='parked', last_reason=?2,
            last_error=?5, retry_count=MAX(retry_count,?3), failed_client_version=?4 WHERE id=?1",
            params![
                id,
                reason,
                max_retries,
                super::maintenance::recording_client_version(),
                error
            ],
        )?;
        Ok(())
    }

    /// Classify old client diagnostics even when every row is already terminal
    /// and the push has no pending work. Never infer an origin from this root.
    pub fn classify_unattributed_origin_parks(
        &self,
        team: &str,
        max_retries: i32,
    ) -> Result<(), CasError> {
        let conn = self.conn.lock().unwrap();
        let rows = {
            let mut stmt=conn.prepare("SELECT id,entity_id,payload FROM sync_queue WHERE team_id=?1
                AND entity_type='entry' AND retry_count>=?2 AND last_error='row has no attributable origin_project'")?;
            stmt.query_map(params![team, max_retries], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?
        };
        for (id, entity, payload) in rows {
            if Self::queued_origin(&conn, EntityType::Entry, &entity, payload.as_deref()).is_none()
            {
                conn.execute("UPDATE sync_queue SET last_outcome='parked',last_reason='unattributed_origin' WHERE id=?1",params![id])?;
            }
        }
        Ok(())
    }

    pub fn intentional_park_counts(
        &self,
        team: Option<&str>,
        max_retries: i32,
    ) -> Result<std::collections::BTreeMap<String, usize>, CasError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(&format!(
            "SELECT last_reason,COUNT(*) FROM sync_queue WHERE retry_count>=?1
            AND team_id=?2 AND {INTENTIONAL_PARK} GROUP BY last_reason"
        ))?;
        let rows = stmt.query_map(params![max_retries, team.unwrap_or("")], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? as usize))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Caller holds the task mutation lock while loading endpoint snapshots.
    /// Existing deletes, moves and newer task outbox writes always win. This
    /// transaction either stages the missing tasks and edge, or parks the edge.
    pub fn stage_healed_dependency(
        &self,
        id: &str,
        payload: &str,
        endpoints: &[Task],
        missing: &[Task],
        team: Option<&str>,
        project: &str,
        refusal: Option<&str>,
        max_retries: i32,
    ) -> Result<bool, CasError> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let prior=tx.query_row("SELECT operation,last_reason,last_error FROM sync_queue
            WHERE entity_type='task_dependency' AND entity_id=?1 AND team_id=?2 AND project_id IS NULL",
            params![id,team.unwrap_or("")],|row|Ok((row.get::<_,String>(0)?,row.get::<_,Option<String>>(1)?,row.get::<_,Option<String>>(2)?))).optional()?;
        // A local edit/delete arriving after the pull read the queue wins.
        if prior.as_ref().is_some_and(|(operation, reason, error)| {
            operation != "upsert"
                || !reason.as_deref().is_some_and(|reason| {
                    dependency_repair_reason(reason)
                        && error.as_deref().is_some_and(|error| error.contains(reason))
                })
        }) {
            return Ok(false);
        }
        let mut refusal = refusal.map(str::to_owned);
        for task in endpoints {
            let queued_delete: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sync_queue WHERE entity_type='task'
                AND entity_id=?1 AND team_id=?2 AND operation='delete')",
                params![task.id, team.unwrap_or("")],
                |r| r.get(0),
            )?;
            let moved: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sync_queue WHERE entity_type='task'
                AND entity_id=?1 AND team_id=?2 AND project_id IS NOT NULL AND project_id!=?3)",
                params![task.id, team.unwrap_or(""), project],
                |r| r.get(0),
            )?;
            if queued_delete {
                refusal = Some("dependency_endpoint_deleted".into());
            } else if moved {
                refusal = Some("dependency_endpoint_moved".into());
            }
        }
        for task in missing {
            if let Some(team) = team
                && !Self::upload_teams_on(&tx, EntityType::Task, &task.id, None, Some(team))?
                    .iter().any(|holder| holder == team)
            {
                refusal = Some("dependency_endpoint_foreign".into());
            }
        }
        // Repeated syncs of an unchanged refusal keep the same payload, item
        // ID and creation time. Do not make a stuck item look newly queued.
        if refusal.is_some() && refusal.as_ref() == prior.as_ref().and_then(|(_, reason, _)| reason.as_ref()) {
            return Ok(false);
        }
        if refusal.is_none() {
            for task in missing {
                let body =
                    serde_json::to_string(task).map_err(|e| CasError::Other(e.to_string()))?;
                insert_task_upsert_if_absent(&tx, &task.id, &body, team.unwrap_or(""), project)?;
                let present: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sync_queue WHERE entity_type='task'
                    AND entity_id=?1 AND team_id=?2 AND operation='upsert')",
                    params![task.id, team.unwrap_or("")],
                    |row| row.get(0),
                )?;
                if !present {
                    return Err(CasError::Other(format!(
                        "Could not stage dependency endpoint {}",
                        task.id
                    )));
                }
            }
        }
        upsert_queue_row(
            &tx,
            EntityType::TaskDependency,
            id,
            SyncOperation::Upsert,
            Some(payload),
            team.unwrap_or(""),
            None,
        )?;
        // Clear a prior orphan verdict only after staging its prerequisites.
        tx.execute("UPDATE sync_queue SET last_outcome=?3,last_reason=?4,retry_count=?5,last_error=?4
            WHERE entity_type='task_dependency' AND entity_id=?1 AND team_id=?2 AND project_id IS NULL",
            params![id,team.unwrap_or(""),refusal.as_ref().map(|_|"parked"),refusal,if refusal.is_some(){max_retries}else{0}])?;
        tx.commit()?;
        Ok(refusal.is_none())
    }

    /// Where a dependency edge's endpoint tasks stand in one sync scope's
    /// outbox. Tasks are pushed first; an edge is sent only once neither
    /// endpoint has a queued row left (cas-9b5d). A pending endpoint will be
    /// retried, so the edge waits. A terminally parked endpoint will not be
    /// retried until an operator acts, so waiting on it would hold the edge
    /// in the pending queue forever; the caller parks the edge instead.
    pub fn dependency_endpoint_state(
        &self,
        from: &str,
        to: &str,
        team: &str,
        max_retries: i32,
    ) -> Result<DependencyEndpointState, CasError> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT entity_id, retry_count < ?4,
                    COALESCE(last_reason, last_error, 'parked')
                FROM sync_queue WHERE entity_type='task'
                AND entity_id IN (?1,?2) AND team_id=?3
                ORDER BY retry_count ASC, id ASC LIMIT 1",
                params![from, to, team, max_retries],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, bool>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?;
        Ok(match row {
            None => DependencyEndpointState::Clear,
            Some((_, true, _)) => DependencyEndpointState::Pending,
            Some((endpoint, false, reason)) => {
                DependencyEndpointState::Parked { endpoint, reason }
            }
        })
    }
}

/// Outbox state of a dependency edge's endpoint tasks; see
/// [`SyncQueue::dependency_endpoint_state`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DependencyEndpointState {
    /// Neither endpoint has a queued row: the edge may be sent.
    Clear,
    /// An endpoint row is still pending: the edge waits for it.
    Pending,
    /// Only terminally parked endpoint rows remain.
    Parked { endpoint: String, reason: String },
}
