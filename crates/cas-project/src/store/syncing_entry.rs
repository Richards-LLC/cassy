//! Syncing entry store wrapper
//!
//! Automatically queues entry changes for cloud sync on add/update/delete.
//! When a team is configured and the entry passes the T1 filter policy
//! (see `share_policy::eligible_for_team_entry`), the write is dual-enqueued
//! to both the personal queue and the team queue so the next
//! `cas cloud sync` drains both. Under `cloud.team_only` nothing is queued
//! for the personal push: eligible writes go to the team only, and the rest
//! stay local.

use std::path::Path;
use std::sync::Arc;

use crate::cloud::sync_queue::{QueuedWrite, TeamTarget};
use crate::cloud::{CloudConfig, EntityType, SyncQueue};
use crate::store::queued_save::{queue_after, queue_step};
use crate::store::share_policy::{
    LiveCloudConfig, eligible_for_team_entry, origin_is_foreign_or_unknown, resolve_team_id,
};
use crate::store::{Result, SqliteStore, Store};
use crate::types::{Entry, Scope};

fn is_user_prompt(entry: &Entry) -> bool {
    entry.tags.iter().any(|tag| tag == "user-prompt")
}

/// An entry store wrapper that queues changes for cloud sync
#[derive(Clone)]
pub struct SyncingEntryStore {
    inner: Arc<dyn Store>,
    queue: Arc<SyncQueue>,
    /// Pre-resolved team UUID for dual-enqueue. Cached at
    /// `with_cloud_config` time rather than resolved per-write so the
    /// hot write path does zero heap allocations to read it. `None`
    /// preserves the historical personal-only behavior — used by tests
    /// and callers that predate the team-memories work.
    ///
    /// Stores that outlive one command use `with_live_cloud_config`, which
    /// re-resolves it for each write.
    team_id: Option<Arc<str>>,
    team_only: bool,
    live_config: Option<LiveCloudConfig>,
}

impl SyncingEntryStore {
    /// Create a new syncing entry store with personal-only sync.
    pub fn new(inner: Arc<dyn Store>, queue: Arc<SyncQueue>) -> Self {
        Self {
            inner,
            queue,
            team_id: None,
            team_only: false,
            live_config: None,
        }
    }

    /// Attach a cloud config so this store can auto-dual-enqueue eligible
    /// writes to the team queue when a team is configured. No-op when
    /// the config has no `active_team_id()`. Builder-style to preserve
    /// existing 2-arg `new` call sites.
    #[must_use]
    pub fn with_cloud_config(mut self, cloud_config: Arc<CloudConfig>) -> Self {
        self.team_id = resolve_team_id(&cloud_config);
        self.team_only = cloud_config.team_only && self.team_id.is_some();
        self
    }

    /// [`Self::with_cloud_config`], re-read from the project before each write.
    #[must_use]
    pub fn with_live_cloud_config(mut self, cloud_config: Arc<CloudConfig>) -> Self {
        self.live_config = Some(LiveCloudConfig::new(self.queue.cas_dir(), Arc::clone(&cloud_config)));
        self.with_cloud_config(cloud_config)
    }

    /// This store on the sync route configured now. Take it once per write, so
    /// every push of that write uses one route.
    fn routed(&self) -> Self {
        match &self.live_config {
            Some(live) => self.clone().with_cloud_config(live.current()),
            None => self.clone(),
        }
    }

    /// What saving `entry` queues. A team-only project never runs the personal
    /// push, so a personal row there would wait forever (GH #2920): entries the
    /// team may not see stay local.
    fn queued_upsert(&self, entry: &Entry) -> Result<QueuedWrite> {
        if is_user_prompt(entry) {
            return Ok(QueuedWrite::LocalOnly);
        }
        Ok(QueuedWrite::Upsert {
            payload: serde_json::to_string(entry)?,
            personal: !self.team_only,
            team: eligible_for_team_entry(entry)
                .then(|| TeamTarget { active: self.team_id.clone(), row_team: entry.team_id.clone() }),
        })
    }

    /// Run `write` on entry `id` with its push: `deletion`, or an upsert of
    /// the row as committed. `None` from `write` means nothing was written.
    fn save<T>(
        &self,
        id: &str,
        deletion: Option<QueuedWrite>,
        write: impl Fn(&dyn Store) -> Result<Option<T>>,
    ) -> Result<Option<T>> {
        let (this, removed) = (self.routed(), deletion.clone());
        let after = this.clone();
        let step = queue_step(&self.queue, EntityType::Entry, move |tx, id| match &removed {
            Some(deletion) => Ok(deletion.clone()),
            None => match SqliteStore::stored_entry(tx, id)? {
                Some((_, entry)) => this.queued_upsert(&entry),
                None => Err(cas_store::StoreError::EntryNotFound(id.into())),
            },
        });
        if let Some(store) = self.inner.with_commit_step(&self.queue.db_path(), step) {
            return write(&*store);
        }
        let written = write(&*self.inner)?;
        if written.is_some() {
            queue_after(&self.queue, EntityType::Entry, id, || match deletion {
                Some(deletion) => Ok(deletion),
                None => {
                    let saved = self.inner.get(id).or_else(|_| self.inner.get_archived(id))?;
                    after.queued_upsert(&saved)
                }
            });
        }
        Ok(written)
    }
}

/// SessionStart reinforces surfaced memories in place. Those updates change
/// only local access telemetry and should not become cloud content writes (or
/// make a destructive purge look like it has unsent work). Keep every other
/// field in the comparison so a real content edit is still queued.
fn is_access_metadata_only_update(before: &Entry, after: &Entry) -> bool {
    let (Ok(mut before), Ok(mut after)) =
        (serde_json::to_value(before), serde_json::to_value(after))
    else {
        return false;
    };
    for key in ["last_accessed", "access_count", "stability"] {
        if let Some(object) = before.as_object_mut() {
            object.remove(key);
        }
        if let Some(object) = after.as_object_mut() {
            object.remove(key);
        }
    }
    before == after
}

impl Store for SyncingEntryStore {
    fn init(&self) -> Result<()> {
        self.inner.init()
    }

    fn generate_id(&self) -> Result<String> {
        self.inner.generate_id()
    }

    fn add(&self, entry: &Entry) -> Result<()> {
        self.save(&entry.id, None, |store| store.add(entry).map(Some)).map(drop)
    }

    fn get(&self, id: &str) -> Result<Entry> {
        self.inner.get(id)
    }

    fn get_archived(&self, id: &str) -> Result<Entry> {
        self.inner.get_archived(id)
    }

    fn record_recall_access(&self, id: &str, promote: bool) -> Result<()> {
        self.inner.record_recall_access(id, promote)
    }

    fn update(&self, entry: &Entry) -> Result<()> {
        let access_metadata_only = self
            .inner
            .get(&entry.id)
            .or_else(|_| self.inner.get_archived(&entry.id))
            .is_ok_and(|before| is_access_metadata_only_update(&before, entry));
        if access_metadata_only {
            return self.inner.update(entry);
        }
        self.save(&entry.id, None, |store| store.update(entry).map(Some)).map(drop)
    }

    fn update_if_unmodified(
        &self,
        entry: &Entry,
        expected_updated_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<Option<(chrono::DateTime<chrono::Utc>, Entry)>> {
        self.save(&entry.id, None, |store| store.update_if_unmodified(entry, expected_updated_at))
    }

    fn delete(&self, id: &str) -> Result<()> {
        let before = self
            .inner
            .get(id)
            .or_else(|_| self.inner.get_archived(id))
            .ok();
        let team_eligible = before.as_ref().is_some_and(eligible_for_team_entry);
        let foreign = before.as_ref().is_some_and(|entry| {
            entry.scope == Scope::Project
                && origin_is_foreign_or_unknown(
                    entry.origin_project.as_deref(),
                    crate::cloud::resolve_canonical_id(self.inner.cas_dir()).as_deref(),
                )
        });
        // See `share_policy` module docs: a delete fans out to the team queue
        // whatever the row's eligibility, except in a team-only project.
        let deletion = if before.as_ref().is_some_and(is_user_prompt) || foreign {
            QueuedWrite::LocalOnly
        } else {
            let routed = self.routed();
            QueuedWrite::Delete {
                personal: !routed.team_only,
                team: (!routed.team_only || team_eligible).then(|| TeamTarget {
                    active: routed.team_id,
                    row_team: before.and_then(|entry| entry.team_id),
                }),
                team_project: None,
            }
        };
        self.save(id, Some(deletion), |store| store.delete(id).map(Some)).map(drop)
    }

    fn list(&self) -> Result<Vec<Entry>> {
        self.inner.list()
    }

    fn list_by_scope_and_tag(&self, scope: Scope, tag: &str) -> Result<Vec<Entry>> {
        self.inner.list_by_scope_and_tag(scope, tag)
    }

    fn recent_ranked(&self, n: usize) -> Result<Vec<(chrono::DateTime<chrono::Utc>, Entry)>> {
        self.inner.recent_ranked(n)
    }

    fn recent_timestamp(&self, entry: &Entry) -> Result<chrono::DateTime<chrono::Utc>> {
        self.inner.recent_timestamp(entry)
    }

    fn conflict_timestamp(&self, entry: &Entry) -> Result<chrono::DateTime<chrono::Utc>> {
        self.inner.conflict_timestamp(entry)
    }

    fn archive(&self, id: &str) -> Result<()> {
        self.save(id, None, |store| store.archive(id).map(Some)).map(drop)
    }

    fn unarchive(&self, id: &str) -> Result<()> {
        self.save(id, None, |store| store.unarchive(id).map(Some)).map(drop)
    }

    fn list_archived(&self) -> Result<Vec<Entry>> {
        self.inner.list_archived()
    }

    fn list_by_branch(&self, branch: &str) -> Result<Vec<Entry>> {
        self.inner.list_by_branch(branch)
    }

    fn list_pending(&self, limit: usize) -> Result<Vec<Entry>> {
        self.inner.list_pending(limit)
    }

    fn mark_extracted(&self, id: &str) -> Result<()> {
        self.save(id, None, |store| store.mark_extracted(id).map(Some)).map(drop)
    }

    fn list_pinned(&self) -> Result<Vec<Entry>> {
        self.inner.list_pinned()
    }

    fn list_helpful(&self, limit: usize) -> Result<Vec<Entry>> {
        self.inner.list_helpful(limit)
    }

    fn list_by_session(&self, session_id: &str) -> Result<Vec<Entry>> {
        self.inner.list_by_session(session_id)
    }

    fn list_unreviewed_learnings(&self, limit: usize) -> Result<Vec<Entry>> {
        self.inner.list_unreviewed_learnings(limit)
    }

    fn mark_reviewed(&self, id: &str) -> Result<()> {
        self.save(id, None, |store| store.mark_reviewed(id).map(Some)).map(drop)
    }

    fn list_pending_index(&self, limit: usize) -> Result<Vec<Entry>> {
        self.inner.list_pending_index(limit)
    }

    fn mark_indexed(&self, id: &str) -> Result<()> {
        self.inner.mark_indexed(id)
        // Note: We don't queue for sync on mark_indexed as it's a local-only flag
    }

    fn mark_indexed_batch(&self, ids: &[&str]) -> Result<()> {
        self.inner.mark_indexed_batch(ids)
        // Note: We don't queue for sync on mark_indexed as it's a local-only flag
    }

    fn mark_entries_indexed(&self, indexed: &[Entry]) -> Result<()> {
        self.inner.mark_entries_indexed(indexed)
    }

    fn mark_index_pending_batch(&self, ids: &[&str]) -> Result<()> {
        self.inner.mark_index_pending_batch(ids)
        // Index state is local-only and must not enter the cloud sync queue.
    }

    fn cas_dir(&self) -> &Path {
        self.inner.cas_dir()
    }

    fn close(&self) -> Result<()> {
        self.inner.close()
    }
}

#[cfg(test)]
mod tests {
    use crate::cloud::SyncOperation;
    use crate::store::syncing_entry::*;
    use cas_types::MemoryTier;
    use tempfile::TempDir;

    fn create_test_store() -> (TempDir, SyncingEntryStore) {
        let temp = TempDir::new().unwrap();
        let cas_dir = temp.path();

        let inner = SqliteStore::open(cas_dir).unwrap();
        inner.init().unwrap();

        let queue = SyncQueue::open(cas_dir).unwrap();
        queue.init().unwrap();

        let store = SyncingEntryStore::new(Arc::new(inner), Arc::new(queue));
        (temp, store)
    }

    #[test]
    fn test_add_queues_sync() {
        let (temp, store) = create_test_store();
        let queue = SyncQueue::open(temp.path()).unwrap();

        let entry = Entry::new("entry-001".to_string(), "Test content".to_string());
        store.add(&entry).unwrap();

        let pending = queue.pending(10, 5).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].entity_type, EntityType::Entry);
        assert_eq!(pending[0].entity_id, entry.id);
        assert_eq!(pending[0].operation, SyncOperation::Upsert);
    }

    #[test]
    fn user_prompt_stays_local_on_add_update_and_delete() {
        let (temp, store) = create_team_store(None);
        let queue = SyncQueue::open(temp.path()).unwrap();
        let mut entry = Entry::new(
            "prompt-local".to_string(),
            "User request: fix this".to_string(),
        );
        entry.tags.push("user-prompt".to_string());
        store.add(&entry).unwrap();
        assert_eq!(store.get(&entry.id).unwrap().content, entry.content);
        assert_eq!(queue_counts(&queue), (0, 0));

        // An older capture has no share override, but its tag still prevents
        // both queues from receiving an update and clears legacy queued rows.
        let payload = serde_json::to_string(&entry).unwrap();
        queue
            .enqueue(
                EntityType::Entry,
                &entry.id,
                SyncOperation::Upsert,
                Some(&payload),
            )
            .unwrap();
        queue
            .enqueue_for_team(
                EntityType::Entry,
                &entry.id,
                SyncOperation::Upsert,
                Some(&payload),
                TEST_TEAM,
            )
            .unwrap();
        assert_eq!(queue_counts(&queue), (1, 1));
        entry.content.push_str(" now");
        store.update(&entry).unwrap();
        assert_eq!(store.get(&entry.id).unwrap().content, entry.content);
        assert_eq!(queue_counts(&queue), (0, 0));

        store.delete(&entry.id).unwrap();
        assert_eq!(queue_counts(&queue), (0, 0));
    }

    #[test]
    fn test_update_queues_sync() {
        let (temp, store) = create_test_store();
        let queue = SyncQueue::open(temp.path()).unwrap();

        let mut entry = Entry::new("entry-002".to_string(), "Test content".to_string());
        store.add(&entry).unwrap();

        // Clear queue
        queue.clear().unwrap();

        entry.content = "Updated content".to_string();
        store.update(&entry).unwrap();

        let pending = queue.pending(10, 5).unwrap();
        assert_eq!(pending.len(), 1);
        assert!(
            pending[0]
                .payload
                .as_ref()
                .unwrap()
                .contains("Updated content")
        );

        // GH #2919: the wrapper reports and enforces the inner revision, and a
        // conditional merge is queued only when it lands.
        let revision = store.recent_timestamp(&entry).unwrap();
        assert!(revision > entry.created);
        queue.clear().unwrap();
        entry.content = "Stale content".to_string();
        assert!(
            store
                .update_if_unmodified(&entry, entry.created)
                .unwrap()
                .is_none()
        );
        assert!(queue.pending(10, 5).unwrap().is_empty());
        entry.content = "Merged content".to_string();
        let (merged_at, _) = store
            .update_if_unmodified(&entry, revision)
            .unwrap()
            .unwrap();
        let pending = queue.pending(10, 5).unwrap();
        assert_eq!(pending.len(), 1);
        assert!(
            pending[0]
                .payload
                .as_ref()
                .unwrap()
                .contains("Merged content")
        );
        assert_eq!(store.recent_timestamp(&entry).unwrap(), merged_at);
        assert_eq!(store.recent_ranked(1).unwrap()[0].0, merged_at);

        // A tier change keeps the revision but is queued, and the wrapper
        // reports the conflict clock the write advanced.
        queue.clear().unwrap();
        entry.memory_tier = MemoryTier::Cold;
        store.update(&entry).unwrap();
        assert_eq!(store.recent_timestamp(&entry).unwrap(), merged_at);
        assert!(store.conflict_timestamp(&entry).unwrap() > merged_at);
        assert_eq!(queue.pending(10, 5).unwrap().len(), 1);

        // An archive landing as the merge commits: the wrapper queues the row
        // the write returned rather than failing an active-only reload.
        rusqlite::Connection::open(temp.path().join("cas.db"))
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER archive_on_merge AFTER UPDATE OF content ON entries
                 BEGIN UPDATE entries SET archived = 1 WHERE id = NEW.id; END",
            )
            .unwrap();
        queue.clear().unwrap();
        entry.content = "Merged as archived".to_string();
        let (archived_at, persisted) = store
            .update_if_unmodified(&entry, merged_at)
            .unwrap()
            .unwrap();
        assert!(persisted.archived);
        let pending = queue.pending(10, 5).unwrap();
        let payload: Entry = serde_json::from_str(pending[0].payload.as_ref().unwrap()).unwrap();
        assert!(payload.archived);
        assert_eq!(payload.content, "Merged as archived");

        // A merge from a caller that read the row active is now a conflict,
        // and nothing is queued.
        queue.clear().unwrap();
        entry.content = "Merged after archive".to_string();
        assert!(
            store
                .update_if_unmodified(&entry, archived_at)
                .unwrap()
                .is_none()
        );
        assert!(queue.pending(10, 5).unwrap().is_empty());
    }

    #[test]
    fn update_archived_entry_queues_persisted_state_without_false_failure() {
        let (temp, store) = create_test_store();
        let queue = SyncQueue::open(temp.path()).unwrap();
        let mut entry = Entry::new("entry-archive-update".into(), "Archive me".into());
        store.add(&entry).unwrap();
        queue.clear().unwrap();

        // Opinion contradiction archives by updating the entry, rather than
        // calling Store::archive. The post-write read must follow its state.
        entry.archived = true;
        store
            .update(&entry)
            .expect("archive update must report success");
        assert!(store.get(&entry.id).is_err());
        assert!(store.get_archived(&entry.id).unwrap().archived);
        let pending = queue.pending(10, 5).unwrap();
        assert_eq!(pending.len(), 1);
        let payload: Entry = serde_json::from_str(pending[0].payload.as_ref().unwrap()).unwrap();
        assert!(payload.archived);
        assert_eq!(
            payload.origin_project,
            store.get_archived(&entry.id).unwrap().origin_project
        );

        queue.clear().unwrap();
        let mut archived = store.get_archived(&entry.id).unwrap();
        archived.reinforce();
        store.update(&archived).unwrap();
        assert!(queue.pending(10, 5).unwrap().is_empty());

        archived.content = "Edited while archived".into();
        store.update(&archived).unwrap();
        let pending = queue.pending(10, 5).unwrap();
        assert_eq!(pending.len(), 1);
        let payload: Entry = serde_json::from_str(pending[0].payload.as_ref().unwrap()).unwrap();
        assert!(payload.archived);
        assert_eq!(payload.content, archived.content);
    }

    #[test]
    fn conditional_merge_on_markdown_store_is_queued() {
        let temp = TempDir::new().unwrap();
        let inner = crate::store::MarkdownStore::open(temp.path()).unwrap();
        inner.init().unwrap();
        let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
        queue.init().unwrap();
        SqliteStore::open(temp.path()).unwrap().init().unwrap();
        let store = SyncingEntryStore::new(Arc::new(inner), queue.clone());

        let mut entry = Entry::new("markdown-merge".into(), "Original".into());
        store.add(&entry).unwrap();
        queue.clear().unwrap();
        entry.content = "Merged".into();
        let read_at = store.recent_timestamp(&entry).unwrap();
        assert!(
            store
                .update_if_unmodified(&entry, read_at)
                .unwrap()
                .is_some()
        );

        let pending = queue.pending(10, 5).unwrap();
        assert_eq!(pending.len(), 1);
        assert!(pending[0].payload.as_deref().unwrap().contains("Merged"));

        // cas-575b: the file is written before the push is queued, so a push
        // that cannot be queued does not fail the save.
        rusqlite::Connection::open(temp.path().join("cas.db"))
            .unwrap()
            .execute_batch("DROP TABLE sync_queue")
            .unwrap();
        entry.content = "Edited".into();
        store.update(&entry).unwrap();
        assert_eq!(store.get(&entry.id).unwrap().content, "Edited");
    }

    #[test]
    fn access_metadata_only_update_does_not_queue_sync() {
        let (temp, store) = create_test_store();
        let queue = SyncQueue::open(temp.path()).unwrap();

        let entry = Entry::new(
            "entry-access-refresh".to_string(),
            "Test content".to_string(),
        );
        store.add(&entry).unwrap();
        queue.clear().unwrap();

        let mut surfaced = store.get(&entry.id).unwrap();
        surfaced.reinforce();
        store.update(&surfaced).unwrap();

        assert!(
            queue.pending(10, 5).unwrap().is_empty(),
            "SessionStart access reinforcement is local telemetry, not a content push"
        );
        assert_eq!(store.get(&entry.id).unwrap().access_count, 1);
    }

    #[test]
    fn test_delete_queues_sync() {
        let (temp, store) = create_test_store();
        let queue = SyncQueue::open(temp.path()).unwrap();

        let entry = Entry::new("entry-003".to_string(), "Test content".to_string());
        store.add(&entry).unwrap();

        // Clear queue
        queue.clear().unwrap();

        store.delete(&entry.id).unwrap();

        let pending = queue.pending(10, 5).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].operation, SyncOperation::Delete);
    }

    // ── Dual-enqueue behaviour (cas-82a1) ────────────────────────────────

    use cas_types::{EntryType, Scope, ShareScope};

    use crate::store::share_policy::TEST_TEAM_UUID as TEST_TEAM;

    /// Build a SyncingEntryStore with a team configured via CloudConfig.
    fn create_team_store(team_auto_promote: Option<bool>) -> (TempDir, SyncingEntryStore) {
        let temp = TempDir::new().unwrap();
        let cas_dir = temp.path();

        let inner = SqliteStore::open(cas_dir).unwrap();
        inner.init().unwrap();

        let queue = SyncQueue::open(cas_dir).unwrap();
        queue.init().unwrap();

        let mut cfg = CloudConfig::default();
        cfg.set_team(TEST_TEAM, "test-team");
        cfg.team_auto_promote = team_auto_promote;

        let store = SyncingEntryStore::new(Arc::new(inner), Arc::new(queue))
            .with_cloud_config(Arc::new(cfg));
        (temp, store)
    }

    /// Convenience: count rows in personal queue (team_id = '') and in
    /// the given team's queue.
    fn queue_counts(queue: &SyncQueue) -> (usize, usize) {
        let personal = queue.pending(100, 5).unwrap().len();
        let team = queue.pending_for_team(TEST_TEAM, 100, 5).unwrap().len();
        (personal, team)
    }

    #[test]
    fn dual_enqueue_when_team_configured_and_entry_eligible() {
        let (temp, store) = create_team_store(None);
        let queue = SyncQueue::open(temp.path()).unwrap();

        // Default Entry is Project scope, Learning type, no share override —
        // passes T1 filter.
        let entry = Entry::new("p-test-001".to_string(), "team-visible".to_string());
        store.add(&entry).unwrap();

        let (personal, team) = queue_counts(&queue);
        assert_eq!(personal, 1, "personal queue should have the entry");
        assert_eq!(team, 1, "team queue should have the entry (dual-enqueue)");
    }

    #[test]
    fn team_only_entry_routes_project_to_team_and_keeps_private_local() {
        // GH #2920: a team-only project never runs the personal push, so every
        // personal row it queued (Preference memories) waited forever.
        let (temp, mut store) = create_team_store(None);
        store.team_only = true;
        let queue = SyncQueue::open(temp.path()).unwrap();
        let project = Entry::new("team-only-entry".to_string(), "shared".to_string());
        store.add(&project).unwrap();
        assert_eq!(queue_counts(&queue), (0, 1));

        let mut preference = Entry::new("pref-entry".to_string(), "I use vim".to_string());
        preference.entry_type = EntryType::Preference;
        let mut private = Entry::new("private-entry".to_string(), "private".to_string());
        private.share = Some(ShareScope::Private);
        for mut entry in [preference, private] {
            store.add(&entry).unwrap();
            entry.content.push_str(" (edited)");
            store.update(&entry).unwrap();
            assert_eq!(store.get(&entry.id).unwrap().content, entry.content);
            store.delete(&entry.id).unwrap();
        }
        let team = queue.pending_for_team(TEST_TEAM, 100, 5).unwrap();
        assert_eq!(queue_counts(&queue), (0, 1), "private writes stay local");
        assert_eq!(team[0].entity_id, project.id, "the team sees only its entry, once");
    }

    #[test]
    fn team_only_update_retains_the_older_personal_copy() {
        let (temp, mut store) = create_team_store(None);
        let queue = SyncQueue::open(temp.path()).unwrap();
        let mut entry = Entry::new("switching-entry".to_string(), "before".to_string());
        store.add(&entry).unwrap();
        assert_eq!(queue_counts(&queue), (1, 1));

        let original_personal = queue.pending(10, 5).unwrap().remove(0).payload;
        store.team_only = true;
        entry.content = "after".to_string();
        store.update(&entry).unwrap();
        assert_eq!(queue_counts(&queue), (1, 1));
        assert_eq!(queue.pending(10, 5).unwrap().remove(0).payload, original_personal,
            "routing changes must preserve the original mutation payload");
        // An unproven personal row stays recoverable through a delete too.
        store.delete(&entry.id).unwrap();
        let personal = queue.pending(10, 5).unwrap();
        assert_eq!((personal.len(), personal[0].payload.clone()), (1, original_personal));
    }

    #[test]
    fn team_only_without_team_keeps_personal_queue() {
        let (temp, store) = create_test_store();
        let mut config = CloudConfig::default();
        config.team_only = true;
        let store = store.with_cloud_config(Arc::new(config));
        let queue = SyncQueue::open(temp.path()).unwrap();
        store
            .add(&Entry::new(
                "unlinked-entry".to_string(),
                "local".to_string(),
            ))
            .unwrap();
        assert_eq!(queue.pending(10, 5).unwrap().len(), 1);
    }

    #[test]
    fn personal_only_when_no_cloud_config_attached() {
        // No with_cloud_config call — historical behavior preserved.
        let (temp, store) = create_test_store();
        let queue = SyncQueue::open(temp.path()).unwrap();

        let entry = Entry::new("p-test-002".to_string(), "no-team".to_string());
        store.add(&entry).unwrap();

        let (personal, team) = queue_counts(&queue);
        assert_eq!(personal, 1);
        assert_eq!(team, 0, "no team configured → no team enqueue");
    }

    #[test]
    fn personal_only_when_team_id_unset() {
        let (temp, store) = {
            let temp = TempDir::new().unwrap();
            let cas_dir = temp.path();
            let inner = SqliteStore::open(cas_dir).unwrap();
            inner.init().unwrap();
            let queue = SyncQueue::open(cas_dir).unwrap();
            queue.init().unwrap();
            // CloudConfig with no team set.
            let cfg = CloudConfig::default();
            let store = SyncingEntryStore::new(Arc::new(inner), Arc::new(queue))
                .with_cloud_config(Arc::new(cfg));
            (temp, store)
        };
        let queue = SyncQueue::open(temp.path()).unwrap();

        let entry = Entry::new("p-test-003".to_string(), "no-team-id".to_string());
        store.add(&entry).unwrap();

        let (personal, team) = queue_counts(&queue);
        assert_eq!(personal, 1);
        assert_eq!(team, 0);
    }

    #[test]
    fn personal_only_when_entry_is_preference_type() {
        let (temp, store) = create_team_store(None);
        let queue = SyncQueue::open(temp.path()).unwrap();

        let mut entry = Entry::new("p-pref-001".to_string(), "I use vim".to_string());
        entry.entry_type = EntryType::Preference;
        store.add(&entry).unwrap();

        let (personal, team) = queue_counts(&queue);
        assert_eq!(personal, 1);
        assert_eq!(team, 0, "Preference type never auto-promotes");
    }

    #[test]
    fn personal_only_when_entry_is_global_scope() {
        let (temp, store) = create_team_store(None);
        let queue = SyncQueue::open(temp.path()).unwrap();

        let mut entry = Entry::new("g-test-001".to_string(), "global learning".to_string());
        entry.scope = Scope::Global;
        store.add(&entry).unwrap();

        let (personal, team) = queue_counts(&queue);
        assert_eq!(personal, 1);
        assert_eq!(team, 0, "Global scope never auto-promotes");
    }

    #[test]
    fn personal_only_when_share_is_private_override() {
        let (temp, store) = create_team_store(None);
        let queue = SyncQueue::open(temp.path()).unwrap();

        let mut entry = Entry::new("p-priv-001".to_string(), "I tried X".to_string());
        entry.share = Some(ShareScope::Private);
        store.add(&entry).unwrap();

        let (personal, team) = queue_counts(&queue);
        assert_eq!(personal, 1);
        assert_eq!(team, 0, "share=Private overrides auto-rule");
    }

    #[test]
    fn dual_enqueue_when_share_is_team_override_even_for_global_preference() {
        // The most extreme override: Global Preference with share=Team still
        // dual-enqueues per precedence table row (though server pull-filter
        // will strip Preference; user warned at T5 CLI time).
        let (temp, store) = create_team_store(None);
        let queue = SyncQueue::open(temp.path()).unwrap();

        let mut entry = Entry::new("g-pref-001".to_string(), "team-wide pref".to_string());
        entry.scope = Scope::Global;
        entry.entry_type = EntryType::Preference;
        entry.share = Some(ShareScope::Team);
        store.add(&entry).unwrap();

        let (personal, team) = queue_counts(&queue);
        assert_eq!(personal, 1);
        assert_eq!(
            team, 1,
            "share=Team forces promotion even for Global+Preference"
        );
    }

    #[test]
    fn personal_only_when_team_auto_promote_disabled() {
        // team_id is set but the coarse kill-switch is engaged — the
        // syncing store sees active_team_id() == None and does NOT
        // dual-enqueue anything.
        let (temp, store) = create_team_store(Some(false));
        let queue = SyncQueue::open(temp.path()).unwrap();

        let entry = Entry::new("p-kill-001".to_string(), "should stay local".to_string());
        store.add(&entry).unwrap();

        let (personal, team) = queue_counts(&queue);
        assert_eq!(personal, 1);
        assert_eq!(
            team, 0,
            "team_auto_promote=false disables dual-enqueue even with team_id set"
        );
    }

    #[test]
    fn delete_dual_enqueues_when_team_configured() {
        let (temp, store) = create_team_store(None);
        let queue = SyncQueue::open(temp.path()).unwrap();

        let entry = Entry::new("p-del-001".to_string(), "to-be-deleted".to_string());
        store.add(&entry).unwrap();
        // Clear so we can count the delete alone.
        queue.clear().unwrap();

        store.delete(&entry.id).unwrap();

        let (personal, team) = queue_counts(&queue);
        assert_eq!(personal, 1);
        assert_eq!(team, 1, "delete fans out to team queue too");
    }

    #[test]
    fn delete_personal_only_when_kill_switch_engaged() {
        // Regression guard for the kill-switch: team_auto_promote=false
        // must silence both upsert AND delete team enqueues. A future
        // refactor that drops active_team_id() from queue_delete would
        // leak deletes to the team queue when the user has opted out.
        let (temp, store) = create_team_store(Some(false));
        let queue = SyncQueue::open(temp.path()).unwrap();

        let entry = Entry::new("p-del-002".to_string(), "kill-switched delete".to_string());
        store.add(&entry).unwrap();
        queue.clear().unwrap();

        store.delete(&entry.id).unwrap();

        let (personal, team) = queue_counts(&queue);
        assert_eq!(personal, 1);
        assert_eq!(team, 0, "kill-switch silences delete fan-out");
    }
}
