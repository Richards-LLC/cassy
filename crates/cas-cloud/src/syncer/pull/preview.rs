//! What a pull would change, without changing it (`cas cloud pull --dry-run`).
//!
//! The rows come from the requests a pull makes, and each outcome from the
//! functions a pull decides with. Nothing here writes: the queue may be open
//! read-only.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::dependencies::{dependency_changes, dependency_sides};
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
use crate::store::{ReadOnlyStores, RuleStore, SkillStore, Store, TaskStore};
use crate::sync_queue::WaitingEdit;
use crate::syncer::entry_identity::{existing_entry, fold_conflict, other_memory, recovery_id};
use crate::syncer::{
    CloudSyncer, ConflictAction, ConflictResolution, KeptRevisions, PullOnly, PullResponse,
    UNSENT_EDIT_KEPT,
};
use crate::types::{CommitLink, Entry, Event, FileChange, Prompt, Rule, Skill, Spec, Task, TaskStatus};
use crate::{EntityType, PULL_ID_COLLISION};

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
    /// `None` when Cloud returned no such row.
    pub remote: Option<PullPreviewCopy>,
    /// The fields whose values differ. No contents are included.
    pub changed_fields: Vec<String>,
    /// A local edit or deletion that Cloud has not received, also one whose
    /// upload failed.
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
    /// Rows that differ, and rows with a queued edit or an open conflict, also
    /// when Cloud has nothing new for them.
    pub rows: Vec<PullPreviewRow>,
    /// Rows that are the same on both sides.
    pub unchanged: usize,
    pub errors: Vec<String>,
    #[serde(skip)]
    waiting: Vec<WaitingEdit>,
    /// The rows compared so far, by kind and id.
    #[serde(skip)]
    compared: BTreeSet<(&'static str, String)>,
}

/// One side of a row: its fields, and what the report shows of it.
type Side = (Value, PullPreviewCopy);

/// A row before the two sides are compared.
struct Compared {
    kind: &'static str,
    id: String,
    local: Option<Side>,
    remote: Option<Side>,
}

struct Planned {
    outcome: PullOutcome,
    reason: String,
    notes_merged: bool,
    /// Report the row also when both sides are the same.
    always: bool,
}

impl Planned {
    fn new(outcome: PullOutcome, reason: impl Into<String>) -> Self {
        Self { outcome, reason: reason.into(), notes_merged: outcome == PullOutcome::UnionNotes, always: false }
    }

    /// A row that is refused or unresolved: whatever is here stays.
    fn held(reason: impl Into<String>) -> Self {
        Self { always: true, ..Self::new(PullOutcome::KeepLocal, reason) }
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

/// Also compares the clocks and known revisions, which are not fields of every
/// kind: an entry carries neither.
fn changed_fields((local, here): &Side, (remote, there): &Side) -> Vec<String> {
    let mut changed = BTreeSet::new();
    if let (Some(local), Some(remote)) = (local.as_object(), remote.as_object()) {
        let value = |side: &serde_json::Map<String, Value>, name: &str| side.get(name).cloned().unwrap_or_default();
        changed.extend(
            local.keys().chain(remote.keys()).filter(|name| value(local, name) != value(remote, name)).cloned(),
        );
    }
    if here.updated_at.zip(there.updated_at).is_some_and(|(here, there)| here != there) {
        changed.insert("updated_at".to_owned());
    }
    if here.revision.zip(there.revision).is_some_and(|(here, there)| here != there) {
        changed.insert("revision".to_owned());
    }
    changed.into_iter().collect()
}

fn local_rule(store: &dyn RuleStore, id: &str) -> Result<Option<Rule>, CasError> {
    match store.get(id) {
        Ok(rule) => Ok(Some(rule)),
        Err(cas_store::StoreError::RuleNotFound(_)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn local_skill(store: &dyn SkillStore, id: &str) -> Result<Option<Skill>, CasError> {
    match store.get(id) {
        Ok(skill) => Ok(Some(skill)),
        Err(cas_store::StoreError::SkillNotFound(_) | cas_store::StoreError::NotFound(_)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// The local side of a row that Cloud sent nothing for.
fn local_side(stores: &ReadOnlyStores, kind: &str, id: &str) -> Result<Option<Side>, CasError> {
    Ok(match kind {
        "entry" => match existing_entry(&*stores.entries, id)? {
            Some(entry) => {
                Some((serde_json::to_value(&entry)?, clock(stores.entries.conflict_timestamp(&entry)?)))
            }
            None => None,
        },
        "task" => match local_task(&*stores.tasks, id)? {
            Some(task) => Some((serde_json::to_value(&task)?, task_copy(&task))),
            None => None,
        },
        "rule" => match local_rule(&*stores.rules, id)? {
            Some(rule) => Some((serde_json::to_value(&rule)?, clock(rule_time(&rule)))),
            None => None,
        },
        _ => match local_skill(&*stores.skills, id)? {
            Some(skill) => Some((serde_json::to_value(&skill)?, clock(skill.updated_at))),
            None => None,
        },
    })
}

impl PullPreview {
    fn is_waiting(&self, kind: &str, id: &str) -> bool {
        self.waiting.iter().any(|edit| edit.entity_type == kind && edit.entity_id == id)
    }

    fn add(&mut self, syncer: &CloudSyncer, row: Compared, planned: Planned) -> Result<(), CasError> {
        let Compared { kind, id, mut local, remote } = row;
        if let (Some((_, copy)), Some(entity)) = (&mut local, EntityType::parse(kind)) {
            copy.revision = syncer.queue.revision(entity, &id)?;
        }
        let queued_edit = self.is_waiting(kind, &id);
        let changed_fields = match (&local, &remote) {
            (Some(local), Some(remote)) => changed_fields(local, remote),
            _ => Vec::new(),
        };
        self.compared.insert((kind, id.clone()));
        // The entry a pull creates gets the time it was saved here, which is
        // later than Cloud's. A local edit would also change a field.
        let saved_later = kind == "entry"
            && changed_fields == ["updated_at"]
            && planned.outcome == PullOutcome::KeepLocal;
        let same = local.is_some() && remote.is_some() && (changed_fields.is_empty() || saved_later);
        if same && !queued_edit && !planned.always {
            self.unchanged += 1;
            return Ok(());
        }
        self.rows.push(PullPreviewRow {
            entity_type: kind,
            entity_id: id,
            local: local.map(|(_, copy)| copy),
            remote: remote.map(|(_, copy)| copy),
            changed_fields,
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
                if let Some((_, copy)) = &mut row.remote {
                    copy.revision = revision;
                }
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
        stores: &ReadOnlyStores,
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
            waiting: self.queue.waiting_edits(team_id)?,
            compared: BTreeSet::new(),
        };
        if body.team_owned_project.is_some() {
            return Ok(preview);
        }
        let strategy = team_id.map(|_| self.config.team_conflict_resolution);

        self.preview_entries(body.entries.unwrap_or_default(), team_id, project_id, &*stores.entries, &mut preview)?;
        let pull = TaskPull {
            project_id,
            strategy,
            sync_id: "preview",
            source: if team_id.is_some() { "team_pull" } else { "personal_pull" },
            // Only a pull records which refused tasks it asked about.
            asked: &Default::default(),
        };
        self.preview_tasks(body.tasks.unwrap_or_default(), &pull, &*stores.tasks, &mut preview)?;
        let dependencies = body.task_dependencies.unwrap_or_default();
        self.preview_dependencies(&dependencies, project_id, &*stores.tasks, &mut preview)?;

        preview.add_each(self, body.rules, "rule", project_id, |rule: Rule, origin| {
            let local = local_rule(&*stores.rules, &rule.id)?;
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
            Ok((Compared { kind: "rule", id: rule.id, local, remote: Some(remote) }, planned))
        });
        preview.add_each(self, body.skills, "skill", project_id, |skill: Skill, _| {
            let local = local_skill(&*stores.skills, &skill.id)?;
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
            Ok((Compared { kind: "skill", id: skill.id, local, remote: Some(remote) }, planned))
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
            Ok((Compared { kind: "spec", id: spec.id, local, remote: Some(remote) }, planned))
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
            Ok((Compared { kind, id, local, remote: Some(remote) }, planned))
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
        self.preview_outstanding(team_id, project_id, dependencies, stores, &mut preview)?;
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
        preview.add(self, Compared {
            kind: "entry",
            local,
            remote: Some((serde_json::to_value(&remote)?, copy)),
            id: remote.id,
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
            let (owned, discarded) = select_owner_task_rows(rows);
            rows = owned;
            for (_, raw) in &discarded {
                self.preview_rejected_task(raw, "owner_wins", store, preview)?;
            }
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
        let local = match local_task(store, &id)? {
            Some(local) => Some((serde_json::to_value(&local)?, task_copy(&local))),
            None => None,
        };
        // An unreadable row still has the values that the report shows.
        let fields = match serde_json::from_value::<Task>(raw.clone()) {
            Ok(task) => serde_json::to_value(&task)?,
            Err(_) => Value::Null,
        };
        let remote = Some((fields, PullPreviewCopy {
            status: raw.get("status").and_then(Value::as_str).map(str::to_owned),
            updated_at: task_wire_updated_at(raw),
            revision: crate::wire_revision(raw),
        }));
        preview.add(self, Compared { kind: "task", id, local, remote }, Planned::held(reason))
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
        let remote = match self.wire_task(&mut raw) {
            Ok(task) => task,
            Err(error) => {
                preview.errors.push(error);
                return self.preview_rejected_task(&raw, "pull_deserialize", store, preview);
            }
        };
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
            remote: Some((serde_json::to_value(&remote)?, copy)),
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
        let changes =
            dependency_changes(raw_dependencies, store, project_id, &created, &mut preview.errors)?;
        for change in changes {
            let local = change.local.map(|edge| (Value::Null, clock(edge.created_at)));
            preview.add(self, Compared {
                kind: "task_dependency",
                id: change.id,
                local,
                remote: Some((Value::Null, clock(change.at))),
            }, Planned { always: true, ..Planned::new(change.outcome, change.reason) })?;
        }
        Ok(())
    }

    /// The task as a pull saves it.
    fn wire_task(&self, raw: &mut Value) -> Result<Task, String> {
        let rendered = render_task_proposal_provenance(raw);
        let mut task: Task = deserialize_pulled_entity(raw.clone(), "task")?;
        take_rendered_provenance(&mut task.notes, rendered);
        self.pull_hooks.take_task_proofs(&mut task);
        Ok(task)
    }

    /// Cloud's side of a row that the pull itself is not sent.
    fn wire_side(&self, mut raw: Value, kind: &str) -> Result<Side, String> {
        fn fields(row: &impl Serialize) -> Result<Value, String> {
            serde_json::to_value(row).map_err(|error| error.to_string())
        }
        let revision = crate::wire_revision(&raw);
        let (fields, copy) = match kind {
            "entry" => {
                let updated_at = pulled_entry_updated_at(&raw);
                let entry: Entry = deserialize_pulled_entity(raw, kind)?;
                let at = updated_at.unwrap_or_else(|| entry.last_accessed.unwrap_or(entry.created));
                (fields(&entry)?, clock(at))
            }
            "task" => {
                let task = self.wire_task(&mut raw)?;
                (fields(&task)?, task_copy(&task))
            }
            "rule" => {
                let rule: Rule = deserialize_pulled_entity(raw, kind)?;
                (fields(&rule)?, clock(rule_time(&rule)))
            }
            _ => {
                let skill: Skill = deserialize_pulled_entity(raw, kind)?;
                (fields(&skill)?, clock(skill.updated_at))
            }
        };
        Ok((fields, PullPreviewCopy { revision, ..copy }))
    }

    /// The rows with an unsent edit or an open conflict that Cloud's answer did
    /// not mention: an incremental pull is sent only what changed there. The
    /// pull leaves them as they are. One read of the collection shows Cloud's
    /// side of them.
    fn preview_outstanding(
        &self,
        team_id: Option<&str>,
        project_id: &str,
        dependencies: Vec<Value>,
        stores: &ReadOnlyStores,
        preview: &mut PullPreview,
    ) -> Result<(), CasError> {
        let mut dependencies = Some(dependencies);
        for (kind, collection) in [
            ("entry", "entries"), ("task", "tasks"), ("rule", "rules"), ("skill", "skills"),
            ("task_dependency", "task_dependencies"),
        ] {
            if self.config.pull_only.is_some_and(|only| only.as_str() != collection) {
                continue;
            }
            let mut reasons = BTreeMap::new();
            for edit in &preview.waiting {
                // A team-only project has no personal pull to show these in.
                let pulled = edit.team_id == team_id.unwrap_or_default()
                    || (edit.team_id.is_empty() && self.cloud_config.team_only);
                let ours = edit.project_id.as_deref().is_none_or(|id| project_ids_match(id, project_id));
                if edit.entity_type == kind && pulled && ours {
                    let refused = edit.reason.as_deref() == Some("revision_conflict");
                    let reason = if refused { "revision_conflict" } else { UNSENT_EDIT_KEPT };
                    reasons.insert(edit.entity_id.clone(), reason.to_owned());
                }
            }
            // Cloud's row as the guard refused it, for a scope that lacks it.
            let mut guarded = BTreeMap::new();
            if kind == "task" {
                for close in self.guarded_peer_closes(&*stores.tasks)? {
                    match close {
                        Ok((id, guard)) => {
                            reasons.insert(id.clone(), guard.reason);
                            guarded.insert(id, guard.rejected_remote);
                        }
                        Err(error) => preview.errors.push(error),
                    }
                }
            }
            reasons.retain(|id, _| !preview.compared.contains(&(kind, id.clone())));
            if reasons.is_empty() {
                continue;
            }
            // Without a position, Cloud's answer already held every row.
            let mut rows = match &preview.since {
                Some(_) => self
                    .fetch_collection_snapshot(team_id, project_id, collection, None)
                    .unwrap_or_else(|error| {
                        preview.errors.push(format!("Could not read Cloud's side of the waiting {collection}: {error}"));
                        Vec::new()
                    }),
                None => Vec::new(),
            };
            if kind == "task_dependency" {
                if preview.since.is_none() {
                    rows = dependencies.take().unwrap_or_default();
                }
                let sides = dependency_sides(&rows, &*stores.tasks, project_id)?;
                for (id, reason) in reasons {
                    let (local, remote) = sides(&id);
                    let side = |at| (Value::Null, clock(at));
                    let row = Compared { kind, id, local: local.map(side), remote: remote.map(side) };
                    preview.add(self, row, Planned::held(reason))?;
                }
                continue;
            }
            let mut cloud: BTreeMap<String, Value> = rows
                .into_iter()
                .filter(|raw| entity_matches_project(raw, project_id, kind))
                .map(|raw| (pull_wire_id(&raw).into_owned(), raw))
                .collect();
            for (id, reason) in reasons {
                let remote = match (cloud.remove(&id), guarded.remove(&id)) {
                    (Some(raw), _) => match self.wire_side(raw, kind) {
                        Ok(side) => Some(side),
                        Err(error) => {
                            preview.errors.push(error);
                            None
                        }
                    },
                    (None, Some(task)) => Some((serde_json::to_value(&task)?, task_copy(&task))),
                    (None, None) => None,
                };
                let local = local_side(stores, kind, &id)?;
                preview.add(self, Compared { kind, id, local, remote }, Planned::held(reason))?;
            }
        }
        Ok(())
    }
}
