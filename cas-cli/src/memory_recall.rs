//! One visibility view for live memory search and context.

use std::path::Path;

use cas_store::{MemoryRecallScope, RecalledMemory, SqliteStore, Store};
use cas_types::{Entry, Scope};
use chrono::{DateTime, Utc};

use crate::cloud::CloudConfig;
use crate::error::MemError;

pub(crate) struct MemoryRecall {
    sqlite: Option<SqliteStore>,
    scope: MemoryRecallScope,
    protected_personal: bool,
    protected_team: bool,
    pub at: DateTime<Utc>,
    pub historical: bool,
}

impl MemoryRecall {
    pub(crate) fn open(cas_root: &Path, as_of: Option<DateTime<Utc>>) -> Result<Self, MemError> {
        let config = CloudConfig::load_from_cas_dir_inheriting_user_credentials(cas_root).ok();
        let scope = MemoryRecallScope {
            project: crate::cloud::resolve_canonical_id(cas_root).unwrap_or_default(),
            team: config.as_ref().and_then(CloudConfig::active_team_id),
            auth_fingerprint: config
                .as_ref()
                .and_then(CloudConfig::memory_auth_fingerprint),
        };
        let sqlite = cas_root
            .join("cas.db")
            .is_file()
            .then(|| SqliteStore::open(cas_root))
            .transpose()?;
        let (protected_personal, protected_team) = match &sqlite {
            Some(store) => store.protected_memory_domains(&scope)?,
            None => (false, false),
        };
        Ok(Self {
            sqlite,
            scope,
            protected_personal,
            protected_team,
            at: as_of.unwrap_or_else(Utc::now),
            historical: as_of.is_some(),
        })
    }

    pub(crate) fn legacy_eligible(&self, entry: &Entry) -> bool {
        entry.is_recallable_at(self.at, self.historical)
            && match &entry.team_id {
                Some(team) => !self.protected_team && self.scope.team.as_ref() == Some(team),
                None => {
                    !self.protected_personal
                        && (!self.protected_team
                            || !crate::store::share_policy::eligible_for_team_entry(entry))
                }
            }
            && (entry.scope == Scope::Global
                || entry.origin_project.as_ref().is_none_or(|origin| {
                    crate::cloud::project_ids_match(origin, &self.scope.project)
                }))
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
        let mut entries = self
            .accepted(None, usize::MAX, |_| true)?
            .into_iter()
            .map(|memory| memory.entry)
            .collect::<Vec<_>>();
        let accepted_ids = entries
            .iter()
            .map(|entry| entry.id.clone())
            .collect::<std::collections::HashSet<_>>();
        if let Some(store) = store {
            entries.extend(
                store.list()?.into_iter().filter(|entry| {
                    self.legacy_eligible(entry) && !accepted_ids.contains(&entry.id)
                }),
            );
        }
        Ok(entries)
    }
}
