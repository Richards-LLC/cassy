//! Accepted decision snapshots and deletion fences from a negotiated scope.

use chrono::{DateTime, Datelike, SecondsFormat, Utc};
use rusqlite::{OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::SqliteStore;
use crate::shared_db::{ImmediateTx, lock_connection, with_write_retry};
use crate::{Result, StoreError};

pub(super) const MEMORY_UNNUMBERED_DELETIONS_SCHEMA: &str =
    "CREATE TABLE IF NOT EXISTS memory_unnumbered_deletions (
        owner_id TEXT NOT NULL,
        project_canonical_id TEXT NOT NULL,
        team_id TEXT NOT NULL,
        entry_id TEXT NOT NULL,
        PRIMARY KEY (project_canonical_id, team_id, entry_id, owner_id)
    ) WITHOUT ROWID";

/// Additive schema installed by the migration runner. Ordinary entry reads,
/// indexing and access metadata never use these tables.
pub const MEMORY_REVISION_SCHEMA: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS memory_revisions (
        owner_id TEXT NOT NULL,
        project_canonical_id TEXT NOT NULL,
        team_id TEXT NOT NULL,
        entry_id TEXT NOT NULL,
        revision INTEGER NOT NULL CHECK (revision > 0),
        snapshot TEXT,
        valid_from TEXT,
        effective_until TEXT,
        PRIMARY KEY (owner_id, project_canonical_id, team_id, entry_id, revision),
        CHECK ((snapshot IS NULL AND valid_from IS NULL AND effective_until IS NULL)
            OR (snapshot IS NOT NULL AND valid_from IS NOT NULL))
    ) WITHOUT ROWID",
    "CREATE INDEX IF NOT EXISTS idx_memory_revisions_effective
        ON memory_revisions (owner_id, project_canonical_id, team_id, entry_id,
                             valid_from DESC, revision DESC)
        WHERE snapshot IS NOT NULL",
    "CREATE INDEX IF NOT EXISTS idx_memory_revisions_visibility
        ON memory_revisions (project_canonical_id, team_id, entry_id, revision DESC, owner_id)",
    MEMORY_UNNUMBERED_DELETIONS_SCHEMA,
];

/// Stable entry identity within an authenticated owner/project/team scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryIdentity {
    pub owner_id: String,
    pub project_canonical_id: String,
    pub team_id: Option<String>,
    pub entry_id: String,
}

impl MemoryIdentity {
    fn key(&self) -> Result<[&str; 4]> {
        if self.owner_id.is_empty()
            || self.project_canonical_id.is_empty()
            || self.team_id.as_deref() == Some("")
            || self.entry_id.is_empty()
        {
            return Err(StoreError::Parse("incomplete memory identity".into()));
        }
        Ok([
            &self.owner_id,
            &self.project_canonical_id,
            self.team_id.as_deref().unwrap_or_default(),
            &self.entry_id,
        ])
    }
}

/// Server snapshot, with source IDs pruned when a source is deleted.
/// Revisions use the protocol's decimal strings.
/// An omitted predecessor (or `"0"`) anchors an initial or adopted record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MemoryRevision {
    pub revision: String,
    pub supersedes_revision: Option<String>,
    pub author_id: String,
    pub recorded_at: DateTime<Utc>,
    pub valid_from: DateTime<Utc>,
    pub valid_until: Option<DateTime<Utc>>,
    pub change_reason: Option<String>,
    #[serde(default)]
    pub source_ids: Vec<String>,
    pub data: Map<String, Value>,
}

/// A retained snapshot and its end after permanent replacement caps. An end
/// equal to `snapshot.valid_from` means a higher revision wins at that start.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredMemoryRevision {
    pub snapshot: MemoryRevision,
    pub effective_until: Option<DateTime<Utc>>,
}

// The first four parameters are the same exact key for every operation.
const SCOPE: &str = "(owner_id, project_canonical_id, team_id, entry_id) = (?1, ?2, ?3, ?4)";
pub(super) const VISIBILITY: &str =
    "project_canonical_id = ?2 AND team_id = ?3 AND (?3 <> '' OR owner_id = ?1)";
pub(super) const DELETED_IDS: &str = "SELECT entry_id FROM (
        SELECT owner_id, project_canonical_id, team_id, entry_id
          FROM memory_revisions WHERE snapshot IS NULL
        UNION ALL
        SELECT owner_id, project_canonical_id, team_id, entry_id FROM memory_unnumbered_deletions
    ) WHERE project_canonical_id = ?2 AND team_id = ?3 AND (?3 <> '' OR owner_id = ?1)";

impl SqliteStore {
    /// Accept a server snapshot in the supplied, already authorized scope.
    /// Returns `false` if the replay matches after pruning deleted sources.
    /// Missing predecessors, competing successors, changed payloads and fences conflict.
    pub fn accept_memory_revision(
        &self,
        identity: &MemoryIdentity,
        snapshot: &MemoryRevision,
    ) -> Result<bool> {
        self.write_memory(|tx| accept_revision(tx, identity, snapshot, false))
    }

    /// Resolve the fact effective at `at`. Pass `Utc::now()` for the current fact.
    pub fn memory_revision_at(
        &self,
        identity: &MemoryIdentity,
        at: DateTime<Utc>,
    ) -> Result<Option<StoredMemoryRevision>> {
        let [owner, project, team, id] = identity.key()?;
        let conn = lock_connection(&self.conn)?;
        let candidate = conn
            .query_row(
                &format!(
                    "SELECT snapshot, effective_until FROM memory_revisions
                      WHERE {SCOPE} AND snapshot IS NOT NULL AND valid_from <= ?5
                      ORDER BY valid_from DESC, revision DESC LIMIT 1"
                ),
                params![owner, project, team, id, effective_time(at)?],
                snapshot_columns,
            )
            .optional()?;
        let candidate = candidate.map(decode_snapshot).transpose()?;
        Ok(candidate.filter(|revision| revision.effective_until.is_none_or(|until| at < until)))
    }

    /// Retained snapshots in descending revision order, capped at 100 rows.
    pub fn memory_revision_history(
        &self,
        identity: &MemoryIdentity,
        limit: usize,
    ) -> Result<Vec<StoredMemoryRevision>> {
        let [owner, project, team, id] = identity.key()?;
        let limit = limit.min(100) as i64;
        let conn = lock_connection(&self.conn)?;
        let mut statement = conn.prepare_cached(&format!(
            "SELECT snapshot, effective_until FROM memory_revisions
             WHERE {SCOPE} AND snapshot IS NOT NULL ORDER BY revision DESC LIMIT ?5",
        ))?;
        let rows =
            statement.query_map(params![owner, project, team, id, limit], snapshot_columns)?;
        rows.map(|row| decode_snapshot(row?)).collect()
    }

    /// Apply an authoritative deletion even if its preceding snapshots are
    /// missing locally. Returns `false` for an exact fence replay.
    pub fn delete_memory_revisions(
        &self,
        identity: &MemoryIdentity,
        server_revision: &str,
    ) -> Result<bool> {
        self.write_memory(|tx| delete_revisions(tx, identity, server_revision))
    }

    pub(super) fn write_memory<T>(
        &self,
        write: impl Fn(&rusqlite::Connection) -> Result<T>,
    ) -> Result<T> {
        with_write_retry(|| {
            let conn = lock_connection(&self.conn)?;
            let tx = ImmediateTx::new(&conn)?;
            let result = write(&tx)?;
            tx.commit()?;
            Ok(result)
        })
    }
}

pub(super) fn accept_revision(
    tx: &rusqlite::Connection,
    identity: &MemoryIdentity,
    snapshot: &MemoryRevision,
    page_replay: bool,
) -> Result<bool> {
    let [owner, project, team, id] = identity.key()?;
    if snapshot.author_id != owner {
        return Err(StoreError::Parse(
            "memory snapshot author does not match owner".into(),
        ));
    }
    let revision = revision_number(&snapshot.revision)?;
    let predecessor = snapshot
        .supersedes_revision
        .as_deref()
        .map(revision_number)
        .transpose()?
        .filter(|number| *number != 0);
    if revision == 0
        || predecessor.is_some_and(|number| number >= revision)
        || snapshot
            .valid_until
            .is_some_and(|until| until <= snapshot.valid_from)
    {
        return Err(StoreError::Parse("invalid accepted memory snapshot".into()));
    }
    let valid_from = effective_time(snapshot.valid_from)?;
    let valid_until = snapshot.valid_until.map(effective_time).transpose()?;
    let payload = serde_json::to_string(snapshot)?;

    if has_unnumbered_deletion(tx, [owner, project, team, id])? {
        // A 410 confirms deletion even though the cursor may still encounter
        // earlier snapshots before the authoritative tombstone.
        return if page_replay {
            Ok(false)
        } else {
            Err(StoreError::MemoryRevisionConflict {
                current_revision: None,
            })
        };
    }
    let head = memory_head(tx, [owner, project, team, id])?;
    let current_revision = head.map(|(number, _)| number);
    let conflict = || StoreError::MemoryRevisionConflict { current_revision };
    if let Some((deleted_revision, true)) = head {
        // A delete acknowledgement may arrive before the cursor reaches the
        // tombstone. Older records in that stream cannot restore the entry.
        return if page_replay && revision < deleted_revision {
            Ok(false)
        } else {
            Err(conflict())
        };
    }
    let payload = if snapshot.source_ids.is_empty() {
        std::borrow::Cow::Borrowed(payload.as_str())
    } else {
        std::borrow::Cow::Owned(tx.query_row(
            &format!("SELECT {} FROM (SELECT ?4 AS snapshot)", pruned_sources()),
            params![owner, project, team, payload],
            |row| row.get::<_, String>(0),
        )?)
    };

    if current_revision.is_some_and(|number| revision <= number) {
        let stored: Option<String> = tx
            .query_row(
                &format!("SELECT snapshot FROM memory_revisions WHERE {SCOPE} AND revision = ?5"),
                params![owner, project, team, id, revision],
                |row| row.get(0),
            )
            .optional()?;
        return match stored {
            Some(stored)
                if serde_json::from_str::<MemoryRevision>(&stored)?
                    == serde_json::from_str::<MemoryRevision>(&payload)? =>
            {
                Ok(false)
            }
            _ => Err(conflict()),
        };
    }
    if predecessor != current_revision {
        return Err(conflict());
    }

    // All retained revisions are lower than the incoming revision.
    // Clip earlier and equal starts, then preserve later starts.
    let next_start: Option<String> = tx.query_row(
        &format!(
            "SELECT MIN(valid_from) FROM memory_revisions WHERE {SCOPE}
                  AND snapshot IS NOT NULL AND valid_from > ?5"
        ),
        params![owner, project, team, id, valid_from],
        |row| row.get(0),
    )?;
    let effective_until = valid_until.iter().chain(next_start.iter()).min();
    tx.execute(
        &format!(
            "UPDATE memory_revisions SET effective_until = ?5 WHERE {SCOPE}
                  AND valid_from <= ?5 AND (effective_until IS NULL OR effective_until > ?5)"
        ),
        params![owner, project, team, id, valid_from],
    )?;
    tx.execute(
        "INSERT INTO memory_revisions (owner_id, project_canonical_id, team_id,
                                       entry_id, revision, snapshot, valid_from, effective_until)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            owner,
            project,
            team,
            id,
            revision,
            payload.as_ref(),
            valid_from,
            effective_until
        ],
    )?;
    Ok(true)
}

pub(super) fn delete_revisions(
    tx: &rusqlite::Connection,
    identity: &MemoryIdentity,
    server_revision: &str,
) -> Result<bool> {
    let key @ [owner, project, team, id] = identity.key()?;
    let revision = revision_number(server_revision)?;
    if revision == 0 {
        return Err(StoreError::Parse("invalid memory deletion revision".into()));
    }

    if let Some((current_revision, deleted)) = memory_head(tx, key)? {
        if deleted && revision == current_revision {
            return Ok(false);
        }
        if deleted || revision <= current_revision {
            return Err(StoreError::MemoryRevisionConflict {
                current_revision: Some(current_revision),
            });
        }
    }
    has_unnumbered_deletion(tx, key)?;
    tx.execute(&format!("DELETE FROM memory_revisions WHERE {SCOPE}"), key)?;
    tx.execute(
        &format!("DELETE FROM memory_unnumbered_deletions WHERE {SCOPE}"),
        key,
    )?;
    tx.execute(
        "INSERT INTO memory_revisions (owner_id, project_canonical_id, team_id, entry_id, revision)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![owner, project, team, id, revision],
    )?;
    prune_deleted_source(tx, key)?;
    Ok(true)
}

/// Invalidate confirmed deletion without guessing the server revision.
pub(super) fn confirm_memory_deletion(
    tx: &rusqlite::Connection,
    identity: &MemoryIdentity,
) -> Result<()> {
    let key = identity.key()?;
    if memory_head(tx, key)?.is_some_and(|(_, deleted)| deleted)
        || has_unnumbered_deletion(tx, key)?
    {
        return Ok(());
    }
    tx.execute(
        "INSERT INTO memory_unnumbered_deletions (owner_id, project_canonical_id, team_id, entry_id)
         VALUES (?1, ?2, ?3, ?4)",
        key,
    )?;
    tx.execute(&format!("DELETE FROM memory_revisions WHERE {SCOPE}"), key)?;
    prune_deleted_source(tx, key)
}

fn has_unnumbered_deletion(conn: &rusqlite::Connection, key: [&str; 4]) -> Result<bool> {
    match conn
        .query_row(
            &format!(
                "SELECT owner_id = ?1 FROM memory_unnumbered_deletions
             WHERE {VISIBILITY} AND entry_id = ?4"
            ),
            key,
            |row| row.get::<_, bool>(0),
        )
        .optional()?
    {
        Some(true) => Ok(true),
        None => Ok(false),
        Some(false) => Err(StoreError::MemoryRevisionConflict {
            current_revision: None,
        }),
    }
}

fn prune_deleted_source(tx: &rusqlite::Connection, key: [&str; 4]) -> Result<()> {
    tx.execute(
        &format!(
            "UPDATE memory_revisions SET snapshot = {}
                  WHERE {VISIBILITY} AND snapshot IS NOT NULL AND EXISTS (
                      SELECT 1 FROM json_each(snapshot, '$.source_ids') WHERE value = ?4
                  )",
            pruned_sources(),
        ),
        key,
    )?;
    Ok(())
}

fn pruned_sources() -> String {
    format!(
        "json_set(snapshot, '$.source_ids', (
            SELECT json_group_array(source_id) FROM (
                SELECT source.value AS source_id FROM json_each(snapshot, '$.source_ids') AS source
                 WHERE source.value NOT IN ({DELETED_IDS}) ORDER BY source.key
            )
        ))"
    )
}

fn memory_head(conn: &rusqlite::Connection, key: [&str; 4]) -> Result<Option<(i64, bool)>> {
    let head: Option<(i64, bool, bool)> = conn
        .query_row(
            &format!(
                "SELECT revision, snapshot IS NULL, owner_id = ?1 FROM memory_revisions
                  WHERE {VISIBILITY} AND entry_id = ?4 ORDER BY revision DESC LIMIT 1"
            ),
            key,
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    match head {
        Some((revision, _, false)) => Err(StoreError::MemoryRevisionConflict {
            current_revision: Some(revision),
        }),
        _ => Ok(head.map(|(revision, deleted, _)| (revision, deleted))),
    }
}

fn revision_number(value: &str) -> Result<i64> {
    value
        .parse::<i64>()
        .ok()
        .filter(|number| *number >= 0 && number.to_string() == value)
        .ok_or_else(|| StoreError::Parse("invalid decimal memory revision".into()))
}

fn effective_time(time: DateTime<Utc>) -> Result<String> {
    if !(0..=9999).contains(&time.year()) {
        return Err(StoreError::Parse(
            "memory validity is outside RFC3339 range".into(),
        ));
    }
    // Fixed width and UTC preserve instant order in SQLite, including fractions.
    Ok(time.to_rfc3339_opts(SecondsFormat::Nanos, true))
}

fn snapshot_columns(row: &Row<'_>) -> rusqlite::Result<(String, Option<String>)> {
    Ok((row.get(0)?, row.get(1)?))
}

fn decode_snapshot(
    (snapshot, effective_until): (String, Option<String>),
) -> Result<StoredMemoryRevision> {
    Ok(StoredMemoryRevision {
        snapshot: serde_json::from_str(&snapshot)?,
        effective_until: effective_until
            .map(|value| value.parse())
            .transpose()
            .map_err(|error| {
                StoreError::Parse(format!("invalid stored memory validity: {error}"))
            })?,
    })
}
