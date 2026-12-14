//! Read-only recall over the accepted, locally authorized memory scopes.

use cas_types::Entry;
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::params;

use super::SqliteStore;
use super::memory_revisions::MemoryRevision;
use crate::{Result, fts_query::fts_or_query, shared_db::lock_connection};

/// The search index follows the snapshot transaction, including bootstrap,
/// hard deletes and scope revocations. Source pruning changes no indexed text.
pub const MEMORY_RECALL_SCHEMA: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS memory_recall_docs (
        doc_id INTEGER PRIMARY KEY,
        owner_id TEXT NOT NULL, project_canonical_id TEXT NOT NULL,
        team_id TEXT NOT NULL, entry_id TEXT NOT NULL, revision INTEGER NOT NULL,
        UNIQUE(owner_id, project_canonical_id, team_id, entry_id, revision)
    )",
    "CREATE VIRTUAL TABLE IF NOT EXISTS memory_recall_fts USING fts5(
        content, title, tags, entry_id, content='', contentless_delete=1
    )",
    "INSERT OR IGNORE INTO memory_recall_docs(owner_id, project_canonical_id, team_id, entry_id, revision)
        SELECT owner_id, project_canonical_id, team_id, entry_id, revision
        FROM memory_revisions WHERE snapshot IS NOT NULL",
    "INSERT INTO memory_recall_fts(rowid, content, title, tags, entry_id)
        SELECT d.doc_id, json_extract(r.snapshot, '$.data.content'),
               json_extract(r.snapshot, '$.data.title'), json_extract(r.snapshot, '$.data.tags'), r.entry_id
        FROM memory_recall_docs d JOIN memory_revisions r USING
            (owner_id, project_canonical_id, team_id, entry_id, revision)
        WHERE r.snapshot IS NOT NULL AND d.doc_id NOT IN (SELECT rowid FROM memory_recall_fts)",
    "CREATE TRIGGER IF NOT EXISTS memory_recall_insert AFTER INSERT ON memory_revisions
        WHEN NEW.snapshot IS NOT NULL BEGIN
        INSERT INTO memory_recall_docs(owner_id, project_canonical_id, team_id, entry_id, revision)
            VALUES (NEW.owner_id, NEW.project_canonical_id, NEW.team_id, NEW.entry_id, NEW.revision);
        INSERT INTO memory_recall_fts(rowid, content, title, tags, entry_id)
            VALUES (last_insert_rowid(), json_extract(NEW.snapshot, '$.data.content'),
                json_extract(NEW.snapshot, '$.data.title'), json_extract(NEW.snapshot, '$.data.tags'), NEW.entry_id);
    END",
    "CREATE TRIGGER IF NOT EXISTS memory_recall_delete AFTER DELETE ON memory_revisions
        WHEN OLD.snapshot IS NOT NULL BEGIN
        DELETE FROM memory_recall_fts WHERE rowid = (
            SELECT doc_id FROM memory_recall_docs WHERE
              (owner_id, project_canonical_id, team_id, entry_id, revision) =
              (OLD.owner_id, OLD.project_canonical_id, OLD.team_id, OLD.entry_id, OLD.revision));
        DELETE FROM memory_recall_docs WHERE
            (owner_id, project_canonical_id, team_id, entry_id, revision) =
            (OLD.owner_id, OLD.project_canonical_id, OLD.team_id, OLD.entry_id, OLD.revision);
    END",
];

/// Local grant and exact project/team scope selected by the caller.
#[derive(Default)]
pub struct MemoryRecallScope {
    pub project: String,
    pub team: Option<String>,
    pub auth_fingerprint: Option<String>,
}

pub struct RecalledMemory {
    pub entry: Entry,
    pub revision: String,
    pub recorded_at: DateTime<Utc>,
    pub score: f64,
}

const AUTHORIZED: &str = "
    r.project_canonical_id = ?1 AND (r.team_id = '' OR r.team_id = ?2)
    AND s.authorized = 1 AND s.viewer_id <> '' AND s.auth_fingerprint = ?3
    AND ((r.team_id = '' AND s.owner_id = r.owner_id AND s.viewer_id = r.owner_id)
        OR (r.team_id <> '' AND s.owner_id = ''))
";

const EFFECTIVE: &str = "
    r.valid_from <= ?4 AND (r.effective_until IS NULL OR ?4 < r.effective_until)
    AND NOT EXISTS (
        SELECT 1 FROM memory_revisions other
            JOIN memory_sync_scopes grant
              ON grant.project_canonical_id = other.project_canonical_id AND grant.team_id = other.team_id
        WHERE other.project_canonical_id = r.project_canonical_id AND other.entry_id = r.entry_id
          AND (other.team_id = '' OR other.team_id = ?2)
          AND grant.authorized = 1 AND grant.viewer_id <> '' AND grant.auth_fingerprint = ?3
          AND ((other.team_id = '' AND grant.owner_id = other.owner_id AND grant.viewer_id = other.owner_id)
            OR (other.team_id <> '' AND grant.owner_id = ''))
          AND (other.team_id <> r.team_id OR other.owner_id <> r.owner_id)
    )
";

impl SqliteStore {
    /// A legacy database may have no scope registry or an empty one.
    pub fn has_memory_sync_scopes(&self) -> Result<bool> {
        let conn = lock_connection(&self.conn)?;
        let has_registry = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = 'memory_sync_scopes')",
            [],
            |row| row.get::<_, bool>(0),
        )?;
        Ok(has_registry
            && conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM memory_sync_scopes)",
                [],
                |row| row.get::<_, bool>(0),
            )?)
    }

    /// Have these local legacy visibility domains ever been put under versioning?
    /// Revocation and an account change must not restore their legacy projections.
    pub fn protected_memory_domains(&self, scope: &MemoryRecallScope) -> Result<(bool, bool)> {
        let conn = lock_connection(&self.conn)?;
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM memory_sync_scopes
                            WHERE project_canonical_id = ?1 AND team_id = ''),
                    EXISTS(SELECT 1 FROM memory_sync_scopes
                            WHERE project_canonical_id = ?1 AND team_id <> '' AND team_id = ?2)",
            params![scope.project, scope.team],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?)
    }

    /// Resolve eligible snapshots before the search or context caller applies its limit.
    /// The indexed search visits matches only. Context visits the selected effective scope.
    pub fn recall_memory_revisions(
        &self,
        scope: &MemoryRecallScope,
        at: DateTime<Utc>,
        query: Option<&str>,
        limit: usize,
        eligible: impl Fn(&Entry) -> bool,
    ) -> Result<Vec<RecalledMemory>> {
        let Some(fingerprint) = &scope.auth_fingerprint else {
            return Ok(Vec::new());
        };
        let fts_query = query.and_then(fts_or_query);
        if limit == 0 || (query.is_some() && fts_query.is_none()) {
            return Ok(Vec::new());
        }

        let conn = lock_connection(&self.conn)?;
        let (score, search_join, search_filter, order) = if fts_query.is_some() {
            (
                "-bm25(memory_recall_fts)",
                "JOIN memory_recall_docs d USING (owner_id, project_canonical_id, team_id, entry_id, revision)
                 JOIN memory_recall_fts ON memory_recall_fts.rowid = d.doc_id",
                "AND memory_recall_fts MATCH ?5",
                "ORDER BY 6 DESC, r.entry_id",
            )
        } else {
            ("0.0", "", "", "")
        };
        let sql = format!(
            "SELECT r.entry_id, r.project_canonical_id, r.team_id, r.snapshot, r.effective_until, {score}
             FROM memory_revisions r {search_join}
             JOIN memory_sync_scopes s
               ON s.project_canonical_id = r.project_canonical_id AND s.team_id = r.team_id
             WHERE {AUTHORIZED} AND {EFFECTIVE} {search_filter} {order}"
        );
        let mut statement = conn.prepare_cached(&sql)?;
        let at = at.to_rfc3339_opts(SecondsFormat::Nanos, true);
        let mut rows = if let Some(query) = fts_query {
            statement.query(params![scope.project, scope.team, fingerprint, at, query])?
        } else {
            statement.query(params![scope.project, scope.team, fingerprint, at])?
        };
        let mut results = Vec::new();
        while results.len() < limit {
            let Some(row) = rows.next()? else { break };
            let snapshot: String = row.get(3)?;
            let snapshot: MemoryRevision = serde_json::from_str(&snapshot)?;
            let mut data = snapshot.data;
            // Identity and validity come from the accepted envelope, never payload fields.
            data.insert("id".into(), serde_json::Value::String(row.get(0)?));
            let Ok(mut entry) = serde_json::from_value::<Entry>(serde_json::Value::Object(data))
            else {
                continue; // The protocol can hold records the local reader doesn't recognize.
            };
            entry.origin_project = Some(row.get(1)?);
            let team: String = row.get(2)?;
            entry.team_id = (!team.is_empty()).then_some(team);
            entry.valid_from = Some(snapshot.valid_from);
            entry.valid_until = row
                .get::<_, Option<String>>(4)?
                .map(|end| end.parse())
                .transpose()
                .map_err(|_| crate::StoreError::Parse("invalid memory revision end".into()))?;
            entry.source_ids = snapshot.source_ids;
            if !entry.archived && eligible(&entry) {
                results.push(RecalledMemory {
                    entry,
                    revision: snapshot.revision,
                    recorded_at: snapshot.recorded_at,
                    score: row.get(5)?,
                });
            }
        }
        Ok(results)
    }
}
