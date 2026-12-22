use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::Deserialize;

use super::record_parked_pull_row;
use super::scope::{
    entity_matches_project, pull_wire_id, row_attribution, task_dependency_matches_project,
};
use crate::syncer::{CloudSyncer, SyncResult};
use crate::{
    EntityType, SyncOperation, SyncQueue, project_ids_match as canonical_project_ids_match,
};
use crate::error::CasError;
use crate::store::TaskStore;
use crate::types::{Dependency, DependencyType};

#[derive(Debug, Deserialize)]
struct TaskDependencyRecord {
    from_id: String,
    to_id: String,
    dep_type: DependencyType,
    /// Older cloud tombstones omit this field. It is unused for deletes, but
    /// defaulting it lets those records still protect the local edge.
    #[serde(default = "default_dependency_created_at")]
    created_at: DateTime<Utc>,
    #[serde(default)]
    operation: Option<String>,
    #[serde(default)]
    deleted: bool,
    /// Delete time carried by a cloud tombstone. The cloud updates the live row
    /// in place, so a tombstone also overwrites `updated_at` with the same
    /// instant; either field dates the deletion.
    #[serde(default)]
    deleted_at: Option<DateTime<Utc>>,
    #[serde(default)]
    updated_at: Option<DateTime<Utc>>,
}

fn default_dependency_created_at() -> DateTime<Utc> {
    Utc::now()
}

impl TaskDependencyRecord {
    fn is_delete(&self) -> bool {
        self.deleted
            || self
                .operation
                .as_deref()
                .is_some_and(|operation| operation.eq_ignore_ascii_case("delete"))
    }

    /// When this delete happened, for ordering against a local edge.
    ///
    /// A tombstone that dates itself only by its absent fields cannot be
    /// ordered, so it is treated as "just now" — the conservative reading that
    /// suppresses an equally undated local edge rather than resurrecting it.
    fn deleted_at(&self) -> DateTime<Utc> {
        self.deleted_at.or(self.updated_at).unwrap_or_else(Utc::now)
    }

    fn dependency(self) -> Dependency {
        Dependency {
            from_id: self.from_id,
            to_id: self.to_id,
            dep_type: self.dep_type,
            created_at: self.created_at,
            created_by: None,
        }
    }
}

/// Whether local state is already past a kept edge upsert: a newer edge joins
/// the same tasks, or the edge was deleted since. Deletes check their own date.
pub(super) fn dependency_overtaken(
    raw: &serde_json::Value,
    task_store: &dyn TaskStore,
    queue: &SyncQueue,
) -> Result<bool, CasError> {
    let Ok(record) = serde_json::from_value::<TaskDependencyRecord>(raw.clone()) else {
        return Ok(false);
    };
    if record.is_delete() {
        return Ok(false);
    }
    let edge = record.dependency();
    let deleted_since = queue
        .dependency_tombstone(&dependency_entity_id(&edge))?
        .is_some_and(|deleted_at| deleted_at >= edge.created_at);
    Ok(deleted_since
        || task_store.get_dependencies(&edge.from_id)?.iter()
            .any(|local| local.to_id == edge.to_id && local.created_at > edge.created_at))
}

fn dependency_entity_id(dependency: &Dependency) -> String {
    format!(
        "{}:{}:{}",
        dependency.from_id, dependency.to_id, dependency.dep_type
    )
}

#[derive(Debug, Default)]
struct RemoteDependencyState {
    live: BTreeMap<String, Dependency>,
    /// Tombstoned edges with the instant the cloud recorded the delete. The
    /// timestamp is what lets a genuinely recreated local edge win.
    deleted: BTreeMap<String, DateTime<Utc>>,
}

fn remote_dependency_state(
    raw_dependencies: &[serde_json::Value],
    current_project_id: &str,
) -> RemoteDependencyState {
    let mut state = RemoteDependencyState::default();
    for raw in raw_dependencies {
        // Same origin-first attribution as the ingest guard (GH #701): the
        // healer must not resurrect an edge the guard just refused.
        let project_matches =
            row_attribution(raw).is_some_and(|(project, _)| project == current_project_id);
        if !project_matches {
            continue;
        }
        let Ok(record) = serde_json::from_value::<TaskDependencyRecord>(raw.clone()) else {
            continue;
        };
        let is_delete = record.is_delete();
        let deleted_at = record.deleted_at();
        let dependency = record.dependency();
        let entity_id = dependency_entity_id(&dependency);
        if is_delete {
            state.live.remove(&entity_id);
            state.deleted.insert(entity_id, deleted_at);
        } else if !state.deleted.contains_key(&entity_id) {
            state.live.insert(entity_id, dependency);
        }
    }
    state
}

fn local_dependency_map(
    task_store: &dyn TaskStore,
) -> Result<BTreeMap<String, Dependency>, CasError> {
    Ok(task_store
        .list_dependencies(None)?
        .into_iter()
        .map(|dependency| (dependency_entity_id(&dependency), dependency))
        .collect())
}

fn apply_task_dependencies(
    raw_dependencies: &[serde_json::Value],
    task_store: &dyn TaskStore,
    current_project_id: &str,
    result: &mut SyncResult,
    deleted_dependency_ids: &BTreeMap<String, DateTime<Utc>>,
    queue: &SyncQueue,
) {
    for raw in raw_dependencies {
        if !task_dependency_matches_project(raw, current_project_id) {
            continue;
        }
        let edge_id = raw
            .get("id")
            .or_else(|| raw.get("entity_id"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("<unknown>")
            .to_owned();
        let record: TaskDependencyRecord = match serde_json::from_value(raw.clone()) {
            Ok(record) => record,
            Err(error) => {
                let reason = format!("task dependency deserialize error (id={edge_id}): {error}");
                if let Err(parking_error) = record_parked_pull_row(
                    queue,
                    EntityType::TaskDependency.as_str(),
                    raw,
                    "pull_deserialize",
                    &reason,
                ) {
                    result.errors.push(format!(
                        "{reason}; could not persist parked row: {parking_error}"
                    ));
                } else {
                    result.errors.push(reason);
                }
                continue;
            }
        };
        let is_delete = record.is_delete();
        let deleted_at = record.deleted_at();
        let dependency = record.dependency();
        let dependency_id = dependency_entity_id(&dependency);
        if is_delete {
            if let Err(error) = apply_dependency_tombstone(
                &dependency,
                &dependency_id,
                deleted_at,
                task_store,
                queue,
                result,
            ) {
                // An undated delete means "now"; a retry must keep this "now".
                let mut dated = raw.clone();
                dated["deleted_at"] = serde_json::json!(deleted_at);
                result.retry_row("task_dependency", &dated, false,
                    format!("Task dependency delete error ({dependency_id}): {error}"));
            }
            continue;
        }

        // A delete tombstone wins for the whole response, regardless of wire
        // ordering. This prevents a stale upsert in the same envelope from
        // recreating an edge just removed by the user.
        if deleted_dependency_ids.contains_key(&dependency_id) {
            continue;
        }

        let mut missing = false;
        let mut waiting = None;
        for id in [&dependency.from_id, &dependency.to_id] {
            match task_store.get(id) {
                Ok(_) => {}
                Err(cas_store::StoreError::TaskNotFound(_)) => {
                    missing = true;
                    if result.failed_rows.iter().any(|failed| failed.entity == "task" && pull_wire_id(&failed.row) == id.as_str()) {
                        waiting = Some(format!("task {id} is not applied yet"));
                    }
                }
                Err(error) => waiting = Some(error.to_string()),
            }
        }
        // An undated edge was created "now"; a retry must keep this "now".
        let dated = || {
            let mut dated = raw.clone();
            if raw.get("created_at").is_none() {
                dated["created_at"] = serde_json::json!(dependency.created_at);
            }
            dated
        };
        if let Some(reason) = waiting {
            result.retry_row("task_dependency", &dated(), false,
                format!("Task dependency upsert error ({dependency_id}): {reason}"));
            continue;
        }
        if missing {
            tracing::warn!(
                from_id = %dependency.from_id,
                to_id = %dependency.to_id,
                dep_type = %dependency.dep_type,
                "Parking dangling task dependency from cloud pull because one or both tasks are absent locally"
            );
            continue;
        }

        if let Err(error) = task_store.add_dependency(&dependency) {
            result.retry_row("task_dependency", &dated(), false, format!(
                "Task dependency upsert error ({}:{}): {error}",
                dependency.from_id, dependency.to_id
            ));
        } else {
            result.pulled_task_dependencies += 1;
        }
    }
}

/// Apply one cloud deletion tombstone: drop the local edge, remember the
/// delete, and retire any queued upsert for it.
///
/// The ledger write is the durable half. An incremental pull delivers a
/// tombstone once, so without a local record the next reconciliation would see
/// a local-only edge and push it straight back — the resurrection loop GH #640
/// exists to close.
fn apply_dependency_tombstone(
    dependency: &Dependency,
    dependency_id: &str,
    deleted_at: DateTime<Utc>,
    task_store: &dyn TaskStore,
    queue: &SyncQueue,
    result: &mut SyncResult,
) -> Result<(), CasError> {
    let existing = task_store
        .get_dependencies(&dependency.from_id)?
        .into_iter()
        .find(|existing| existing.to_id == dependency.to_id && existing.dep_type == dependency.dep_type);
    // The user recreated the edge after this delete; the newer edge wins.
    if existing.as_ref().is_some_and(|existing| existing.created_at > deleted_at) {
        return Ok(());
    }
    task_store.remove_dependency_of_type(
        &dependency.from_id,
        &dependency.to_id,
        dependency.dep_type,
    )?;
    if existing.is_some() {
        result.deleted_task_dependencies += 1;
    }
    queue.record_dependency_tombstone(
        dependency_id,
        &dependency.from_id,
        &dependency.to_id,
        &dependency.dep_type.to_string(),
        deleted_at,
    )?;
    // The server refuses a stale resurrection anyway; dropping the queued row
    // stops every future push from retrying a request that cannot succeed.
    let _ = queue.drop_queued_dependency_upsert(dependency_id);
    Ok(())
}

#[derive(Debug, Default)]
pub(super) struct DependencyHealReport {
    to_cloud: usize,
    from_cloud: usize,
    skipped_by_tombstone: usize,
}

/// How often a watermarked pull spends one extra request on a full dependency
/// snapshot. Reconciliation is a repair path, not a per-pull duty: the ordinary
/// edge lifecycle is already queued by `dep_add`/`dep_remove`.
const DEPENDENCY_RECONCILE_INTERVAL_SECS: i64 = 6 * 60 * 60;

impl CloudSyncer {
    /// Apply the endpoint's dependency envelope, then reconcile the complete
    /// local edge set against it. An omitted field is handled by the caller as
    /// an older endpoint response and intentionally skips healing.
    pub(super) fn apply_and_heal_task_dependencies(
        &self,
        raw_dependencies: Vec<serde_json::Value>,
        endpoint_tasks: Option<Vec<serde_json::Value>>,
        task_store: &dyn TaskStore,
        current_project_id: &str,
        team_id: Option<&str>,
        incremental: bool,
        result: &mut SyncResult,
    ) -> Result<DependencyHealReport, CasError> {
        let local_before = local_dependency_map(task_store)?;
        let remote = remote_dependency_state(&raw_dependencies, current_project_id);

        apply_task_dependencies(
            &raw_dependencies,
            task_store,
            current_project_id,
            result,
            &remote.deleted,
            &self.queue,
        );

        let local_after = local_dependency_map(task_store)?;

        // Existing queue state is authoritative for idempotency: a pending
        // local delete must never be overwritten by this repair pass.
        let pending = match team_id {
            Some(team_id) => self.queue.pending_for_team(team_id, usize::MAX, i32::MAX)?,
            None => self.queue.pending_for_entity_type(
                Some(EntityType::TaskDependency),
                usize::MAX,
                i32::MAX,
            )?,
        };
        let pending_operations = pending
            .into_iter()
            .map(|item| (item.entity_id.clone(), item))
            .collect::<BTreeMap<_, _>>();
        // A `since=`-filtered envelope says which edges CHANGED, not which
        // edges the cloud holds. Diffing the full local set against it made
        // every untouched local edge look cloud-missing and re-queued it on
        // every pull (cas-cf1f; 1,371 rows from one pull on the reporting
        // host). Reconciliation therefore needs a complete snapshot: the
        // envelope itself when no watermark was sent, otherwise one extra
        // `types=task_dependencies` request, taken on an interval.
        let snapshot = if incremental {
            match self.due_dependency_reconcile(team_id, current_project_id)?
                || pending_operations
                    .values()
                    .any(|row| row.last_reason.as_deref() == Some("orphan_dependency")
                        || (row.retry_count < self.config.max_retries
                            && row.last_reason.as_deref().is_some_and(crate::sync_queue::dependency_repair_reason)))
            {
                false => None,
                true => match self.fetch_dependency_snapshot(team_id, current_project_id) {
                    Ok(raw_snapshot) => {
                        let snapshot_state =
                            remote_dependency_state(&raw_snapshot, current_project_id);
                        // Apply only the snapshot's deltas: a full re-application
                        // of thousands of unchanged edges is pure write churn.
                        let pending_records = snapshot_records_needing_apply(
                            raw_snapshot,
                            current_project_id,
                            &local_after,
                        );
                        apply_task_dependencies(
                            &pending_records,
                            task_store,
                            current_project_id,
                            result,
                            &snapshot_state.deleted,
                            &self.queue,
                        );
                        Some(snapshot_state)
                    }
                    Err(error) => {
                        // A repair pass that cannot see the cloud's full edge
                        // set must do nothing rather than guess.
                        tracing::debug!("[Cassy sync] dependency reconciliation skipped: {error}");
                        None
                    }
                },
            }
        } else {
            Some(remote)
        };

        let Some(snapshot) = snapshot else {
            return Ok(DependencyHealReport {
                to_cloud: 0,
                from_cloud: materialized_from_cloud(&local_before, &local_after),
                skipped_by_tombstone: 0,
            });
        };

        let local_after = local_dependency_map(task_store)?;
        let from_cloud = materialized_from_cloud(&local_before, &local_after);

        let tombstones = self.queue.dependency_tombstones()?;

        // A watermarked task envelope is not a remote inventory. Read one
        // complete task snapshot lazily, only if an edge actually needs repair.
        let mut remote_endpoint_tasks = if incremental { None } else { endpoint_tasks };
        let quarantined = self.queue.quarantined_ids(EntityType::Task.as_str())?;
        let mut to_cloud = 0;
        let mut skipped_by_tombstone = 0;
        for (entity_id, dependency) in local_after {
            let prior = pending_operations.get(&entity_id);
            let repairable = prior.is_some_and(|row| {
                row.operation == SyncOperation::Upsert
                    && row.last_reason.as_deref().is_some_and(|reason| {
                        crate::sync_queue::dependency_repair_reason(reason)
                            && row.last_error.as_deref().is_some_and(|error| error.contains(reason))
                    })
            });
            if snapshot.live.contains_key(&entity_id) {
                if repairable && prior.unwrap().last_reason.as_deref() == Some("orphan_dependency") {
                    self.queue.mark_synced(prior.unwrap().id)?;
                    continue;
                }
                // A parked ownership failure still needs fresh endpoint
                // validation, even if the remote edge already exists.
                if !repairable {
                    continue;
                }
            }
            if prior.is_some() && !repairable {
                continue;
            }

            // Ordering, not arrival, decides: a tombstone suppresses an edge
            // created at or before the delete, while an edge recreated after it
            // is newer state that must reach the cloud (and retires the
            // tombstone so it cannot suppress the edge again).
            let tombstoned_at = snapshot
                .deleted
                .get(&entity_id)
                .copied()
                .into_iter()
                .chain(tombstones.get(&entity_id).copied())
                .max();
            if let Some(tombstoned_at) = tombstoned_at {
                if dependency.created_at <= tombstoned_at {
                    skipped_by_tombstone += 1;
                    if let Err(error) = task_store.remove_dependency_of_type(
                        &dependency.from_id,
                        &dependency.to_id,
                        dependency.dep_type,
                    ) {
                        result.errors.push(format!(
                            "Task dependency delete error ({}:{}): {error}",
                            dependency.from_id, dependency.to_id
                        ));
                    }
                    let _ = self.queue.record_dependency_tombstone(
                        &entity_id,
                        &dependency.from_id,
                        &dependency.to_id,
                        &dependency.dep_type.to_string(),
                        tombstoned_at,
                    );
                    let _ = self.queue.drop_queued_dependency_upsert(&entity_id);
                    continue;
                }
                self.queue.clear_dependency_tombstone(&entity_id)?;
            }

            let payload = serde_json::json!({
                "from_id": dependency.from_id,
                "to_id": dependency.to_id,
                "dep_type": dependency.dep_type.to_string(),
                "created_at": dependency.created_at,
                "origin_project": current_project_id,
            });
            let payload = serde_json::to_string(&payload).map_err(|error| {
                CasError::Other(format!(
                    "Could not serialize healed task dependency: {error}"
                ))
            })?;
            if remote_endpoint_tasks.is_none() {
                match self.fetch_task_snapshot(team_id, current_project_id) {
                    Ok(tasks) => remote_endpoint_tasks = Some(tasks),
                    Err(error) => {
                        result.errors.push(format!(
                            "Dependency endpoint inventory unavailable: {error}"
                        ));
                        return Ok(DependencyHealReport {
                            to_cloud,
                            from_cloud,
                            skipped_by_tombstone,
                        });
                    }
                }
            }
            let remote_tasks = remote_endpoint_tasks.as_ref().unwrap();
            let _mutation_guard = self
                .queue
                .lock_task_sync_mutations(&[&dependency.from_id, &dependency.to_id])?;
            let mut endpoints = Vec::new();
            let mut missing = Vec::new();
            let mut refusal = None;
            for id in [&dependency.from_id, &dependency.to_id] {
                let task = match task_store.get(id) {
                    Ok(task) => task,
                    Err(cas_store::StoreError::TaskNotFound(_)) => {
                        refusal = Some("dependency_endpoint_unavailable");
                        continue;
                    }
                    Err(error) => {
                        return Err(CasError::Other(format!(
                            "Cannot read dependency endpoint {id}: {error}"
                        )));
                    }
                };
                if task.scope != crate::types::Scope::Project
                    || quarantined.contains(id)
                    || !task.origin_project.as_deref().is_some_and(|origin| {
                        origin != "unknown"
                            && canonical_project_ids_match(origin, current_project_id)
                    })
                {
                    refusal = Some("dependency_endpoint_foreign");
                }
                let remote_rows = remote_tasks
                    .iter()
                    .filter(|row| pull_wire_id(row) == id.as_str())
                    .collect::<Vec<_>>();
                if remote_rows.iter().any(|row| {
                    row.get("deleted").and_then(|v| v.as_bool()) == Some(true)
                        || row
                            .get("operation")
                            .and_then(|v| v.as_str())
                            .is_some_and(|op| op.eq_ignore_ascii_case("delete"))
                        || row.get("deleted_at").is_some_and(|v| !v.is_null())
                }) {
                    refusal = Some("dependency_endpoint_deleted");
                } else if !remote_rows.is_empty()
                    && !remote_rows
                        .iter()
                        .any(|row| entity_matches_project(row, current_project_id, "task"))
                {
                    refusal = Some("dependency_endpoint_foreign");
                } else if remote_rows.is_empty() {
                    missing.push(task.clone());
                }
                endpoints.push(task);
            }
            if self.queue.stage_healed_dependency(
                &entity_id,
                &payload,
                &endpoints,
                &missing,
                team_id,
                current_project_id,
                refusal,
                self.config.max_retries,
            )? {
                to_cloud += 1;
            }
        }

        self.queue.set_metadata(
            &dependency_reconcile_key(team_id, current_project_id),
            &Utc::now().to_rfc3339(),
        )?;
        // Follow the cloud's 90-day tombstone horizon so the ledger cannot
        // outlive the server's own memory of the delete.
        let _ = self.queue.prune_dependency_tombstones(Utc::now());

        Ok(DependencyHealReport {
            to_cloud,
            from_cloud,
            skipped_by_tombstone,
        })
    }

    /// Whether a watermarked pull should spend one request on a full snapshot.
    fn due_dependency_reconcile(
        &self,
        team_id: Option<&str>,
        project_id: &str,
    ) -> Result<bool, CasError> {
        let key = dependency_reconcile_key(team_id, project_id);
        let Some(previous) = self.queue.get_metadata(&key)? else {
            return Ok(true);
        };
        let Ok(previous) = DateTime::parse_from_rfc3339(&previous) else {
            return Ok(true);
        };
        Ok((Utc::now() - previous.with_timezone(&Utc)).num_seconds()
            >= DEPENDENCY_RECONCILE_INTERVAL_SECS)
    }

    pub(super) fn record_dependency_heal(result: &mut SyncResult, report: DependencyHealReport) {
        result.healed_task_dependencies_to_cloud += report.to_cloud;
        result.healed_task_dependencies_from_cloud += report.from_cloud;
        result.skipped_task_dependencies_by_tombstone += report.skipped_by_tombstone;
        if let Some(summary) = result.dependency_heal_summary() {
            tracing::debug!("[Cassy sync] {summary}");
        }
    }
}

/// Edges present locally only because this pull materialized them.
fn materialized_from_cloud(
    before: &BTreeMap<String, Dependency>,
    after: &BTreeMap<String, Dependency>,
) -> usize {
    after
        .keys()
        .filter(|entity_id| !before.contains_key(*entity_id))
        .count()
}

fn dependency_reconcile_key(team_id: Option<&str>, project_id: &str) -> String {
    match team_id {
        Some(team_id) => format!("last_dependency_reconcile_at_{team_id}_{project_id}"),
        None => format!("last_dependency_reconcile_at_personal_{project_id}"),
    }
}

/// Narrow a full snapshot to the records that change local state: tombstones
/// for edges still held locally, and live edges the local database is missing.
fn snapshot_records_needing_apply(
    raw_snapshot: Vec<serde_json::Value>,
    current_project_id: &str,
    local: &BTreeMap<String, Dependency>,
) -> Vec<serde_json::Value> {
    raw_snapshot
        .into_iter()
        .filter(|raw| {
            let Ok(record) = serde_json::from_value::<TaskDependencyRecord>(raw.clone()) else {
                return false;
            };
            let is_delete = record.is_delete();
            let entity_id = dependency_entity_id(&record.dependency());
            if is_delete {
                local.contains_key(&entity_id)
            } else {
                !local.contains_key(&entity_id)
            }
        })
        .filter(|raw| task_dependency_matches_project(raw, current_project_id))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::remote_dependency_state;
    use serde_json::json;

    /// The healer reads the same attribution as the guard, or it would
    /// resurrect edges the guard just refused.
    #[test]
    fn the_dependency_healer_ignores_rows_the_ingest_guard_refuses() {
        let raw = vec![
            json!({
                "id": "a:b:parent-child", "from_id": "a", "to_id": "b",
                "dep_type": "parent-child", "created_at": "2026-01-01T00:00:00Z",
                "origin_project": "cas-src", "project_id": "gabber-studio"
            }),
            json!({
                "id": "c:d:parent-child", "from_id": "c", "to_id": "d",
                "dep_type": "parent-child", "created_at": "2026-01-01T00:00:00Z",
                "origin_project": "gabber-studio", "project_id": "gabber-studio"
            }),
        ];

        let state = remote_dependency_state(&raw, "gabber-studio");

        assert_eq!(state.live.len(), 1, "only the native edge survives");
        assert!(state.live.contains_key("c:d:parent-child"));
    }
}
