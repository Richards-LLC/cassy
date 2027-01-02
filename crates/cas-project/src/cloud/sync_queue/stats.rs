use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

use chrono::{DateTime, Utc};

use crate::cloud::sync_queue::{
    EntityType, PendingByType, QueueHealth, QueueStats, QueuedSync, SyncConflictRecord, SyncQueue,
};
use crate::error::CasError;

/// A local change that waits in the upload queue.
#[derive(Debug, Clone)]
pub struct WaitingEdit {
    pub entity_type: String,
    pub entity_id: String,
    /// Empty for the personal queue.
    pub team_id: String,
    /// Why Cloud refused it last.
    pub reason: Option<String>,
    pub project_id: Option<String>,
}

/// Leaves out a personal upload whose edit the team in parameter `team` has.
fn not_delivered(team: &str) -> String {
    format!(
        "NOT (team_id = '' AND EXISTS (SELECT 1 FROM sync_metadata
            WHERE key = 'team_delivery_ack:' || sync_queue.id
              AND json_extract(value, '$.team_id') = {team}
              AND replace(json_extract(value, '$.created_at'), 'Z', '+00:00') = sync_queue.created_at))"
    )
}

impl SyncQueue {
    /// Personal rows retained while a project routes team-visible rows only
    /// to its team. Includes retry-exhausted rows so the held count is honest.
    pub fn personal_row_count(&self) -> Result<usize, CasError> {
        let conn = self.conn.lock().unwrap();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sync_queue WHERE team_id = ''",
            [],
            |row| row.get(0),
        )?;
        Ok(count as usize)
    }

    /// Get items grouped by entity type for batched sync.
    pub fn pending_by_type(
        &self,
        limit: usize,
        max_retries: i32,
    ) -> Result<PendingByType, CasError> {
        let items = self.pending(limit, max_retries)?;
        Ok(Self::group_pending_items(items))
    }

    /// The next personal push batch, grouped for the syncer: pending rows
    /// minus edges still waiting on a pending endpoint task (cas-9b5d).
    pub fn pushable_pending_by_type(
        &self,
        entity_type: Option<EntityType>,
        limit: usize,
        max_retries: i32,
    ) -> Result<PendingByType, CasError> {
        let items = self.pushable_pending_for_entity_type(entity_type, limit, max_retries)?;
        Ok(Self::group_pending_items(items))
    }

    /// Get personal pending items for one entity type, grouped for the syncer.
    pub fn pending_by_type_for_entity(
        &self,
        entity_type: EntityType,
        limit: usize,
        max_retries: i32,
    ) -> Result<PendingByType, CasError> {
        let items = self.pending_for_entity_type(Some(entity_type), limit, max_retries)?;
        Ok(Self::group_pending_items(items))
    }

    /// Get items grouped by entity type for a specific team.
    pub fn pending_by_type_for_team(
        &self,
        team_id: &str,
        limit: usize,
        max_retries: i32,
    ) -> Result<PendingByType, CasError> {
        let items = self.pending_for_team(team_id, limit, max_retries)?;
        Ok(Self::group_pending_items(items))
    }

    /// Get queue statistics.
    pub fn stats(&self, max_retries: i32) -> Result<QueueStats, CasError> {
        let conn = self.conn.lock().unwrap();

        let total: i64 = conn.query_row("SELECT COUNT(*) FROM sync_queue", [], |row| row.get(0))?;

        let pending: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sync_queue WHERE retry_count < ?1",
            params![max_retries],
            |row| row.get(0),
        )?;

        let failed: i64 = conn.query_row(
            &format!("SELECT COUNT(*) FROM sync_queue WHERE retry_count >= ?1 AND NOT {}",super::dependency_repair::INTENTIONAL_PARK),
            params![max_retries],
            |row| row.get(0),
        )?;

        let mut by_type = HashMap::new();
        let mut stmt =
            conn.prepare("SELECT entity_type, COUNT(*) FROM sync_queue GROUP BY entity_type")?;
        let rows = stmt.query_map([], |row| {
            let entity_type: String = row.get(0)?;
            let count: i64 = row.get(1)?;
            Ok((entity_type, count as usize))
        })?;

        for row in rows {
            let (entity_type, count) = row?;
            by_type.insert(entity_type, count);
        }

        // oldest_item reports the head of the *pending* queue (retry_count <
        // max_retries) so that parked/failed items don't hold oldest_item
        // frozen after the poison-head fix (defect B / cas-8dd8).
        let oldest_item: Option<String> = conn
            .query_row(
                "SELECT created_at FROM sync_queue WHERE retry_count < ?1 ORDER BY created_at ASC LIMIT 1",
                params![max_retries],
                |row| row.get(0),
            )
            .optional()?;

        let mut parked_stmt=conn.prepare(&format!("SELECT last_reason,COUNT(*) FROM sync_queue WHERE retry_count>=?1 AND {} GROUP BY last_reason",super::dependency_repair::INTENTIONAL_PARK))?;
        let parked_by_reason=parked_stmt.query_map(params![max_retries],|row|Ok((row.get::<_,String>(0)?,row.get::<_,i64>(1)? as usize)))?.collect::<Result<_,_>>()?;
        Ok(QueueStats {
            total: total as usize,
            pending: pending as usize,
            failed: failed as usize,
            parked_by_reason,
            by_type,
            oldest_item,
        })
    }

    /// Capture the queue facts needed to detect a stalled cloud push path.
    pub fn health(&self, max_retries: i32, now: DateTime<Utc>) -> Result<QueueHealth, CasError> {
        let conn = self.conn.lock().unwrap();
        let pending: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sync_queue WHERE retry_count < ?1",
            params![max_retries],
            |row| row.get(0),
        )?;
        let oldest_item_text: Option<String> = conn
            .query_row(
                "SELECT created_at FROM sync_queue WHERE retry_count < ?1 ORDER BY created_at ASC LIMIT 1",
                params![max_retries],
                |row| row.get(0),
            )
            .optional()?;
        let oldest_item = oldest_item_text
            .as_deref()
            .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
            .map(|value| value.with_timezone(&Utc));
        let last_error: Option<String> = conn
            .query_row(
                "SELECT last_error FROM sync_queue WHERE last_error IS NOT NULL ORDER BY id DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        let has_conflict_table: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'sync_conflicts')",
            [],
            |row| row.get(0),
        )?;
        let unreviewed_conflicts = if has_conflict_table {
            conn.query_row("SELECT COUNT(*) FROM sync_conflicts", [], |row| {
                row.get::<_, i64>(0)
            })? as usize
        } else {
            0
        };

        Ok(QueueHealth {
            pending: pending as usize,
            oldest_age_secs: oldest_item.map(|created_at| (now - created_at).num_seconds().max(0)),
            oldest_item,
            last_error,
            unreviewed_conflicts,
        })
    }

    /// Persist a full local row before a pull replaces or merges it.
    ///
    /// `local_revision`/`remote_revision` are the server revisions the decision
    /// was made on. Both are `None` when the conflict was settled on the
    /// timestamp path, which is a real and legitimate state — an operator
    /// auditing the journal has to be able to tell the two regimes apart.
    pub fn record_conflict(
        &self,
        entity_type: &str,
        entity_id: &str,
        discarded_row_json: &str,
        winner_side: &str,
        strategy: &str,
        local_revision: Option<i64>,
        remote_revision: Option<i64>,
    ) -> Result<(), CasError> {
        // One atomic statement also deduplicates writers on other connections.
        // Preserve every distinct state and verdict; repeats retain their
        // original observation time rather than extending retention. The same
        // discarded state under a newer revision pair is a re-echo of one
        // conflict, not new evidence (cas-258e: 22 GB of identical rows).
        // Lifecycle guards and id clashes have a latest-state consumer: A -> B -> A must
        // publish A again, while A -> A is still a duplicate.
        Self::record_conflict_on(
            &self.conn.lock().unwrap(), entity_type, entity_id, discarded_row_json, winner_side, strategy,
            local_revision, remote_revision,
        )
    }

    /// Keep a write that no team may get, as `cas cloud conflicts` shows it.
    pub(super) fn journal_held_write(
        conn: &Connection,
        entity_type: EntityType,
        entity_id: &str,
        payload: Option<&str>,
    ) -> Result<(), CasError> {
        let delete = serde_json::json!({ "id": entity_id, "operation": "delete" }).to_string();
        Self::record_conflict_on(
            conn, entity_type.as_str(), entity_id, payload.unwrap_or(&delete), "local",
            super::TEAM_OWNERSHIP_HELD, None, None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn record_conflict_on(
        conn: &Connection,
        entity_type: &str,
        entity_id: &str,
        discarded_row_json: &str,
        winner_side: &str,
        strategy: &str,
        local_revision: Option<i64>,
        remote_revision: Option<i64>,
    ) -> Result<(), CasError> {
        let digest: [u8; 32] = Sha256::digest(discarded_row_json.as_bytes()).into();
        conn.execute(
            "INSERT INTO sync_conflicts (entity_type, entity_id, discarded_row_json, winner_side, strategy, resolved_at, local_revision, remote_revision)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8
             WHERE NOT EXISTS (SELECT 1 FROM sync_conflicts
                 WHERE entity_type=?1 AND entity_id=?2
                   AND winner_side=?4 AND strategy=?5
                   AND ((discarded_body_digest IS NULL AND discarded_row_json=?3)
                     OR (?5 NOT IN ('task_lifecycle_guard', 'pull_id_collision') AND discarded_body_digest=?9))
                   AND (?5 NOT IN ('task_lifecycle_guard', 'pull_id_collision') OR id = (
                       SELECT MAX(id) FROM sync_conflicts
                       WHERE entity_type=?1 AND entity_id=?2 AND strategy=?5)))",
            rusqlite::params![entity_type, entity_id, discarded_row_json, winner_side, strategy, Utc::now().to_rfc3339(), local_revision, remote_revision, digest.as_slice()],
        )?;
        if conn.changes() > 0 {
            trim_entity_conflicts(conn, entity_type, entity_id)?;
        }
        Ok(())
    }

    /// Whether this machine still has a local queued mutation for the row.
    pub fn has_pending_entity_change(
        &self,
        entity_type: EntityType,
        entity_id: &str,
    ) -> Result<bool, CasError> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM sync_queue WHERE entity_type = ?1 AND entity_id = ?2)",
            params![entity_type.as_str(), entity_id],
            |row| row.get(0),
        )?)
    }

    /// Every queued upload and deletion that the pulled scope (`team`, or
    /// personal) has not received, by the rule of [`Self::waiting_since`].
    pub fn waiting_edits(&self, team: Option<&str>) -> Result<Vec<WaitingEdit>, CasError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(&format!(
            "SELECT entity_type, entity_id, COALESCE(team_id, ''), last_reason,
                    COALESCE(project_id, CASE WHEN json_valid(payload)
                        THEN json_extract(payload, '$.origin_project') END)
             FROM sync_queue WHERE {} ORDER BY id",
            not_delivered("?1"),
        ))?;
        let rows = stmt.query_map(params![team], |row| {
            Ok(WaitingEdit {
                entity_type: row.get(0)?,
                entity_id: row.get(1)?,
                team_id: row.get(2)?,
                reason: row.get(3)?,
                project_id: row.get(4)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// When the newest local edit of this row that the pulled scope (`team`, or
    /// personal) has not received was made; `None` when nothing waits. Counts
    /// uploads that failed, back off or were given up: those edits exist nowhere
    /// else. Not counted in a team pull: a personal upload whose edit the team
    /// received (its `team_delivery` receipt has the same queue time). It stays
    /// queued for when the project leaves its team. A pull that replaces an
    /// entry, rule or skill drops its uploads. A task's stays, for the notes
    /// it may still hold; the task then has Cloud's time, not an edit's.
    pub fn waiting_since(
        &self,
        entity_type: EntityType,
        entity_id: &str,
        team: Option<&str>,
    ) -> Result<Option<chrono::DateTime<Utc>>, CasError> {
        let conn = self.conn.lock().unwrap();
        let at: Option<String> = conn.query_row(
            &format!(
                "SELECT MAX(created_at) FROM sync_queue
                 WHERE entity_type = ?1 AND entity_id = ?2 AND operation = 'upsert' AND {}",
                not_delivered("?3"),
            ),
            params![entity_type.as_str(), entity_id, team],
            |row| row.get(0),
        )?;
        at.map(|at| {
            chrono::DateTime::parse_from_rfc3339(&at).map(|at| at.with_timezone(&Utc)).map_err(|error| {
                CasError::Other(format!("unreadable upload time {at:?} of {entity_id}: {error}"))
            })
        })
        .transpose()
    }

    pub fn list_conflicts(&self, limit: usize) -> Result<Vec<SyncConflictRecord>, CasError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, entity_type, entity_id, discarded_row_json, winner_side, strategy, resolved_at, local_revision, remote_revision FROM sync_conflicts ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |row| {
            Ok(SyncConflictRecord {
                id: row.get(0)?,
                entity_type: row.get(1)?,
                entity_id: row.get(2)?,
                discarded_row_json: row.get(3)?,
                winner_side: row.get(4)?,
                strategy: row.get(5)?,
                resolved_at: row.get(6)?,
                local_revision: row.get(7)?,
                remote_revision: row.get(8)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn task_lifecycle_conflict(&self, id: i64) -> Result<Option<String>, CasError> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.query_row(
            "SELECT discarded_row_json FROM sync_conflicts AS candidate
             WHERE id = ?1 AND entity_type = 'task' AND strategy = 'task_lifecycle_guard'
               AND discarded_body_digest IS NULL
               AND id = (SELECT MAX(id) FROM sync_conflicts WHERE entity_type = 'task'
                 AND entity_id = candidate.entity_id AND strategy IN (
                    'task_lifecycle_guard', 'parked_retarget_keep_local', 'parked_retarget_accept_peer'))",
            [id],
            |row| row.get(0),
        ).optional()?)
    }

    pub fn kept_parked_retarget(&self, id: &str) -> Result<Option<String>, CasError> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.query_row(
            "SELECT discarded_row_json FROM sync_conflicts WHERE entity_type = 'task'
             AND entity_id = ?1 AND strategy = 'parked_retarget_keep_local'
             ORDER BY id DESC LIMIT 1",
            [id],
            |row| row.get(0),
        ).optional()?)
    }

    /// Latest lifecycle guard per task, without a recent-history limit that
    /// could hide a still-protected delivery behind unrelated conflicts.
    pub fn latest_task_lifecycle_conflicts(&self) -> Result<Vec<(String, String)>, CasError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT entity_id, discarded_row_json FROM sync_conflicts
             WHERE id IN (
                 SELECT MAX(id) FROM sync_conflicts
                 WHERE entity_type = 'task' AND strategy = 'task_lifecycle_guard'
                 GROUP BY entity_id
             ) AND discarded_body_digest IS NULL ORDER BY id",
        )?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Local task ids that a different pulled task also uses, most recent
    /// first, each with that task's title. Pass an id to read only that one.
    ///
    /// Reads the newest row parked as a
    /// [`PULL_ID_COLLISION`](crate::cloud::PULL_ID_COLLISION) and the newest
    /// terminal guard, which is where a clash landed before cas-b885. Each is
    /// compared with the local task as it is now, so a pair that no longer
    /// differs is left out.
    pub fn pull_id_collisions(&self, id: Option<&str>) -> Result<Vec<(String, String)>, CasError> {
        let conn = self.conn.lock().unwrap();
        let one = if id.is_some() { "AND c.entity_id = ?2" } else { "AND ?2 IS NULL" };
        let mut stmt = conn.prepare(&format!(
            "SELECT c.entity_id, c.strategy, c.discarded_row_json, t.title, t.created_at
             FROM sync_conflicts AS c JOIN tasks AS t ON t.id = c.entity_id
             WHERE c.id IN (SELECT MAX(id) FROM sync_conflicts AS c
                 WHERE c.entity_type = 'task' AND c.strategy IN (?1, 'terminal_status_guard') {one}
                 GROUP BY c.entity_id, c.strategy)
             ORDER BY c.id DESC"
        ))?;
        let rows = stmt.query_map(params![super::PULL_ID_COLLISION, id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
        })?;
        let mut seen = std::collections::HashSet::new();
        let mut found = Vec::new();
        for row in rows {
            let (id, strategy, body, title, created): (String, String, String, String, String) = row?;
            let body: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
            let parked = strategy == super::PULL_ID_COLLISION;
            let peer = &body[if parked { "row" } else { "rejected_remote" }];
            let peer_title = peer["title"].as_str().unwrap_or("(untitled)");
            let at = |raw: &str| DateTime::parse_from_rfc3339(raw).ok().map(|at| at.to_utc());
            let clash = if parked {
                peer_title != title
            } else {
                at(&created).zip(peer["created_at"].as_str().and_then(at)).is_some_and(
                    |(local, remote)| super::is_task_id_clash((&title, local), (peer_title, remote)),
                )
            };
            // A parked row is the verdict on its pair, even when it says the
            // two now match. A guard for the same task says nothing.
            if (clash || parked) && seen.insert(id.clone()) && clash {
                found.push((id, peer_title.to_string()));
            }
        }
        Ok(found)
    }

    /// Opaque folded-memory IDs with retained conflict copies, newest first.
    pub fn memory_fold_conflict_ids(&self) -> Result<Vec<String>, CasError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT entity_id FROM sync_conflicts WHERE entity_type = ?1 AND strategy = ?2
             GROUP BY entity_id ORDER BY MAX(id) DESC",
        )?;
        let rows = stmt.query_map(
            params![EntityType::Entry.as_str(), super::MEMORY_FOLD_CONFLICT],
            |row| row.get::<_, String>(0),
        )?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn unreviewed_conflict_count(&self) -> Result<usize, CasError> {
        let conn = self.conn.lock().unwrap();
        Ok(
            conn.query_row("SELECT COUNT(*) FROM sync_conflicts", [], |row| {
                row.get::<_, i64>(0)
            })? as usize,
        )
    }

    /// Age one batch of discarded bodies, leaving the journal rows in place.
    /// `resolved_at` records observation time even for parked pulls. Age only
    /// known settlements and guards superseded by a newer guard. The latest
    /// guard and keep-local decision are inputs to later pulls. A guard that
    /// holds an id clash is what [`Self::pull_id_collisions`] reports.
    pub fn age_resolved_conflict_bodies(&self, now: DateTime<Utc>) -> Result<usize, CasError> {
        let conn = self.conn.lock().unwrap();
        let cutoff = (now - chrono::Duration::days(30)).to_rfc3339();
        let tx = cas_store::shared_db::ImmediateTx::new(&conn)?;
        let aged = {
            let mut candidates = tx.prepare(
                "SELECT candidate.id, candidate.discarded_row_json FROM sync_conflicts AS candidate
                WHERE julianday(candidate.resolved_at) < julianday(?1)
                  AND candidate.winner_side <> 'parked'
                  AND candidate.discarded_body_digest IS NULL
                  AND (candidate.strategy IN (
                      'entry_id_collision_rekey', 'local_wins', 'notes_union', 'owner_wins',
                      'parked_retarget_accept_peer', 'receipted_terminal', 'remote_wins',
                      'revision_settlement', 'terminal_status_guard', 'timestamp_lww',
                      'unattributed_rule_keeps_local', 'unsent_edit_kept'
                  ) OR (candidate.entity_type = 'task' AND candidate.strategy = 'task_lifecycle_guard'
                    AND EXISTS (
                        SELECT 1 FROM sync_conflicts AS newer
                        WHERE newer.entity_type = candidate.entity_type
                          AND newer.entity_id = candidate.entity_id
                          AND newer.strategy = candidate.strategy AND newer.id > candidate.id
                    )))
                  AND NOT COALESCE(candidate.strategy = 'terminal_status_guard'
                    AND json_extract(candidate.discarded_row_json, '$.local.title')
                        <> json_extract(candidate.discarded_row_json, '$.rejected_remote.title')
                    AND abs(julianday(json_extract(candidate.discarded_row_json, '$.local.created_at'))
                        - julianday(json_extract(candidate.discarded_row_json, '$.rejected_remote.created_at')))
                        * 86400 > 1, 0)
                ORDER BY candidate.resolved_at LIMIT 256",
            )?;
            let rows = candidates.query_map([cutoff], |row| {
                let id: i64 = row.get(0)?;
                let body: String = row.get(1)?;
                let digest = <[u8; 32]>::from(Sha256::digest(body.as_bytes()));
                Ok((id, digest))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut update = tx.prepare(
            "UPDATE sync_conflicts SET discarded_row_json = '', discarded_body_digest = ?2
             WHERE id = ?1",
        )?;
        for (id, digest) in &aged {
            update.execute(params![id, digest.as_slice()])?;
        }
        drop(update);
        tx.commit()?;
        Ok(aged.len())
    }

    pub fn prune_conflicts(&self, older_than_days: i64) -> Result<usize, CasError> {
        let conn = self.conn.lock().unwrap();
        let cutoff = Utc::now() - chrono::Duration::days(older_than_days);
        Ok(conn.execute(
            "DELETE FROM sync_conflicts WHERE resolved_at <= ?1",
            params![cutoff.to_rfc3339()],
        )?)
    }

    fn group_pending_items(items: Vec<QueuedSync>) -> PendingByType {
        let mut grouped = PendingByType::default();
        for item in items {
            match item.entity_type {
                EntityType::Entry => grouped.entries.push(item),
                EntityType::Task => grouped.tasks.push(item),
                EntityType::Rule => grouped.rules.push(item),
                EntityType::Skill => grouped.skills.push(item),
                EntityType::Session => grouped.sessions.push(item),
                EntityType::Verification => grouped.verifications.push(item),
                EntityType::Event => grouped.events.push(item),
                EntityType::Prompt => grouped.prompts.push(item),
                EntityType::FileChange => grouped.file_changes.push(item),
                EntityType::CommitLink => grouped.commit_links.push(item),
                EntityType::Agent => grouped.agents.push(item),
                EntityType::Worktree => grouped.worktrees.push(item),
                EntityType::TaskDependency => grouped.task_dependencies.push(item),
                EntityType::KnowledgePage => grouped.knowledge_pages.push(item),
            }
        }
        grouped
    }
}

/// Bound one entity's journal after a new row (cas-3ade): keep its newest
/// [`super::SYNC_CONFLICTS_KEPT_PER_ENTITY`] rows and the newest row of each strategy,
/// which the lifecycle guard, collision and fold readers consume.
fn trim_entity_conflicts(
    conn: &rusqlite::Connection,
    entity_type: &str,
    entity_id: &str,
) -> Result<usize, CasError> {
    Ok(conn.execute(
        "DELETE FROM sync_conflicts WHERE entity_type = ?1 AND entity_id = ?2
           AND id NOT IN (SELECT id FROM sync_conflicts
               WHERE entity_type = ?1 AND entity_id = ?2 ORDER BY id DESC LIMIT ?3)
           AND id NOT IN (SELECT MAX(id) FROM sync_conflicts
               WHERE entity_type = ?1 AND entity_id = ?2 GROUP BY strategy)",
        params![
            entity_type,
            entity_id,
            crate::cloud::sync_queue::SYNC_CONFLICTS_KEPT_PER_ENTITY as i64
        ],
    )?)
}
