//! One visibility view for live memory search and context.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use cas_store::{MemoryRecallScope, RecalledMemory, SqliteStore, Store};
use cas_types::{Entry, Scope};
use chrono::{DateTime, Utc};

use crate::cloud::CloudConfig;
use crate::error::MemError;

pub(crate) struct MemoryRecall {
    cas_root: PathBuf,
    project: OnceLock<String>,
    sqlite: Option<SqliteStore>,
    scope: MemoryRecallScope,
    protected_domains: Vec<String>,
    protected_personal: bool,
    protected_team: bool,
    pub at: DateTime<Utc>,
    pub historical: bool,
}

impl MemoryRecall {
    pub(crate) fn open(cas_root: &Path, as_of: Option<DateTime<Utc>>) -> Result<Self, MemError> {
        let config = CloudConfig::load_from_cas_dir_inheriting_user_credentials(cas_root).ok();
        let sqlite = cas_root
            .join("cas.db")
            .is_file()
            .then(|| SqliteStore::open(cas_root))
            .transpose()?;
        let mut recall = Self {
            cas_root: cas_root.to_path_buf(),
            project: OnceLock::new(),
            sqlite,
            scope: MemoryRecallScope {
                team: config.as_ref().and_then(CloudConfig::active_team_id),
                auth_fingerprint: config
                    .as_ref()
                    .and_then(CloudConfig::memory_auth_fingerprint),
                ..Default::default()
            },
            protected_domains: Vec::new(),
            protected_personal: false,
            protected_team: false,
            at: as_of.unwrap_or_else(Utc::now),
            historical: as_of.is_some(),
        };
        if let Some(store) = &recall.sqlite
            && store.has_memory_sync_scopes()?
        {
            recall.scope.project = recall.project_id().to_owned();
            recall.protected_domains = store.protected_memory_domains(&recall.scope.project)?;
            recall.protected_personal = recall.protects_domain("");
            recall.protected_team = recall
                .scope
                .team
                .as_deref()
                .is_some_and(|team| recall.protects_domain(team));
        }
        Ok(recall)
    }

    // Unscoped legacy lookups need no Git origin probe.
    fn project_id(&self) -> &str {
        self.project
            .get_or_init(|| crate::cloud::resolve_canonical_id(&self.cas_root).unwrap_or_default())
    }

    pub(crate) fn legacy_eligible(&self, entry: &Entry) -> bool {
        entry.is_recallable_at(self.at, self.historical)
            && self.legacy_visible(entry)
            && entry
                .team_id
                .as_ref()
                .is_none_or(|team| self.scope.team.as_ref() == Some(team))
            && (entry.scope == Scope::Global
                || entry.origin_project.as_ref().is_none_or(|origin| {
                    crate::cloud::project_ids_match(origin, self.project_id())
                }))
    }

    fn protects_domain(&self, team: &str) -> bool {
        self.protected_domains.iter().any(|protected| protected == team)
    }

    pub(crate) fn legacy_visible(&self, entry: &Entry) -> bool {
        match &entry.team_id {
            Some(team) => !self.protects_domain(team),
            None => {
                !self.protected_personal
                    && (!self.protected_team
                        || !crate::store::share_policy::eligible_for_team_entry(entry))
            }
        }
    }

    pub(crate) fn accepted(
        &self,
        query: Option<&str>,
        limit: usize,
        eligible: impl Fn(&Entry) -> bool,
    ) -> Result<Vec<RecalledMemory>, MemError> {
        let Some(store) = &self.sqlite else {
            return Ok(Vec::new());
        };
        if !self.protected_personal && !self.protected_team {
            return Ok(Vec::new());
        }
        Ok(store.recall_memory_revisions(&self.scope, self.at, query, limit, eligible)?)
    }

    pub(crate) fn current_entries(
        &self,
        store: Option<&dyn Store>,
    ) -> Result<Vec<Entry>, MemError> {
        self.current_entries_from(
            || store.map_or_else(|| Ok(Vec::new()), |store| store.list()),
            |entry| self.legacy_eligible(entry),
        )
    }

    pub(crate) fn listed_entries(&self, store: &dyn Store) -> Result<Vec<Entry>, MemError> {
        self.current_entries_from(|| store.list(), |entry| self.legacy_visible(entry))
    }

    pub(crate) fn current_pins(&self, store: Option<&dyn Store>) -> Result<Vec<Entry>, MemError> {
        let mut entries = self.current_entries_from(
            || store.map_or_else(|| Ok(Vec::new()), |store| store.list_pinned()),
            |entry| self.legacy_eligible(entry),
        )?;
        // An accepted unpin also shadows a pinned legacy row with the same ID.
        entries.retain(Entry::is_pinned);
        Ok(entries)
    }

    fn current_entries_from(
        &self,
        load_legacy: impl FnOnce() -> cas_store::Result<Vec<Entry>>,
        visible: impl Fn(&Entry) -> bool,
    ) -> Result<Vec<Entry>, MemError> {
        let mut entries = self
            .accepted(None, usize::MAX, |_| true)?
            .into_iter()
            .map(|memory| memory.entry)
            .collect::<Vec<_>>();
        let accepted_ids = entries
            .iter()
            .map(|entry| entry.id.clone())
            .collect::<std::collections::HashSet<_>>();
        entries.extend(
            load_legacy()?
                .into_iter()
                .filter(|entry| visible(entry) && !accepted_ids.contains(&entry.id)),
        );
        Ok(entries)
    }
}
