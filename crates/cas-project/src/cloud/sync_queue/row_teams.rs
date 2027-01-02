//! Which team owns a row. Its edits and deletes go there, not to whichever team
//! the project uses now (GH #3000).

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use rusqlite::{Connection, Row, ToSql, params};

use crate::cloud::sync_queue::{EntityType, SyncOperation, SyncQueue};
use crate::error::CasError;

/// Strategy of the `sync_conflicts` rows that keep a write no team may get.
pub const TEAM_OWNERSHIP_HELD: &str = "team_ownership_held";

/// Where a write of one row may go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RowTeam {
    Unowned,
    Team(String),
    /// Ownership is contradictory: no team gets the row until it is settled.
    Held,
}

impl RowTeam {
    fn of(teams: BTreeSet<String>) -> Self {
        let mut teams = teams.into_iter();
        match (teams.next(), teams.next()) {
            (None, _) => Self::Unowned,
            (Some(team), None) => Self::Team(team),
            _ => Self::Held,
        }
    }

    pub(crate) fn is(&self, team: &str) -> bool {
        matches!(self, Self::Team(owner) if owner == team)
    }

    pub(crate) fn team(&self) -> Option<&str> {
        match self {
            Self::Team(team) => Some(team),
            _ => None,
        }
    }
}

/// An empty result also stands for a table or column this database lacks: a
/// preview can read an old one, and rules can live in Markdown files.
fn read<T>(
    conn: &Connection,
    sql: &str,
    params: &[&dyn ToSql],
    map: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>, CasError> {
    match conn.prepare(sql) {
        Ok(mut stmt) => Ok(stmt.query_map(params, map)?.collect::<Result<_, _>>()?),
        Err(error) if ["no such table", "no such column"].iter().any(|gap| error.to_string().contains(gap)) => {
            Ok(Vec::new())
        }
        Err(error) => Err(error.into()),
    }
}

/// The team a stored row names, and when the row was created.
fn stored_row(
    conn: &Connection,
    entity_type: EntityType,
    entity_id: &str,
) -> Result<(Option<String>, Option<DateTime<Utc>>), CasError> {
    let (table, created) = match entity_type {
        EntityType::Entry => ("entries", "created"),
        EntityType::Task => ("tasks", "created_at"),
        EntityType::Rule => ("rules", "created"),
        EntityType::Skill => ("skills", "created_at"),
        _ => return Ok((None, None)),
    };
    let sql = format!("SELECT team_id, {created} FROM {table} WHERE id = ?1");
    let row = read(conn, &sql, &[&entity_id], |row| {
        Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<String>>(1)?))
    })?;
    let (team, created) = row.into_iter().next().unwrap_or_default();
    let created = created
        .and_then(|at| DateTime::parse_from_rfc3339(&at).ok())
        .map(|at| at.with_timezone(&Utc));
    Ok((team.filter(|team| !team.is_empty()), created))
}

pub(super) fn record_row_team(
    conn: &Connection,
    entity_type: EntityType,
    entity_id: &str,
    team_id: &str,
    queued_at: Option<&str>,
) -> Result<(), CasError> {
    let tracked = matches!(
        entity_type,
        EntityType::Entry
            | EntityType::Task
            | EntityType::Rule
            | EntityType::Skill
            | EntityType::TaskDependency
    );
    if tracked && !team_id.is_empty() {
        conn.execute(
            "INSERT INTO sync_row_teams (entity_type, entity_id, team_id, queued_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT DO UPDATE SET collides = 0, queued_at =
                NULLIF(MAX(COALESCE(queued_at, ''), COALESCE(excluded.queued_at, '')), '')",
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
        "DELETE FROM sync_row_teams WHERE entity_type = ?1 AND entity_id = ?2 AND collides = 0",
        params![entity_type.as_str(), entity_id],
    )?;
    Ok(())
}

/// The team that owns the row: the one the row names, its task route and its
/// recorded owner must agree. Only without any of them does an upload still
/// waiting from an older build count.
fn row_owner(
    conn: &Connection,
    entity_type: EntityType,
    entity_id: &str,
    row_team: Option<&str>,
) -> Result<RowTeam, CasError> {
    let kind = entity_type.as_str();
    let team = |row: &Row<'_>| row.get::<_, String>(0);
    let mut teams: BTreeSet<String> = row_team.filter(|team| !team.is_empty()).map(str::to_owned).into_iter().collect();
    teams.extend(stored_row(conn, entity_type, entity_id)?.0);
    teams.extend(read(
        conn,
        "SELECT team_id FROM sync_row_teams WHERE entity_type = ?1 AND entity_id = ?2 AND collides = 0",
        &[&kind, &entity_id],
        team,
    )?);
    if entity_type == EntityType::Task {
        teams.extend(read(
            conn,
            "SELECT team_id FROM task_sync_routes WHERE entity_id = ?1 AND COALESCE(team_id, '') <> ''",
            &[&entity_id],
            team,
        )?);
    }
    if teams.is_empty() {
        teams.extend(read(
            conn,
            "SELECT team_id FROM sync_queue WHERE entity_type = ?1 AND entity_id = ?2
                AND operation = 'upsert' AND COALESCE(team_id, '') <> ''",
            &[&kind, &entity_id],
            team,
        )?);
    }
    Ok(RowTeam::of(teams))
}

/// The teams this project had used, when the row is older than the record of
/// row teams.
fn teams_before_record(
    conn: &Connection,
    entity_type: EntityType,
    entity_id: &str,
) -> Result<BTreeSet<String>, CasError> {
    let Some(created) = stored_row(conn, entity_type, entity_id)?.1 else { return Ok(BTreeSet::new()) };
    let teams = read(
        conn,
        "SELECT team_id FROM sync_row_teams WHERE entity_type = 'store' AND team_id <> '' AND queued_at > ?1",
        &[&created.to_rfc3339()],
        |row| row.get(0),
    )?;
    Ok(teams.into_iter().collect())
}

impl SyncQueue {
    /// The one decision for every team write: the row's owner, or else the
    /// `active` team. A dependency follows the task it starts from.
    pub(crate) fn upload_team_on(
        conn: &Connection,
        entity_type: EntityType,
        entity_id: &str,
        row_team: Option<&str>,
        active: Option<&str>,
    ) -> Result<RowTeam, CasError> {
        let (entity_type, entity_id) = match (entity_type, entity_id.split_once(':')) {
            (EntityType::TaskDependency, Some((from_id, _))) => (EntityType::Task, from_id),
            _ => (entity_type, entity_id),
        };
        let owner = row_owner(conn, entity_type, entity_id, row_team)?;
        if owner != RowTeam::Unowned {
            return Ok(owner);
        }
        let mut teams = teams_before_record(conn, entity_type, entity_id)?;
        if teams.is_empty() {
            teams.extend(active.map(str::to_owned));
        }
        let target = RowTeam::of(teams);
        let collides = !read(
            conn,
            "SELECT 1 FROM sync_row_teams WHERE entity_type = ?1 AND entity_id = ?2 AND team_id = ?3 AND collides = 1",
            &[&entity_type.as_str(), &entity_id, &target.team()],
            |_| Ok(()),
        )?
        .is_empty();
        Ok(if collides { RowTeam::Held } else { target })
    }

    /// The team an edit of this task is queued for while `active` is the
    /// project's team, or `None` while its ownership is contradictory.
    pub fn task_upload_team(&self, task_id: &str, active: &str) -> Result<Option<String>, CasError> {
        let conn = self.conn.lock().unwrap();
        let target = Self::upload_team_on(&conn, EntityType::Task, task_id, None, Some(active))?;
        Ok(target.team().map(str::to_owned))
    }

    /// Whether another team owns this row, so a pull from `team_id` must not
    /// replace it.
    pub fn owned_by_another_team(
        &self,
        entity_type: EntityType,
        entity_id: &str,
        team_id: &str,
    ) -> Result<bool, CasError> {
        let owner = row_owner(&self.conn.lock().unwrap(), entity_type, entity_id, None)?;
        Ok(owner != RowTeam::Unowned && !owner.is(team_id))
    }

    /// Record that `team_id` owns this row, because its copy was saved here.
    pub fn record_pulled_row_team(
        &self,
        entity_type: EntityType,
        entity_id: &str,
        team_id: &str,
    ) -> Result<(), CasError> {
        record_row_team(&self.conn.lock().unwrap(), entity_type, entity_id, team_id, None)
    }

    /// Record that `team_id` holds a different row under this id: one created
    /// at another time than the local row. It never makes the team an owner.
    pub fn record_row_collision(
        &self,
        entity_type: EntityType,
        entity_id: &str,
        team_id: &str,
        created: DateTime<Utc>,
    ) -> Result<(), CasError> {
        let conn = self.conn.lock().unwrap();
        let local = stored_row(&conn, entity_type, entity_id)?.1;
        if local.is_some_and(|local| (local - created).num_milliseconds().abs() >= 1000) {
            conn.execute(
                "INSERT INTO sync_row_teams (entity_type, entity_id, team_id, collides) VALUES (?1, ?2, ?3, 1)
                 ON CONFLICT DO NOTHING",
                params![entity_type.as_str(), entity_id, team_id],
            )?;
        }
        Ok(())
    }

    /// Before a push to `team_id`: park each waiting write whose row that team
    /// may not get, and record the others with the time they were queued, which
    /// an older build did not.
    pub fn settle_waiting_team_rows(&self, team_id: &str, max_retries: i32) -> Result<(), CasError> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let waiting = tx
            .prepare(
                "SELECT id, entity_type, entity_id, operation, created_at FROM sync_queue
                 WHERE team_id = ?1 AND retry_count < ?2
                   AND entity_type IN ('entry', 'task', 'rule', 'skill', 'task_dependency')",
            )?
            .query_map(params![team_id, max_retries], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?, row.get::<_, String>(4)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (id, kind, entity_id, operation, queued_at) in waiting {
            let Some(entity_type) = EntityType::parse(&kind) else { continue };
            if !Self::upload_team_on(&tx, entity_type, &entity_id, None, Some(team_id))?.is(team_id) {
                tx.execute(
                    "UPDATE sync_queue SET last_outcome = 'parked', last_reason = ?2, last_error = ?2,
                        retry_count = MAX(retry_count, ?3) WHERE id = ?1",
                    params![id, TEAM_OWNERSHIP_HELD, max_retries],
                )?;
            } else if operation == SyncOperation::Upsert.as_str() {
                record_row_team(&tx, entity_type, &entity_id, team_id, Some(&queued_at))?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Save once, when this store starts to record row teams, which teams it
    /// used before: the rows it already holds can only belong to one of those.
    pub(super) fn start_row_team_record(&self, conn: &Connection) -> Result<(), CasError> {
        let started: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sync_row_teams WHERE entity_type = 'store')", [], |row| row.get(0),
        )?;
        if !started {
            conn.execute(
                "INSERT OR IGNORE INTO sync_row_teams (entity_type, entity_id, team_id, queued_at)
                 SELECT 'store', '', substr(team || '_', 1, instr(team || '_', '_') - 1), ?1 FROM (
                    SELECT '' AS team
                    UNION SELECT substr(key, 19) FROM sync_metadata WHERE substr(key, 1, 18) = 'last_team_pull_at_'
                    UNION SELECT team_id FROM task_sync_routes WHERE COALESCE(team_id, '') <> '')",
                [Utc::now().to_rfc3339()],
            )?;
        }
        Ok(())
    }
}
