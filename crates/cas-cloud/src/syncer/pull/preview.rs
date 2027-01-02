//! What a pull would change, without changing it (`cas cloud pull --dry-run`).
//!
//! The rows come from the requests a pull makes, and each outcome from the
//! functions a pull decides with. Nothing here writes: the queue may be open
//! read-only.

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::dependencies::dependency_changes;
use super::scope::{
    deserialize_pulled_entity, entity_matches_project, project_ids_match, pull_scope_rejection,
    pull_wire_id, render_task_proposal_provenance, row_origin_project, take_rendered_provenance,
};
use super::tasks::{
    KeptTask, TaskPlan, TaskPull, can_settle_task, is_other_task, is_web_close_tombstone,
    local_task, select_owner_task_rows, settled_task, task_wire_is_owner, task_wire_updated_at,
};
use super::{pulled_entry_updated_at, quarantine_reconsidered_key, rule_time, team_pull_watermark_key};
use crate::error::CasError;
use crate::store::{
    CommitLinkStore, FileChangeStore, PromptStore, RuleStore, SkillStore, SpecStore, Store, TaskStore,
};
use crate::syncer::entry_identity::{existing_entry, fold_conflict, other_memory, recovery_id};
use crate::syncer::{
    CloudSyncer, ConflictAction, ConflictResolution, KeptRevisions, PullOnly, PullResponse,
    UNSENT_EDIT_KEPT,
};
use crate::types::{CommitLink, Entry, Event, FileChange, Prompt, Rule, Skill, Spec, Task, TaskStatus};
use crate::{EntityType, PULL_ID_COLLISION};

/// The local stores a pull compares Cloud's rows with.
pub struct PullStores<'a> {
    pub entries: &'a dyn Store,
    pub tasks: &'a dyn TaskStore,
    pub rules: &'a dyn RuleStore,
    pub skills: &'a dyn SkillStore,
    pub specs: &'a dyn SpecStore,
    pub prompts: &'a dyn PromptStore,
    pub file_changes: &'a dyn FileChangeStore,
    pub commit_links: &'a dyn CommitLinkStore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PullOutcome {
    /// The local row stays.
    KeepLocal,
    /// Cloud's row replaces the local one.
    OverwriteLocal,
    /// Cloud's fields replace the local ones; the notes of both are kept.
    UnionNotes,
    /// The local task is closed or cancelled and Cloud's row would reopen it:
    /// the local row stays.
    TerminalStatusGuard,
    /// Cloud's row is new here.
    CreateLocal,
    /// Cloud deleted this task dependency, so the local one is removed.
    DeleteLocal,
}

impl PullOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::KeepLocal => "keep_local",
            Self::OverwriteLocal => "overwrite_local",
            Self::UnionNotes => "union_notes",
            Self::TerminalStatusGuard => "terminal_status_guard",
            Self::CreateLocal => "create_local",
            Self::DeleteLocal => "delete_local",
        }
    }
}

/// One side of a compared row.
#[derive(Debug, Clone, Default, Serialize)]
pub struct PullPreviewCopy {
    /// Tasks only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    pub updated_at: Option<DateTime<Utc>>,
    pub revision: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PullPreviewRow {
    pub entity_type: &'static str,
    pub entity_id: String,
    /// `None` when the row does not exist here.
    pub local: Option<PullPreviewCopy>,
    pub remote: PullPreviewCopy,
    /// The fields whose values differ. No contents are included.
    pub changed_fields: Vec<String>,
    /// A local edit that Cloud has not received, also one whose upload failed.
    pub queued_edit: bool,
    pub outcome: PullOutcome,
    /// The rule that decided it, as `cas cloud conflicts` names it.
    pub reason: String,
    /// The saved task keeps the notes of both sides, also when its other
    /// fields stay local.
    pub notes_merged: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct PullPreview {
    /// `None` for a personal pull.
    pub team_id: Option<String>,
    /// The position Cloud was asked to start from; `None` when it was asked
    /// for every row.
    pub since: Option<String>,
    /// Rows that differ, and rows with a queued edit.
    pub rows: Vec<PullPreviewRow>,
    /// Rows that are the same on both sides.
    pub unchanged: usize,
    pub errors: Vec<String>,
}

/// A row before the two sides are compared.
struct Compared {
    kind: &'static str,
    /// `None` for the kinds that have no upload queue of their own.
    queued_as: Option<EntityType>,
    id: String,
    local: Option<(Value, PullPreviewCopy)>,
    remote: (Value, PullPreviewCopy),
}

struct Planned {
    outcome: PullOutcome,
    reason: String,
    notes_merged: bool,
}

impl Planned {
    fn new(outcome: PullOutcome, reason: impl Into<String>) -> Self {
        Self { outcome, reason: reason.into(), notes_merged: outcome == PullOutcome::UnionNotes }
    }

    fn create() -> Self {
        Self::new(PullOutcome::CreateLocal, "not_present")
    }

    /// What [`CloudSyncer::decide_conflict`] chose, by `strategy`.
    fn decided((action, unsent): (ConflictAction, Option<KeptRevisions>), strategy: ConflictResolution) -> Self {
        match action {
            ConflictAction::UseRemote => Self::new(PullOutcome::OverwriteLocal, strategy.as_str()),
            _ if unsent.is_some() => Self::new(PullOutcome::KeepLocal, UNSENT_EDIT_KEPT),
            _ => Self::new(PullOutcome::KeepLocal, "local_conflict"),
        }
    }
}

fn clock(updated_at: DateTime<Utc>) -> PullPreviewCopy {
    PullPreviewCopy { updated_at: Some(updated_at), ..Default::default() }
}

fn task_copy(task: &Task) -> PullPreviewCopy {
    PullPreviewCopy { status: Some(task.status.to_string()), ..clock(task.updated_at) }
}

fn changed_fields(local: &Value, remote: &Value) -> Vec<String> {
    let (Some(local), Some(remote)) = (local.as_object(), remote.as_object()) else {
        return Vec::new();
    };
    let names: BTreeSet<&String> = local.keys().chain(remote.keys()).collect();
    names
        .into_iter()
        .filter(|name| {
            local.get(*name).unwrap_or(&Value::Null) != remote.get(*name).unwrap_or(&Value::Null)
        })
        .cloned()
        .collect()
}

impl PullPreview {
    fn add(&mut self, syncer: &CloudSyncer, row: Compared, planned: Planned) -> Result<(), CasError> {
        let Compared { kind, queued_as, id, local, remote: (remote_value, remote) } = row;
        let queued_edit = match queued_as {
            Some(entity) => {
                syncer.queue.waiting_since(entity, &id, syncer.pulled_team().as_deref())?.is_some()
            }
            None => false,
        };
        let (changed, local) = match local {
            Some((value, mut copy)) => {
                if let Some(entity) = queued_as {
                    copy.revision = syncer.queue.revision(entity, &id)?;
                }
                (changed_fields(&value, &remote_value), Some(copy))
            }
            None => (Vec::new(), None),
        };
        if local.is_some() && changed.is_empty() && !queued_edit {
            self.unchanged += 1;
            return Ok(());
        }
        self.rows.push(PullPreviewRow {
            entity_type: kind,
            entity_id: id,
            local,
            remote,
            changed_fields: changed,
            queued_edit,
            outcome: planned.outcome,
            reason: planned.reason,
            notes_merged: planned.notes_merged,
        });
        Ok(())
    }

    /// Plan every row of one kind that belongs to this project.
    fn add_each<T: DeserializeOwned>(
        &mut self,
        syncer: &CloudSyncer,
        raw_rows: Option<Vec<Value>>,
        kind: &'static str,
        project_id: &str,
        mut plan: impl FnMut(T, Option<&str>) -> Result<(Compared, Planned), CasError>,
    ) {
        for raw in raw_rows.unwrap_or_default() {
            if !entity_matches_project(&raw, project_id, kind) {
                continue;
            }
            let id = pull_wire_id(&raw).into_owned();
            let origin = row_origin_project(&raw).map(str::to_owned);
            let revision = crate::wire_revision(&raw);
            match kind {
                "rule" => syncer.note_incoming_revision(EntityType::Rule, &id, &raw),
                "skill" => syncer.note_incoming_revision(EntityType::Skill, &id, &raw),
                _ => {}
            }
            let row: T = match deserialize_pulled_entity(raw, kind) {
                Ok(row) => row,
                Err(error) => {
                    self.errors.push(error);
                    continue;
                }
            };
            let added = plan(row, origin.as_deref()).and_then(|(mut row, planned)| {
                row.remote.1.revision = revision;
                self.add(syncer, row, planned)
            });
            if let Err(error) = added {
                self.errors.push(format!("{kind} {id}: {error}"));
            }
        }
    }
}

impl CloudSyncer {
    /// Ask Cloud for what a pull of this scope would ask for now, and report
    /// what that pull would do with each row. `team_id` is `None` for a
    /// personal pull.
    ///
    /// Not covered: the periodic repair that compares every task dependency
    /// with Cloud, and edits made here before the pull runs.
    pub fn preview_pull(
        &self,
        team_id: Option<&str>,
        stores: &PullStores,
    ) -> Result<PullPreview, CasError> {
        self.clear_conflict_log();
        self.begin_pull(team_id);
        let project_id = &*self.personal_push_project_id()?;
        let (position, recheck) = match team_id {
            Some(team) => (
                team_pull_watermark_key(team, project_id),
                self.reconsiders_quarantine(&quarantine_reconsidered_key(team, project_id))?,
            ),
            None => ("last_pull_at".to_owned(), false),
        };
        let full = self.config.pull_full || recheck || self.replays_tasks(team_id, project_id)?;
        let since = if full { None } else { self.queue.get_metadata(&position)? };
        let body = match team_id {
            Some(team) => {
                let body = self.fetch_team_pull(team, project_id, since.as_deref())?;
                PullResponse {
                    entries: body.entries,
                    tasks: body.tasks,
                    rules: body.rules,
                    skills: body.skills,
                    task_dependencies: body.task_dependencies,
                    ..Default::default()
                }
            }
            None => self.fetch_personal_pull(since.as_deref())?.0,
        };
        let mut preview = PullPreview {
            team_id: team_id.map(str::to_owned),
            since,
            rows: Vec::new(),
            unchanged: 0,
            errors: Vec::new(),
        };
        if body.team_owned_project.is_some() {
            return Ok(preview);
        }
        let strategy = team_id.map(|_| self.config.team_conflict_resolution);

        self.preview_entries(body.entries.unwrap_or_default(), team_id, project_id, stores.entries, &mut preview)?;
        let pull = TaskPull {
            project_id,
            strategy,
            sync_id: "preview",
            source: if team_id.is_some() { "team_pull" } else { "personal_pull" },
        };
        self.preview_tasks(body.tasks.unwrap_or_default(), &pull, stores.tasks, &mut preview)?;
        self.preview_dependencies(
            &body.task_dependencies.unwrap_or_default(), project_id, stores.tasks, &mut preview,
        )?;

        preview.add_each(self, body.rules, "rule", project_id, |rule: Rule, origin| {
            let local = match stores.rules.get(&rule.id) {
                Ok(local) => Some(local),
                Err(cas_store::StoreError::RuleNotFound(_)) => None,
                Err(error) => return Err(error.into()),
            };
            let remote = (serde_json::to_value(&rule)?, clock(rule_time(&rule)));
            let (local, planned) = match local {
                None => (None, Planned::create()),
                Some(local) => {
                    let value = serde_json::to_value(&local)?;
                    let planned = if self.keeps_authored_rule(&rule.id, origin, strategy)? {
                        Planned::new(PullOutcome::KeepLocal, "unattributed_rule_keeps_local")
                    } else {
                        let strategy = strategy.unwrap_or_default();
                        Planned::decided(self.decide_conflict(
                            EntityType::Rule, &rule.id, rule_time(&local), rule_time(&rule),
                            value != remote.0, strategy,
                        )?, strategy)
                    };
                    (Some((value, clock(rule_time(&local)))), planned)
                }
            };
            Ok((Compared { kind: "rule", queued_as: Some(EntityType::Rule), id: rule.id, local, remote }, planned))
        });
        preview.add_each(self, body.skills, "skill", project_id, |skill: Skill, _| {
            let local = match stores.skills.get(&skill.id) {
                Ok(local) => Some(local),
                Err(cas_store::StoreError::SkillNotFound(_) | cas_store::StoreError::NotFound(_)) => None,
                Err(error) => return Err(error.into()),
            };
            let strategy = strategy.unwrap_or_default();
            let planned = match &local {
                None => Planned::create(),
                Some(local) => Planned::decided(self.decide_conflict(
                    EntityType::Skill, &skill.id, local.updated_at, skill.updated_at, false, strategy,
                )?, strategy),
            };
            let local = match local {
                Some(local) => Some((serde_json::to_value(&local)?, clock(local.updated_at))),
                None => None,
            };
            let remote = (serde_json::to_value(&skill)?, clock(skill.updated_at));
            Ok((Compared { kind: "skill", queued_as: Some(EntityType::Skill), id: skill.id, local, remote }, planned))
        });
        preview.add_each(self, body.specs, "spec", project_id, |spec: Spec, _| {
            let local = match stores.specs.get(&spec.id) {
                Ok(local) => Some(local),
                Err(cas_store::StoreError::NotFound(_)) => None,
                Err(error) => return Err(error.into()),
            };
            let planned = match &local {
                None => Planned::create(),
                Some(local) if spec.updated_at > local.updated_at => {
                    Planned::new(PullOutcome::OverwriteLocal, ConflictResolution::KeepRecent.as_str())
                }
                Some(_) => Planned::new(PullOutcome::KeepLocal, "local_conflict"),
            };
            let local = match local {
                Some(local) => Some((serde_json::to_value(&local)?, clock(local.updated_at))),
                None => None,
            };
            let remote = (serde_json::to_value(&spec)?, clock(spec.updated_at));
            Ok((Compared { kind: "spec", queued_as: None, id: spec.id, local, remote }, planned))
        });

        // These kinds are only ever added: a row that exists here stays.
        fn added<T: Serialize>(
            kind: &'static str,
            id: String,
            local: Option<T>,
            remote: T,
            at: impl Fn(&T) -> DateTime<Utc>,
        ) -> Result<(Compared, Planned), CasError> {
            let planned = match &local {
                None => Planned::create(),
                Some(_) => Planned::new(PullOutcome::KeepLocal, "already_present"),
            };
            let local = match local {
                Some(local) => Some((serde_json::to_value(&local)?, clock(at(&local)))),
                None => None,
            };
            let remote = (serde_json::to_value(&remote)?, clock(at(&remote)));
            Ok((Compared { kind, queued_as: None, id, local, remote }, planned))
        }
        preview.add_each(self, body.prompts, "prompt", project_id, |row: Prompt, _| {
            added("prompt", row.id.clone(), stores.prompts.get(&row.id)?, row, |row| row.timestamp)
        });
        preview.add_each(self, body.file_changes, "file_change", project_id, |row: FileChange, _| {
            added("file_change", row.id.clone(), stores.file_changes.get(&row.id)?, row, |row| row.created_at)
        });
        preview.add_each(self, body.commit_links, "commit_link", project_id, |row: CommitLink, _| {
            let local = stores.commit_links.get(&row.commit_hash)?;
            added("commit_link", row.commit_hash.clone(), local, row, |row| row.committed_at)
        });
        // A pull appends every event it is sent, also one it already has.
        preview.add_each(self, body.events, "event", project_id, |row: Event, _| {
            added("event", row.id.to_string(), None, row, |row| row.created_at)
        });
        Ok(preview)
    }

    fn preview_entries(
        &self,
        raw_entries: Vec<Value>,
        team_id: Option<&str>,
        project_id: &str,
        store: &dyn Store,
        preview: &mut PullPreview,
    ) -> Result<(), CasError> {
        let mut seen = BTreeSet::new();
        for raw in raw_entries {
            let id = pull_wire_id(&raw).into_owned();
            self.note_incoming_revision(EntityType::Entry, &id, &raw);
            if let Err(error) = self.preview_entry(raw, project_id, store, preview) {
                preview.errors.push(format!("entry {id}: {error}"));
            }
            seen.insert(id);
        }
        let Some(team_id) = team_id.filter(|_| self.pulls(PullOnly::Entries)) else { return Ok(()) };
        for (id, revision, raw) in self.fetch_replayed_entries(team_id, project_id)?? {
            if seen.contains(&id) {
                continue;
            }
            // As in `recover_team_entry_conflicts`: a higher base here proves
            // nothing about which body is newer.
            if self.queue.revision(EntityType::Entry, &id)?.is_none_or(|base| base <= revision) {
                self.note_incoming_revision(EntityType::Entry, &id, &raw);
            }
            if let Err(error) = self.preview_entry(raw, project_id, store, preview) {
                preview.errors.push(format!("entry {id}: {error}"));
            }
        }
        Ok(())
    }

    fn preview_entry(
        &self,
        raw: Value,
        project_id: &str,
        store: &dyn Store,
        preview: &mut PullPreview,
    ) -> Result<(), CasError> {
        if !entity_matches_project(&raw, project_id, "entry") {
            return Ok(());
        }
        let revision = crate::wire_revision(&raw);
        let updated_at = pulled_entry_updated_at(&raw);
        let mut remote: Entry = match deserialize_pulled_entity(raw, "entry") {
            Ok(entry) => entry,
            Err(error) => {
                preview.errors.push(error);
                return Ok(());
            }
        };
        let updated_at = updated_at.unwrap_or_else(|| remote.last_accessed.unwrap_or(remote.created));
        let rekeyed = other_memory(store, &remote)?.is_some();
        if rekeyed {
            remote.id = recovery_id(&remote);
        }
        let local = existing_entry(store, &remote.id)?;
        let (local, planned) = match local {
            None if rekeyed => {
                (None, Planned::new(PullOutcome::CreateLocal, "entry_id_collision_rekey"))
            }
            None => (None, Planned::create()),
            Some(local) => {
                let local_time = store.conflict_timestamp(&local)?;
                let planned = match fold_conflict(&local, &remote) {
                    Some(reason) => Planned::new(PullOutcome::KeepLocal, reason),
                    None => Planned::decided(self.decide_conflict(
                        EntityType::Entry, &remote.id, local_time, updated_at, false,
                        ConflictResolution::KeepRecent,
                    )?, ConflictResolution::KeepRecent),
                };
                (Some((serde_json::to_value(&local)?, clock(local_time))), planned)
            }
        };
        let copy = PullPreviewCopy { revision, ..clock(updated_at) };
        let remote = (serde_json::to_value(&remote)?, copy, remote.id);
        preview.add(self, Compared {
            kind: "entry",
            queued_as: Some(EntityType::Entry),
            id: remote.2,
            local,
            remote: (remote.0, remote.1),
        }, planned)
    }

    fn preview_tasks(
        &self,
        raw_tasks: Vec<Value>,
        pull: &TaskPull,
        store: &dyn TaskStore,
        preview: &mut PullPreview,
    ) -> Result<(), CasError> {
        if raw_tasks.is_empty() {
            return Ok(());
        }
        let quarantined = self.pull_quarantined_task_ids(&raw_tasks, pull.project_id)?;
        let (hidden, mut rows): (Vec<_>, Vec<_>) =
            raw_tasks.into_iter().partition(|raw| quarantined.contains(&*pull_wire_id(raw)));
        for raw in &hidden {
            self.preview_rejected_task(raw, "quarantined", store, preview)?;
        }
        if pull.strategy.is_some() {
            // The pull settles duplicate ids the same way, before it applies any.
            rows = select_owner_task_rows(rows).0;
        }
        let db = cas_store::shared_db::open_read_only(&self.queue.db_path())?;
        for raw in rows {
            let id = pull_wire_id(&raw).into_owned();
            if let Err(error) = self.preview_task(raw, pull, store, &db, preview) {
                preview.errors.push(format!("task {id}: {error}"));
            }
        }
        Ok(())
    }

    /// A row that the pull parks: whatever is here stays.
    fn preview_rejected_task(
        &self,
        raw: &Value,
        reason: &str,
        store: &dyn TaskStore,
        preview: &mut PullPreview,
    ) -> Result<(), CasError> {
        let id = pull_wire_id(raw).into_owned();
        let local = local_task(store, &id)?;
        let typed = serde_json::from_value::<Task>(raw.clone()).ok();
        let (changed, local) = match &local {
            Some(local) => {
                let changed = match &typed {
                    Some(remote) => {
                        changed_fields(&serde_json::to_value(local)?, &serde_json::to_value(remote)?)
                    }
                    None => Vec::new(),
                };
                let revision = self.queue.revision(EntityType::Task, &id)?;
                (changed, Some(PullPreviewCopy { revision, ..task_copy(local) }))
            }
            None => (Vec::new(), None),
        };
        let queued_edit =
            self.queue.waiting_since(EntityType::Task, &id, self.pulled_team().as_deref())?.is_some();
        preview.rows.push(PullPreviewRow {
            entity_type: "task",
            entity_id: id,
            local,
            remote: PullPreviewCopy {
                status: raw.get("status").and_then(Value::as_str).map(str::to_owned),
                updated_at: task_wire_updated_at(raw),
                revision: crate::wire_revision(raw),
            },
            changed_fields: changed,
            queued_edit,
            outcome: PullOutcome::KeepLocal,
            reason: reason.to_owned(),
            notes_merged: false,
        });
        Ok(())
    }

    fn preview_task(
        &self,
        mut raw: Value,
        pull: &TaskPull,
        store: &dyn TaskStore,
        db: &rusqlite::Connection,
        preview: &mut PullPreview,
    ) -> Result<(), CasError> {
        let project_id = pull.project_id;
        if !entity_matches_project(&raw, project_id, "task") {
            let (reason, _) = pull_scope_rejection(&raw, project_id);
            return self.preview_rejected_task(&raw, reason, store, preview);
        }
        let web_close = pull.strategy.is_none() && is_web_close_tombstone(&raw);
        let wire_is_owner = pull.strategy.is_some() && task_wire_is_owner(&raw);
        let revision = crate::wire_revision(&raw);
        self.note_incoming_revision(EntityType::Task, &pull_wire_id(&raw), &raw);
        let rendered = render_task_proposal_provenance(&mut raw);
        let mut remote: Task = match deserialize_pulled_entity(raw.clone(), "task") {
            Ok(task) => task,
            Err(error) => {
                preview.errors.push(error);
                return self.preview_rejected_task(&raw, "pull_deserialize", store, preview);
            }
        };
        take_rendered_provenance(&mut remote.notes, rendered);
        self.pull_hooks.take_task_proofs(&mut remote);
        let Some(origin) = remote.origin_project.as_deref() else {
            return self.preview_rejected_task(&raw, "pull_missing_origin", store, preview);
        };
        let incoming_is_owner = wire_is_owner || project_ids_match(origin, project_id);
        let local = local_task(store, &remote.id)?;
        if local.as_ref().is_some_and(|local| is_other_task(local, &remote, project_id)) {
            return self.preview_rejected_task(&raw, PULL_ID_COLLISION, store, preview);
        }
        let planned = match &local {
            None => Planned::create(),
            Some(local) => {
                self.preview_task_merge(local, &remote, revision, web_close, incoming_is_owner, pull, db)?
            }
        };
        let local = match &local {
            Some(local) => Some((serde_json::to_value(local)?, task_copy(local))),
            None => None,
        };
        let copy = PullPreviewCopy { revision, ..task_copy(&remote) };
        preview.add(self, Compared {
            kind: "task",
            queued_as: Some(EntityType::Task),
            remote: (serde_json::to_value(&remote)?, copy),
            id: remote.id,
            local,
        }, planned)
    }

    #[allow(clippy::too_many_arguments)]
    fn preview_task_merge(
        &self,
        local: &Task,
        remote: &Task,
        revision: Option<i64>,
        web_close: bool,
        incoming_is_owner: bool,
        pull: &TaskPull,
        db: &rusqlite::Connection,
    ) -> Result<Planned, CasError> {
        let replaced = |reason: &str| {
            let outcome = if local.notes == remote.notes {
                PullOutcome::OverwriteLocal
            } else {
                PullOutcome::UnionNotes
            };
            Planned::new(outcome, reason)
        };
        let (skipped, mut kept) = if web_close {
            if local.status != TaskStatus::Closed {
                // Only the close is taken; the local text and notes stay.
                return Ok(Planned::new(PullOutcome::OverwriteLocal, "web_close"));
            }
            ("local_conflict", Planned::new(PullOutcome::KeepLocal, "already_closed"))
        } else {
            match self.plan_task(local, remote, incoming_is_owner, pull.strategy, pull.sync_id, pull.source)? {
                TaskPlan::CorrectPark(_) => {
                    return Ok(Planned {
                        notes_merged: true,
                        ..Planned::new(PullOutcome::KeepLocal, "parked_retarget")
                    });
                }
                TaskPlan::Replace { row, strategy, .. } => {
                    return Ok(if cas_store::sync_write_refused(db, &row, local)? {
                        Planned::new(PullOutcome::KeepLocal, "local_mutation_or_delivery_or_live_execution")
                    } else {
                        replaced(strategy)
                    });
                }
                TaskPlan::Keep { skipped, journal } => (skipped, match journal {
                    KeptTask::DeliveryRegression if local.is_terminal() => {
                        Planned::new(PullOutcome::TerminalStatusGuard, "terminal_status_guard")
                    }
                    KeptTask::UnsentEdit(_) => Planned::new(PullOutcome::KeepLocal, UNSENT_EDIT_KEPT),
                    _ => Planned::new(PullOutcome::KeepLocal, skipped),
                }),
            }
        };
        // A kept task may still take Cloud's notes, or Cloud's text for a park
        // that Cloud refused.
        if revision.is_some() && can_settle_task(local, remote, incoming_is_owner, skipped) {
            let refused =
                self.queue.task_has_revision_conflict(&local.id, self.pulled_team().as_deref())?;
            if let Some((merged, _)) = settled_task(local, remote, refused)
                && !cas_store::sync_write_refused(db, &merged, local)?
            {
                if refused && local.status == TaskStatus::AwaitingMerge {
                    return Ok(replaced("revision_settlement"));
                }
                kept.notes_merged = true;
            }
        }
        Ok(kept)
    }

    fn preview_dependencies(
        &self,
        raw_dependencies: &[Value],
        project_id: &str,
        store: &dyn TaskStore,
        preview: &mut PullPreview,
    ) -> Result<(), CasError> {
        if raw_dependencies.is_empty() {
            return Ok(());
        }
        let created = preview
            .rows
            .iter()
            .filter(|row| row.entity_type == "task" && row.outcome == PullOutcome::CreateLocal)
            .map(|row| row.entity_id.clone())
            .collect();
        let (added, deleted) = dependency_changes(raw_dependencies, store, project_id, &created)?;
        let row = |id, local, at, outcome, reason: &str| PullPreviewRow {
            entity_type: EntityType::TaskDependency.as_str(),
            entity_id: id,
            local,
            remote: clock(at),
            changed_fields: Vec::new(),
            queued_edit: false,
            outcome,
            reason: reason.to_owned(),
            notes_merged: false,
        };
        preview.rows.extend(added.into_iter().map(|(id, edge)| {
            row(id, None, edge.created_at, PullOutcome::CreateLocal, "not_present")
        }));
        preview.rows.extend(deleted.into_iter().map(|(id, edge, at)| {
            row(id, Some(clock(edge.created_at)), at, PullOutcome::DeleteLocal, "deleted_in_cloud")
        }));
        Ok(())
    }
}
