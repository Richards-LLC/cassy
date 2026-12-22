use crate::Result;
use crate::error::StoreError;
use crate::event_store::record_event_with_conn;
use crate::sqlite::{ENTRIES_RULES_SCHEMA, SqliteStore};
use crate::tracing::{DevTracer, TraceTimer};
use cas_types::{Entry, Event, EventEntityType, EventType, Scope};
use chrono::{DateTime, Duration, Utc};
use rusqlite::{OptionalExtension, params};

const ENTRY_COLUMNS: &str = "id, type, tags, created, content, title, helpful_count,
     harmful_count, last_accessed, archived, session_id, source_tool,
     pending_extraction, observation_type, stability, access_count,
     raw_content, compressed, memory_tier, importance, valid_from, valid_until, review_after, last_reviewed, pending_embedding,
     belief_type, confidence, domain, branch, scope, team_id, share, source_ids, origin_project";

impl SqliteStore {
    pub(crate) fn store_init(&self) -> Result<()> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        // ENTRIES_RULES_SCHEMA covers entries, rules, metadata, sessions
        // (+ all indexes including the helpful-score expression index).
        // No additional inline DDL needed here — single source of truth.
        // NOTE: Column migrations are now handled by `cas update --schema-only`
        // See cas-cli/src/migration/migrations.rs for the migration definitions.
        conn.execute_batch(ENTRIES_RULES_SCHEMA)?;
        Ok(())
    }
    pub(crate) fn store_generate_id(&self) -> Result<String> {
        Ok(Entry::generate_id())
    }
    pub(crate) fn store_add(&self, entry: &Entry) -> Result<()> {
        let timer = TraceTimer::new();
        crate::shared_db::with_write_retry(|| {
            let conn = crate::shared_db::lock_connection(&self.conn)?;
            let tx = crate::shared_db::ImmediateTx::new(&conn)?;
            let now = Utc::now().to_rfc3339();
            let result = tx.execute(
            "INSERT INTO entries (id, type, tags, created, content, title,
             helpful_count, harmful_count, last_accessed, archived,
             session_id, source_tool, pending_extraction, observation_type,
             stability, access_count, raw_content, compressed, memory_tier, importance,
             valid_from, valid_until, review_after, last_reviewed, pending_embedding, belief_type, confidence, domain, branch, scope, team_id, share, updated_at, source_ids, origin_project)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30, ?31, ?32, ?33, ?34, ?35)",
            params![
                entry.id,
                entry.entry_type.to_string(),
                Self::tags_to_string(&entry.tags),
                entry.created.to_rfc3339(),
                entry.content,
                entry.title,
                entry.helpful_count,
                entry.harmful_count,
                entry.last_accessed.map(|t| t.to_rfc3339()),
                entry.archived as i32,
                entry.session_id,
                entry.source_tool,
                entry.pending_extraction as i32,
                entry.observation_type.map(|t| t.to_string()),
                entry.stability,
                entry.access_count,
                entry.raw_content,
                entry.compressed as i32,
                entry.memory_tier.to_string(),
                entry.importance,
                entry.valid_from.map(|t| t.to_rfc3339()),
                entry.valid_until.map(|t| t.to_rfc3339()),
                entry.review_after.map(|t| t.to_rfc3339()),
                entry.last_reviewed.map(|t| t.to_rfc3339()),
                entry.pending_embedding as i32,
                entry.belief_type.to_string(),
                entry.confidence,
                entry.domain,
                entry.branch,
                entry.scope.to_string(),
                entry.team_id,
                entry.share.as_ref().map(|s| s.to_string()),
                now, // updated_at = created time for new entries
                Self::source_ids_to_string(&entry.source_ids),
                entry.origin_project.as_ref().or_else(|| {
                    (entry.scope == Scope::Project).then(|| self.origin_project.as_ref()).flatten()
                }),
            ],
        );

            // Record trace (only if store ops tracing is enabled)
            if let Some(tracer) = DevTracer::get() {
                if tracer.should_trace_store_ops() {
                    let (success, error) = match &result {
                        Ok(_) => (true, None),
                        Err(e) => (false, Some(e.to_string())),
                    };
                    let _ = tracer.record_store_op(
                        "add",
                        "sqlite",
                        &[entry.id.as_str()],
                        if success { 1 } else { 0 },
                        timer.elapsed_ms(),
                        success,
                        error.as_deref(),
                    );
                }
            }

            match result {
                Ok(_) => {}
                Err(rusqlite::Error::SqliteFailure(sqlite_error, message))
                    if sqlite_error.code == rusqlite::ffi::ErrorCode::ConstraintViolation
                        && message.as_deref().is_some_and(|message| {
                            message.contains("UNIQUE constraint failed: entries.id")
                        }) =>
                {
                    return Err(StoreError::EntryExists(entry.id.clone()));
                }
                Err(error) => return Err(StoreError::Database(error)),
            }

            // Record event for sidecar activity feed (within same transaction)
            let summary = entry.title.as_deref().unwrap_or_else(|| {
                // Truncate content for summary
                if entry.content.len() > 50 {
                    &entry.content[..50]
                } else {
                    &entry.content
                }
            });
            let event = Event::new(
                EventType::MemoryStored,
                EventEntityType::Entry,
                &entry.id,
                format!("Memory stored: {summary}"),
            )
            .with_session(entry.session_id.as_deref().unwrap_or(""));
            let _ = record_event_with_conn(&tx, &event);

            crate::shared_db::before_commit(&self.commit_step, &tx, &entry.id)?;
            tx.commit()?;
            Ok(())
        }) // with_write_retry
    }
    pub(crate) fn store_get(&self, id: &str) -> Result<Entry> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let entry = conn
            .query_row(
                "SELECT id, type, tags, created, content, title, helpful_count,
                 harmful_count, last_accessed, archived, session_id, source_tool,
                 pending_extraction, observation_type, stability, access_count,
                 raw_content, compressed, memory_tier, importance, valid_from, valid_until, review_after, last_reviewed, pending_embedding,
                 belief_type, confidence, domain, branch, scope, team_id, share, source_ids, origin_project
                 FROM entries WHERE id = ? AND archived = 0",
                params![id],
                Self::row_to_entry,
            )
            .optional()?
            .ok_or_else(|| StoreError::EntryNotFound(id.to_string()))?;
        Ok(entry)
    }
    pub(crate) fn store_get_archived(&self, id: &str) -> Result<Entry> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let entry = conn
            .query_row(
                "SELECT id, type, tags, created, content, title, helpful_count,
                 harmful_count, last_accessed, archived, session_id, source_tool,
                 pending_extraction, observation_type, stability, access_count,
                 raw_content, compressed, memory_tier, importance, valid_from, valid_until, review_after, last_reviewed, pending_embedding,
                 belief_type, confidence, domain, branch, scope, team_id, share, source_ids, origin_project
                 FROM entries WHERE id = ? AND archived = 1",
                params![id],
                Self::row_to_entry,
            )
            .optional()?
            .ok_or_else(|| StoreError::EntryNotFound(id.to_string()))?;
        Ok(entry)
    }
    pub(crate) fn store_update(&self, entry: &Entry) -> Result<()> {
        let timer = TraceTimer::new();
        crate::shared_db::with_write_retry(|| {
            let conn = crate::shared_db::lock_connection(&self.conn)?;
            let tx = crate::shared_db::ImmediateTx::new(&conn)?;
            // Only an edit moves the revision. Maintenance (decay, access,
            // feedback, review, tier, sync metadata) keeps it, so a sweep cannot
            // promote old memories in `recent` (GH #2919). Every write moves
            // changed_at, the clock cloud conflict resolution compares.
            let revision = Self::stored_entry(&tx, &entry.id)?
                .filter(|(_, current)| Self::edited_fields_differ(current, entry))
                .map(|(prior, _)| Self::next_revision(prior).to_rfc3339());
            let result = tx.execute(
            "UPDATE entries SET type = ?1, tags = ?2, content = ?3, title = ?4,
             helpful_count = ?5, harmful_count = ?6, last_accessed = ?7, archived = ?8,
             session_id = ?9, source_tool = ?10, pending_extraction = ?11, observation_type = ?12,
             stability = ?13, access_count = ?14, raw_content = ?15, compressed = ?16,
             memory_tier = ?17, importance = ?18, valid_from = ?19, valid_until = ?20, review_after = ?21,
             last_reviewed = ?22, pending_embedding = ?23, belief_type = ?24, confidence = ?25, domain = ?26, branch = ?27,
             updated_at = COALESCE(?28, updated_at), scope = ?29, share = ?30, source_ids = ?31,
             indexed_at = CASE WHEN ?28 IS NULL THEN indexed_at END,
             origin_project = COALESCE(?33, origin_project), changed_at = ?34
             WHERE id = ?32",
            params![
                entry.entry_type.to_string(),
                Self::tags_to_string(&entry.tags),
                entry.content,
                entry.title,
                entry.helpful_count,
                entry.harmful_count,
                entry.last_accessed.map(|t| t.to_rfc3339()),
                entry.archived as i32,
                entry.session_id,
                entry.source_tool,
                entry.pending_extraction as i32,
                entry.observation_type.map(|t| t.to_string()),
                entry.stability,
                entry.access_count,
                entry.raw_content,
                entry.compressed as i32,
                entry.memory_tier.to_string(),
                entry.importance,
                entry.valid_from.map(|t| t.to_rfc3339()),
                entry.valid_until.map(|t| t.to_rfc3339()),
                entry.review_after.map(|t| t.to_rfc3339()),
                entry.last_reviewed.map(|t| t.to_rfc3339()),
                entry.pending_embedding as i32,
                entry.belief_type.to_string(),
                entry.confidence,
                entry.domain,
                entry.branch,
                revision,
                entry.scope.to_string(),
                entry.share.as_ref().map(|s| s.to_string()),
                Self::source_ids_to_string(&entry.source_ids),
                entry.id,
                entry.origin_project.as_ref(),
                Utc::now().to_rfc3339(),
            ],
        );

            // Record trace (only if store ops tracing is enabled)
            if let Some(tracer) = DevTracer::get() {
                if tracer.should_trace_store_ops() {
                    let (success, error) = match &result {
                        Ok(rows) => (*rows > 0, None),
                        Err(e) => (false, Some(e.to_string())),
                    };
                    let _ = tracer.record_store_op(
                        "update",
                        "sqlite",
                        &[entry.id.as_str()],
                        result.as_ref().copied().unwrap_or(0),
                        timer.elapsed_ms(),
                        success,
                        error.as_deref(),
                    );
                }
            }

            let rows = result?;
            if rows == 0 {
                return Err(StoreError::EntryNotFound(entry.id.clone()));
            }
            crate::shared_db::before_commit(&self.commit_step, &tx, &entry.id)?;
            tx.commit()?;
            Ok(())
        }) // with_write_retry
    }

    /// Whether `next` writes anything beyond maintenance metadata: feedback,
    /// access, decay, tier, review and pending-work flags. Every other written
    /// field is an edit, including share, scope and archive changes.
    pub(super) fn edited_fields_differ(current: &Entry, next: &Entry) -> bool {
        current.entry_type != next.entry_type
            || current.tags != next.tags
            || current.content != next.content
            || current.title != next.title
            || current.importance != next.importance
            || current.valid_from != next.valid_from
            || current.valid_until != next.valid_until
            || current.archived != next.archived
            || current.share != next.share
            || current.scope != next.scope
            || current.branch != next.branch
            || current.source_ids != next.source_ids
            || current.session_id != next.session_id
            || current.source_tool != next.source_tool
            || current.observation_type != next.observation_type
            || current.raw_content != next.raw_content
            || current.compressed != next.compressed
            || current.belief_type != next.belief_type
            || current.confidence != next.confidence
            || current.domain != next.domain
    }

    /// Atomically apply the fields used by a memory merge only while the
    /// revision and archive state observed by the caller still match, and
    /// return the new revision with the row as written. `None` is a normal
    /// optimistic-concurrency conflict.
    pub(crate) fn store_update_if_unmodified(
        &self,
        entry: &Entry,
        expected_updated_at: DateTime<Utc>,
    ) -> Result<Option<(DateTime<Utc>, Entry)>> {
        crate::shared_db::with_write_retry(|| {
            let conn = crate::shared_db::lock_connection(&self.conn)?;
            let tx = crate::shared_db::ImmediateTx::new(&conn)?;
            let prior = tx
                .query_row(
                    "SELECT created, updated_at, archived FROM entries WHERE id = ?",
                    params![entry.id],
                    |row| Ok((Self::row_revision(row, 0, 1)?, row.get::<_, bool>(2)?)),
                )
                .optional()?;
            let Some((prior, archived)) = prior else {
                return Ok(None);
            };
            if prior != expected_updated_at || archived != entry.archived {
                return Ok(None);
            }
            let revision = Self::next_revision(prior);
            tx.execute(
                "UPDATE entries SET type = ?1, tags = ?2, content = ?3, title = ?4,
                 importance = ?5, valid_from = ?6, valid_until = ?7,
                 pending_embedding = 1, updated_at = ?8, indexed_at = NULL
                 WHERE id = ?9",
                params![
                    entry.entry_type.to_string(),
                    Self::tags_to_string(&entry.tags),
                    entry.content,
                    entry.title,
                    entry.importance,
                    entry.valid_from.map(|t| t.to_rfc3339()),
                    entry.valid_until.map(|t| t.to_rfc3339()),
                    revision.to_rfc3339(),
                    entry.id,
                ],
            )?;
            let persisted = tx.query_row(
                &format!("SELECT {ENTRY_COLUMNS} FROM entries WHERE id = ?"),
                params![entry.id],
                Self::row_to_entry,
            )?;
            crate::shared_db::before_commit(&self.commit_step, &tx, &entry.id)?;
            tx.commit()?;
            Ok(Some((revision, persisted)))
        })
    }

    /// The stored entry with its revision, read on `conn` so a caller can act
    /// on that exact row inside its own transaction.
    pub fn stored_entry(
        conn: &rusqlite::Connection,
        id: &str,
    ) -> rusqlite::Result<Option<(DateTime<Utc>, Entry)>> {
        conn.query_row(
            &format!("SELECT {ENTRY_COLUMNS}, updated_at FROM entries WHERE id = ?"),
            params![id],
            |row| Ok((Self::row_revision(row, 3, 34)?, Self::row_to_entry(row)?)),
        )
        .optional()
    }

    /// The instant `recent` ranks a row by and a conditional edit compares:
    /// the later of its creation and its last edit. Parsed rather than
    /// compared as text, so mixed RFC3339 encodings order chronologically.
    fn row_revision(
        row: &rusqlite::Row,
        created: usize,
        updated_at: usize,
    ) -> rusqlite::Result<DateTime<Utc>> {
        let created = Self::parse_datetime(&row.get::<_, String>(created)?)
            .unwrap_or(DateTime::<Utc>::MIN_UTC);
        let updated_at = row.get::<_, Option<String>>(updated_at)?;
        Ok(updated_at
            .as_deref()
            .and_then(Self::parse_datetime)
            .map_or(created, |edited| edited.max(created)))
    }

    /// The revision an edit writes: now, or just past the prior revision when
    /// that is ahead of this clock, so a stale caller always sees the change.
    fn next_revision(prior: DateTime<Utc>) -> DateTime<Utc> {
        Utc::now().max(prior + Duration::microseconds(1))
    }
    pub(crate) fn store_delete(&self, id: &str) -> Result<()> {
        let timer = TraceTimer::new();
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let tx = crate::shared_db::ImmediateTx::new(&conn)?;
        let result = tx.execute("DELETE FROM entries WHERE id = ?", params![id]);

        // Record trace (only if store ops tracing is enabled)
        if let Some(tracer) = DevTracer::get() {
            if tracer.should_trace_store_ops() {
                let (success, error) = match &result {
                    Ok(rows) => (*rows > 0, None),
                    Err(e) => (false, Some(e.to_string())),
                };
                let _ = tracer.record_store_op(
                    "delete",
                    "sqlite",
                    &[id],
                    result.as_ref().copied().unwrap_or(0),
                    timer.elapsed_ms(),
                    success,
                    error.as_deref(),
                );
            }
        }

        let rows = result?;
        if rows == 0 {
            return Err(StoreError::EntryNotFound(id.to_string()));
        }
        crate::shared_db::before_commit(&self.commit_step, &tx, id)?;
        tx.commit()?;
        Ok(())
    }
    pub(crate) fn store_list(&self) -> Result<Vec<Entry>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let mut stmt = conn.prepare_cached(
            "SELECT id, type, tags, created, content, title, helpful_count,
             harmful_count, last_accessed, archived, session_id, source_tool,
             pending_extraction, observation_type, stability, access_count,
             raw_content, compressed, memory_tier, importance, valid_from, valid_until, review_after, last_reviewed, pending_embedding,
             belief_type, confidence, domain, branch, scope, team_id, share, source_ids, origin_project
             FROM entries WHERE archived = 0 ORDER BY created DESC LIMIT 10000",
        )?;

        let entries = stmt
            .query_map([], Self::row_to_entry)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(entries)
    }

    pub(crate) fn store_list_by_scope_and_tag(
        &self,
        scope: Scope,
        tag: &str,
    ) -> Result<Vec<Entry>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let mut stmt = conn.prepare_cached(
            "SELECT id, type, tags, created, content, title, helpful_count,
             harmful_count, last_accessed, archived, session_id, source_tool,
             pending_extraction, observation_type, stability, access_count,
             raw_content, compressed, memory_tier, importance, valid_from, valid_until, review_after, last_reviewed, pending_embedding,
             belief_type, confidence, domain, branch, scope, team_id, share, source_ids, origin_project
             FROM entries
             WHERE archived = 0
               AND scope = ?
               AND tags IS NOT NULL
               AND instr(lower(tags), lower(?)) > 0
             ORDER BY created DESC LIMIT 10000",
        )?;

        let entries = stmt
            .query_map(params![scope.to_string(), tag], Self::row_to_entry)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(entries)
    }

    pub(crate) fn store_list_decayable(&self) -> Result<Vec<Entry>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let mut stmt = conn.prepare_cached(
            "SELECT id, type, tags, created, content, title, helpful_count,
             harmful_count, last_accessed, archived, session_id, source_tool,
             pending_extraction, observation_type, stability, access_count,
             raw_content, compressed, memory_tier, importance, valid_from, valid_until, review_after, last_reviewed, pending_embedding,
             belief_type, confidence, domain, branch, scope, team_id, share, source_ids, origin_project
             FROM entries WHERE archived = 0 AND memory_tier NOT IN ('in-context', 'archive')
             ORDER BY created DESC LIMIT 10000",
        )?;

        let entries = stmt
            .query_map([], Self::row_to_entry)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(entries)
    }

    pub(crate) fn store_list_prunable(&self, stability_threshold: f32) -> Result<Vec<Entry>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let mut stmt = conn.prepare_cached(
            "SELECT id, type, tags, created, content, title, helpful_count,
             harmful_count, last_accessed, archived, session_id, source_tool,
             pending_extraction, observation_type, stability, access_count,
             raw_content, compressed, memory_tier, importance, valid_from, valid_until, review_after, last_reviewed, pending_embedding,
             belief_type, confidence, domain, branch, scope, team_id, share, source_ids, origin_project
             FROM entries WHERE archived = 0 AND stability < ?
             ORDER BY stability ASC LIMIT 10000",
        )?;

        let entries = stmt
            .query_map(rusqlite::params![stability_threshold], Self::row_to_entry)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(entries)
    }

    /// Rank every active row by its parsed revision, newest first with ties
    /// by id, before taking `n`; both reads share one snapshot.
    pub(crate) fn store_recent_ranked(&self, n: usize) -> Result<Vec<(DateTime<Utc>, Entry)>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let tx = conn.unchecked_transaction()?;
        let mut ranked = tx
            .prepare_cached("SELECT id, created, updated_at FROM entries WHERE archived = 0")?
            .query_map([], |row| {
                Ok((Self::row_revision(row, 1, 2)?, row.get::<_, String>(0)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        ranked.sort_unstable_by(|a, b| b.cmp(a));
        ranked.truncate(n);

        let mut stmt =
            tx.prepare_cached(&format!("SELECT {ENTRY_COLUMNS} FROM entries WHERE id = ?"))?;
        ranked
            .into_iter()
            .map(|(revision, id)| -> Result<_> {
                Ok((revision, stmt.query_row([id], Self::row_to_entry)?))
            })
            .collect()
    }

    pub(crate) fn store_recent_timestamp(&self, entry: &Entry) -> Result<DateTime<Utc>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        Ok(conn.query_row(
            "SELECT created, updated_at FROM entries WHERE id = ?",
            params![entry.id],
            |row| Self::row_revision(row, 0, 1),
        )?)
    }

    /// The later of the row's revision and its last local write of any field.
    /// Rows last written before changed_at existed keep their revision, which
    /// every write advanced then.
    pub(crate) fn store_conflict_timestamp(&self, entry: &Entry) -> Result<DateTime<Utc>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        Ok(conn.query_row(
            "SELECT created, updated_at, changed_at FROM entries WHERE id = ?",
            params![entry.id],
            |row| {
                let revision = Self::row_revision(row, 0, 1)?;
                let changed_at = row.get::<_, Option<String>>(2)?;
                Ok(changed_at
                    .as_deref()
                    .and_then(Self::parse_datetime)
                    .map_or(revision, |changed| changed.max(revision)))
            },
        )?)
    }

    pub(crate) fn store_archive(&self, id: &str) -> Result<()> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let tx = crate::shared_db::ImmediateTx::new(&conn)?;
        let rows = tx.execute(
            "UPDATE entries SET archived = 1 WHERE id = ? AND archived = 0",
            params![id],
        )?;
        if rows == 0 {
            return Err(StoreError::EntryNotFound(id.to_string()));
        }
        crate::shared_db::before_commit(&self.commit_step, &tx, id)?;
        tx.commit()?;
        Ok(())
    }
    pub(crate) fn store_unarchive(&self, id: &str) -> Result<()> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let tx = crate::shared_db::ImmediateTx::new(&conn)?;
        let rows = tx.execute(
            "UPDATE entries SET archived = 0 WHERE id = ? AND archived = 1",
            params![id],
        )?;
        if rows == 0 {
            return Err(StoreError::EntryNotFound(id.to_string()));
        }
        crate::shared_db::before_commit(&self.commit_step, &tx, id)?;
        tx.commit()?;
        Ok(())
    }
    pub(crate) fn store_list_archived(&self) -> Result<Vec<Entry>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let mut stmt = conn.prepare_cached(
            "SELECT id, type, tags, created, content, title, helpful_count,
             harmful_count, last_accessed, archived, session_id, source_tool,
             pending_extraction, observation_type, stability, access_count,
             raw_content, compressed, memory_tier, importance, valid_from, valid_until, review_after, last_reviewed, pending_embedding,
             belief_type, confidence, domain, branch, scope, team_id, share, source_ids, origin_project
             FROM entries WHERE archived = 1 ORDER BY created DESC LIMIT 10000",
        )?;

        let entries = stmt
            .query_map([], Self::row_to_entry)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(entries)
    }

    pub(crate) fn store_list_by_branch(&self, branch: &str) -> Result<Vec<Entry>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let mut stmt = conn.prepare_cached(
            "SELECT id, type, tags, created, content, title, helpful_count,
             harmful_count, last_accessed, archived, session_id, source_tool,
             pending_extraction, observation_type, stability, access_count,
             raw_content, compressed, memory_tier, importance, valid_from, valid_until, review_after, last_reviewed, pending_embedding,
             belief_type, confidence, domain, branch, scope, team_id, share, source_ids, origin_project
             FROM entries WHERE branch = ? AND archived = 0 ORDER BY created DESC",
        )?;

        let entries = stmt
            .query_map(params![branch], Self::row_to_entry)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(entries)
    }
}
