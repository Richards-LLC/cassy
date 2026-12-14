//! SQLite state for a negotiated memory scope. Pages, cursors and deletions
//! share one transaction. Drafts are never visible to accepted-memory readers.

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use super::SqliteStore;
use super::memory_revisions::{
    DELETED_IDS, MEMORY_UNNUMBERED_DELETIONS_SCHEMA, VISIBILITY, accept_revision,
    confirm_memory_deletion, delete_revisions,
};
use crate::shared_db::lock_connection;
use crate::{MemoryIdentity, MemoryRevision, Result, StoreError};

pub const MEMORY_SYNC_SCHEMA: &[&str] = &[
    // Upgrades can already have migration 311 without this table.
    MEMORY_UNNUMBERED_DELETIONS_SCHEMA,
    "CREATE TABLE IF NOT EXISTS memory_sync_scopes (
        owner_id TEXT NOT NULL,
        project_canonical_id TEXT NOT NULL,
        team_id TEXT NOT NULL,
        viewer_id TEXT NOT NULL,
        auth_fingerprint TEXT NOT NULL,
        endpoint_fingerprint TEXT NOT NULL,
        generation INTEGER NOT NULL,
        authorized INTEGER NOT NULL CHECK (authorized IN (0, 1)),
        cursor TEXT,
        PRIMARY KEY (owner_id, project_canonical_id, team_id)
    ) WITHOUT ROWID",
    "CREATE TABLE IF NOT EXISTS memory_sync_drafts (
        seq INTEGER PRIMARY KEY,
        viewer_id TEXT NOT NULL,
        project_canonical_id TEXT NOT NULL,
        team_id TEXT NOT NULL,
        mutation_id TEXT NOT NULL,
        entry_id TEXT NOT NULL,
        payload TEXT NOT NULL,
        rejection TEXT,
        UNIQUE (viewer_id, project_canonical_id, team_id, mutation_id)
    )",
];

/// Viewer is the Cloud account. In a team, accepted records retain each
/// author's own identity while the cache belongs to the authenticated viewer.
#[derive(Clone, Debug)]
pub struct MemorySyncScope {
    pub viewer_id: String,
    pub auth_fingerprint: String,
    pub endpoint_fingerprint: String,
    pub project_canonical_id: String,
    pub team_id: Option<String>,
}

impl MemorySyncScope {
    fn key(&self) -> Result<[&str; 3]> {
        if self.viewer_id.is_empty()
            || self.auth_fingerprint.is_empty()
            || self.endpoint_fingerprint.is_empty()
            || self.project_canonical_id.is_empty()
            || self.team_id.as_deref() == Some("")
        {
            return Err(StoreError::Parse("incomplete memory sync scope".into()));
        }
        Ok([
            if self.team_id.is_none() {
                &self.viewer_id
            } else {
                ""
            },
            &self.project_canonical_id,
            self.team_id.as_deref().unwrap_or_default(),
        ])
    }

    fn identity(&self, author_id: &str, entry_id: &str) -> Result<MemoryIdentity> {
        if self.team_id.is_none() && author_id != self.viewer_id {
            return Err(StoreError::Parse(
                "foreign author in personal memory page".into(),
            ));
        }
        Ok(MemoryIdentity {
            owner_id: author_id.into(),
            project_canonical_id: self.project_canonical_id.clone(),
            team_id: self.team_id.clone(),
            entry_id: entry_id.into(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemorySyncState {
    viewer_id: String,
    auth_fingerprint: String,
    endpoint_fingerprint: String,
    generation: i64,
    authorized: bool,
    pub cursor: Option<String>,
}

impl MemorySyncState {
    pub fn matches_credentials(&self, scope: &MemorySyncScope) -> bool {
        self.viewer_id == scope.viewer_id
            && self.auth_fingerprint == scope.auth_fingerprint
            && self.endpoint_fingerprint == scope.endpoint_fingerprint
    }
}

pub enum MemoryPageRecord {
    Snapshot {
        id: String,
        revision: MemoryRevision,
    },
    Deleted {
        id: String,
        author_id: String,
        revision: String,
    },
}

pub struct MemorySyncDraft {
    pub mutation_id: String,
    pub entry_id: String,
    pub payload: Value,
    pub rejection: Option<String>,
}

const SCOPE_KEY: &str = "(owner_id, project_canonical_id, team_id) = (?1, ?2, ?3)";
const DRAFT_SCOPE: &str = "(viewer_id, project_canonical_id, team_id) = (?1, ?2, ?3)";

impl SqliteStore {
    pub fn memory_sync_viewer(
        &self,
        project: &str,
        team: Option<&str>,
        auth_fingerprint: &str,
    ) -> Result<Option<String>> {
        let conn = lock_connection(&self.conn)?;
        Ok(conn.query_row(
            "SELECT viewer_id FROM memory_sync_scopes
             WHERE project_canonical_id = ?1 AND team_id = ?2 AND auth_fingerprint = ?3",
            params![project, team.unwrap_or_default(), auth_fingerprint],
            |row| row.get(0),
        ).optional()?)
    }

    pub fn memory_sync_state(&self, scope: &MemorySyncScope) -> Result<Option<MemorySyncState>> {
        let conn = lock_connection(&self.conn)?;
        read_state(&conn, scope)
    }

    /// Record a checked Cloud authorization. Keep the scope marker on revoke
    /// so recall and sync can still distinguish protected data from legacy.
    pub fn record_memory_scope_access(
        &self,
        scope: &MemorySyncScope,
        observed: Option<&MemorySyncState>,
        authorized: bool,
    ) -> Result<MemorySyncState> {
        self.write_memory(|tx| {
            let current = read_state(tx, scope)?;
            if current.as_ref().map(|state| state.generation)
                != observed.map(|state| state.generation)
            {
                return Err(changed_scope());
            }
            if let Some(state) = &current
                && state.viewer_id == scope.viewer_id
                && state.auth_fingerprint == scope.auth_fingerprint
                && state.authorized == authorized
            {
                return Ok(state.clone());
            }

            let [owner, project, team] = scope.key()?;
            // This also removes the old viewer's team cache on account change.
            // Rows for other projects, teams and personal owners are independent.
            let cursor = current
                .as_ref()
                .filter(|state| {
                    state.viewer_id == scope.viewer_id && state.authorized && authorized
                })
                .and_then(|state| state.cursor.clone());
            if cursor.is_none() {
                tx.execute(
                    &format!("DELETE FROM memory_revisions WHERE {VISIBILITY}"),
                    params![owner, project, team],
                )?;
                tx.execute(
                    &format!("DELETE FROM memory_unnumbered_deletions WHERE {VISIBILITY}"),
                    params![owner, project, team],
                )?;
            }
            if !authorized
                || current
                    .as_ref()
                    .is_some_and(|state| state.viewer_id != scope.viewer_id)
            {
                tx.execute(
                    "DELETE FROM memory_sync_drafts
                     WHERE project_canonical_id = ?2 AND team_id = ?3
                       AND (?3 <> '' OR viewer_id = ?1)",
                    params![owner, project, team],
                )?;
            }
            let generation = current.map_or(1, |state| state.generation + 1);
            tx.execute(
                "INSERT INTO memory_sync_scopes
                    (owner_id, project_canonical_id, team_id, viewer_id, auth_fingerprint,
                     endpoint_fingerprint, generation, authorized, cursor)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT (owner_id, project_canonical_id, team_id) DO UPDATE SET
                    viewer_id = excluded.viewer_id, auth_fingerprint = excluded.auth_fingerprint,
                    generation = excluded.generation, authorized = excluded.authorized,
                    cursor = excluded.cursor",
                params![
                    owner,
                    project,
                    team,
                    scope.viewer_id,
                    scope.auth_fingerprint,
                    scope.endpoint_fingerprint,
                    generation,
                    authorized,
                    cursor
                ],
            )?;
            Ok(MemorySyncState {
                viewer_id: scope.viewer_id.clone(),
                auth_fingerprint: scope.auth_fingerprint.clone(),
                endpoint_fingerprint: scope.endpoint_fingerprint.clone(),
                generation,
                authorized,
                cursor,
            })
        })
    }

    pub fn apply_memory_sync_page(
        &self,
        scope: &MemorySyncScope,
        state: &MemorySyncState,
        records: &[MemoryPageRecord],
        next_cursor: &str,
    ) -> Result<MemorySyncState> {
        self.write_memory(|tx| {
            let current = active_state(tx, scope)?;
            if &current != state {
                return Err(changed_scope());
            }
            for record in records {
                match record {
                    MemoryPageRecord::Snapshot { id, revision } => {
                        let identity = scope.identity(&revision.author_id, id)?;
                        accept_revision(tx, &identity, revision, true)?;
                    }
                    MemoryPageRecord::Deleted {
                        id,
                        author_id,
                        revision,
                    } => {
                        let identity = scope.identity(author_id, id)?;
                        delete_revisions(tx, &identity, revision)?;
                        purge_deleted_drafts(tx, scope, id)?;
                    }
                }
            }
            let [owner, project, team] = scope.key()?;
            tx.execute(
                &format!("UPDATE memory_sync_scopes SET cursor = ?4 WHERE {SCOPE_KEY}"),
                params![owner, project, team, next_cursor],
            )?;
            Ok(MemorySyncState {
                cursor: Some(next_cursor.into()),
                ..current
            })
        })
    }

    pub fn enqueue_memory_draft(
        &self,
        scope: &MemorySyncScope,
        draft: &MemorySyncDraft,
    ) -> Result<()> {
        self.write_memory(|tx| {
            active_state(tx, scope)?;
            let [_, project, team] = scope.key()?;
            let existing: Option<(String, String)> = tx
                .query_row(
                    &format!(
                        "SELECT entry_id, payload FROM memory_sync_drafts
                          WHERE {DRAFT_SCOPE} AND mutation_id = ?4"
                    ),
                    params![scope.viewer_id, project, team, draft.mutation_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let payload = serde_json::to_string(&draft.payload)?;
            if let Some((entry, previous)) = existing {
                if entry != draft.entry_id || previous != payload {
                    return Err(StoreError::Parse(
                        "memory mutation ID already queued with a different request".into(),
                    ));
                }
                return Ok(());
            }
            let deleted: bool = tx.query_row(
                &format!(
                    "SELECT EXISTS (SELECT 1 FROM ({DELETED_IDS})
                     WHERE entry_id = ?4 OR entry_id IN (
                         SELECT value FROM json_each(?5, '$.source_ids')
                     ))"
                ),
                params![scope.viewer_id, project, team, draft.entry_id, payload],
                |row| row.get(0),
            )?;
            if deleted {
                return Err(StoreError::Parse(
                    "memory draft refers to a deleted entry".into(),
                ));
            }
            tx.execute(
                "INSERT INTO memory_sync_drafts
                    (viewer_id, project_canonical_id, team_id, mutation_id, entry_id, payload)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    scope.viewer_id,
                    project,
                    team,
                    draft.mutation_id,
                    draft.entry_id,
                    payload
                ],
            )?;
            Ok(())
        })
    }

    pub fn memory_sync_drafts(&self, scope: &MemorySyncScope) -> Result<Vec<MemorySyncDraft>> {
        let conn = lock_connection(&self.conn)?;
        active_state(&conn, scope)?;
        let [_, project, team] = scope.key()?;
        let mut stmt = conn.prepare(&format!(
            "SELECT mutation_id, entry_id, payload, rejection FROM memory_sync_drafts
             WHERE {DRAFT_SCOPE} ORDER BY seq",
        ))?;
        let rows = stmt.query_map(params![scope.viewer_id, project, team], draft_columns)?;
        rows.map(|row| decode_draft(row?)).collect()
    }

    pub fn next_memory_sync_draft(
        &self,
        scope: &MemorySyncScope,
        state: &MemorySyncState,
    ) -> Result<Option<MemorySyncDraft>> {
        let conn = lock_connection(&self.conn)?;
        if active_state(&conn, scope)?.generation != state.generation {
            return Err(changed_scope());
        }
        let [_, project, team] = scope.key()?;
        let row = conn
            .query_row(
                &format!(
                    "SELECT mutation_id, entry_id, payload, rejection FROM memory_sync_drafts
                      WHERE {DRAFT_SCOPE} AND rejection IS NULL ORDER BY seq LIMIT 1"
                ),
                params![scope.viewer_id, project, team],
                draft_columns,
            )
            .optional()?;
        row.map(decode_draft).transpose()
    }

    /// Keep conflicts for explicit resolution. Acknowledgements and explicit
    /// discards remove the draft. Match the original draft in case it was
    /// concurrently discarded or the account changed during the request.
    pub fn settle_memory_draft(
        &self,
        scope: &MemorySyncScope,
        state: &MemorySyncState,
        draft: &MemorySyncDraft,
        rejection: Option<&str>,
        deleted: bool,
        deletion_revision: Option<&str>,
    ) -> Result<()> {
        self.write_memory(|tx| {
            if active_state(tx, scope)?.generation != state.generation {
                return Err(changed_scope());
            }
            let [_, project, team] = scope.key()?;
            if deleted {
                let identity = scope.identity(&scope.viewer_id, &draft.entry_id)?;
                if let Some(revision) = deletion_revision {
                    delete_revisions(tx, &identity, revision)?;
                } else {
                    confirm_memory_deletion(tx, &identity)?;
                }
                return purge_deleted_drafts(tx, scope, &draft.entry_id);
            }
            let payload = serde_json::to_string(&draft.payload)?;
            let statement = if rejection.is_some() {
                format!(
                    "UPDATE memory_sync_drafts SET rejection = ?7 WHERE {DRAFT_SCOPE}
                         AND mutation_id = ?4 AND entry_id = ?5 AND payload = ?6"
                )
            } else {
                format!(
                    "DELETE FROM memory_sync_drafts WHERE {DRAFT_SCOPE}
                         AND mutation_id = ?4 AND entry_id = ?5 AND payload = ?6 AND ?7 IS NULL"
                )
            };
            tx.execute(
                &statement,
                params![
                    scope.viewer_id,
                    project,
                    team,
                    draft.mutation_id,
                    draft.entry_id,
                    payload,
                    rejection,
                ],
            )?;
            Ok(())
        })
    }
}

fn read_state(conn: &Connection, scope: &MemorySyncScope) -> Result<Option<MemorySyncState>> {
    let state = conn
        .query_row(
            &format!(
                "SELECT viewer_id, auth_fingerprint, endpoint_fingerprint, generation, authorized, cursor
                  FROM memory_sync_scopes WHERE {SCOPE_KEY}"
            ),
            scope.key()?,
            |row| {
                Ok(MemorySyncState {
                    viewer_id: row.get(0)?,
                    auth_fingerprint: row.get(1)?,
                    endpoint_fingerprint: row.get(2)?,
                    generation: row.get(3)?,
                    authorized: row.get(4)?,
                    cursor: row.get(5)?,
                })
            },
        )
        .optional()?;
    if state
        .as_ref()
        .is_some_and(|state| state.endpoint_fingerprint != scope.endpoint_fingerprint)
    {
        return Err(StoreError::Parse(
            "protected memory scope belongs to another Cloud endpoint".into(),
        ));
    }
    Ok(state)
}

fn active_state(conn: &Connection, scope: &MemorySyncScope) -> Result<MemorySyncState> {
    read_state(conn, scope)?
        .filter(|state| state.authorized && state.matches_credentials(scope))
        .ok_or_else(changed_scope)
}

fn changed_scope() -> StoreError {
    StoreError::Parse("protected memory scope is unavailable or changed during sync".into())
}

fn purge_deleted_drafts(tx: &Connection, scope: &MemorySyncScope, entry_id: &str) -> Result<()> {
    let [_, project, team] = scope.key()?;
    tx.execute(
        "DELETE FROM memory_sync_drafts
         WHERE project_canonical_id = ?2 AND team_id = ?3 AND (?3 <> '' OR viewer_id = ?1)
           AND (entry_id = ?4 OR EXISTS (
               SELECT 1 FROM json_each(payload, '$.source_ids') WHERE value = ?4
           ))",
        params![scope.viewer_id, project, team, entry_id],
    )?;
    Ok(())
}

type DraftColumns = (String, String, String, Option<String>);

fn draft_columns(row: &rusqlite::Row<'_>) -> rusqlite::Result<DraftColumns> {
    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
}

fn decode_draft(
    (mutation_id, entry_id, payload, rejection): DraftColumns,
) -> Result<MemorySyncDraft> {
    Ok(MemorySyncDraft {
        mutation_id,
        entry_id,
        payload: serde_json::from_str(&payload)?,
        rejection,
    })
}
