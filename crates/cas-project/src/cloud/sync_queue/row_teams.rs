//! Which teams hold a row. An edit goes back to them, not to whichever team the
//! project uses now (GH #3000).

use std::collections::BTreeSet;

use rusqlite::{Connection, params};

use crate::cloud::sync_queue::{EntityType, SyncQueue};
use crate::error::CasError;

pub(super) fn record_row_team(
    conn: &Connection,
    entity_type: EntityType,
    entity_id: &str,
    team_id: &str,
    queued_at: Option<&str>,
) -> Result<(), CasError> {
    let owned = matches!(
        entity_type,
        EntityType::Entry | EntityType::Task | EntityType::Rule | EntityType::Skill
    );
    if owned && !team_id.is_empty() {
        conn.execute(
            "INSERT INTO sync_row_teams (entity_type, entity_id, team_id, queued_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT DO UPDATE SET queued_at = COALESCE(excluded.queued_at, queued_at)",
            params![entity_type.as_str(), entity_id, team_id, queued_at],
        )?;
    }
    Ok(())
}

pub(super) fn forget_row_teams(
    conn: &Connection,
    entity_type: EntityType,
    entity_id: &str,
) -> Result<(), CasError> {
    conn.execute(
        "DELETE FROM sync_row_teams WHERE entity_type = ?1 AND entity_id = ?2",
        params![entity_type.as_str(), entity_id],
    )?;
    Ok(())
}

/// Every team known to hold the row: recorded, waiting in its queue, or the
/// task's last route. A preview can read a database without these tables.
pub(super) fn holding_teams(
    conn: &Connection,
    entity_type: EntityType,
    entity_id: &str,
) -> Result<BTreeSet<String>, CasError> {
    let mut teams = BTreeSet::new();
    for sql in [
        "SELECT team_id FROM sync_row_teams WHERE entity_type = ?1 AND entity_id = ?2",
        "SELECT team_id FROM sync_queue WHERE entity_type = ?1 AND entity_id = ?2
            AND operation = 'upsert' AND COALESCE(team_id, '') <> ''",
        "SELECT team_id FROM task_sync_routes WHERE ?1 = 'task' AND entity_id = ?2
            AND COALESCE(team_id, '') <> ''",
    ] {
        let mut stmt = match conn.prepare(sql) {
            Ok(stmt) => stmt,
            Err(error) if error.to_string().contains("no such table") => continue,
            Err(error) => return Err(error.into()),
        };
        for team in stmt.query_map(params![entity_type.as_str(), entity_id], |row| row.get(0))? {
            teams.insert(team?);
        }
    }
    Ok(teams)
}

impl SyncQueue {
    /// The teams a write of this row goes to: those that hold it, including
    /// the team the row itself names, or else the `active` one. A dependency
    /// follows the task it starts from.
    pub(crate) fn upload_teams_on(
        conn: &Connection,
        entity_type: EntityType,
        entity_id: &str,
        row_team: Option<&str>,
        active: Option<&str>,
    ) -> Result<Vec<String>, CasError> {
        let (entity_type, entity_id) = match (entity_type, entity_id.split_once(':')) {
            (EntityType::TaskDependency, Some((from_id, _))) => (EntityType::Task, from_id),
            _ => (entity_type, entity_id),
        };
        let mut teams = holding_teams(conn, entity_type, entity_id)?;
        teams.extend(row_team.filter(|team| !team.is_empty()).map(str::to_owned));
        if teams.is_empty() {
            teams.extend(active.map(str::to_owned));
        }
        Ok(teams.into_iter().collect())
    }

    /// The teams an edit of this task is queued for while `active` is the
    /// project's team.
    pub fn task_upload_teams(&self, task_id: &str, active: &str) -> Result<Vec<String>, CasError> {
        let conn = self.conn.lock().unwrap();
        Self::upload_teams_on(&conn, EntityType::Task, task_id, None, Some(active))
    }

    /// Record that `team_id` holds this row, because a pull from it returned it.
    pub fn record_pulled_row_team(
        &self,
        entity_type: EntityType,
        entity_id: &str,
        team_id: &str,
    ) -> Result<(), CasError> {
        record_row_team(&self.conn.lock().unwrap(), entity_type, entity_id, team_id, None)
    }
}
