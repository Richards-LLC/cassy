use crate::sqlite::SqliteStore;
use crate::{Result, Store};
use cas_types::{Entry, Scope};
use chrono::{DateTime, Utc};
use std::path::Path;

impl Store for SqliteStore {
    fn init(&self) -> Result<()> {
        self.store_init()
    }

    fn generate_id(&self) -> Result<String> {
        self.store_generate_id()
    }

    fn add(&self, entry: &Entry) -> Result<()> {
        self.store_add(entry)
    }

    fn get(&self, id: &str) -> Result<Entry> {
        self.store_get(id)
    }

    fn get_archived(&self, id: &str) -> Result<Entry> {
        self.store_get_archived(id)
    }

    fn update(&self, entry: &Entry) -> Result<()> {
        self.store_update(entry)
    }

    fn record_recall_access(&self, id: &str, promote: bool) -> Result<()> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        conn.execute(
            "UPDATE entries SET last_accessed = ?2, access_count = access_count + 1,
                stability = MIN(1.0, stability + (1.0 - stability) * 0.3),
                memory_tier = CASE WHEN ?3 AND memory_tier IN ('cold', 'archive')
                    THEN 'working' ELSE memory_tier END
             WHERE id = ?1 AND archived = 0",
            rusqlite::params![id, Utc::now().to_rfc3339(), promote],
        )?;
        Ok(())
    }

    fn update_if_unmodified(
        &self,
        entry: &Entry,
        expected_updated_at: DateTime<Utc>,
    ) -> Result<Option<(DateTime<Utc>, Entry)>> {
        self.store_update_if_unmodified(entry, expected_updated_at)
    }

    fn delete(&self, id: &str) -> Result<()> {
        self.store_delete(id)
    }

    fn list(&self) -> Result<Vec<Entry>> {
        self.store_list()
    }

    fn list_by_scope_and_tag(&self, scope: Scope, tag: &str) -> Result<Vec<Entry>> {
        self.store_list_by_scope_and_tag(scope, tag)
    }

    fn list_decayable(&self) -> Result<Vec<Entry>> {
        self.store_list_decayable()
    }

    fn list_prunable(&self, stability_threshold: f32) -> Result<Vec<Entry>> {
        self.store_list_prunable(stability_threshold)
    }

    fn recent_ranked(&self, n: usize) -> Result<Vec<(DateTime<Utc>, Entry)>> {
        self.store_recent_ranked(n)
    }

    fn recent_timestamp(&self, entry: &Entry) -> Result<DateTime<Utc>> {
        self.store_recent_timestamp(entry)
    }

    fn conflict_timestamp(&self, entry: &Entry) -> Result<DateTime<Utc>> {
        self.store_conflict_timestamp(entry)
    }

    fn archive(&self, id: &str) -> Result<()> {
        self.store_archive(id)
    }

    fn unarchive(&self, id: &str) -> Result<()> {
        self.store_unarchive(id)
    }

    fn list_archived(&self) -> Result<Vec<Entry>> {
        self.store_list_archived()
    }

    fn list_by_branch(&self, branch: &str) -> Result<Vec<Entry>> {
        self.store_list_by_branch(branch)
    }

    fn list_pending(&self, limit: usize) -> Result<Vec<Entry>> {
        self.store_list_pending(limit)
    }

    fn mark_extracted(&self, id: &str) -> Result<()> {
        self.store_mark_extracted(id)
    }

    fn list_pinned(&self) -> Result<Vec<Entry>> {
        self.store_list_pinned()
    }

    fn list_helpful(&self, limit: usize) -> Result<Vec<Entry>> {
        self.store_list_helpful(limit)
    }

    fn list_by_session(&self, session_id: &str) -> Result<Vec<Entry>> {
        self.store_list_by_session(session_id)
    }

    fn list_unreviewed_learnings(&self, limit: usize) -> Result<Vec<Entry>> {
        self.store_list_unreviewed_learnings(limit)
    }

    fn mark_reviewed(&self, id: &str) -> Result<()> {
        self.store_mark_reviewed(id)
    }

    fn list_pending_index(&self, limit: usize) -> Result<Vec<Entry>> {
        self.store_list_pending_index(limit)
    }

    fn mark_indexed(&self, id: &str) -> Result<()> {
        self.store_mark_indexed(id)
    }

    fn mark_indexed_batch(&self, ids: &[&str]) -> Result<()> {
        self.store_mark_indexed_batch(ids)
    }

    fn mark_entries_indexed(&self, indexed: &[Entry]) -> Result<()> {
        self.store_mark_entries_indexed(indexed)
    }

    fn mark_index_pending_batch(&self, ids: &[&str]) -> Result<()> {
        self.store_mark_index_pending_batch(ids)
    }

    fn cas_dir(&self) -> &Path {
        self.store_cas_dir()
    }

    fn with_commit_step(&self, db: &Path, step: crate::CommitStep) -> Option<Box<dyn Store>> {
        crate::shared_db::is_open_on(&self.conn, db).then(|| {
            Box::new(Self {
                conn: std::sync::Arc::clone(&self.conn),
                cas_dir: self.cas_dir.clone(),
                origin_project: self.origin_project.clone(),
                commit_step: Some(step),
            }) as Box<dyn Store>
        })
    }

    fn close(&self) -> Result<()> {
        self.store_close()
    }
}
