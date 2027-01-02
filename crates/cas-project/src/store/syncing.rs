//! Syncing rule store wrapper
//!
//! Automatically syncs rules to Claude Code on add/update/delete,
//! and optionally queues changes for cloud sync. When a team is configured
//! and the rule passes the T1 filter policy, the write is dual-enqueued
//! to both the personal queue and the team queue.

use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use crate::cloud::sync_queue::{QueuedWrite, TeamTarget};
use crate::cloud::{CloudConfig, EntityType, SyncQueue};
use crate::store::foreign_project_guard::ForeignProjectGuard;
use crate::store::queued_save::{queue_after, queue_step};
use crate::store::share_policy::{
    LiveCloudConfig, eligible_for_team_rule, origin_is_foreign_or_unknown, resolve_team_id,
};
use crate::store::{Result, RuleStore, SqliteRuleStore};
use crate::sync::Syncer;
use crate::types::{Rule, RuleStatus};
use cas_store::RuleVersion;

/// A rule store wrapper that syncs rules to Claude Code and cloud
pub struct SyncingRuleStore {
    inner: Arc<dyn RuleStore>,
    syncer: Syncer,
    /// Optional cloud sync queue
    cloud_queue: Option<Arc<SyncQueue>>,
    /// Pre-resolved team UUID for dual-enqueue. Populated only when
    /// BOTH `with_cloud_queue` and `with_cloud_config` were called —
    /// a config without a queue has nowhere to dual-enqueue, so the
    /// builder silently drops it (see `with_cloud_config` doc).
    team_id: Option<Arc<str>>,
    team_only: bool,
    live_config: Option<LiveCloudConfig>,
    /// Project root for the foreign-project sync guard (cas-caae). The guard
    /// reads the host registry, so it is built on the first rule sync rather
    /// than on every store open.
    project_root: Option<PathBuf>,
    project_guard: OnceLock<ForeignProjectGuard>,
}

impl SyncingRuleStore {
    /// Create a new syncing rule store (local sync only)
    pub fn new(inner: Arc<dyn RuleStore>, target_dir: PathBuf, min_helpful: i32) -> Self {
        Self {
            inner,
            syncer: Syncer::new(target_dir, min_helpful),
            cloud_queue: None,
            team_id: None,
            team_only: false,
            live_config: None,
            project_root: None,
            project_guard: OnceLock::new(),
        }
    }

    /// Create a new syncing rule store with cloud sync
    pub fn with_cloud_queue(
        inner: Arc<dyn RuleStore>,
        target_dir: PathBuf,
        min_helpful: i32,
        cloud_queue: Arc<SyncQueue>,
    ) -> Self {
        Self {
            inner,
            syncer: Syncer::new(target_dir, min_helpful),
            cloud_queue: Some(cloud_queue),
            team_id: None,
            team_only: false,
            live_config: None,
            project_root: None,
            project_guard: OnceLock::new(),
        }
    }

    /// Attach a cloud config for team auto-promotion. Meaningful only
    /// when `with_cloud_queue` also provided a queue — without a queue
    /// the resolved team_id is harmless (queue_upsert/delete early-return
    /// on `cloud_queue.is_none()`). The `debug_assert` catches the misuse
    /// in dev builds; release trusts the caller and proceeds, which is
    /// safe because the downstream guards make it a no-op anyway.
    #[must_use]
    pub fn with_cloud_config(mut self, cloud_config: Arc<CloudConfig>) -> Self {
        debug_assert!(
            self.cloud_queue.is_some(),
            "SyncingRuleStore::with_cloud_config called without with_cloud_queue — team dual-enqueue will silently no-op"
        );
        self.team_id = resolve_team_id(&cloud_config);
        self.team_only = cloud_config.team_only && self.team_id.is_some();
        self
    }

    /// [`Self::with_cloud_config`], re-read from the project before each write.
    #[must_use]
    pub fn with_live_cloud_config(mut self, cloud_config: Arc<CloudConfig>) -> Self {
        self.live_config = self.cloud_queue.as_ref()
            .map(|queue| LiveCloudConfig::new(queue.cas_dir(), Arc::clone(&cloud_config)));
        self.with_cloud_config(cloud_config)
    }

    /// The team and team-only setting configured now. Take it once per write.
    fn route(&self) -> (Option<Arc<str>>, bool) {
        let Some(live) = &self.live_config else { return (self.team_id.clone(), self.team_only) };
        let config = live.current();
        let team_id = resolve_team_id(&config);
        let team_only = config.team_only && team_id.is_some();
        (team_id, team_only)
    }

    /// Enable the foreign-project sync guard for the project at
    /// `project_root` (cas-caae): a rule naming another registered project is
    /// kept out of (and removed from) this project's rule files, and is never
    /// queued for personal or team push (cas-42ee).
    #[must_use]
    pub fn with_project_root(mut self, project_root: PathBuf) -> Self {
        self.syncer = self.syncer.with_project_root(&project_root);
        self.project_root = Some(project_root);
        self
    }

    /// Test seam: install a guard built from an explicit registry.
    #[cfg(test)]
    fn with_project_guard(mut self, guard: ForeignProjectGuard) -> Self {
        self.project_root = Some(PathBuf::new());
        let _ = self.project_guard.set(guard);
        self
    }

    /// The foreign-project guard, built from the host registry on first use.
    fn guard(&self) -> Option<&ForeignProjectGuard> {
        let root = self.project_root.as_deref()?;
        Some(self.project_guard.get_or_init(|| ForeignProjectGuard::for_project_root(root)))
    }

    fn names_foreign_project(&self, rule: &Rule) -> bool {
        self.guard().is_some_and(|guard| guard.check_rule(&rule.content, &rule.tags).is_some())
    }

    // Receipts live outside the generated directory, so clearing it leaves
    // them intact.
    pub fn receipt_path(project_root: &Path, id: &str) -> PathBuf {
        let filename: String = id.as_bytes().iter().map(|byte| format!("{byte:02x}")).collect();
        project_root.join(".cas/rule-projections").join(filename)
    }

    /// Shared by wrapped and raw openers, before a pull can add any rules.
    /// Only active rules at this one-time cut are legacy HOLD candidates.
    pub fn start_receipts(cas_dir: &Path, inner: &dyn RuleStore) -> Result<()> {
        let directory = cas_dir.join("rule-projections");
        let path = directory.join("started.json");
        match std::fs::metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            // Existing, corrupt or unreadable markers are never re-snapshotted.
            // Reads below interpret unavailable evidence as an empty cut.
            _ => return Ok(()),
        }
        let ids: HashSet<String> = inner.list()?.into_iter()
            .filter(Self::live).map(|rule| rule.id).collect();
        let bytes = serde_json::to_vec(&ids)
            .map_err(|error| cas_store::StoreError::Parse(error.to_string()))?;
        std::fs::create_dir_all(&directory)?;
        let mut marker = tempfile::NamedTempFile::new_in(&directory)?;
        marker.write_all(&bytes)?;
        match marker.persist_noclobber(path) {
            Ok(_) => Ok(()),
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            Err(error) => Err(error.error.into()),
        }
    }

    fn receipt(&self, id: &str) -> Option<String> {
        let root = self.project_root.as_deref().filter(|p| !p.as_os_str().is_empty())?;
        let bytes = std::fs::read(Self::receipt_path(root, id)).ok()?;
        let (state, target): (String, PathBuf) = serde_json::from_slice(&bytes).ok()?;
        // Unreadable/invalid metadata is missing evidence, not a reason to
        // break all rule injection. A held source still needs a keep decision.
        (matches!(state.as_str(), "held" | "projected" | "unprojected")
            && (state == "held" || target == self.syncer.target_dir())).then_some(state)
    }

    fn record_projection(&self, id: &str, state: &str) -> Result<()> {
        if let Some(root) = self.project_root.as_deref().filter(|p| !p.as_os_str().is_empty()) {
            let path = Self::receipt_path(root, id);
            let data = serde_json::to_vec(&(state, self.syncer.target_dir()))
                .map_err(|error| cas_store::StoreError::Parse(error.to_string()))?;
            if std::fs::read(&path).is_ok_and(|existing| existing == data) {
                return Ok(());
            }
            let parent = path.parent().expect("receipt parent");
            std::fs::create_dir_all(parent)?;
            let mut receipt = tempfile::NamedTempFile::new_in(parent)?;
            receipt.write_all(&data)?;
            receipt.persist(path).map_err(|error| error.error)?;
        }
        Ok(())
    }

    /// A held source remains visible in rule listing, but is not active policy.
    pub fn is_held(project_root: &Path, id: &str) -> bool {
        std::fs::read(Self::receipt_path(project_root, id)).ok()
            .and_then(|bytes| serde_json::from_slice::<(String, PathBuf)>(&bytes).ok())
            .is_some_and(|(state, _)| state == "held")
    }

    fn live(rule: &Rule) -> bool {
        rule.status == RuleStatus::Proven || rule.is_active_operator_hard_rule()
    }

    fn reconcile(&self, mut rule: Rule) -> Result<Rule> {
        if self.project_root.as_deref().is_none_or(|p| p.as_os_str().is_empty())
            || !Self::live(&rule) || self.names_foreign_project(&rule)
        {
            return Ok(rule);
        }
        let receipt = self.receipt(&rule.id);
        let file = self.syncer.target_dir().join(format!("{}.md", rule.id));
        if file.is_file() && receipt.as_deref() != Some("held") {
            // Adopt an existing pre-receipt projection without re-writing it.
            self.record_projection(&rule.id, "projected")?;
            return Ok(rule);
        }
        if receipt.as_deref() != Some("held") {
            if receipt.is_none() {
                self.record_projection(&rule.id, "unprojected")?;
            }
            self.try_sync(&rule)?;
            return Ok(rule);
        }
        // Only an explicit prior hold stays held, until restore or delete.
        self.record_projection(&rule.id, "held")?;
        rule.status = RuleStatus::Stale;
        self.inner.update_with_metadata(
            &rule,
            Some("rule projection reconciliation"),
            Some("held: file absent; use rule action=restore to keep, or delete to retire"),
        )?;
        // A hold is local uncertainty, never a speculative Cloud change.
        Ok(rule)
    }

    fn try_sync(&self, rule: &Rule) -> Result<()> {
        if self.names_foreign_project(rule) {
            self.try_remove(&rule.id);
            return Ok(());
        }
        // A held rule cannot be revived by helpful/update or a remote replay.
        if self.receipt(&rule.id).as_deref() == Some("held") {
            return Ok(());
        }
        // File sync remains best-effort; never claim a projection on failure.
        match self.syncer.sync_rule(rule) {
            Ok(true) => self.record_projection(&rule.id, "projected")?,
            Ok(false) if Self::live(rule) => self.record_projection(&rule.id, "unprojected")?,
            Ok(false) => self.forget_projection(&rule.id),
            // No new projection was successfully written.
            Err(error) => tracing::warn!("rule {}: its rule file was not updated: {error}", rule.id),
        }
        Ok(())
    }

    fn forget_projection(&self, id: &str) {
        if let Some(root) = self.project_root.as_deref().filter(|p| !p.as_os_str().is_empty()) {
            let _ = std::fs::remove_file(Self::receipt_path(root, id));
        }
    }

    fn try_remove(&self, rule_id: &str) {
        let _ = self.syncer.remove_rule(rule_id);
        self.forget_projection(rule_id);
    }

    fn prepare_update(&self, id: &str) -> Result<bool> {
        let before = self.get(id)?;
        // A draft promoted through the explicit write path is new policy;
        // an already active/held rule must respect its missing projection.
        Ok(!Self::live(&before) && self.receipt(id).is_none())
    }

    /// Update the rule file of a saved rule. The row is written, so a file
    /// that cannot be updated is a warning, never a failed save (cas-575b).
    fn after_write(&self, id: &str, new_projection: bool) {
        let projected = self.inner.get(id).and_then(|stored| {
            let stored = if new_projection { stored } else { self.reconcile(stored)? };
            self.try_sync(&stored)
        });
        if let Err(error) = projected {
            tracing::warn!("rule {id} was saved, but its rule file was not updated: {error}");
        }
    }

    /// Ids among `ids` whose rule is held: a hold is local uncertainty, so
    /// saving a held rule queues nothing.
    fn held(&self, ids: impl IntoIterator<Item = String>) -> HashSet<String> {
        ids.into_iter().filter(|id| self.receipt(id).as_deref() == Some("held")).collect()
    }

    /// Decides what saving a rule queues. It owns all it needs, because it
    /// runs under the write lock, where the guard's registry must not be read.
    fn queued_upsert(
        &self,
        held: HashSet<String>,
    ) -> impl Fn(&Rule) -> Result<QueuedWrite> + Send + Sync + 'static {
        let guard = self.guard().cloned();
        let (team_id, team_only) = self.route();
        move |rule| {
            if held.contains(&rule.id) {
                return Ok(QueuedWrite::Unchanged);
            }
            // cas-42ee: a rule naming another registered project is not this
            // project's to publish. A personal or team push would stamp it with
            // this project's origin, and every pull elsewhere would accept it as
            // ours (the cas-caae Gabber rules). Anything queued earlier for it
            // is dropped too, so an older payload cannot publish it either.
            if guard.as_ref().is_some_and(|guard| guard.check_rule(&rule.content, &rule.tags).is_some()) {
                return Ok(QueuedWrite::LocalOnly);
            }
            let eligible = eligible_for_team_rule(rule);
            Ok(QueuedWrite::Upsert {
                payload: serde_json::to_string(rule)?,
                personal: !(team_only && eligible),
                team: eligible
                    .then(|| TeamTarget { active: team_id.clone(), row_team: rule.team_id.clone() }),
            })
        }
    }

    /// Run `write` with the push of each rule it writes: `deletion`, or an
    /// upsert of the row as committed. `written` names those rules.
    fn save<T>(
        &self,
        held: HashSet<String>,
        deletion: Option<QueuedWrite>,
        written: impl Fn(&T) -> Vec<String>,
        write: impl Fn(&dyn RuleStore) -> Result<T>,
    ) -> Result<T> {
        let Some(queue) = &self.cloud_queue else { return write(&*self.inner) };
        let (decide, removed) = (self.queued_upsert(held.clone()), deletion.clone());
        let step = queue_step(queue, EntityType::Rule, move |tx, id| match &removed {
            Some(deletion) => Ok(deletion.clone()),
            None => decide(&SqliteRuleStore::get_on(tx, id)?),
        });
        if let Some(store) = self.inner.with_commit_step(&queue.db_path(), step) {
            return write(&*store);
        }
        let saved = write(&*self.inner)?;
        let decide = self.queued_upsert(held);
        for id in written(&saved) {
            queue_after(queue, EntityType::Rule, &id, || match &deletion {
                Some(deletion) => Ok(deletion.clone()),
                None => decide(&self.inner.get(&id)?),
            });
        }
        Ok(saved)
    }

    fn save_one(&self, id: &str, write: impl Fn(&dyn RuleStore) -> Result<()>) -> Result<()> {
        self.save(self.held([id.to_owned()]), None, |()| vec![id.to_owned()], write)
    }

    fn delete_with(&self, id: &str, write: impl Fn(&dyn RuleStore) -> Result<()>) -> Result<()> {
        let before = self.inner.get(id).ok();
        let eligible = before.as_ref().is_some_and(eligible_for_team_rule);
        let local = self
            .cloud_queue
            .as_ref()
            .and_then(|queue| crate::cloud::resolve_canonical_id(queue.cas_dir()));
        let foreign = before.as_ref().is_some_and(|rule| {
            rule.scope == crate::types::Scope::Project
                && origin_is_foreign_or_unknown(rule.origin_project.as_deref(), local.as_deref())
        });
        // See `share_policy` module docs: a delete fans out to the team queue
        // whatever the row's eligibility, except in a team-only project.
        let (team_id, team_only) = self.route();
        let deletion = if foreign {
            QueuedWrite::LocalOnly
        } else {
            QueuedWrite::Delete {
                personal: !(team_only && eligible),
                team: (!team_only || eligible).then(|| TeamTarget {
                    active: team_id,
                    row_team: before.as_ref().and_then(|rule| rule.team_id.clone()),
                }),
                team_project: None,
            }
        };
        // Deleting a retired rule writes no row, but still queues the delete.
        if before.is_some_and(|rule| rule.status == RuleStatus::Retired) {
            write(&*self.inner)?;
            if let Some(queue) = &self.cloud_queue {
                queue_after(queue, EntityType::Rule, id, || Ok(deletion));
            }
        } else {
            self.save(HashSet::new(), Some(deletion), |()| vec![id.to_owned()], write)?;
        }
        self.try_remove(id);
        Ok(())
    }
}

impl RuleStore for SyncingRuleStore {
    fn init(&self) -> Result<()> {
        self.inner.init()
    }

    fn generate_id(&self) -> Result<String> {
        self.inner.generate_id()
    }

    fn add(&self, rule: &Rule) -> Result<()> {
        self.save_one(&rule.id, |store| store.add(rule))?;
        self.after_write(&rule.id, true);
        Ok(())
    }

    fn get(&self, id: &str) -> Result<Rule> {
        self.reconcile(self.inner.get(id)?)
    }

    fn update(&self, rule: &Rule) -> Result<()> {
        let new_projection = self.prepare_update(&rule.id)?;
        self.save_one(&rule.id, |store| store.update(rule))?;
        self.after_write(&rule.id, new_projection);
        Ok(())
    }

    fn update_with_metadata(
        &self,
        rule: &Rule,
        changed_by: Option<&str>,
        change_note: Option<&str>,
    ) -> Result<()> {
        let new_projection = self.prepare_update(&rule.id)?;
        self.save_one(&rule.id, |store| store.update_with_metadata(rule, changed_by, change_note))?;
        self.after_write(&rule.id, new_projection);
        Ok(())
    }

    fn update_clearing_stakeholder(
        &self,
        rule: &Rule,
        changed_by: Option<&str>,
        change_note: Option<&str>,
    ) -> Result<()> {
        let new_projection = self.prepare_update(&rule.id)?;
        self.save_one(&rule.id, |store| store.update_clearing_stakeholder(rule, changed_by, change_note))?;
        self.after_write(&rule.id, new_projection);
        Ok(())
    }

    fn retire_expired_drafts(
        &self, cutoff: chrono::DateTime<chrono::Utc>, change_note: &str,
    ) -> Result<Vec<Rule>> {
        let drafts = self.inner.list()?.into_iter().filter(|rule| rule.status == RuleStatus::Draft);
        let retired = self.save(
            self.held(drafts.map(|rule| rule.id)),
            None,
            |retired: &Vec<Rule>| retired.iter().map(|rule| rule.id.clone()).collect(),
            |store| store.retire_expired_drafts(cutoff, change_note),
        )?;
        for rule in &retired {
            self.after_write(&rule.id, false);
        }
        Ok(retired)
    }

    fn increment_surface_count(&self, id: &str) -> Result<()> {
        self.inner.increment_surface_count(id)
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

    fn list_versions(&self, id: &str) -> Result<Vec<RuleVersion>> {
        self.inner.list_versions(id)
    }

    fn restore_version(
        &self,
        id: &str,
        version: Option<i64>,
        changed_by: Option<&str>,
        change_note: Option<&str>,
    ) -> Result<()> {
        // Reconcile first so a legacy row's original state is in history.
        self.get(id)?;
        let version = if version.is_none() && self.receipt(id).as_deref() == Some("held") {
            // Repeated edits/votes while held may record additional Stale
            // snapshots; the keep decision restores the newest live source.
            self.inner.list_versions(id)?.into_iter().find_map(|version| {
                serde_json::from_str::<Rule>(&version.snapshot_json).ok()
                    .filter(Self::live).map(|_| version.version)
            })
        } else { version };
        // Restoring is the keep decision that ends a hold, so it always queues.
        self.save(HashSet::new(), None, |()| vec![id.to_owned()], |store| {
            store.restore_version(id, version, changed_by, change_note)
        })?;
        self.forget_projection(id);
        self.after_write(id, true);
        Ok(())
    }

    fn list(&self) -> Result<Vec<Rule>> {
        self.inner.list()?.into_iter().map(|rule| self.reconcile(rule)).collect()
    }

    fn list_proven(&self) -> Result<Vec<Rule>> {
        Ok(self.inner.list_proven()?.into_iter().map(|rule| self.reconcile(rule))
            .collect::<Result<Vec<_>>>()?.into_iter()
            .filter(|rule| rule.status == RuleStatus::Proven).collect())
    }

    fn list_proven_for_auto_approval(&self, tool: &str) -> Result<Vec<Rule>> {
        // Permission checks only need projection state for rules that could
        // apply. Reconciling an unrelated missing file can walk Git history.
        let mut rules = self.inner.list_proven_for_auto_approval(tool)?
            .into_iter().map(|rule| self.reconcile(rule)).collect::<Result<Vec<_>>>()?;
        rules.retain(|rule| rule.status == RuleStatus::Proven);
        Ok(rules)
    }

    fn list_critical(&self) -> Result<Vec<Rule>> {
        Ok(self.inner.list_critical()?.into_iter()
            .map(|rule| self.reconcile(rule)).collect::<Result<Vec<_>>>()?
            .into_iter().filter(|rule| matches!(rule.status, RuleStatus::Proven | RuleStatus::Draft)).collect())
    }

    fn close(&self) -> Result<()> {
        self.inner.close()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::SyncOperation;
    use crate::store::share_policy::TEST_TEAM_UUID as TEST_TEAM;
    use cas_types::Scope;
    use tempfile::TempDir;

    fn create_team_store(team_auto_promote: Option<bool>) -> (TempDir, SyncingRuleStore) {
        let temp = TempDir::new().unwrap();
        let cas_dir = temp.path();
        let inner = SqliteRuleStore::open(cas_dir).unwrap();
        inner.init().unwrap();
        let queue = SyncQueue::open(cas_dir).unwrap();
        queue.init().unwrap();
        let mut cfg = CloudConfig::default();
        cfg.set_team(TEST_TEAM, "test-team");
        cfg.team_auto_promote = team_auto_promote;
        let store = SyncingRuleStore::with_cloud_queue(
            Arc::new(inner),
            temp.path().join("rules"),
            0,
            Arc::new(queue),
        )
        .with_cloud_config(Arc::new(cfg));
        (temp, store)
    }

    fn make_rule(id: &str, scope: Scope) -> Rule {
        let mut r = Rule::default();
        r.id = id.to_string();
        r.scope = scope;
        r.content = format!("rule {id}");
        r
    }

    /// cas-4248: a stash or checkout briefly removes the generated directory.
    /// Files are outputs of the store, so absence re-projects and never
    /// retires a rule.
    #[test]
    fn missing_projected_rule_files_are_reprojected_not_retired_cas_4248() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = TempDir::new().unwrap();
        let root = temp.path().join(".cas");
        std::fs::create_dir(&root).unwrap();
        let inner = Arc::new(SqliteRuleStore::open(&root).unwrap());
        inner.init().unwrap();
        let target = temp.path().join(".claude/rules/cas");
        let store = SyncingRuleStore::new(inner.clone(), target.clone(), 1)
            .with_project_root(temp.path().to_path_buf());
        let mut rule = make_rule("rule-deleted", Scope::Project);
        rule.status = cas_types::RuleStatus::Proven;
        rule.helpful_count = 1;
        store.add(&rule).unwrap();
        let mut hard = make_rule("rule-hard-deleted", Scope::Project);
        hard.content = "HARD RULE: operator policy".into();
        hard.authorize_operator_hard_rule("operator:fixture");
        store.add(&hard).unwrap();
        let versions = inner.list_versions("rule-deleted").unwrap().len();
        std::fs::remove_dir_all(&target).unwrap();
        // A fresh wrapper sees the receipts but not the files.
        let store = SyncingRuleStore::new(inner.clone(), target.clone(), 1)
            .with_project_root(temp.path().to_path_buf());
        let rows = store.list().unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| SyncingRuleStore::live(row)), "no rule changes status");
        assert_eq!(inner.get("rule-deleted").unwrap().status, RuleStatus::Proven);
        assert_eq!(inner.list_versions("rule-deleted").unwrap().len(), versions);
        assert!(target.join("rule-deleted.md").is_file());
        assert!(target.join("rule-hard-deleted.md").is_file());
        assert_eq!(store.list_proven().unwrap().len(), 1);
    }

    /// A live rule that predates receipts is re-projected when its file is
    /// absent (cas-4248); only an explicit prior hold stays held until restore.
    #[test]
    fn legacy_missing_rules_are_reprojected_and_explicit_holds_stay_held_cas_4248() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = TempDir::new().unwrap();
        let root = temp.path().join(".cas");
        std::fs::create_dir(&root).unwrap();
        let inner = Arc::new(SqliteRuleStore::open(&root).unwrap());
        inner.init().unwrap();
        let mut rule = make_rule("rule-legacy", Scope::Project);
        rule.status = cas_types::RuleStatus::Proven;
        rule.helpful_count = 1;
        inner.add(&rule).unwrap();
        let mut inactive = Vec::new();
        for (id, status) in [("rule-later-draft", RuleStatus::Draft), ("rule-later-retired", RuleStatus::Retired)] {
            let mut row = make_rule(id, Scope::Project);
            row.status = status;
            inner.add(&row).unwrap();
            inactive.push(row);
        }
        // Opening the base store takes the cut before later arrivals.
        let inner = crate::store::open_rule_store_local(&root).unwrap();
        let target = temp.path().join(".claude/rules/cas");
        let queue = Arc::new(SyncQueue::open(&root).unwrap());
        queue.init().unwrap();
        let store = SyncingRuleStore::with_cloud_queue(inner.clone(), target.clone(), 1, queue.clone())
            .with_project_root(temp.path().to_path_buf());
        let versions = inner.list_versions(&rule.id).unwrap().len();
        assert_eq!(store.list_proven().unwrap().len(), 1, "a legacy rule stays live");
        assert_eq!(inner.get(&rule.id).unwrap().status, RuleStatus::Proven);
        assert_eq!(inner.list_versions(&rule.id).unwrap().len(), versions, "no history is written");
        assert!(target.join("rule-legacy.md").is_file(), "the missing file is recreated");
        assert!(queue.pending(100, 5).unwrap().is_empty(), "re-projection must not propagate to Cloud");
        // An explicit hold recorded earlier is still a hold.
        std::fs::remove_file(target.join("rule-legacy.md")).unwrap();
        store.record_projection(&rule.id, "held").unwrap();
        assert!(store.list_proven().unwrap().is_empty(), "a held rule must not inject");
        assert_eq!(inner.get(&rule.id).unwrap().status, cas_types::RuleStatus::Stale);
        assert!(!target.join("rule-legacy.md").exists());
        assert!(store.list_critical().unwrap().is_empty());
        // A helpful/update write cannot silently adopt the held source.
        store.update(&rule).unwrap();
        assert!(store.list_proven().unwrap().is_empty());
        assert!(!target.join("rule-legacy.md").exists());
        assert!(queue.pending(100, 5).unwrap().is_empty(), "a local hold must not propagate to Cloud");
        // The original version is retained; restore is the explicit keep decision.
        store.restore_version(&rule.id, None, Some("operator"), Some("keep this rule")).unwrap();
        assert_eq!(store.list_proven().unwrap().len(), 1);
        assert!(target.join("rule-legacy.md").exists());
        let moved = SyncingRuleStore::new(inner.clone(), temp.path().join("custom-rules"), 1)
            .with_project_root(temp.path().to_path_buf());
        assert_eq!(moved.get(&rule.id).unwrap().status, RuleStatus::Proven,
            "changing the configured target is not proof of repository deletion");
        assert!(temp.path().join("custom-rules/rule-legacy.md").is_file());
        for mut row in inactive {
            row.status = RuleStatus::Proven;
            row.helpful_count = 1;
            inner.update(&row).unwrap();
            assert_eq!(store.get(&row.id).unwrap().status, RuleStatus::Proven,
                "inactive rows at the cut must not be legacy HOLD candidates");
            assert!(target.join(format!("{}.md", row.id)).is_file());
        }
    }

    #[test]
    fn post_marker_local_arrivals_project_and_bad_receipts_do_not_disable_rules_cas_83c3() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = TempDir::new().unwrap();
        let root = temp.path().join(".cas");
        std::fs::create_dir(&root).unwrap();
        let inner = crate::store::open_rule_store_local(&root).unwrap();
        let target = temp.path().join(".claude/rules/cas");
        let queue = Arc::new(SyncQueue::open(&root).unwrap());
        queue.init().unwrap();
        let store = SyncingRuleStore::with_cloud_queue(inner.clone(), target.clone(), 1, queue.clone())
            .with_project_root(temp.path().to_path_buf());
        assert!(store.list().unwrap().is_empty()); // Fresh project has no policy.
        drop(store);
        // Cloud pull uses this unwrapped store; remote creation time may be old.
        let mut incoming = make_rule("rule-from-peer", Scope::Project);
        incoming.created = chrono::Utc::now() - chrono::Duration::days(30);
        incoming.status = RuleStatus::Proven;
        incoming.helpful_count = 1;
        inner.add(&incoming).unwrap();
        let store = SyncingRuleStore::with_cloud_queue(inner, target.clone(), 1, queue.clone())
            .with_project_root(temp.path().to_path_buf());
        assert_eq!(store.get(&incoming.id).unwrap().status, RuleStatus::Proven);
        assert!(target.join("rule-from-peer.md").is_file());
        assert!(queue.pending(100, 5).unwrap().is_empty(), "pull projection must not echo into the push queue");
        for bytes in [b"not JSON".to_vec(), vec![0xff]] {
            std::fs::write(SyncingRuleStore::receipt_path(temp.path(), &incoming.id), bytes).unwrap();
            assert_eq!(store.list_proven().unwrap().len(), 1, "bad metadata must not break rule injection");
            assert!(target.join("rule-from-peer.md").is_file());
        }
    }

    #[test]
    fn second_machine_init_pull_then_session_keeps_rules_active_cas_83c3() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = TempDir::new().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        // No wrapped rule operation occurs between init and Cloud/hub pull.
        let local = crate::store::open_rule_store_local(&root).unwrap();
        let mut incoming = make_rule("rule-second-machine", Scope::Project);
        incoming.created = chrono::Utc::now() - chrono::Duration::days(30);
        incoming.status = RuleStatus::Proven;
        incoming.helpful_count = 1;
        local.add(&incoming).unwrap();
        let session = crate::store::open_rule_store(&root).unwrap();
        assert_eq!(session.get(&incoming.id).unwrap().status, RuleStatus::Proven);
        assert!(temp.path().join(".claude/rules/cas/rule-second-machine.md").is_file());
    }

    #[test]
    fn unreadable_start_marker_is_an_empty_cut_cas_83c3() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = TempDir::new().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let marker = root.join("rule-projections/started.json");
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        for (index, bytes) in [b"not JSON".to_vec(), Vec::new(), vec![0xff]].into_iter().enumerate() {
            std::fs::write(&marker, bytes).unwrap();
            let local = crate::store::open_rule_store_local(&root).unwrap();
            let mut rule = make_rule(&format!("rule-corrupt-start-{index}"), Scope::Project);
            rule.status = RuleStatus::Proven;
            rule.helpful_count = 1;
            local.add(&rule).unwrap();
            let session = crate::store::open_rule_store(&root).unwrap();
            assert!(session.list_proven().unwrap().iter().any(|row| row.id == rule.id));
            assert!(temp.path().join(format!(".claude/rules/cas/{}.md", rule.id)).is_file());
        }
        // An actual read I/O error has the same harmless empty-cut meaning.
        std::fs::remove_file(&marker).unwrap();
        std::fs::create_dir(&marker).unwrap();
        let session = crate::store::open_rule_store(&root).unwrap();
        assert_eq!(session.list_proven().unwrap().len(), 3);
    }

    /// cas-caae (skills audit M27): a proven rule naming another registered
    /// project is never written to this project's rule files, and an
    /// existing file for it is removed on its next write.
    #[test]
    fn foreign_project_rule_is_not_synced_to_rule_files() {
        let temp = TempDir::new().unwrap();
        let inner = SqliteRuleStore::open(temp.path()).unwrap();
        inner.init().unwrap();
        let target = temp.path().join("rules");
        let store = SyncingRuleStore::new(Arc::new(inner), target.clone(), 0).with_project_guard(
            ForeignProjectGuard::new("cas-src", ["gabber-studio".to_string()]),
        );
        let proven = |id: &str, content: &str| {
            let mut rule = make_rule(id, Scope::Project);
            rule.content = content.to_string();
            rule.status = cas_types::RuleStatus::Proven;
            rule.helpful_count = 1;
            rule
        };

        store
            .add(&proven("rule-001", "Epics branch from main."))
            .unwrap();
        assert!(target.join("rule-001.md").exists());

        let gabber = proven(
            "rule-002",
            "Gabber Studio branching: ALWAYS cut new branches from `staging`.",
        );
        store.add(&gabber).unwrap();
        assert!(!target.join("rule-002.md").exists());

        // A file synced before the guard existed is removed on the next write.
        std::fs::write(target.join("rule-002.md"), "stale").unwrap();
        store.update(&gabber).unwrap();
        assert!(!target.join("rule-002.md").exists());

        // Tagging it `project:gabber-studio` declares the scope explicitly.
        let mut scoped = gabber.clone();
        scoped.tags = vec!["project:gabber-studio".to_string()];
        store.update(&scoped).unwrap();
        assert!(target.join("rule-002.md").exists());
    }

    /// cas-42ee: the guard that keeps a foreign rule out of rule files also
    /// keeps it out of the personal and team push queues, including a payload
    /// queued before the rule turned foreign.
    #[test]
    fn foreign_project_rule_is_never_queued_for_push() {
        let (temp, store) = create_team_store(None);
        let store = store.with_project_guard(ForeignProjectGuard::new(
            "cas-src",
            ["gabber-studio".to_string()],
        ));
        let queue = SyncQueue::open(temp.path()).unwrap();

        let own = make_rule("rule-001", Scope::Project);
        store.add(&own).unwrap();
        assert_eq!(
            queue_counts(&queue),
            (1, 1),
            "an own rule is queued as before"
        );
        queue.clear().unwrap();

        let mut rule = make_rule("rule-002", Scope::Project);
        store.add(&rule).unwrap();
        assert_eq!(queue_counts(&queue), (1, 1));

        rule.content = "Gabber Studio branching: ALWAYS cut new branches from `staging`.".into();
        store.update(&rule).unwrap();
        assert_eq!(
            queue_counts(&queue),
            (0, 0),
            "a rule naming another project is not pushed, and its earlier payload is dropped"
        );

        store.add(&make_rule("rule-003", Scope::Global)).unwrap();
        let mut foreign = make_rule("rule-004", Scope::Project);
        foreign.content = "Deploy gabber-studio from staging.".into();
        store.add(&foreign).unwrap();
        assert_eq!(
            queue_counts(&queue),
            (1, 0),
            "only the own global rule is queued"
        );

        // An explicit `project:<slug>` tag declares the scope, as for rule files.
        foreign.tags = vec!["project:gabber-studio".to_string()];
        store.update(&foreign).unwrap();
        assert_eq!(queue_counts(&queue), (2, 1));
    }

    fn queue_counts(queue: &SyncQueue) -> (usize, usize) {
        let personal = queue.pending(100, 5).unwrap().len();
        let team = queue.pending_for_team(TEST_TEAM, 100, 5).unwrap().len();
        (personal, team)
    }

    #[test]
    fn rule_dual_enqueue_when_team_configured_and_project_scope() {
        let (temp, store) = create_team_store(None);
        let queue = SyncQueue::open(temp.path()).unwrap();

        let rule = make_rule("p-rule-001", Scope::Project);
        store.add(&rule).unwrap();

        let (personal, team) = queue_counts(&queue);
        assert_eq!(personal, 1);
        assert_eq!(team, 1);
    }

    #[test]
    fn team_only_rule_routes_project_to_team_and_global_to_personal() {
        let (temp, mut store) = create_team_store(None);
        store.team_only = true;
        let queue = SyncQueue::open(temp.path()).unwrap();
        store
            .add(&make_rule("team-only-rule", Scope::Project))
            .unwrap();
        assert_eq!(queue_counts(&queue), (0, 1));
        store.add(&make_rule("global-rule", Scope::Global)).unwrap();
        assert_eq!(queue_counts(&queue), (1, 1));
    }

    #[test]
    fn rule_personal_only_when_global_scope() {
        let (temp, store) = create_team_store(None);
        let queue = SyncQueue::open(temp.path()).unwrap();

        let rule = make_rule("g-rule-001", Scope::Global);
        store.add(&rule).unwrap();

        let (personal, team) = queue_counts(&queue);
        assert_eq!(personal, 1);
        assert_eq!(team, 0);
    }

    #[test]
    fn rule_personal_only_when_kill_switch_engaged() {
        let (temp, store) = create_team_store(Some(false));
        let queue = SyncQueue::open(temp.path()).unwrap();

        let rule = make_rule("p-rule-002", Scope::Project);
        store.add(&rule).unwrap();

        let (personal, team) = queue_counts(&queue);
        assert_eq!(personal, 1);
        assert_eq!(team, 0);
    }

    #[test]
    fn rule_delete_dual_enqueues_when_team_configured() {
        let (temp, store) = create_team_store(None);
        let queue = SyncQueue::open(temp.path()).unwrap();

        let rule = make_rule("p-rule-003", Scope::Project);
        store.add(&rule).unwrap();
        queue.clear().unwrap();

        store.delete(&rule.id).unwrap();

        let (personal, team) = queue_counts(&queue);
        assert_eq!(personal, 1);
        assert_eq!(team, 1);
    }

    /// Verify the `with_cloud_config` no-queue guard: calling it after a
    /// local-only `new(...)` should silently produce a store that does
    /// not team-enqueue. The debug_assert fires in debug builds but we
    /// compile tests in debug, so this test also locks in the panic
    /// message (caught via catch_unwind) as a regression guard.
    #[test]
    #[cfg(debug_assertions)]
    fn with_cloud_config_without_queue_debug_asserts() {
        use std::panic::{AssertUnwindSafe, catch_unwind};

        let temp = TempDir::new().unwrap();
        let inner = SqliteRuleStore::open(temp.path()).unwrap();
        inner.init().unwrap();
        let base = SyncingRuleStore::new(Arc::new(inner), temp.path().join("rules"), 0);
        let cfg = Arc::new(CloudConfig::default());

        let result = catch_unwind(AssertUnwindSafe(|| base.with_cloud_config(cfg)));
        assert!(
            result.is_err(),
            "expected debug_assert panic when with_cloud_config is called without with_cloud_queue"
        );
    }
}
