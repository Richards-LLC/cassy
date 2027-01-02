//! Syncing skill store wrapper
//!
//! Automatically queues skill changes for cloud sync on add/update/delete.
//! When a team is configured and the skill passes the T1 filter policy,
//! the write is dual-enqueued to both the personal queue and the team queue.

use std::sync::Arc;

use crate::cloud::sync_queue::{QueuedWrite, TeamTarget};
use crate::cloud::{CloudConfig, EntityType, SyncQueue};
use crate::store::queued_save::{queue_after, queue_step};
use crate::store::share_policy::{LiveCloudConfig, eligible_for_team_skill, resolve_team_id};
use crate::store::{Result, SkillStore, SqliteSkillStore};
use crate::types::{Scope, Skill, SkillStatus};
use cas_store::SkillVersion;

/// A skill store wrapper that queues changes for cloud sync
#[derive(Clone)]
pub struct SyncingSkillStore {
    inner: Arc<dyn SkillStore>,
    queue: Arc<SyncQueue>,
    /// Pre-resolved team UUID for dual-enqueue; see
    /// `SyncingEntryStore::team_id` for the protocol. `None` preserves
    /// personal-only behaviour.
    team_id: Option<Arc<str>>,
    team_only: bool,
    live_config: Option<LiveCloudConfig>,
}

impl SyncingSkillStore {
    /// Create a new syncing skill store (personal queue only).
    pub fn new(inner: Arc<dyn SkillStore>, queue: Arc<SyncQueue>) -> Self {
        Self {
            inner,
            queue,
            team_id: None,
            team_only: false,
            live_config: None,
        }
    }

    /// Attach a cloud config for team auto-promotion.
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

    fn queued_upsert(&self, skill: &Skill) -> Result<QueuedWrite> {
        let eligible = eligible_for_team_skill(skill);
        Ok(QueuedWrite::Upsert {
            payload: serde_json::to_string(skill)?,
            personal: !(self.team_only && eligible),
            team: eligible
                .then(|| TeamTarget { active: self.team_id.clone(), row_team: skill.team_id.clone() }),
        })
    }

    /// Run `write` on skill `id` with its push: `deletion`, or an upsert of
    /// the row as committed. The table has no scope column, so a saved skill's
    /// own `scope` is passed along.
    fn save(
        &self,
        id: &str,
        scope: Scope,
        deletion: Option<QueuedWrite>,
        write: impl Fn(&dyn SkillStore) -> Result<()>,
    ) -> Result<()> {
        let (this, removed) = (self.routed(), deletion.clone());
        let after = this.clone();
        let step = queue_step(&self.queue, EntityType::Skill, move |tx, id| match &removed {
            Some(deletion) => Ok(deletion.clone()),
            None => this.queued_upsert(&Skill { scope, ..SqliteSkillStore::get_on(tx, id)? }),
        });
        if let Some(store) = self.inner.with_commit_step(&self.queue.db_path(), step) {
            return write(&*store);
        }
        write(&*self.inner)?;
        queue_after(&self.queue, EntityType::Skill, id, || match deletion {
            Some(deletion) => Ok(deletion),
            None => after.queued_upsert(&Skill { scope, ..self.inner.get(id)? }),
        });
        Ok(())
    }

    fn delete_with(&self, id: &str, write: impl Fn(&dyn SkillStore) -> Result<()>) -> Result<()> {
        let before = self.inner.get(id).ok();
        let eligible = before.as_ref().is_some_and(eligible_for_team_skill);
        // See `share_policy` module docs: a delete fans out to the team queue
        // whatever the row's eligibility, except in a team-only project.
        let routed = self.routed();
        let deletion = QueuedWrite::Delete {
            personal: !(routed.team_only && eligible),
            team: (!routed.team_only || eligible).then(|| TeamTarget {
                active: routed.team_id,
                row_team: before.as_ref().and_then(|skill| skill.team_id.clone()),
            }),
            team_project: None,
        };
        // Deleting a retired skill writes no row, but still queues the delete.
        if before.is_some_and(|skill| skill.status == SkillStatus::Retired) {
            write(&*self.inner)?;
            queue_after(&self.queue, EntityType::Skill, id, || Ok(deletion));
            return Ok(());
        }
        self.save(id, Scope::default(), Some(deletion), write)
    }
}

impl SkillStore for SyncingSkillStore {
    fn init(&self) -> Result<()> {
        self.inner.init()
    }

    fn generate_id(&self) -> Result<String> {
        self.inner.generate_id()
    }

    fn add(&self, skill: &Skill) -> Result<()> {
        self.save(&skill.id, skill.scope, None, |store| store.add(skill))
    }

    fn get(&self, id: &str) -> Result<Skill> {
        self.inner.get(id)
    }

    fn update(&self, skill: &Skill) -> Result<()> {
        self.save(&skill.id, skill.scope, None, |store| store.update(skill))
    }

    fn update_with_metadata(
        &self,
        skill: &Skill,
        changed_by: Option<&str>,
        change_note: Option<&str>,
    ) -> Result<()> {
        self.save(&skill.id, skill.scope, None, |store| {
            store.update_with_metadata(skill, changed_by, change_note)
        })
    }

    fn delete(&self, id: &str) -> Result<()> {
        self.delete_with(id, |store| store.delete(id))
    }

    fn delete_with_metadata(
        &self,
        id: &str,
        changed_by: Option<&str>,
        change_note: Option<&str>,
    ) -> Result<()> {
        self.delete_with(id, |store| store.delete_with_metadata(id, changed_by, change_note))
    }

    fn list_versions(&self, id: &str) -> Result<Vec<SkillVersion>> {
        self.inner.list_versions(id)
    }

    fn restore_version(
        &self,
        id: &str,
        version: Option<i64>,
        changed_by: Option<&str>,
        change_note: Option<&str>,
    ) -> Result<()> {
        self.save(id, Scope::default(), None, |store| {
            store.restore_version(id, version, changed_by, change_note)
        })
    }

    fn list(&self, status: Option<SkillStatus>) -> Result<Vec<Skill>> {
        self.inner.list(status)
    }

    fn list_enabled(&self) -> Result<Vec<Skill>> {
        self.inner.list_enabled()
    }

    fn search(&self, query: &str) -> Result<Vec<Skill>> {
        self.inner.search(query)
    }

    fn close(&self) -> Result<()> {
        self.inner.close()
    }
}

#[cfg(test)]
mod tests {
    use crate::cloud::SyncOperation;
    use crate::store::syncing_skill::*;
    use crate::types::SkillType;
    use tempfile::TempDir;

    fn create_test_store() -> (TempDir, SyncingSkillStore) {
        let temp = TempDir::new().unwrap();
        let cas_dir = temp.path();

        let inner = SqliteSkillStore::open(cas_dir).unwrap();
        inner.init().unwrap();

        let queue = SyncQueue::open(cas_dir).unwrap();
        queue.init().unwrap();

        let store = SyncingSkillStore::new(Arc::new(inner), Arc::new(queue));
        (temp, store)
    }

    #[test]
    fn test_add_queues_sync() {
        let (temp, store) = create_test_store();
        let queue = SyncQueue::open(temp.path()).unwrap();

        let mut skill = Skill::new("test-skill".to_string(), "Test Skill".to_string());
        skill.description = "A test skill".to_string();
        skill.invocation = "test".to_string();
        skill.skill_type = SkillType::Command;
        store.add(&skill).unwrap();

        let pending = queue.pending(10, 5).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].entity_type, EntityType::Skill);
        assert_eq!(pending[0].entity_id, skill.id);
        assert_eq!(pending[0].operation, SyncOperation::Upsert);
    }

    #[test]
    fn test_delete_queues_sync() {
        let (temp, store) = create_test_store();
        let queue = SyncQueue::open(temp.path()).unwrap();

        let mut skill = Skill::new("test-skill-2".to_string(), "Test Skill".to_string());
        skill.description = "A test skill".to_string();
        skill.invocation = "test".to_string();
        skill.skill_type = SkillType::Command;
        store.add(&skill).unwrap();

        // Clear queue
        queue.clear().unwrap();

        store.delete(&skill.id).unwrap();

        let pending = queue.pending(10, 5).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].operation, SyncOperation::Delete);
    }

    // ── Dual-enqueue behaviour (cas-82a1) ────────────────────────────────

    use cas_types::Scope;

    use crate::store::share_policy::TEST_TEAM_UUID as TEST_TEAM;

    fn create_team_store(team_auto_promote: Option<bool>) -> (TempDir, SyncingSkillStore) {
        let temp = TempDir::new().unwrap();
        let cas_dir = temp.path();
        let inner = SqliteSkillStore::open(cas_dir).unwrap();
        inner.init().unwrap();
        let queue = SyncQueue::open(cas_dir).unwrap();
        queue.init().unwrap();
        let mut cfg = CloudConfig::default();
        cfg.set_team(TEST_TEAM, "test-team");
        cfg.team_auto_promote = team_auto_promote;
        let store = SyncingSkillStore::new(Arc::new(inner), Arc::new(queue))
            .with_cloud_config(Arc::new(cfg));
        (temp, store)
    }

    fn make_skill(id: &str) -> Skill {
        let mut skill = Skill::new(id.to_string(), "Test Skill".to_string());
        skill.description = "A test skill".to_string();
        skill.invocation = "test".to_string();
        skill.skill_type = SkillType::Command;
        skill
    }

    fn queue_counts(queue: &SyncQueue) -> (usize, usize) {
        let personal = queue.pending(100, 5).unwrap().len();
        let team = queue.pending_for_team(TEST_TEAM, 100, 5).unwrap().len();
        (personal, team)
    }

    #[test]
    fn skill_dual_enqueue_when_team_configured_and_project_scope() {
        let (temp, store) = create_team_store(None);
        let queue = SyncQueue::open(temp.path()).unwrap();

        // Skill::new defaults to Global scope; explicitly set Project for
        // the auto-promote path (Skill type has no Preference analogue,
        // so scope is the only predicate input).
        let mut skill = make_skill("p-skill-001");
        skill.scope = Scope::Project;
        store.add(&skill).unwrap();

        let (personal, team) = queue_counts(&queue);
        assert_eq!(personal, 1);
        assert_eq!(team, 1);
    }

    #[test]
    fn team_only_skill_routes_project_to_team_and_global_to_personal() {
        let (temp, mut store) = create_team_store(None);
        store.team_only = true;
        let queue = SyncQueue::open(temp.path()).unwrap();
        let mut project = make_skill("team-only-skill");
        project.scope = Scope::Project;
        store.add(&project).unwrap();
        assert_eq!(queue_counts(&queue), (0, 1));

        let global = make_skill("global-skill");
        store.add(&global).unwrap();
        assert_eq!(queue_counts(&queue), (1, 1));
    }

    #[test]
    fn skill_personal_only_when_global_scope() {
        let (temp, store) = create_team_store(None);
        let queue = SyncQueue::open(temp.path()).unwrap();

        let mut skill = make_skill("g-skill-001");
        skill.scope = Scope::Global;
        store.add(&skill).unwrap();

        let (personal, team) = queue_counts(&queue);
        assert_eq!(personal, 1);
        assert_eq!(team, 0);
    }

    #[test]
    fn skill_personal_only_when_kill_switch_engaged() {
        let (temp, store) = create_team_store(Some(false));
        let queue = SyncQueue::open(temp.path()).unwrap();

        // Project scope so we'd otherwise dual-enqueue; kill-switch must
        // still suppress it.
        let mut skill = make_skill("p-skill-002");
        skill.scope = Scope::Project;
        store.add(&skill).unwrap();

        let (personal, team) = queue_counts(&queue);
        assert_eq!(personal, 1);
        assert_eq!(team, 0);
    }

    #[test]
    fn skill_delete_dual_enqueues_when_team_configured() {
        let (temp, store) = create_team_store(None);
        let queue = SyncQueue::open(temp.path()).unwrap();

        let mut skill = make_skill("p-skill-003");
        skill.scope = Scope::Project;
        store.add(&skill).unwrap();
        queue.clear().unwrap();

        store.delete(&skill.id).unwrap();

        let (personal, team) = queue_counts(&queue);
        assert_eq!(personal, 1);
        assert_eq!(team, 1);
    }
}
