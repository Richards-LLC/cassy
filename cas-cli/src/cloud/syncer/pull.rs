use crate::mcp::tools::core::task::audit;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::cloud::syncer::{
    CloudSyncer, ConflictAction, ConflictResolution, PullResponse, SyncResult,
    TaskStatusTransition, TeamPullResponse, UpsertResult,
};
use crate::cloud::{
    EntityType, PULL_ID_COLLISION, SyncOperation, SyncQueue,
    project_ids_match as canonical_project_ids_match,
};
use crate::error::CasError;
use crate::store::{
    CommitLinkStore, EventStore, FileChangeStore, PromptStore, RuleStore, SkillStore, SpecStore,
    Store, TaskStore,
};
use crate::types::{
    CommitLink, Dependency, DependencyType, Entry, Event, FileChange, Prompt, Rule, Session, Skill,
    Spec, Task, TaskStatus,
};

/// Path of the cloud sync pull endpoint.
///
/// Single source of truth: this is the only place in shipped source where the
/// pull path literal is written. Every production caller must build its URL
/// through [`build_scoped_pull_url`], which is what keeps the pull scoped to
/// the current project (cas-2eb3 / cas-ed15).
pub(crate) const PULL_PATH: &str = "/api/sync/pull";

/// One deduplicated project-scoping warning observed during a pull or doctor
/// contamination scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SyncWarningSummary {
    pub entity_kind: String,
    pub project: String,
    pub count: usize,
}

thread_local! {
    static WARNING_SINK: RefCell<Option<BTreeMap<(String, String), usize>>> = const { RefCell::new(None) };
}

/// Collect project-scope warnings for a bounded operation. The normal cloud
/// pull path has no collector and therefore logs the original warning through
/// tracing without writing directly to stderr.
pub(crate) fn collect_sync_warnings<T>(
    operation: impl FnOnce() -> T,
) -> (T, Vec<SyncWarningSummary>) {
    WARNING_SINK.with(|sink| {
        let previous = sink.replace(Some(BTreeMap::new()));
        let result = operation();
        let collected = sink.replace(previous).unwrap_or_default();
        let warnings = collected
            .into_iter()
            .map(|((entity_kind, project), count)| SyncWarningSummary {
                entity_kind,
                project,
                count,
            })
            .collect();
        (result, warnings)
    })
}

fn record_project_warning(entity_kind: &str, project: &str, message: &str) {
    let collected = WARNING_SINK.with(|sink| {
        sink.borrow_mut()
            .as_mut()
            .map(|warnings| {
                *warnings
                    .entry((entity_kind.to_string(), project.to_string()))
                    .or_default() += 1;
            })
            .is_some()
    });
    if collected {
        return;
    }

    tracing::debug!("[Cassy sync] WARNING: {message}");
}

/// Deserialize one raw pull entity while retaining its wire identifier in any
/// error. Pull payloads are raw JSON specifically so one malformed row does
/// not abort the rest of a sync; without this boundary the resulting warning
/// was un-actionable because it named neither the row nor its entity type.
pub(crate) fn deserialize_pulled_entity<T: DeserializeOwned>(
    mut raw: serde_json::Value,
    entity_type: &str,
) -> Result<T, String> {
    if entity_type == "task" {
        normalize_legacy_task_nulls(&mut raw);
    }
    let id = raw
        .get("id")
        .or_else(|| raw.get("entity_id"))
        .or_else(|| raw.get("commit_hash"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("<missing-id>")
        .to_owned();
    serde_json::from_value(raw)
        .map_err(|error| format!("{entity_type} deserialize error (id={id}): {error}"))
}

/// Legacy task rows used nullable JSON columns for fields that are now typed.
/// An explicit JSON `null` does not trigger serde's `#[serde(default)]`, so
/// normalize those old values at the wire boundary before deserialization.
/// `metadata` is retained as an empty object for newer task models that may
/// expose it; the current task model ignores this compatibility field.
fn normalize_legacy_task_nulls(raw: &mut serde_json::Value) {
    let Some(object) = raw.as_object_mut() else {
        return;
    };
    if object
        .get("metadata")
        .is_some_and(serde_json::Value::is_null)
    {
        object.insert("metadata".to_string(), serde_json::json!({}));
    }
    for field in ["depth", "deliverables"] {
        if object.get(field).is_some_and(serde_json::Value::is_null) {
            object.remove(field);
        }
    }
}

fn pull_wire_id(raw: &serde_json::Value) -> &str {
    raw.get("id")
        .or_else(|| raw.get("entity_id"))
        .or_else(|| raw.get("commit_hash"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("<missing-id>")
}

fn pull_scope_rejection(
    raw: &serde_json::Value,
    current_project_id: &str,
) -> (&'static str, String) {
    let id = pull_wire_id(raw);
    match row_attribution(raw) {
        Some((project, "origin_project")) => (
            "pull_foreign_origin",
            format!(
                "foreign origin_project '{project}' for {id} (requested scope '{current_project_id}')"
            ),
        ),
        Some((project, _)) => (
            "pull_project_scope",
            format!(
                "project scope '{project}' for {id} does not match requested scope '{current_project_id}'"
            ),
        ),
        None => (
            "pull_missing_project",
            format!("no project identity for {id} (requested scope '{current_project_id}')"),
        ),
    }
}

/// Keep a rejected pull row in the local conflict journal and, for tasks, in
/// the reversible quarantine ledger. The next pull consults that ledger before
/// applying rows, so a cloud replica or poison row cannot be re-admitted after
/// purge or retried on every sync. The raw row is nested with its reason so an
/// operator has both the exact evidence and an actionable explanation.
fn record_parked_pull_row(
    queue: &SyncQueue,
    entity_type: &str,
    raw: &serde_json::Value,
    strategy: &str,
    reason: &str,
) -> Result<(), CasError> {
    let entity_id = pull_wire_id(raw);
    let discarded = serde_json::json!({
        "row": raw,
        "reason": reason,
    })
    .to_string();
    queue.record_conflict(
        entity_type,
        entity_id,
        &discarded,
        "parked",
        strategy,
        None,
        crate::cloud::wire_revision(raw),
    )?;
    if entity_type == EntityType::Task.as_str() && entity_id != "<missing-id>" {
        queue.quarantine_row(EntityType::Task.as_str(), entity_id, reason)?;
    }
    Ok(())
}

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

/// The row's own statement of which project it belongs to.
///
/// `origin_project` is written by the client that created the row and travels
/// with it. It is the only field on a pulled row that survives replication
/// intact — see [`row_attribution`].
fn row_origin_project(raw: &serde_json::Value) -> Option<&str> {
    raw.get("origin_project")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|origin| !origin.is_empty())
}

/// Which project a pulled row actually belongs to (GH #701).
///
/// # Why `origin_project` outranks the scope stamp
///
/// The cloud stamps every row it returns with `project_id = <the scope you
/// asked for>`, so that field says nothing about ownership — it is an echo of
/// the request. Measured on this account 2026-09-03:
/// `GET /api/sync/pull?project_id=richards-llc-accounting` returns **1** task
/// and **3,002** task-dependency rows, and all 3,002 are stamped
/// `project_id: "richards-llc-accounting"` while carrying
/// `origin_project: "cas-src"`. Reading the stamp first — which is what this
/// client did — admits every one of them, which is the inflow behind the
/// foreign-row growth in GH #701 (1,772 → 1,862 rows across 9 → 12 projects,
/// three of them ephemeral probes).
///
/// So attribution reads `origin_project` **first**, and falls back to the scope
/// stamp only when the row does not carry one. That fallback is load-bearing,
/// not laziness: rows written before `origin_project` existed have no origin,
/// and rejecting those would silently drop real history instead of fixing the
/// leak.
///
/// Comparison runs through `project_ids_match`, so a legacy spelling folded by
/// the cloud's alias record (GH #669) is still recognized as this project's own.
fn row_attribution<'a>(raw: &'a serde_json::Value) -> Option<(&'a str, &'static str)> {
    if let Some(origin) = row_origin_project(raw) {
        return Some((origin, "origin_project"));
    }
    raw.get("project_canonical_id")
        .or_else(|| raw.get("project_id"))
        .and_then(serde_json::Value::as_str)
        .map(|scope| (scope, "project_id"))
}

pub(crate) fn task_dependency_matches_project(
    raw: &serde_json::Value,
    current_project_id: &str,
) -> bool {
    let edge_id = raw
        .get("id")
        .or_else(|| raw.get("entity_id"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("<unknown>");
    match row_attribution(raw) {
        Some((project, _)) if project_ids_match(project, current_project_id) => true,
        Some((project, field)) => {
            tracing::debug!(
                "[Cassy sync] WARNING: skipping task dependency '{edge_id}' from foreign project '{project}' (by {field}; expected '{current_project_id}')"
            );
            false
        }
        None => {
            tracing::debug!(
                "[Cassy sync] WARNING: parking task dependency '{edge_id}' — no project identity (expected '{current_project_id}')"
            );
            false
        }
    }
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
            apply_dependency_tombstone(
                &dependency,
                &dependency_id,
                deleted_at,
                task_store,
                queue,
                result,
            );
            continue;
        }

        // A delete tombstone wins for the whole response, regardless of wire
        // ordering. This prevents a stale upsert in the same envelope from
        // recreating an edge just removed by the user.
        if deleted_dependency_ids.contains_key(&dependency_id) {
            continue;
        }

        let from_exists = task_store.get(&dependency.from_id).is_ok();
        let to_exists = task_store.get(&dependency.to_id).is_ok();
        if !from_exists || !to_exists {
            tracing::warn!(
                from_id = %dependency.from_id,
                to_id = %dependency.to_id,
                dep_type = %dependency.dep_type,
                "Parking dangling task dependency from cloud pull because one or both tasks are absent locally"
            );
            continue;
        }

        if let Err(error) = task_store.add_dependency(&dependency) {
            result.errors.push(format!(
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
) {
    let existed = task_store
        .get_dependencies(&dependency.from_id)
        .map(|dependencies| {
            dependencies.iter().any(|existing| {
                existing.to_id == dependency.to_id && existing.dep_type == dependency.dep_type
            })
        })
        .unwrap_or(false);
    if let Err(error) = task_store.remove_dependency_of_type(
        &dependency.from_id,
        &dependency.to_id,
        dependency.dep_type,
    ) {
        result.errors.push(format!(
            "Task dependency delete error ({}:{}): {error}",
            dependency.from_id, dependency.to_id
        ));
        return;
    }
    if existed {
        result.deleted_task_dependencies += 1;
    }
    if let Err(error) = queue.record_dependency_tombstone(
        dependency_id,
        &dependency.from_id,
        &dependency.to_id,
        &dependency.dep_type.to_string(),
        deleted_at,
    ) {
        result.errors.push(format!(
            "Task dependency tombstone error ({dependency_id}): {error}"
        ));
    }
    // The server refuses a stale resurrection anyway; dropping the queued row
    // stops every future push from retrying a request that cannot succeed.
    let _ = queue.drop_queued_dependency_upsert(dependency_id);
}

#[derive(Debug, Default)]
struct DependencyHealReport {
    to_cloud: usize,
    from_cloud: usize,
    skipped_by_tombstone: usize,
}

/// How often a watermarked pull spends one extra request on a full dependency
/// snapshot. Reconciliation is a repair path, not a per-pull duty: the ordinary
/// edge lifecycle is already queued by `dep_add`/`dep_remove`.
const DEPENDENCY_RECONCILE_INTERVAL_SECS: i64 = 6 * 60 * 60;

impl CloudSyncer {
    pub(crate) fn pull_task_park(
        &self,
        store: &dyn TaskStore,
        task_id: &str,
    ) -> Result<Option<TaskStatus>, CasError> {
        let root = self.queue.cas_dir();
        crate::store::detect::guard_implicit_worktree_write(root, "refresh parked task")?;
        let project = self.personal_push_project_id()?;
        let team = self.cloud_config.active_team_id();
        self.cloud_config.validate_team_only().map_err(CasError::Other)?;
        let token = self.cloud_config.token.as_deref().filter(|token| !token.is_empty())
            .ok_or_else(|| CasError::Other("Cloud login is unavailable".into()))?;
        let mut url = url::Url::parse(&self.cloud_config.endpoint)
            .map_err(|_| CasError::Other("invalid Cloud endpoint".into()))?;
        {
            let mut path = url.path_segments_mut()
                .map_err(|_| CasError::Other("invalid Cloud endpoint".into()))?;
            path.clear().push("api");
            if let Some(team) = team.as_deref() {
                path.push("teams").push(team);
            }
            path.push("sync").push("task").push(task_id);
        }
        url.query_pairs_mut().append_pair("project_id", &project);
        let agent = ureq::AgentBuilder::new().redirects(0).build();
        let mut row: serde_json::Value = match agent.get(url.as_str())
            .set("Authorization", &format!("Bearer {token}"))
            .timeout(self.config.timeout)
            .call()
        {
            Ok(response) => response.into_json()
                .map_err(|_| CasError::Other("invalid Cloud task response".into()))?,
            Err(ureq::Error::Status(404, _)) => return Ok(None),
            Err(ureq::Error::Status(status, _)) => {
                return Err(CasError::Other(format!("Cloud task endpoint returned HTTP {status}")));
            }
            Err(_) => return Err(CasError::Other("Cloud task request failed".into())),
        };
        if task_wire_id(&row) != Some(task_id)
            || !task_wire_origin_project(&row).is_some_and(|origin| project_ids_match(origin, &project))
            || !entity_matches_project(&row, &project, "task")
        {
            return Err(CasError::Other("Cloud returned a different task or project".into()));
        }
        let rendered = render_task_proposal_provenance(&mut row);
        let mut task: Task = deserialize_pulled_entity(row, "task").map_err(CasError::Other)?;
        if task.status != TaskStatus::AwaitingMerge {
            return Ok(Some(task.status));
        }
        let provenance = take_rendered_provenance(&mut task.notes, rendered);
        let proofs = crate::artifacts::proof::take_published_proof_notes(&mut task.notes, task_id);
        let qa = crate::qa_pass::sync::take(&mut task.notes, task_id);
        let strategy = team.map(|_| self.config.team_conflict_resolution);
        let outcome = self.upsert_task_with_owner_preference(
            store, task.clone(), true, strategy, &uuid::Uuid::new_v4().to_string(), "merge_task_pull",
        )?;
        without_apply_clock(store, task_id, || {
            restore_task_proofs(Some(root), store, &task, true, &proofs, &qa)?;
            if matches!(outcome, UpsertResult::Created | UpsertResult::Updated)
                && let Some(provenance) = provenance.as_deref()
            {
                store.append_trusted_note(task_id, provenance)?;
            }
            Ok(())
        })?;
        Ok(Some(task.status))
    }

    /// Apply the endpoint's dependency envelope, then reconcile the complete
    /// local edge set against it. An omitted field is handled by the caller as
    /// an older endpoint response and intentionally skips healing.
    fn apply_and_heal_task_dependencies(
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
                            && row.last_reason.as_deref().is_some_and(crate::cloud::sync_queue::dependency_repair_reason)))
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
                        crate::cloud::sync_queue::dependency_repair_reason(reason)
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

    /// Fetch the cloud's complete dependency-edge set for this project.
    ///
    /// `types=task_dependencies` (the plural wire key) with no `since` is the
    /// only supported full-snapshot request; the cloud has no `full=1` flag and
    /// no per-entity count/hash endpoint to diff against instead.
    pub(crate) fn fetch_dependency_snapshot(
        &self,
        team_id: Option<&str>,
        project_id: &str,
    ) -> Result<Vec<serde_json::Value>, CasError> {
        self.fetch_collection_snapshot(team_id, project_id, "task_dependencies", None)
    }
    pub(crate) fn fetch_task_snapshot(
        &self,
        team_id: Option<&str>,
        project_id: &str,
    ) -> Result<Vec<serde_json::Value>, CasError> {
        self.fetch_collection_snapshot(team_id, project_id, "tasks", None)
    }

    /// Rows of `collection` that changed after this team scope's last
    /// completed pull. That pull already filled the local store, so a reader
    /// that merges these rows over it sees Cloud's current inventory without
    /// downloading the whole project history (172 MB of tasks on cas-src,
    /// GH #2560). A scope that has never pulled has no local mirror and reads
    /// the full collection.
    pub(crate) fn fetch_changes_since_last_pull(
        &self,
        team_id: Option<&str>,
        project_id: &str,
        collection: &str,
    ) -> Result<Vec<serde_json::Value>, CasError> {
        // An unreadable watermark reads as none: the full collection is the
        // safe superset, never a narrower answer.
        let since = team_id.and_then(|team_id| {
            self.queue
                .get_metadata(&team_pull_watermark_key(team_id, project_id))
                .ok()
                .flatten()
        });
        self.fetch_collection_snapshot(team_id, project_id, collection, since.as_deref())
    }

    fn fetch_collection_snapshot(
        &self,
        team_id: Option<&str>,
        project_id: &str,
        collection: &str,
        since: Option<&str>,
    ) -> Result<Vec<serde_json::Value>, CasError> {
        let body = match team_id {
            Some(team_id) => {
                let token = self
                    .cloud_config
                    .token
                    .as_ref()
                    .ok_or_else(|| CasError::Other("Not logged in".to_string()))?;
                let since = since
                    .map(|since| format!("&since={since}"))
                    .unwrap_or_default();
                let url = format!(
                    "{}/api/teams/{}/sync/pull?project_id={}&types={collection}{since}",
                    self.cloud_config.endpoint,
                    team_id,
                    project_id.replace('/', "%2F")
                );
                // These messages reach the epic-admission warning, so they
                // carry the failure's kind and status but never the request
                // URL (team id) or the response body.
                let mode = if since.is_empty() { "full" } else { "delta" };
                let fail = |detail: String| {
                    CasError::Other(format!("{collection} read={mode} {detail}"))
                };
                let timeout = format!("timeout={}s", self.config.timeout.as_secs());
                match ureq::get(&url)
                    .timeout(self.config.timeout)
                    .set("Authorization", &format!("Bearer {token}"))
                    .call()
                {
                    Ok(response) => response.into_json::<serde_json::Value>().map_err(|error| {
                        fail(match error.kind() {
                            std::io::ErrorKind::TimedOut => timeout,
                            _ => "invalid_json".to_string(),
                        })
                    })?,
                    Err(ureq::Error::Status(code, _)) => {
                        return Err(fail(format!("http_status={code}")));
                    }
                    Err(ureq::Error::Transport(error)) => {
                        use std::error::Error as _;
                        let timed_out = error
                            .source()
                            .and_then(|source| source.downcast_ref::<std::io::Error>())
                            .is_some_and(|io| io.kind() == std::io::ErrorKind::TimedOut);
                        return Err(fail(if timed_out {
                            timeout
                        } else {
                            format!("network_error={:?}", error.kind())
                        }));
                    }
                }
            }
            None => {
                self.fetch_pull_json(Some(project_id), &[format!("types={collection}")])?
                    .0
            }
        };
        body.get(collection)
            .and_then(|value| value.as_array())
            .cloned()
            .ok_or_else(|| CasError::Other(format!("Full snapshot missing {collection} inventory")))
    }

    fn record_dependency_heal(result: &mut SyncResult, report: DependencyHealReport) {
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

/// Metadata key of a team scope's last completed pull (cas-53d5).
fn team_pull_watermark_key(team_id: &str, project_id: &str) -> String {
    format!("last_team_pull_at_{team_id}_{project_id}")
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

/// Read the cloud mutation timestamp carried by a pulled entry.
///
/// The local `Entry` model predates the wire-level `updated_at` field, so
/// retain the timestamp as pull metadata instead of changing that public
/// model. Older responses fall back to `last_accessed`/`created` below.
fn pulled_entry_updated_at(raw: &serde_json::Value) -> Option<DateTime<Utc>> {
    raw.get("updated_at")
        .or_else(|| raw.get("updatedAt"))
        .and_then(serde_json::Value::as_str)
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
        .map(|value| value.with_timezone(&Utc))
}

const PROPOSAL_PROVENANCE_BEGIN: &str = "--- BEGIN SERVER-ATTESTED PROPOSAL PROVENANCE ---";
const PROPOSAL_PROVENANCE_END: &str = "--- END CLIENT-ASSERTED PROPOSAL PROVENANCE ---";

fn render_provenance_value(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"(unrenderable)\"".to_string())
}

fn unique_complete_provenance_block(notes: &str) -> Option<(usize, usize)> {
    let begins = notes
        .match_indices(PROPOSAL_PROVENANCE_BEGIN)
        .collect::<Vec<_>>();
    let ends = notes
        .match_indices(PROPOSAL_PROVENANCE_END)
        .collect::<Vec<_>>();
    if begins.len() != 1 || ends.len() != 1 {
        return None;
    }
    let start = begins[0].0;
    let end = ends[0].0 + PROPOSAL_PROVENANCE_END.len();
    let marker_is_line = |offset: usize, marker_len: usize| {
        (offset == 0 || notes.as_bytes().get(offset.wrapping_sub(1)) == Some(&b'\n'))
            && (offset + marker_len == notes.len()
                || notes.as_bytes().get(offset + marker_len) == Some(&b'\n'))
    };
    (start < ends[0].0
        && marker_is_line(start, PROPOSAL_PROVENANCE_BEGIN.len())
        && marker_is_line(ends[0].0, PROPOSAL_PROVENANCE_END.len()))
    .then_some((start, end))
}

/// Remove the renderer's marker block from ordinary task text. The caller
/// persists the body through the untrusted sink, then appends this block with
/// `TaskStore::append_trusted_note`. A note block alone is never attestation.
pub(crate) fn take_rendered_provenance(
    notes: &mut String,
    rendered_from_provenance: bool,
) -> Option<String> {
    if !rendered_from_provenance {
        return None;
    }
    let (start, end) = unique_complete_provenance_block(notes)?;
    let rendered = notes[start..end].to_string();
    *notes = format!("{}{}", &notes[..start], &notes[end..])
        .trim()
        .to_string();
    Some(rendered)
}

/// cas-3556: whether text carries a proposal provenance marker. Only
/// `render_task_proposal_provenance` writes the block; agent note writes that
/// contain a marker are refused so a forged block never reaches the notes.
pub(crate) fn contains_proposal_provenance_marker(text: &str) -> bool {
    text.lines().any(|line| {
        [
            PROPOSAL_PROVENANCE_BEGIN,
            PROPOSAL_PROVENANCE_END,
            "--- END SERVER-ATTESTED PROPOSAL PROVENANCE ---",
            "--- BEGIN CLIENT-ASSERTED PROPOSAL PROVENANCE ---",
        ]
        .iter()
        .any(|marker| line.starts_with(marker))
    })
}

/// cas-3556: remember a pulled, server-attested accepted proposal as this
/// project's task. Ownership checks read only this record, never notes; the
/// row is written only when the provenance attests this very task id and
/// this project as its target.
pub(crate) fn record_pulled_accepted_proposal(
    cas_root: &std::path::Path,
    raw: &serde_json::Value,
    current_project_id: &str,
) {
    if !accepted_proposal_targets_project(raw, current_project_id) {
        return;
    }
    let Some(provenance) = raw.get("proposal_provenance").and_then(|value| {
        serde_json::from_value::<crate::cloud::task_proposals::ProposalProvenance>(value.clone())
            .ok()
    }) else {
        return;
    };
    let server = &provenance.server_attested;
    if let Err(error) = cas_store::record_accepted_proposal_target(
        cas_root,
        &server.target_task_id,
        &server.proposal_id,
        &server.target_project_canonical_id,
    ) {
        tracing::warn!(task_id = %server.target_task_id, %error, "could not record accepted proposal");
    }
}

/// Persist proposal provenance visibly in the ordinary local task record.
/// The cloud proposal row remains authoritative; this rendering is explicitly
/// labeled and is refreshed whenever the materialized task is pulled.
/// Returns whether valid server provenance was available to render.
pub(crate) fn render_task_proposal_provenance(raw: &mut serde_json::Value) -> bool {
    let Some(raw_provenance) = raw.get("proposal_provenance").cloned() else {
        return false;
    };
    let Ok(provenance) =
        serde_json::from_value::<crate::cloud::task_proposals::ProposalProvenance>(raw_provenance)
    else {
        return false;
    };
    let server = &provenance.server_attested;
    let client = &provenance.client_asserted;
    let rendered = format!(
        "{PROPOSAL_PROVENANCE_BEGIN}\n  proposal_id: {}\n  target_task_id: {}\n  creator_user_id: {}\n  team_id: {}\n  origin_project_canonical_id: {}\n  target_project_canonical_id: {}\n  received_at: {}\n  client_request_id: {}\n--- END SERVER-ATTESTED PROPOSAL PROVENANCE ---\n\n--- BEGIN CLIENT-ASSERTED PROPOSAL PROVENANCE ---\n  origin_session_id: {}\n  origin_agent_id: {}\n  origin_agent_name: {}\n  origin_agent_role: {}\n  client_version: {}\n  client_build: {}\n{PROPOSAL_PROVENANCE_END}",
        render_provenance_value(&server.proposal_id),
        render_provenance_value(&server.target_task_id),
        render_provenance_value(&server.creator_user_id),
        render_provenance_value(&server.team_id),
        render_provenance_value(&server.origin_project_canonical_id),
        render_provenance_value(&server.target_project_canonical_id),
        render_provenance_value(&server.received_at),
        render_provenance_value(&server.client_request_id),
        client
            .origin_session_id
            .as_deref()
            .map(render_provenance_value)
            .unwrap_or_else(|| "(not asserted)".to_string()),
        client
            .origin_agent_id
            .as_deref()
            .map(render_provenance_value)
            .unwrap_or_else(|| "(not asserted)".to_string()),
        client
            .origin_agent_name
            .as_deref()
            .map(render_provenance_value)
            .unwrap_or_else(|| "(not asserted)".to_string()),
        client
            .origin_agent_role
            .as_deref()
            .map(render_provenance_value)
            .unwrap_or_else(|| "(not asserted)".to_string()),
        client
            .client_version
            .as_deref()
            .map(render_provenance_value)
            .unwrap_or_else(|| "(not asserted)".to_string()),
        client
            .client_build
            .as_deref()
            .map(render_provenance_value)
            .unwrap_or_else(|| "(not asserted)".to_string()),
    );
    let notes = raw
        .get("notes")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let updated = if let Some((start, end)) = unique_complete_provenance_block(notes) {
        format!("{}{}{}", &notes[..start], rendered, &notes[end..])
    } else if notes.split("\n\n").any(is_provenance_paragraph) {
        // cas-a8e2: a row that already holds several (or partial) copies is
        // normalised to the one freshly rendered block, kept where the first was.
        let mut kept = Vec::new();
        for paragraph in notes.split("\n\n") {
            if !is_provenance_paragraph(paragraph) {
                kept.push(paragraph);
            } else if !kept.contains(&rendered.as_str()) {
                kept.push(rendered.as_str());
            }
        }
        kept.join("\n\n")
    } else if notes.is_empty() {
        rendered
    } else {
        format!("{}\n\n{}", notes.trim_end(), rendered)
    };
    raw["notes"] = serde_json::Value::String(updated);
    true
}

/// cas-a8e2: one section (server-attested or client-asserted) of a rendered
/// provenance block, as one `\n\n`-separated notes paragraph.
fn is_provenance_paragraph(paragraph: &str) -> bool {
    let paragraph = paragraph.trim();
    (paragraph.starts_with(PROPOSAL_PROVENANCE_BEGIN)
        && paragraph.ends_with("--- END SERVER-ATTESTED PROPOSAL PROVENANCE ---"))
        || (paragraph.starts_with("--- BEGIN CLIENT-ASSERTED PROPOSAL PROVENANCE ---")
            && paragraph.ends_with(PROPOSAL_PROVENANCE_END))
}

/// Build a project-scoped `/api/sync/pull` URL, **failing closed** when the
/// supplied project scope cannot be resolved. The resolver parameter is kept
/// as a small test seam for the unresolvable (`None`) branch.
pub(crate) fn build_scoped_pull_url_with(
    endpoint: &str,
    extra_params: &[String],
    resolve_project_id: impl FnOnce() -> Option<String>,
) -> Result<(String, String), CasError> {
    let project_id = resolve_project_id().ok_or_else(|| {
        CasError::Other("Cannot pull: not inside a CAS project directory".to_string())
    })?;
    let mut params: Vec<String> = extra_params.to_vec();
    params.push(format!("project_id={}", project_id.replace('/', "%2F")));
    let url = format!("{endpoint}{PULL_PATH}?{}", params.join("&"));
    Ok((url, project_id))
}

/// Check whether a raw JSON entity belongs to the current project.
///
/// Returns `true` if the entity should be accepted, `false` if it should be skipped.
///
/// An entity is accepted only when its `project_canonical_id` or `project_id` field
/// is a string that exactly matches `current_project_id`. All other cases — missing
/// field, null field, wrong project, or unexpected type — are rejected. The legacy
/// "no field = accept" and "null = accept" paths have been removed now that the cloud
/// always echoes `project_id` in every pull-response row (cas-6479).
/// The per-row ingest guard. Shared with the knowledge pull (`knowledge.rs`)
/// so both directions of the sync client apply *one* definition of "is this
/// row mine", rather than a second implementation that can drift from this one.
///
/// Project identities are compared through the canonical cloud normalizer so
/// a legacy remote-shaped row can match an explicit bare-slug pin. Values that
/// normalize to different host/org/repository identities remain foreign.
pub(crate) fn entity_matches_project(
    raw: &serde_json::Value,
    current_project_id: &str,
    entity_kind: &str,
) -> bool {
    let entity_id = raw
        .get("id")
        .and_then(|value| value.as_str())
        .unwrap_or("<unknown>");

    // Accepted cross-project proposals are the one deliberate exception to
    // the origin-first rule below. Their task row belongs to the receiving
    // project, while `origin_project` records the proposing project. The
    // server-attested provenance binds the exception to both the requested
    // target scope and the exact task id; an ordinary foreign row cannot pass
    // this predicate.
    if entity_kind == "task" {
        if accepted_proposal_targets_project(raw, current_project_id) {
            return true;
        }
        if accepted_proposal_origin_project(raw, current_project_id) {
            return false;
        }
    }

    // GH #701: the row's own `origin_project` outranks the server's scope
    // stamp. See `row_attribution` for the measurement that forced this — the
    // stamp is an echo of the requested scope, so reading it first admits
    // every replicated row as native.
    if let Some(origin) = row_origin_project(raw) {
        if project_ids_match(origin, current_project_id) {
            return true;
        }
        record_project_warning(
            entity_kind,
            origin,
            &format!(
                "skipping {entity_kind} '{entity_id}' — origin project '{origin}' is not \
                 '{current_project_id}' (the row was replicated into this scope)"
            ),
        );
        return false;
    }

    // Check both field names the server might use
    let project_field = raw
        .get("project_canonical_id")
        .or_else(|| raw.get("project_id"));

    match project_field {
        None => {
            // Missing field — cloud now always includes project_id; treat as unscoped/foreign.
            record_project_warning(
                entity_kind,
                "<missing>",
                &format!(
                    "skipping {entity_kind} '{entity_id}' — no project_id field (expected '{current_project_id}')"
                ),
            );
            false
        }
        Some(serde_json::Value::Null) => {
            // Explicitly null — no longer accepted; cloud must scope all entities.
            record_project_warning(
                entity_kind,
                "<null>",
                &format!(
                    "skipping {entity_kind} '{entity_id}' — null project_id (expected '{current_project_id}')"
                ),
            );
            false
        }
        Some(serde_json::Value::String(s)) => {
            if project_ids_match(s, current_project_id) {
                true
            } else {
                record_project_warning(
                    entity_kind,
                    s,
                    &format!(
                        "skipping {entity_kind} '{entity_id}' from foreign project '{s}' (expected '{current_project_id}')"
                    ),
                );
                false
            }
        }
        Some(_) => {
            // Unexpected type — reject; unexpected field shapes shouldn't be silently accepted.
            record_project_warning(
                entity_kind,
                "<invalid>",
                &format!(
                    "skipping {entity_kind} '{entity_id}' — unexpected project_id type (expected string '{current_project_id}')"
                ),
            );
            false
        }
    }
}

fn accepted_proposal_targets_project(raw: &serde_json::Value, current_project_id: &str) -> bool {
    let Some(task_id) = raw.get("id").and_then(serde_json::Value::as_str) else {
        return false;
    };
    let Some(raw_provenance) = raw.get("proposal_provenance") else {
        return false;
    };
    let Ok(provenance) = serde_json::from_value::<crate::cloud::task_proposals::ProposalProvenance>(
        raw_provenance.clone(),
    ) else {
        return false;
    };
    let server = &provenance.server_attested;
    if server.target_task_id != task_id
        || !project_ids_match(&server.target_project_canonical_id, current_project_id)
    {
        return false;
    }

    // Keep the normal server-scope requirement in force. The exception is
    // only for the origin-vs-target ownership distinction, never for a row
    // that lacks or contradicts the target scope stamp.
    let Some(server_scope) = task_wire_cloud_project(raw) else {
        return false;
    };
    if !project_ids_match(server_scope, current_project_id) {
        return false;
    }
    raw.get("origin_project")
        .and_then(serde_json::Value::as_str)
        .is_none_or(|origin| project_ids_match(origin, &server.origin_project_canonical_id))
}

fn accepted_proposal_origin_project(raw: &serde_json::Value, current_project_id: &str) -> bool {
    let Some(task_id) = raw.get("id").and_then(serde_json::Value::as_str) else {
        return false;
    };
    let Some(raw_provenance) = raw.get("proposal_provenance") else {
        return false;
    };
    let Ok(provenance) = serde_json::from_value::<crate::cloud::task_proposals::ProposalProvenance>(
        raw_provenance.clone(),
    ) else {
        return false;
    };
    let server = &provenance.server_attested;
    server.target_task_id == task_id
        && project_ids_match(&server.origin_project_canonical_id, current_project_id)
        && raw
            .get("origin_project")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|origin| project_ids_match(origin, &server.origin_project_canonical_id))
        && task_wire_cloud_project(raw)
            .is_some_and(|scope| project_ids_match(scope, &server.target_project_canonical_id))
}

fn project_ids_match(candidate: &str, current: &str) -> bool {
    canonical_project_ids_match(candidate, current)
}

fn task_wire_id(raw: &serde_json::Value) -> Option<&str> {
    raw.get("id").and_then(serde_json::Value::as_str)
}

fn task_wire_origin_project(raw: &serde_json::Value) -> Option<&str> {
    raw.get("origin_project")
        .and_then(serde_json::Value::as_str)
}

/// Return the project key the cloud attached to a task row, when one exists.
///
/// This key is only used to recognize an owner row (its origin matches the
/// key). It is never copied into `origin_project`: the cloud fills it from the
/// requested scope, so a foreign row without an origin carries the puller's
/// own project here (cas-7a63). Rows without an origin are parked.
fn task_wire_cloud_project(raw: &serde_json::Value) -> Option<&str> {
    ["project_canonical_id", "project_id"]
        .into_iter()
        .find_map(|field| {
            raw.get(field)
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|project| !project.is_empty())
        })
}

fn task_wire_is_owner(raw: &serde_json::Value) -> bool {
    task_wire_origin_project(raw).is_some_and(|origin| {
        task_wire_cloud_project(raw)
            .is_some_and(|cloud_project| project_ids_match(origin, cloud_project))
    })
}

fn task_wire_updated_at(raw: &serde_json::Value) -> Option<DateTime<Utc>> {
    raw.get("updated_at")
        .or_else(|| raw.get("updatedAt"))
        .and_then(serde_json::Value::as_str)
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
        .map(|value| value.with_timezone(&Utc))
}

/// Collapse duplicate task IDs in a team envelope before deserialization and
/// upsert. A row whose origin matches its cloud project key is the owner row;
/// owner status wins even when a foreign replica row has a newer timestamp.
/// Rows without an owner signal retain timestamp ordering, but are still
/// reduced to one row so wire order cannot make the result nondeterministic.
fn select_owner_task_rows(
    raw_tasks: Vec<serde_json::Value>,
) -> (Vec<serde_json::Value>, Vec<(String, serde_json::Value)>) {
    let mut grouped = BTreeMap::<String, Vec<serde_json::Value>>::new();
    let mut unkeyed = Vec::new();
    for raw in raw_tasks {
        let Some(id) = task_wire_id(&raw) else {
            unkeyed.push(raw);
            continue;
        };
        grouped.entry(id.to_owned()).or_default().push(raw);
    }

    let mut selected = unkeyed;
    let mut discarded = Vec::new();
    for (id, mut rows) in grouped {
        if rows.len() == 1 {
            selected.push(rows.pop().expect("one-row task group is non-empty"));
            continue;
        }

        let winner_index = rows
            .iter()
            .enumerate()
            .max_by(|(left_index, left), (right_index, right)| {
                task_wire_is_owner(left)
                    .cmp(&task_wire_is_owner(right))
                    .then_with(|| task_wire_updated_at(left).cmp(&task_wire_updated_at(right)))
                    .then_with(|| left_index.cmp(right_index))
            })
            .map(|(index, _)| index)
            .expect("multi-row task group is non-empty");
        let winner = rows.swap_remove(winner_index);
        discarded.extend(rows.into_iter().map(|row| (id.clone(), row)));
        selected.push(winner);
    }
    (selected, discarded)
}

/// cas-fc52: detect a teammate's web-initiated close (cloud contract §4).
///
/// The cloud server records a web close as a soft tombstone merged into the
/// task's `data`: `closed_via == "web"` (plus `status="closed"`,
/// `close_reason`, `closed_at`) with a bumped `updated_at`. The marker arrives
/// at the top level of the pulled task JSON (the same level the strongly-typed
/// `Task` deserializes from). `closed_via == "web"` is the discriminator: the
/// client's OWN pushed closes never carry it, so this never reconciles a
/// self-close as web-initiated (no loop, no double-close).
fn is_web_close_tombstone(raw: &serde_json::Value) -> bool {
    raw.get("closed_via").and_then(|v| v.as_str()) == Some("web")
}

/// cas-fc52: apply a teammate's web-initiated close as the authoritative local
/// close (cloud contract §4). Unlike the timestamp-gated [`upsert_task`], this
/// forces the closed status even when the local row looks newer — a web close
/// is an explicit instruction, not a data-merge race.
///
/// Side effects mirror a real close at the task-store level: status becomes
/// `Closed` (carried on the tombstone `Task`, along with `close_reason` /
/// `closed_at`), and the task's `assignee` is cleared so no stale ownership
/// lingers on the closed task. The separate agent-lease row (if any) is left to
/// the existing lease GC — a closed task is not claimable, so a lingering lease
/// is inert.
///
/// Idempotent: a task already locally `Closed` is a no-op.
fn reconcile_web_close(
    store: &dyn TaskStore,
    task: Task,
    sync_id: &str,
    source: &str,
) -> Result<UpsertResult, CasError> {
    match store.get(&task.id) {
        Ok(local) => {
            if local.status == TaskStatus::Closed {
                // Already closed locally — nothing to do.
                return Ok(UpsertResult::Skipped("local_conflict"));
            }
            // Merge ONLY the close signal onto the local row. A full overwrite
            // with the remote tombstone would clobber locally-authored,
            // not-yet-pushed content (notes / description / acceptance_criteria):
            // the web close is authoritative about the CLOSE, not the body.
            let mut merged = local.clone();
            merged.status = TaskStatus::Closed;
            merged.close_reason = task.close_reason;
            merged.closed_at = task.closed_at.or(merged.closed_at);
            merged.updated_at = task.updated_at;
            merged.assignee = None;
            append_sync_status_provenance(&mut merged, &local, sync_id, source);
            store.update(&merged)?;
            tracing::info!(
                task_id = %task.id,
                "cas-fc52: reconciled web-initiated close from cloud pull"
            );
            Ok(UpsertResult::Updated)
        }
        Err(cas_store::StoreError::TaskNotFound(_)) => {
            // Never had this task locally — record the closed tombstone as-is
            // (no local content to preserve).
            let mut tombstone = task;
            tombstone.assignee = None;
            store.add(&tombstone)?;
            Ok(UpsertResult::Created)
        }
        Err(e) => Err(e.into()),
    }
}

/// Proof and provenance restores append notes after a pulled row is applied,
/// and the store stamps each append with the local clock. That apply-time
/// stamp made the owner machine's next lifecycle row (a park) look older than
/// this copy, so the park was dropped as stale (GH #2105, cas-3122 class).
fn without_apply_clock<T>(
    store: &dyn TaskStore,
    task_id: &str,
    apply: impl FnOnce() -> Result<T, CasError>,
) -> Result<T, CasError> {
    let before = store.get(task_id).ok().map(|task| task.updated_at);
    let out = apply();
    if let Some(before) = before
        && let Ok(after) = store.get(task_id)
    {
        store.rewind_sync_clock(task_id, after.updated_at, before)?;
    }
    out
}

/// Proof has its own immutable/monotonic authority. A newer task body must
/// not discard an owner's review verdict or published bytes on another host.
fn restore_task_proofs(
    root: Option<&std::path::Path>,
    store: &dyn TaskStore,
    remote: &Task,
    incoming_is_owner: bool,
    proofs: &[String],
    qa: &[String],
) -> Result<(), CasError> {
    if !incoming_is_owner {
        return Ok(());
    }
    let local = store.get(&remote.id)?;
    if local.origin_project != remote.origin_project {
        return Ok(());
    }
    for proof in proofs {
        store.append_trusted_note(&remote.id, proof)?;
    }
    if crate::qa_evidence::cited_bundle_path(&local.notes).is_none()
        && let Some(cited) = crate::qa_evidence::cited_bundle_path(&remote.notes)
    {
        store.append_note(&remote.id, &crate::qa_evidence::bundle_citation_note(&cited))?;
    }
    if let Some(root) = root {
        crate::qa_pass::sync::import(root, remote, qa)
            .map_err(|error| CasError::Other(format!("QA snapshot import failed: {error}")))?;
    }
    Ok(())
}

/// Merge append-only task-note blocks without allowing a whole-row conflict
/// resolution to discard one machine's timeline.
pub(crate) fn merge_task_notes(local: &str, remote: &str) -> String {
    use cas_store::task_note_markers::{compact_gate_notes, compacted_fingerprints, remove_compacted_blocks};
    // cas-a8e2: the remote row's provenance is rendered fresh from Cloud's
    // attested record, so it replaces the local copy. A union would keep both
    // whenever a field's formatting differs (received_at did) and leave two
    // server-attested sections, which no reader can trust.
    let remote_has_provenance = remote.split("\n\n").any(is_provenance_paragraph);
    // GH #2309: blocks an intentional compaction archived on either machine
    // stay archived; a peer's older copy cannot restore them.
    let mut archived = compacted_fingerprints(local);
    archived.extend(compacted_fingerprints(remote));
    let local = remove_compacted_blocks(local, &archived);
    let remote = remove_compacted_blocks(remote, &archived);
    let local = compact_gate_notes(&local);
    let remote = compact_gate_notes(&remote);
    let mut blocks = Vec::<(Option<chrono::NaiveDateTime>, usize, String)>::new();
    // cas-3588: a timestamped note can be read with a different untimestamped
    // tail on each machine (note_blocks glues a following orphan paragraph to
    // it). One note entry is its timestamp, type and body, so a copy whose
    // paragraphs are a prefix of another copy's is the same entry; the longer
    // copy, which holds everything, is kept.
    fn paragraphs(block: &str) -> Vec<&str> {
        block.split("\n\n").map(str::trim).filter(|p| !p.is_empty()).collect()
    }
    for (is_local, notes) in [(true, local.as_ref()), (false, remote.as_ref())] {
        for block in cas_store::task_note_markers::note_blocks(notes) {
            let block = block.trim();
            if block.is_empty()
                || (is_local && remote_has_provenance && is_provenance_paragraph(block))
                || blocks.iter().any(|(_, _, existing)| existing == block)
            {
                continue;
            }
            let timestamp = block
                .strip_prefix('[')
                .and_then(|value| value.split_once(']'))
                .and_then(|(value, _)| {
                    chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M").ok()
                });
            if timestamp.is_some() {
                let new = paragraphs(block);
                if blocks.iter().any(|(at, _, existing)| *at == timestamp && paragraphs(existing).starts_with(&new)) {
                    continue;
                }
                if let Some((_, _, existing)) = blocks
                    .iter_mut()
                    .find(|(at, _, existing)| *at == timestamp && new.starts_with(&paragraphs(existing)))
                {
                    *existing = block.to_string();
                    continue;
                }
            }
            let order = blocks.len();
            blocks.push((timestamp, order, block.to_string()));
        }
    }
    blocks.sort_by_key(|(timestamp, order, _)| (timestamp.is_none(), *timestamp, *order));
    let merged = blocks
        .into_iter()
        .map(|(_, _, note)| note)
        .collect::<Vec<_>>()
        .join("\n\n");
    compact_gate_notes(&merged).into_owned()
}

/// Parked and terminal deliveries are lifecycle outcomes, not whole-row LWW
/// projections. A newer body/replica clock alone cannot authorize rework.
fn rejects_delivery_regression(local: &Task, remote: &Task) -> bool {
    let regresses = (local.is_terminal() && !remote.is_terminal())
        || (local.status == crate::types::TaskStatus::AwaitingMerge
            && matches!(
                remote.status,
                crate::types::TaskStatus::Open | crate::types::TaskStatus::InProgress
            ));
    (regresses && !has_explicit_remote_reopen(local, remote))
        || closes_before_local_park(local, remote)
}

/// A terminal row for another anchor, closed before this machine's latest
/// park, is the previous cycle's outcome. A newer row clock cannot let it end
/// the park.
fn closes_before_local_park(local: &Task, remote: &Task) -> bool {
    let minute = |at: DateTime<Utc>| at.timestamp().div_euclid(60);
    let latest_park = local
        .notes
        .split("\n\n")
        .filter_map(lifecycle_audit_note)
        .filter(|(_, event)| event.starts_with(audit::PARKED) && event.contains(audit::PARKED_STATE))
        .map(|(at, _)| at)
        .max();
    local.status == TaskStatus::AwaitingMerge
        && remote.is_terminal()
        && remote.deliverables.factory_branch_anchor != local.deliverables.factory_branch_anchor
        && remote
            .closed_at
            .zip(latest_park)
            .is_some_and(|(closed, parked)| minute(closed) < minute(parked))
}

fn target_correction_note(task: &Task) -> Option<(DateTime<Utc>, &str)> {
    let target = task.deliverables.work_target.as_ref()?;
    let ending = format!(
        " Work target is now {} @ {}. Ordinary delivery and close proofs still apply; no failed-review verdict was recorded.",
        target.repo_selector, target.target_branch,
    );
    cas_store::task_note_markers::note_blocks(&task.notes).into_iter().rev().find_map(|block| {
        let (at, event) = lifecycle_audit_note(block)?;
        let decision = event.strip_prefix(audit::PROOF_SCOPE_FIX)?;
        decision.ends_with(&ending).then_some((exact_correction_time(decision).unwrap_or(at), block.trim()))
    })
}

/// A note's own stamp has minute precision; new corrections also record their
/// exact instant. Older notes have no marker and keep the minute stamp.
fn exact_correction_time(decision: &str) -> Option<DateTime<Utc>> {
    let (_, reason) = decision.split_once("): ")?;
    let (stamp, _) = reason.strip_prefix(audit::PROOF_SCOPE_FIX_AT)?.split_once(']')?;
    Some(DateTime::parse_from_rfc3339(stamp).ok()?.with_timezone(&Utc))
}

pub(crate) fn parked_retarget_projection(local: &Task, peer: &Task) -> Option<Task> {
    let (parked, other) = match (local.status, peer.status) {
        (TaskStatus::AwaitingMerge, TaskStatus::Open | TaskStatus::AwaitingMerge) => (local, peer),
        (TaskStatus::Open, TaskStatus::AwaitingMerge) => (peer, local),
        _ => return None,
    };
    let parked_target = parked.deliverables.work_target.as_ref()?;
    let other_target = other.deliverables.work_target.as_ref()?;
    let anchor = parked.deliverables.factory_branch_anchor.as_deref()?;
    if !parked.same_parked_source(other)
        || parked_target.repo_selector != other_target.repo_selector
        || [parked, other].iter().any(|task| task.deliverables.declined_factory_anchors()
            .iter().any(|tip| tip.eq_ignore_ascii_case(anchor)))
        || !parked.notes.split("\n\n").filter_map(lifecycle_audit_note).any(|(_, event)|
            event.starts_with(audit::PARKED) && event.contains(audit::PARKED_STATE))
        || (other.status == TaskStatus::AwaitingMerge && parked_target == other_target
            && parked.deliverables.work_target_pinned == other.deliverables.work_target_pinned)
    {
        return None;
    }
    if other.status == TaskStatus::Open {
        let (_, correction) = target_correction_note(other)?;
        if has_explicit_remote_reopen_except(parked, other, Some(correction)) {
            return None;
        }
    }
    let retargeted = [local, peer].into_iter().filter_map(|task| {
        let (at, note) = target_correction_note(task)?;
        Some(((at, task.updated_at, note), task))
    }).max_by_key(|(key, _)| *key)?.1;

    let mut projected = if peer.updated_at > local.updated_at { peer.clone() } else { local.clone() };
    projected.status = TaskStatus::AwaitingMerge;
    projected.pending_verification = retargeted.pending_verification && other.status != TaskStatus::Open;
    projected.pending_worktree_merge = if other.status == TaskStatus::Open {
        parked.pending_worktree_merge
    } else {
        retargeted.pending_worktree_merge
    };
    projected.deliverables = if other.status == TaskStatus::Open {
        parked.deliverables.clone()
    } else {
        retargeted.deliverables.clone()
    };
    projected.deliverables.work_target = retargeted.deliverables.work_target.clone();
    projected.deliverables.work_target_pinned = retargeted.deliverables.work_target_pinned;
    projected.deliverables.prior_work_targets = retargeted.deliverables.prior_work_targets.clone();
    projected.deliverables.record_prior_work_target(parked.deliverables.work_target.as_ref());
    projected.deliverables.record_prior_work_target(other.deliverables.work_target.as_ref());
    if other.status == TaskStatus::Open {
        projected.deliverables.clear_target_proof();
        for receipt in &other.deliverables.test_receipts {
            if !projected.deliverables.test_receipts.contains(receipt) {
                projected.deliverables.test_receipts.push(receipt.clone());
            }
        }
    }
    projected.notes = merge_task_notes(&local.notes, &peer.notes);
    Some(projected)
}

pub(crate) fn verify_live_parked_source(cas_root: &std::path::Path, task: &Task) -> anyhow::Result<()> {
    let target = task.deliverables.work_target.as_ref().ok_or_else(|| anyhow::anyhow!("No work target"))?;
    let branch = task.deliverables.parked_branch.as_deref().ok_or_else(|| anyhow::anyhow!("No parked branch"))?;
    let anchor = task.deliverables.factory_branch_anchor.as_deref().ok_or_else(|| anyhow::anyhow!("No parked commit"))?;
    let context = crate::mcp::tools::core::task::repo_context::resolve_repo_context(cas_root, target)
        .map_err(anyhow::Error::msg)?;
    let git = crate::worktree::GitOperations::new(context.repo_root);
    let live_tip = if task.delivery_mode == cas_types::DeliveryMode::LocalMerge {
        git.resolve_commit(&format!("refs/heads/{branch}"))
    } else {
        git.origin_branch_tip(branch, std::time::Duration::from_secs(10))?
    };
    anyhow::ensure!(live_tip.as_deref() == Some(anchor),
        "The live tip of {branch} does not match parked commit {anchor}");
    Ok(())
}

#[derive(Deserialize)]
pub(crate) struct TaskLifecycleConflict {
    pub(crate) local: Task,
    pub(crate) rejected_remote: Task,
    pub(crate) reason: String,
}

/// The peer park a lifecycle conflict can restore on an Open local row.
pub(crate) fn peer_park_projection(local: &Task, peer: &Task) -> Option<Task> {
    parked_retarget_projection(local, peer).or_else(|| receipted_park_projection(local, peer))
}

/// A receiver's later bookkeeping clock cannot hide a completed peer park
/// for the exact execution already recorded here. This imports no approval
/// or publication authority; merge admission still checks the pushed tip.
/// The receiver's own scope edit (its work target) is a field edit, not a
/// lifecycle event: the park wins the lifecycle and the edit is kept, whichever
/// clock is newer (cas-b3f4).
fn receipted_park_projection(local: &Task, remote: &Task) -> Option<Task> {
    if !matches!(local.status, TaskStatus::Open | TaskStatus::InProgress | TaskStatus::Blocked)
        || remote.status != TaskStatus::AwaitingMerge
        || local.deliverables.delivery_cycle != remote.deliverables.delivery_cycle
        || local.assignee != remote.assignee
        || local.deliverables.factory_branch_start != remote.deliverables.factory_branch_start
        || has_explicit_remote_reopen(remote, local)
    { return None; }
    let anchor = remote.deliverables.factory_branch_anchor.as_deref()?;
    let branch = remote.deliverables.parked_branch.as_deref()?;
    if anchor.len() != 40 || !anchor.bytes().all(|b| b.is_ascii_hexdigit())
        || local.deliverables.factory_branch_anchor.as_deref().is_some_and(|tip| tip != anchor)
        || local.deliverables.declined_factory_anchors().iter().any(|tip| tip.eq_ignore_ascii_case(anchor))
        || !remote.notes.split("\n\n").filter_map(lifecycle_audit_note).any(|(_, event)|
            event.starts_with(audit::PARKED) && event.contains(audit::PARKED_STATE))
    { return None; }
    // A recorded start names the exact execution this park must belong to.
    // A task with no declared target never records one, so there is nothing
    // further to compare for it. A park may name the start's target or the
    // receiver's current one: after a proof-scope retarget the start still
    // names the target the worker began on.
    if let Some(start) = local.deliverables.factory_branch_start.as_ref()
        && (local.assignee.as_deref() != Some(start.assignee.as_str())
            || branch != start.branch
            || remote.deliverables.work_target.as_ref().is_none_or(|target| {
                *target != start.work_target
                    && local.deliverables.work_target.as_ref() != Some(target)
            }))
    { return None; }
    // Open is still a review decision. A builder which acknowledged this
    // owner's exact request_changes and then parked that cycle can supersede
    // it. The owner's own proof-scope correction opens the row without a
    // verdict, so a park it never saw supersedes it; an unrelated Open row or
    // a later decision stays held.
    if local.status == TaskStatus::Open {
        let decision = local.notes.rsplit("\n\n").find(|block|
            lifecycle_audit_note(block).is_some_and(|(_, event)|
                event.starts_with(cas_store::REQUEST_CHANGES_AUDIT_PREFIX)
                    || event.starts_with(audit::PROOF_SCOPE_FIX)))?;
        let scope_fix = lifecycle_audit_note(decision)
            .is_some_and(|(_, event)| event.starts_with(audit::PROOF_SCOPE_FIX));
        if !scope_fix {
            let mut after = remote.notes.split("\n\n").skip_while(|block| block.trim() != decision.trim());
            after.next()?;
            if !after.filter_map(lifecycle_audit_note).any(|(_, event)|
                event.starts_with(audit::PARKED) && event.contains(audit::PARKED_STATE))
            { return None; }
        }
    }
    // The newer row carries the other fields; the park supplies the lifecycle
    // and the receiver keeps its own target edit.
    let remote_newer = remote.updated_at > local.updated_at;
    let mut projected = if remote_newer { remote.clone() } else { local.clone() };
    projected.status = remote.status;
    projected.pending_verification = remote.pending_verification;
    projected.pending_worktree_merge = remote.pending_worktree_merge;
    projected.deliverables = remote.deliverables.clone();
    let edited = &local.deliverables;
    if !remote_newer
        || edited.work_target.is_some()
        || edited.work_target_cleared
        || !edited.prior_work_targets.is_empty()
    {
        projected.deliverables.work_target = edited.work_target.clone();
        projected.deliverables.work_target_pinned = edited.work_target_pinned;
        projected.deliverables.work_target_cleared = edited.work_target_cleared;
        projected.deliverables.prior_work_targets = edited.prior_work_targets.clone();
    }
    projected.notes = merge_task_notes(&local.notes, &remote.notes);
    Some(projected)
}

fn peer_close_ends_local_park(local: &Task, remote: &Task) -> bool {
    local.status == TaskStatus::AwaitingMerge
        && remote.status == TaskStatus::Closed
        && remote.closed_at.is_some()
        && matches!(remote.terminal_outcome, None | Some(cas_types::TaskTerminalOutcome::Delivered))
        && local.deliverables.factory_branch_anchor.as_deref().is_some_and(|anchor| {
            remote.deliverables.declined_factory_anchors().iter()
                .any(|declined| declined.eq_ignore_ascii_case(anchor))
        })
}

/// A later receiver note is not a new delivery. Import only the completion
/// of its exact approved, merged cycle; body LWW and explicit rework remain
/// independent. The caller still applies this through the store's atomic
/// mutation/live-delivery guard, never a forced status write.
fn receipted_terminal_projection(local: &Task, remote: &Task) -> Option<Task> {
    if !matches!(local.status, TaskStatus::Blocked | TaskStatus::AwaitingMerge)
        || remote.status != TaskStatus::Closed || remote.updated_at > local.updated_at
        || remote.closed_at.is_none() || remote.close_reason.as_deref()?.trim().is_empty()
        || remote.pending_verification || remote.pending_worktree_merge
        || has_explicit_remote_reopen(remote, local)
        || local.deliverables.delivery_cycle != remote.deliverables.delivery_cycle
        || local.deliverables.work_target.is_none()
        || local.deliverables.work_target != remote.deliverables.work_target
    { return None; }
    let anchor = local.deliverables.factory_branch_anchor.as_deref()?;
    let merged = remote.deliverables.green_merge_commit.as_deref()?;
    let full_sha = |sha: &str| sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit());
    let approval = remote.deliverables.premerge_approval.as_ref()?;
    if !full_sha(anchor) || !full_sha(merged)
        || remote.deliverables.factory_branch_anchor.as_deref() != Some(anchor)
        || local.deliverables.declined_factory_anchors().iter().any(|sha| sha.eq_ignore_ascii_case(anchor))
        || approval.approved_anchor != anchor
        || approval.delivery_cycle != remote.deliverables.delivery_cycle
        || approval.verdict_id.trim().is_empty() || approval.dispatch_id.trim().is_empty()
    { return None; }
    let mut projected = local.clone();
    projected.status = remote.status;
    projected.closed_at = remote.closed_at;
    projected.close_reason = remote.close_reason.clone();
    projected.terminal_outcome = remote.terminal_outcome.clone();
    projected.pending_verification = remote.pending_verification;
    projected.pending_worktree_merge = remote.pending_worktree_merge;
    projected.deliverables = remote.deliverables.clone();
    projected.notes = merge_task_notes(&local.notes, &remote.notes);
    Some(projected)
}

pub(crate) fn lifecycle_audit_note(note: &str) -> Option<(chrono::DateTime<chrono::Utc>, &str)> {
    let (timestamp, event) = note.trim().strip_prefix('[')?.split_once(']')?;
    let timestamp = chrono::NaiveDateTime::parse_from_str(timestamp, "%Y-%m-%d %H:%M").ok()?;
    Some((timestamp.and_utc(), event.trim_start()))
}

/// The replicated timeline is the existing authorization contract: reopen
/// names an actor/reason, request_changes a supervisor/reason, reset its
/// explicit transition/recovery reason, and a re-park follows the close it
/// replaces. Previously observed actions cannot undo a later park, even if a
/// replica uploads them under a newer row clock.
fn has_explicit_remote_reopen(local: &Task, remote: &Task) -> bool {
    has_explicit_remote_reopen_except(local, remote, None)
}

fn has_explicit_remote_reopen_except(local: &Task, remote: &Task, correction: Option<&str>) -> bool {
    let local_boundary = local
        .notes
        .split("\n\n")
        .filter_map(|block| {
            let (at, event) = lifecycle_audit_note(block)?;
            let is_boundary = if local.is_terminal() {
                event.starts_with(audit::CLOSED) || event.starts_with(audit::CANCELLED)
            } else {
                event.starts_with(audit::PARKED) && event.contains(audit::PARKED_STATE)
            };
            is_boundary.then_some((at, block.trim()))
        })
        .max_by_key(|(at, _)| *at);
    // A prior cycle can leave closed_at on a reset row. Only a terminal
    // state uses it; a current park is anchored to its own lifecycle note.
    // CAS_SYNC_STATUS is apply provenance and never establishes a new park.
    let boundary = (local.is_terminal().then_some(local.closed_at).flatten())
        .or(local_boundary.map(|(at, _)| at))
        .unwrap_or(local.updated_at);
    cas_store::task_note_markers::note_blocks(&remote.notes).into_iter().any(|block| {
        if correction == Some(block.trim()) {
            return false;
        }
        let Some((at, event)) = lifecycle_audit_note(block) else {
            return false;
        };
        let known = local
            .notes
            .split("\n\n")
            .any(|known| known.trim() == block.trim());
        let reopen = [audit::REOPENED, audit::REVIEW_SCOPE_RESET, audit::UNBLOCKED]
            .into_iter()
            .find_map(|prefix| event.strip_prefix(prefix))
            .and_then(|audit| audit.trim().strip_prefix("actor="))
            .and_then(|audit| audit.split_once(" reason="))
            .is_some_and(|(actor, reason)| !actor.trim().is_empty() && !reason.trim().is_empty());
        let request_changes = event
            .strip_prefix(cas_store::REQUEST_CHANGES_AUDIT_PREFIX)
            .is_some_and(|reason| !reason.trim().is_empty());
        let reset = event
            .strip_prefix(audit::RESET)
            .and_then(|audit| audit.split_once("→Open (prior assignee: "))
            .and_then(|(_, audit)| audit.split_once(") — "))
            .is_some_and(|(_, reason)| !reason.trim().is_empty());
        let scope_fix = event
            .strip_prefix(audit::PROOF_SCOPE_FIX)
            .is_some_and(|decision| !decision.trim().is_empty());
        let merge_recovery = remote.status == crate::types::TaskStatus::InProgress
            && event
                .strip_prefix(audit::MERGE_RECOVERY)
                .is_some_and(|decision| !decision.trim().is_empty());
        // A machine that never applied this close cannot name a reopen. Its
        // park after the close still starts a new cycle, even when an earlier
        // refused pull already copied that park into local notes.
        let repark = local.is_terminal()
            && remote.status == crate::types::TaskStatus::AwaitingMerge
            && event.starts_with(audit::PARKED)
            && event.contains(audit::PARKED_STATE);
        if known && !repark {
            return false;
        }
        if !(reopen || request_changes || reset || scope_fix || merge_recovery || repark) {
            return false;
        }
        // Notes have minute precision. At an equal minute require causal
        // ordering in the remote timeline, rather than an arbitrary grace.
        match at
            .timestamp()
            .div_euclid(60)
            .cmp(&boundary.timestamp().div_euclid(60))
        {
            std::cmp::Ordering::Greater => true,
            std::cmp::Ordering::Less => false,
            std::cmp::Ordering::Equal => !known && local_boundary.is_some_and(|(_, prior)| {
                remote
                    .notes
                    .find(prior)
                    .zip(remote.notes.find(block.trim()))
                    .is_some_and(|(prior, action)| prior < action)
            }),
        }
    })
}

fn append_imported_park_provenance(task: &mut Task, sync_id: &str, source: &str) {
    if task.status != cas_types::TaskStatus::AwaitingMerge { return }
    let note = format!("[{}] [CAS_SYNC_STATUS] sync_id={sync_id} source={source} prior_status=not_present applied_status=awaiting_merge observer_machine={} observed_at={}",
        chrono::Utc::now().format("%Y-%m-%d %H:%M"), cas_types::Agent::get_or_generate_machine_id(), chrono::Utc::now().to_rfc3339());
    if !task.notes.is_empty() { task.notes.push_str("\n\n"); }
    task.notes.push_str(&note);
}

fn append_sync_status_provenance(merged: &mut Task, local: &Task, sync_id: &str, source: &str) {
    let machine = cas_types::Agent::get_or_generate_machine_id();
    // A same-state refresh can be this machine's first observation of a park.
    // Old snapshots have no observation clock and must stay unmeasurable.
    let first_park_observation = merged.status == cas_types::TaskStatus::AwaitingMerge
        && !local.notes.lines().any(|line| line.contains("[CAS_SYNC_STATUS]")
            && line.contains("applied_status=awaiting_merge")
            && line.split_whitespace().any(|word| word == format!("observer_machine={machine}")));
    if local.status == merged.status && !first_park_observation { return; }

    let timestamp = chrono::Utc::now().format("%Y-%m-%d %H:%M");
    let prior_close_reason = local
        .close_reason
        .as_deref()
        .unwrap_or("<none>")
        .replace(['\n', '\r'], " ");
    let note = format!(
        "[{timestamp}] [CAS_SYNC_STATUS] sync_id={sync_id} source={source} prior_status={} prior_close_reason={prior_close_reason} applied_status={} observer_machine={} observed_at={}",
        local.status, merged.status, cas_types::Agent::get_or_generate_machine_id(), chrono::Utc::now().to_rfc3339(),
    );
    if merged.notes.is_empty() {
        merged.notes = note;
    } else {
        merged.notes.push_str("\n\n");
        merged.notes.push_str(&note);
    }
}

fn revision_reconciliation_required(entity: &str, id: &str) -> String {
    format!("revision_reconciliation_required: {entity} {id}; inspect cas cloud conflicts --json and cas cloud queue --verbose; resolve the lifecycle or missing Cloud row before retrying")
}

impl CloudSyncer {
    /// Settle the authorship ledger for one applied entry, rule or skill
    /// (cas-3a90, GH #909).
    ///
    /// A row carrying this project's `origin_project` is ours: any earlier
    /// marker is cleared. A row with no origin can only be attributed by the
    /// project scope field, which echoes the request, so when the pull
    /// *created* it locally it is recorded as not authored here, and pushes
    /// never publish it under this project. An update to a row that already
    /// existed locally changes nothing. A foreign origin never reaches this
    /// point, because `entity_matches_project` refuses it first.
    fn note_pulled_authorship(
        &self,
        entity_type: EntityType,
        entity_id: &str,
        row_origin: Option<&str>,
        created: bool,
        current_project_id: &str,
        result: &mut SyncResult,
    ) {
        let outcome = match row_origin {
            Some(origin) if project_ids_match(origin, current_project_id) => self
                .queue
                .forget_unauthored_pull(entity_type.as_str(), entity_id)
                .map(|_| ()),
            None if created => self
                .queue
                .record_unauthored_pull(
                    entity_type.as_str(),
                    entity_id,
                    "pulled without origin_project; the project scope echoes the request",
                )
                .map(|_| ()),
            _ => Ok(()),
        };
        if let Err(error) = outcome {
            result.errors.push(format!(
                "Could not record the authorship of pulled {} {entity_id}: {error}",
                entity_type.as_str()
            ));
        }
    }

    /// Park a pulled task row that will not be applied (cas-7a63, GH #1000).
    ///
    /// The quarantine ledger is keyed by bare task id, and short ids collide
    /// across projects. When the id already names a live local task that
    /// belongs to this project, quarantining it would hide that local task
    /// from the board and drop its queued pushes. So that row goes only to the
    /// conflict journal and the local task is left untouched: as
    /// [`PULL_ID_COLLISION`] when the titles differ (a different task that
    /// shares the id, which `cas doctor` reports), or under the original
    /// strategy when they match (a stale legacy copy of the same task). Every
    /// other rejected row keeps the park-and-quarantine behaviour.
    fn park_pulled_task_row(
        &self,
        task_store: &dyn TaskStore,
        raw: &serde_json::Value,
        strategy: &str,
        reason: &str,
        current_project_id: &str,
    ) -> Result<(), CasError> {
        let id = pull_wire_id(raw);
        let local = task_store.get(id).ok().filter(|local| {
            local
                .origin_project
                .as_deref()
                .is_none_or(|origin| project_ids_match(origin, current_project_id))
        });
        let Some(local) = local else {
            return record_parked_pull_row(
                &self.queue,
                EntityType::Task.as_str(),
                raw,
                strategy,
                reason,
            );
        };
        let same_task =
            raw.get("title").and_then(serde_json::Value::as_str) == Some(local.title.as_str());
        let journal_strategy = if same_task {
            strategy
        } else {
            PULL_ID_COLLISION
        };
        if !same_task {
            record_project_warning(
                "task",
                task_wire_origin_project(raw).unwrap_or("<unattributed>"),
                &format!(
                    "parking task '{id}' — a different pulled task shares the id of local task \
                     '{}' ({reason}); the local task is unchanged",
                    local.title
                ),
            );
        }
        let discarded = serde_json::json!({
            "row": raw,
            "reason": reason,
            "parked_as": strategy,
            "local_title": local.title,
            "local_origin_project": local.origin_project,
        })
        .to_string();
        self.queue.record_conflict(
            EntityType::Task.as_str(),
            id,
            &discarded,
            "local",
            journal_strategy,
            None,
            crate::cloud::wire_revision(raw),
        )
    }

    /// Park a pulled task row that carries no `origin_project` (cas-7a63).
    ///
    /// The cloud stamps `project_id` with the scope the client asked for, so
    /// on a row without its own origin that field only repeats the request.
    /// Adopting it gave foreign legacy rows the puller's identity and made
    /// them look like the local task with the same id. The store would stamp
    /// a missing origin with this project too, so no such row can be admitted
    /// without being mis-attributed: it is parked instead.
    fn park_unattributed_task_row(
        &self,
        task_store: &dyn TaskStore,
        raw: &serde_json::Value,
        task_id: &str,
        current_project_id: &str,
    ) -> Result<(), CasError> {
        let reason = format!(
            "no origin_project for {task_id}; the project scope on a pulled row echoes the \
             request and cannot prove which project owns it"
        );
        record_project_warning(
            "task",
            "<missing>",
            &format!("parking task '{task_id}' — {reason}"),
        );
        self.park_pulled_task_row(
            task_store,
            raw,
            "pull_missing_origin",
            &reason,
            current_project_id,
        )
    }

    fn record_owner_conflict_value(
        &self,
        task_id: &str,
        discarded_row: &serde_json::Value,
    ) -> Result<(), CasError> {
        let discarded_row_json = serde_json::to_string(&serde_json::json!({
            "rejected_remote": discarded_row,
            "reason": "owner_wins",
        }))
        .map_err(|error| {
            CasError::Other(format!("Could not serialize owner sync conflict: {error}"))
        })?;
        self.queue.record_conflict(
            EntityType::Task.as_str(),
            task_id,
            &discarded_row_json,
            "owner",
            "owner_wins",
            None,
            None,
        )?;
        Ok(())
    }

    fn upsert_owner_task(
        &self,
        store: &dyn TaskStore,
        task: Task,
        sync_id: &str,
        source: &str,
    ) -> Result<UpsertResult, CasError> {
        match store.get(&task.id) {
            Ok(local) => {
                if rejects_delivery_regression(&local, &task) {
                    self.record_delivery_regression_conflict(&local, &task)?;
                    return Ok(UpsertResult::Skipped("delivery_lifecycle_event"));
                }
                if !local.lifecycle_matches(&task) && task.updated_at <= local.updated_at {
                    self.record_task_lifecycle_conflict(&local, &task, "lifecycle_timestamp")?;
                    return Ok(UpsertResult::Skipped("lifecycle_timestamp"));
                }
                let notes_differ = local.notes != task.notes;
                let mut merged = task;
                if notes_differ {
                    merged.notes = merge_task_notes(&local.notes, &merged.notes);
                }
                append_sync_status_provenance(&mut merged, &local, sync_id, source);
                self.apply_task_from_sync(store, &merged, &local, "owner", "owner_wins")
            }
            Err(cas_store::StoreError::TaskNotFound(_)) => {
                let mut task = task;
                append_imported_park_provenance(&mut task, sync_id, source);
                store.add(&task)?;
                Ok(UpsertResult::Created)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Apply owner identity before the ordinary timestamp/strategy resolver.
    /// A local row carrying a different owner is a replica and cannot replace
    /// the owner row. Conversely, an owner row replaces a foreign replica even
    /// when its timestamp is older, provided the lifecycle is unchanged.
    /// Lifecycle writes still require freshness and explicit terminal reopen.
    // gate-audit[incoming_is_owner]: selector Resolves replica conflicts using the origin role established by Cloud routing; lifecycle guards still apply.
    fn upsert_task_with_owner_preference(
        &self,
        store: &dyn TaskStore,
        task: Task,
        incoming_is_owner: bool,
        strategy: Option<ConflictResolution>,
        sync_id: &str,
        source: &str,
    ) -> Result<UpsertResult, CasError> {
        if let Ok(local) = store.get(&task.id) {
            let origins_differ = match (
                local.origin_project.as_deref(),
                task.origin_project.as_deref(),
            ) {
                (Some(local), Some(incoming)) => !project_ids_match(local, incoming),
                (None, None) => false,
                _ => true,
            };
            if incoming_is_owner && !origins_differ
                && let Some(mut projected) = parked_retarget_projection(&local, &task)
            {
                if let Some(row) = self.queue.kept_parked_retarget(&local.id)? {
                    let kept: TaskLifecycleConflict = serde_json::from_str(&row)?;
                    if local.lifecycle_matches(&kept.local)
                        && task.lifecycle_matches(&kept.rejected_remote)
                    {
                        return Ok(UpsertResult::Skipped("parked_retarget_kept_local"));
                    }
                }
                if strategy == Some(ConflictResolution::LocalWins) {
                    self.record_task_lifecycle_conflict(&local, &task, "parked_retarget_local_wins")?;
                    return Ok(UpsertResult::Skipped("parked_retarget_local_wins"));
                }
                if local.status == TaskStatus::Open
                    && let Err(error) = verify_live_parked_source(self.queue.cas_dir(), &projected)
                {
                    tracing::warn!(task_id = %local.id, %error, "Peer park source could not be confirmed");
                    self.record_task_lifecycle_conflict(&local, &task, "parked_retarget_source_unconfirmed")?;
                    return Ok(UpsertResult::Skipped("parked_retarget_source_unconfirmed"));
                }
                append_sync_status_provenance(&mut projected, &local, sync_id, source);
                if local.status == TaskStatus::AwaitingMerge {
                    return self.apply_correction_to_local_park(store, &local, &task, projected);
                }
                return self.apply_task_from_sync(store, &projected, &local, "merged", "parked_retarget");
            }
            if local.status == TaskStatus::AwaitingMerge
                && incoming_is_owner && !origins_differ
                && !peer_close_ends_local_park(&local, &task)
                && self.queue.task_has_revision_conflict(&task.id)?
                && (task.deliverables.delivery_cycle > local.deliverables.delivery_cycle
                    || has_explicit_remote_reopen(&local, &task)
                    || (task.deliverables.factory_branch_anchor != local.deliverables.factory_branch_anchor
                        && (task.deliverables.factory_branch_anchor.is_some()
                            || !matches!(task.status, TaskStatus::Open | TaskStatus::InProgress))))
            {
                self.record_task_lifecycle_conflict(&local, &task, "revision_lifecycle_conflict")?;
                return Ok(UpsertResult::Skipped("revision_lifecycle_conflict"));
            }
            if incoming_is_owner && !origins_differ
                && strategy != Some(ConflictResolution::LocalWins)
                && let Some(mut projected) = receipted_park_projection(&local, &task)
            {
                append_sync_status_provenance(&mut projected, &local, sync_id, source);
                return self.apply_task_from_sync(store, &projected, &local,
                    "merged", "receipted_park");
            }
            if incoming_is_owner && !origins_differ
                && strategy != Some(ConflictResolution::LocalWins)
                && let Some(mut projected) = receipted_terminal_projection(&local, &task)
            {
                append_sync_status_provenance(&mut projected, &local, sync_id, source);
                return self.apply_task_from_sync(store, &projected, &local,
                    "merged", "receipted_terminal");
            }
            if incoming_is_owner && origins_differ {
                return self.upsert_owner_task(store, task, sync_id, source);
            }
            if !incoming_is_owner && origins_differ && local.origin_project.is_some() {
                // Preserve the existing terminal guard's conflict strategy and
                // audit shape for an active row attempting to reopen a close.
                if local.is_terminal() && !task.is_terminal() {
                    return match strategy {
                        Some(strategy) => {
                            self.upsert_task_with_strategy(store, task, strategy, sync_id, source)
                        }
                        None => self.upsert_task(store, task, sync_id, source),
                    };
                }
                let discarded = serde_json::to_value(&task).map_err(|error| {
                    CasError::Other(format!("Could not serialize owner sync conflict: {error}"))
                })?;
                self.record_owner_conflict_value(&task.id, &discarded)?;
                return Ok(UpsertResult::Skipped("local_conflict"));
            }
        }

        match strategy {
            Some(strategy) => {
                self.upsert_task_with_strategy(store, task, strategy, sync_id, source)
            }
            None => self.upsert_task(store, task, sync_id, source),
        }
    }

    /// A pulled revision authorizes a retry only with the reconciled local
    /// body, never with the old serialized queue entry. Unsafe skips remain
    /// visible conflicts; they do not silently consume the retry budget.
    fn settle_pulled_revision(
        &self,
        entity: EntityType,
        id: &str,
        revision: Option<i64>,
        outcome: &Result<UpsertResult, CasError>,
        can_reconcile_skip: bool,
        read_payload: impl FnMut(Option<&str>) -> Result<String, CasError>,
        result: &mut SyncResult,
    ) {
        let Some(revision) = revision else { return };
        let settlement = match outcome {
            Ok(UpsertResult::Created | UpsertResult::Updated) => true,
            Ok(UpsertResult::Skipped(_)) => can_reconcile_skip,
            Err(_) => false,
        };
        let settled = if settlement {
            self.queue.reconcile_pulled_revision(
                entity, id, revision, self.config.max_retries, read_payload,
            )
        } else {
            self.queue.park_revision_conflicts(entity, id, self.config.max_retries)
                .map(|count| {
                    if count > 0 {
                        result.errors.push(revision_reconciliation_required(entity.as_str(), id));
                    }
                })
        };
        if let Err(error) = settled {
            result.errors.push(format!("revision reconciliation {} {id}: {error}", entity.as_str()));
        }
    }

    /// Returns `Updated` when settlement wrote the local row, so the pull
    /// caller reports that applied write instead of the original skip.
    #[allow(clippy::too_many_arguments)]
    fn settle_task_revision(
        &self,
        store: &dyn TaskStore,
        remote: &Task,
        revision: Option<i64>,
        outcome: &Result<UpsertResult, CasError>,
        incoming_is_owner: bool,
        sync_id: &str,
        source: &str,
        result: &mut SyncResult,
    ) -> Result<Option<UpsertResult>, CasError> {
        if revision.is_none() { return Ok(None) }
        let local = store.get(&remote.id)?;
        // GH #2318: a delivery regression is a settled local-wins decision,
        // like a lifecycle timestamp. Without it a parked or closed local row
        // never adopts the cloud revision that rejected its push.
        let can_reconcile = incoming_is_owner
            && local.origin_project.as_deref().zip(remote.origin_project.as_deref())
                .is_some_and(|(local, remote)| project_ids_match(local, remote))
            && matches!(outcome, Ok(UpsertResult::Skipped(
                "local_conflict" | "lifecycle_timestamp" | "delivery_lifecycle_event"
            )));
        // A store veto may represent an in-flight delivery, live execution or
        // a concurrent mutation. It is not a settled local-wins decision and
        // must stay an explicit conflict until that authority permits a pull.
        let mut applied = None;
        if can_reconcile {
            let replay_park = local.status == TaskStatus::AwaitingMerge
                && self.queue.task_has_revision_conflict(&remote.id)?;
            let adopts_remote = replay_park
                && !matches!(remote.status, TaskStatus::Open | TaskStatus::InProgress);
            let mut merged = if replay_park { remote.clone() } else { local.clone() };
            if replay_park && !adopts_remote {
                merged.status = local.status;
                merged.branch = local.branch.clone();
                merged.pending_verification = local.pending_verification;
                merged.pending_worktree_merge = local.pending_worktree_merge;
                merged.deliverables.factory_branch_anchor = local.deliverables.factory_branch_anchor.clone();
                merged.deliverables.parked_branch = local.deliverables.parked_branch.clone();
                merged.deliverables.parked_close_reason = local.deliverables.parked_close_reason.clone();
                merged.deliverables.delivery_cycle = local.deliverables.delivery_cycle;
            }
            merged.notes = merge_task_notes(&local.notes, &remote.notes);
            if replay_park || merged.notes != local.notes {
                if merged.status != local.status {
                    append_sync_status_provenance(&mut merged, &local, sync_id, source);
                }
                let written = self.apply_task_from_sync(
                    store, &merged, &local,
                    if adopts_remote { "remote" } else { "merged" },
                    "revision_settlement",
                )?;
                if !matches!(written, UpsertResult::Updated) {
                    self.queue.park_revision_conflicts(EntityType::Task, &remote.id, self.config.max_retries)?;
                    result.errors.push(revision_reconciliation_required(EntityType::Task.as_str(), &remote.id));
                    return Ok(None);
                }
                if adopts_remote {
                    result.conflicts_resolved += 1;
                    result.conflicts_resolved_remote += 1;
                } else {
                    result.record_local_conflict();
                }
                applied = Some(UpsertResult::Updated);
            }
        }
        let team_id = crate::store::share_policy::resolve_team_id(&self.cloud_config);
        self.settle_pulled_revision(
            EntityType::Task, &remote.id, revision, outcome, can_reconcile,
            |previous_payload| {
                // Scope is stored in the intent/queued wire body, not in the
                // task table. Preserve that authority when loading canonical state.
                let previous: serde_json::Value = serde_json::from_str(previous_payload
                    .ok_or_else(|| CasError::Other("task reconciliation has no queued payload".into()))?)?;
                Ok(crate::store::load_canonical_sync_payload(
                    store.get(&remote.id)?,
                    previous.get("scope").and_then(serde_json::Value::as_str) == Some("global"),
                    team_id.as_deref(), self.cloud_config.team_only && team_id.is_some(),
                )?.payload)
            }, result,
        );
        Ok(applied)
    }

    /// The cursor may already have consumed a rejected row, or Cloud may no
    /// longer return it. Keep every unresolved identity and next action in
    /// the pull result even after the one full reconciliation attempt.
    fn report_task_revision_conflicts(
        &self,
        team_id: Option<&str>,
        project_id: &str,
        result: &mut SyncResult,
    ) -> Result<(), CasError> {
        for (id, _) in self.queue.task_revision_conflicts(team_id, project_id, self.config.max_retries)? {
            self.queue.park_revision_conflicts(EntityType::Task, &id, self.config.max_retries)?;
            let diagnostic = revision_reconciliation_required(EntityType::Task.as_str(), &id);
            if !result.errors.contains(&diagnostic) { result.errors.push(diagnostic); }
        }
        Ok(())
    }

    fn apply_correction_to_local_park(
        &self,
        store: &dyn TaskStore,
        local: &Task,
        remote: &Task,
        projected: Task,
    ) -> Result<UpsertResult, CasError> {
        let mut corrected = local.clone();
        corrected.notes = projected.notes;
        corrected.updated_at = projected.updated_at.max(local.updated_at);
        if local.deliverables.work_target == projected.deliverables.work_target
            && local.deliverables.work_target_pinned == projected.deliverables.work_target_pinned
        {
            return self.apply_task_from_sync(store, &corrected, local, "merged", "parked_retarget");
        }
        corrected.deliverables.work_target = projected.deliverables.work_target;
        corrected.deliverables.work_target_pinned = projected.deliverables.work_target_pinned;
        let actor = target_correction_note(&corrected)
            .and_then(|(_, note)| note.split_once("): "))
            .and_then(|(actor, _)| actor.rsplit_once(" ("))
            .map(|(_, id)| id);
        if let Some(actor) = actor {
            match cas_store::correct_parked_delivery_proof_scope(
                self.queue.cas_dir(), &corrected, local.updated_at, actor,
                "Apply the peer's target correction to the same parked delivery",
            ) {
                Ok(_) => {
                    self.journal_local_overwrite(
                        EntityType::Task, &local.id, local, "merged", "parked_retarget",
                    )?;
                    return Ok(UpsertResult::Updated);
                }
                Err(error) => tracing::warn!(task_id = %local.id, %error, "Peer target correction could not be applied"),
            }
        }
        let current = store.get(&local.id)?;
        self.record_task_lifecycle_conflict(&current, remote, "parked_retarget_correction_refused")?;
        Ok(UpsertResult::Skipped("parked_retarget_correction_refused"))
    }

    fn apply_task_from_sync(
        &self,
        store: &dyn TaskStore,
        remote: &Task,
        expected: &Task,
        winner_side: &str,
        strategy: &str,
    ) -> Result<UpsertResult, CasError> {
        if store.update_from_sync(remote, expected)?.is_some() {
            self.journal_local_overwrite(
                EntityType::Task,
                &remote.id,
                expected,
                winner_side,
                strategy,
            )?;
            return Ok(UpsertResult::Updated);
        }
        // Local mutations, live execution leases and delivery transactions win
        // atomically in the store. Preserve the rejected row in the same
        // conflict journal used by the terminal guard; do not bump task time.
        let current = store.get(&remote.id)?;
        self.record_task_lifecycle_conflict(
            &current,
            remote,
            "local_mutation_or_delivery_or_live_execution",
        )?;
        Ok(UpsertResult::Skipped(
            "local_mutation_or_delivery_or_live_execution",
        ))
    }

    fn record_task_lifecycle_conflict(
        &self,
        local: &Task,
        remote: &Task,
        reason: &str,
    ) -> Result<(), CasError> {
        let discarded = serde_json::to_string(&serde_json::json!({
            "local": local,
            "rejected_remote": remote,
            "reason": reason,
        }))?;
        self.queue.record_conflict(
            EntityType::Task.as_str(),
            &local.id,
            &discarded,
            "local",
            "task_lifecycle_guard",
            None,
            None,
        )
    }

    fn record_delivery_regression_conflict(
        &self,
        local: &Task,
        remote: &Task,
    ) -> Result<(), CasError> {
        if local.is_terminal() {
            self.record_terminal_regression_conflict(local, remote)
        } else {
            self.record_task_lifecycle_conflict(local, remote, "delivery_lifecycle_event")
        }
    }

    /// A consumed peer close remains attention-worthy after its pull cursor
    /// advances. Both pull scopes report the durable guard until this local
    /// delivery's lifecycle changes, without fetching or journaling it again.
    /// Policy conflicts are excluded: LocalWins honors operator choice, a
    /// non-superseding row has no newer authority, and owner-wins rejects a
    /// non-owner replica. Those remain ordinary conflict counts/journal rows,
    /// rather than repeated lifecycle-guard warnings (cas-963f).
    fn report_guarded_peer_closes(
        &self,
        task_store: &dyn TaskStore,
        result: &mut SyncResult,
    ) -> Result<(), CasError> {
        for (id, row) in self.queue.latest_task_lifecycle_conflicts()? {
            let guard: TaskLifecycleConflict = match serde_json::from_str(&row) {
                Ok(guard) => guard,
                Err(error) => {
                    result
                        .errors
                        .push(format!("Task {id}: lifecycle guard journal error: {error}"));
                    continue;
                }
            };
            if guard.local.status != TaskStatus::AwaitingMerge
                || !guard.rejected_remote.is_terminal()
            {
                continue;
            }
            let current = match task_store.get(&id) {
                Ok(task) => task,
                Err(cas_store::StoreError::TaskNotFound(_)) => continue,
                Err(error) => return Err(error.into()),
            };
            if current.lifecycle_matches(&guard.local) {
                result.errors.push(format!(
                    "Task {}: remote {} skipped; local awaiting_merge\n      Guard: {}\n      Inspect: cas cloud conflicts --json",
                    id, guard.rejected_remote.status, guard.reason,
                ));
            }
        }
        Ok(())
    }

    fn record_terminal_regression_conflict(
        &self,
        local: &Task,
        remote: &Task,
    ) -> Result<(), CasError> {
        let discarded_row_json = serde_json::to_string(&serde_json::json!({
            "local": local,
            "rejected_remote": remote,
            "reason": "terminal_status_guard",
        }))
        .map_err(|error| {
            CasError::Other(format!(
                "Could not serialize terminal sync conflict: {error}"
            ))
        })?;
        self.queue.record_conflict(
            EntityType::Task.as_str(),
            &local.id,
            &discarded_row_json,
            "local",
            "terminal_status_guard",
            None,
            None,
        )?;
        tracing::warn!(
            task_id = %local.id,
            local_status = %local.status,
            remote_status = %remote.status,
            "cloud pull rejected an unproven terminal task regression"
        );
        Ok(())
    }

    fn journal_local_overwrite<T: serde::Serialize>(
        &self,
        entity_type: EntityType,
        entity_id: &str,
        local: &T,
        winner_side: &str,
        strategy: &str,
    ) -> Result<(), CasError> {
        self.journal_local_overwrite_with_revisions(
            entity_type,
            entity_id,
            local,
            winner_side,
            strategy,
            None,
        )
    }

    /// Journal a discarded local row together with the revisions that settled
    /// the conflict.
    ///
    /// The revisions are read back from the conflict log this pull just wrote,
    /// so the journal row and the logged decision cannot disagree. A conflict
    /// resolved on the timestamp path records `NULL` revisions, which is how an
    /// operator tells the two regimes apart when auditing.
    fn journal_local_overwrite_with_revisions<T: serde::Serialize>(
        &self,
        entity_type: EntityType,
        entity_id: &str,
        local: &T,
        winner_side: &str,
        strategy: &str,
        revisions: Option<(Option<i64>, Option<i64>)>,
    ) -> Result<(), CasError> {
        if self
            .queue
            .has_pending_entity_change(entity_type, entity_id)?
        {
            let json = serde_json::to_string(local).map_err(|error| {
                CasError::Other(format!("Could not serialize sync conflict: {error}"))
            })?;
            let (local_revision, remote_revision) =
                revisions.unwrap_or_else(|| self.logged_revisions(entity_type.as_str(), entity_id));
            self.queue.record_conflict(
                entity_type.as_str(),
                entity_id,
                &json,
                winner_side,
                strategy,
                local_revision,
                remote_revision,
            )?;
        }
        Ok(())
    }

    /// The revisions recorded by the most recent decision for this row.
    fn logged_revisions(&self, entity_type: &str, entity_id: &str) -> (Option<i64>, Option<i64>) {
        self.conflict_log
            .lock()
            .ok()
            .and_then(|conflicts| {
                conflicts
                    .iter()
                    .rev()
                    .find(|conflict| {
                        conflict.entity_type == entity_type && conflict.entity_id == entity_id
                    })
                    .map(|conflict| (conflict.local_revision, conflict.remote_revision))
            })
            .unwrap_or((None, None))
    }

    /// Fetch a project-scoped pull envelope without applying it to local
    /// stores or advancing a pull watermark.
    ///
    /// This is the read-only counterpart used by commands that need to inspect
    /// remote ownership before making a separate mutation, such as
    /// `cas cloud unlink --purge-remote`. The request still goes through the
    /// same scoped URL builder as [`Self::pull`], so adding a query filter
    /// cannot accidentally create an unscoped production pull path.
    pub(crate) fn pull_raw(
        &self,
        project_id: &str,
        entity_types: &[&str],
        team_id: Option<&str>,
    ) -> Result<serde_json::Value, CasError> {
        let mut params = Vec::new();
        if !entity_types.is_empty() {
            params.push(format!("types={}", entity_types.join(",")));
        }
        if let Some(team_id) = team_id {
            params.push(format!("team_id={}", urlencoding::encode(team_id)));
        }
        let (body, _) = self.fetch_pull_json(Some(project_id), &params)?;
        Ok(body)
    }

    fn fetch_pull_json(
        &self,
        project_id: Option<&str>,
        params: &[String],
    ) -> Result<(serde_json::Value, String), CasError> {
        crate::store::detect::guard_implicit_worktree_write(
            self.queue.cas_dir(),
            "start cloud sync",
        )?;
        let (pull_url, project_id) = match project_id {
            Some(project_id) => {
                build_scoped_pull_url_with(&self.cloud_config.endpoint, params, || {
                    Some(project_id.to_owned())
                })?
            }
            None => {
                let project_id = self.personal_push_project_id()?;
                build_scoped_pull_url_with(&self.cloud_config.endpoint, params, || {
                    Some(project_id)
                })?
            }
        };
        let token = self
            .cloud_config
            .token
            .as_ref()
            .ok_or_else(|| CasError::Other("Not logged in".to_string()))?;
        let response = ureq::get(&pull_url)
            .timeout(self.config.timeout)
            .set("Authorization", &format!("Bearer {token}"))
            .call();
        let body = match response {
            Ok(resp) => resp
                .into_json()
                .map_err(|e| CasError::Other(format!("Failed to parse response: {e}")))?,
            Err(ureq::Error::Status(code, resp)) => {
                let body = resp.into_string().unwrap_or_default();
                return Err(CasError::Other(format!(
                    "Pull failed with status {code}: {body}"
                )));
            }
            Err(ureq::Error::Transport(e)) => {
                return Err(CasError::Other(format!("Network error: {e}")));
            }
        };
        Ok((body, project_id))
    }

    /// Mirror the cloud's per-project `aliases` record into
    /// `.cas/config.toml` and drop the cached alias class so the ingest guard
    /// picks it up on this same pull (GH #669).
    ///
    /// Deliberately infallible: identity refresh is an optimization of
    /// *attribution*, never a precondition for syncing rows.
    fn refresh_project_alias_record(&self) {
        let Some(cas_root) = self.push_cas_root.as_deref() else {
            return;
        };
        let Some(token) = self.cloud_config.token.as_deref() else {
            return;
        };
        let Ok(project_id) = self.personal_push_project_id() else {
            return;
        };
        // cas-092e: resolve the record in the scope this checkout syncs in.
        let team_id = self.cloud_config.active_team_id();
        match crate::cloud::refresh_project_alias_record(
            &cas_root,
            &self.cloud_config.endpoint,
            token,
            &project_id,
            team_id.as_deref(),
            self.config.timeout,
        ) {
            Ok(aliases) if !aliases.is_empty() => {
                crate::cloud::invalidate_cached_project_alias_class();
                tracing::debug!(
                    "[Cassy sync] project `{project_id}` has {} registered alias(es): {}",
                    aliases.len(),
                    aliases.join(", ")
                );
            }
            Ok(_) => crate::cloud::invalidate_cached_project_alias_class(),
            Err(e) => tracing::warn!(
                "[Cassy sync] could not refresh the project alias record for \
                 `{project_id}` ({e}); keeping the cached record"
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn pull(
        &self,
        store: &dyn Store,
        task_store: &dyn TaskStore,
        rule_store: &dyn RuleStore,
        skill_store: &dyn SkillStore,
        spec_store: &dyn SpecStore,
        event_store: &dyn EventStore,
        prompt_store: &dyn PromptStore,
        file_change_store: &dyn FileChangeStore,
        commit_link_store: &dyn CommitLinkStore,
    ) -> Result<SyncResult, CasError> {
        self.cloud_config
            .validate_team_only()
            .map_err(CasError::Other)?;
        if self.cloud_config.team_only {
            let team_id = self
                .cloud_config
                .active_team_id()
                .ok_or_else(|| CasError::Other("cloud.team_only has no active team".to_string()))?;
            let project_id = self.personal_push_project_id()?;
            return self.pull_team(
                &team_id,
                &project_id,
                store,
                task_store,
                rule_store,
                skill_store,
            );
        }
        self.clear_conflict_log();
        self.clear_incoming_revisions();
        let mut result = SyncResult::default();
        let start = Instant::now();

        if !self.is_available() {
            return Ok(result);
        }

        // GH #669: refresh the per-project `aliases` record before the ingest
        // guard runs, so rows the server folded into this project's canonical
        // bucket are attributed here instead of skipped as foreign. Failure is
        // logged and the previously cached record is kept — an unreachable
        // identity endpoint must not fail a pull.
        self.refresh_project_alias_record();

        // Get last pull timestamp
        let mut since = self.queue.get_metadata("last_pull_at")?;
        let had_prior_watermark = since.is_some();
        if self.queue.task_revision_conflicts(None, &self.personal_push_project_id()?, self.config.max_retries)?
            .iter().any(|(_, replay)| *replay)
        {
            since = None;
        }

        let mut params = Vec::new();
        if let Some(since) = &since {
            params.push(format!("since={since}"));
        }
        let (raw_body, project_id) = self.fetch_pull_json(None, &params)?;
        let body: PullResponse = serde_json::from_value(raw_body)
            .map_err(|e| CasError::Other(format!("Failed to parse response: {e}")))?;
        // cas-abad: a team-owned project's personal envelope is empty by
        // design. Applying it is a no-op, and healing local edges against it
        // staged every edge and endpoint task for a personal push the cloud
        // refuses. Team scope (`pull_team`) owns this project's rows.
        if body.team_owned_project.is_some() {
            tracing::debug!(project = %project_id, "personal pull skipped: project is team-owned");
            result.duration_ms = start.elapsed().as_millis() as u64;
            return Ok(result);
        }

        // Use the already-resolved project ID for client-side entity validation
        let current_project_id = &project_id;

        // Process entries
        for raw_entry in body.entries.unwrap_or_default() {
            if !entity_matches_project(&raw_entry, &current_project_id, "entry") {
                continue;
            }
            let remote_updated_at = pulled_entry_updated_at(&raw_entry);
            let row_origin = row_origin_project(&raw_entry).map(str::to_owned);
            let entry_revision = crate::cloud::wire_revision(&raw_entry);
            let entry_revision_id = raw_entry
                .get("id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            if let Some(id) = &entry_revision_id {
                self.note_incoming_revision(EntityType::Entry, id, &raw_entry);
            }
            let remote_entry: Entry = match deserialize_pulled_entity(raw_entry, "entry") {
                Ok(e) => e,
                Err(e) => {
                    result.errors.push(e);
                    continue;
                }
            };
            let remote_updated_at = remote_updated_at
                .unwrap_or_else(|| remote_entry.last_accessed.unwrap_or(remote_entry.created));
            let remote_entry = self.prepare_pulled_entry(
                store,
                remote_entry,
                remote_updated_at,
                current_project_id,
                None,
                row_origin.as_deref(),
            )?;
            let remote_entry_id = remote_entry.id.clone();
            let entry_outcome = self.upsert_entry_lww(
                store,
                remote_entry,
                remote_updated_at,
                &mut result.memory_fold_conflicts,
            );
            if entry_revision_id.as_deref() == Some(remote_entry_id.as_str()) {
                self.settle_pulled_revision(
                    EntityType::Entry, &remote_entry_id, entry_revision, &entry_outcome,
                    row_origin.as_deref().is_some_and(|origin| project_ids_match(origin, current_project_id))
                        && !result.memory_fold_conflicts.contains(&remote_entry_id),
                    |_| Ok(serde_json::to_string(&store.get(&remote_entry_id)
                        .or_else(|_| store.get_archived(&remote_entry_id))?)?),
                    &mut result,
                );
            }
            match entry_outcome {
                Ok(outcome @ (UpsertResult::Created | UpsertResult::Updated)) => {
                    result.pulled_entries += 1;
                    self.note_pulled_authorship(
                        EntityType::Entry,
                        &remote_entry_id,
                        row_origin.as_deref(),
                        matches!(outcome, UpsertResult::Created),
                        current_project_id,
                        &mut result,
                    );
                }
                Ok(UpsertResult::Skipped(_)) => {
                    result.record_local_conflict();
                }
                Err(e) => {
                    result.errors.push(format!("Entry error: {e}"));
                }
            }
        }

        // Preserve the inventory before consuming/merging task rows.
        let endpoint_tasks = body.tasks.clone();
        // Process tasks
        let task_sync_id = uuid::Uuid::new_v4().to_string();
        let quarantined_task_ids = self.pull_quarantined_task_ids(
            body.tasks.as_deref().unwrap_or_default(),
            current_project_id,
        )?;
        for mut raw_task in body.tasks.unwrap_or_default() {
            if quarantined_task_ids.contains(pull_wire_id(&raw_task)) {
                continue;
            }
            if !entity_matches_project(&raw_task, &current_project_id, "task") {
                let (strategy, reason) = pull_scope_rejection(&raw_task, current_project_id);
                self.park_pulled_task_row(
                    task_store,
                    &raw_task,
                    strategy,
                    &reason,
                    current_project_id,
                )?;
                continue;
            }
            // cas-fc52: a teammate's web-initiated close arrives as a soft
            // tombstone (closed_via == "web"). The CLI owns the real local
            // close — apply it authoritatively rather than via the
            // timestamp-gated upsert.
            let web_close = is_web_close_tombstone(&raw_task);
            let task_revision = crate::cloud::wire_revision(&raw_task);
            if let Some(id) = raw_task.get("id").and_then(serde_json::Value::as_str) {
                self.note_incoming_revision(EntityType::Task, id, &raw_task);
            }
            if let Some(cas_root) = self.push_cas_root.as_deref() {
                record_pulled_accepted_proposal(cas_root, &raw_task, &current_project_id);
            }
            let rendered_from_provenance = render_task_proposal_provenance(&mut raw_task);
            let raw_task_for_parking = raw_task.clone();
            let mut remote_task: Task = match deserialize_pulled_entity(raw_task, "task") {
                Ok(t) => t,
                Err(e) => {
                    self.park_pulled_task_row(
                        task_store,
                        &raw_task_for_parking,
                        "pull_deserialize",
                        &e,
                        current_project_id,
                    )?;
                    result.errors.push(e);
                    continue;
                }
            };
            let trusted_provenance =
                take_rendered_provenance(&mut remote_task.notes, rendered_from_provenance);
            let trusted_proofs = crate::artifacts::proof::take_published_proof_notes(
                &mut remote_task.notes,
                &remote_task.id,
            );
            let qa_receipts = crate::qa_pass::sync::take(&mut remote_task.notes, &remote_task.id);
            // cas-7a63: a row without its own origin cannot be attributed.
            // Its project scope field echoes the request, so stamping it (as
            // this code once did) gave a foreign legacy row the puller's
            // identity and let it replace a local task by id alone.
            if remote_task.origin_project.is_none() {
                self.park_unattributed_task_row(
                    task_store,
                    &raw_task_for_parking,
                    &remote_task.id,
                    current_project_id,
                )?;
                continue;
            }
            let incoming_is_owner = remote_task
                .origin_project
                .as_deref()
                .is_some_and(|origin| project_ids_match(origin, &current_project_id));
            let previous_status = task_store.get(&remote_task.id).ok().map(|task| task.status);
            let mut task_outcome = if web_close {
                reconcile_web_close(
                    task_store,
                    remote_task.clone(),
                    &task_sync_id,
                    "personal_pull",
                )
            } else {
                self.upsert_task_with_owner_preference(
                    task_store,
                    remote_task.clone(),
                    incoming_is_owner,
                    None,
                    &task_sync_id,
                    "personal_pull",
                )
            };
            let mut task_proofs_restored = true;
            without_apply_clock(task_store, &remote_task.id, || {
                if task_outcome.is_ok() {
                    if let Err(error) = restore_task_proofs(
                        self.push_cas_root.as_deref(),
                        task_store,
                        &remote_task,
                        incoming_is_owner,
                        &trusted_proofs,
                        &qa_receipts,
                    ) {
                        task_proofs_restored = false;
                        // A rejected proof stays rejected without discarding other
                        // task rows in this authenticated incremental batch.
                        result
                            .errors
                            .push(format!("task {} proof restore: {error}", remote_task.id));
                    }
                }
                if matches!(task_outcome, Ok(UpsertResult::Created | UpsertResult::Updated))
                    && let Some(block) = trusted_provenance.as_deref()
                {
                    task_store.append_trusted_note(&remote_task.id, block)?;
                }
                Ok(())
            })?;
            if task_outcome.is_ok() && task_proofs_restored
                && let Some(applied) = self.settle_task_revision(task_store, &remote_task, task_revision,
                    &task_outcome, incoming_is_owner, &task_sync_id, "personal_pull", &mut result)?
            {
                task_outcome = Ok(applied);
            }
            match task_outcome {
                Ok(UpsertResult::Created) | Ok(UpsertResult::Updated) => {
                    result.pulled_tasks += 1;
                    let applied_status = task_store.get(&remote_task.id)
                        .map_or(remote_task.status, |task| task.status);
                    if let Some(from) = previous_status.filter(|from| *from != applied_status) {
                        result.task_status_transitions.push(TaskStatusTransition {
                            task_id: remote_task.id,
                            project_id: current_project_id.to_string(),
                            source: "personal_pull".to_string(),
                            from,
                            to: applied_status,
                        });
                    }
                }
                Ok(UpsertResult::Skipped(_)) => {
                    result.record_local_conflict();
                }
                Err(e) => {
                    result.errors.push(format!("Task error: {e}"));
                }
            }
        }

        // Dependencies are applied after tasks so a fresh pull can materialize
        // an edge whose endpoints arrived in the same envelope. A response
        // without this optional field predates dependency healing, so it is
        // left untouched until the endpoint supports the collection.
        if let Some(raw_dependencies) = body.task_dependencies {
            let report = self.apply_and_heal_task_dependencies(
                raw_dependencies,
                endpoint_tasks,
                task_store,
                current_project_id,
                None,
                since.is_some(),
                &mut result,
            )?;
            Self::record_dependency_heal(&mut result, report);
        }

        // A quarantined task must remain unsendable after a team pull too;
        // personal pulls enforce this invariant at their tail.
        self.reassert_quarantine();

        self.report_task_revision_conflicts(None, current_project_id, &mut result)?;

        // Process rules
        for raw_rule in body.rules.unwrap_or_default() {
            if !entity_matches_project(&raw_rule, &current_project_id, "rule") {
                continue;
            }
            let rule_revision = crate::cloud::wire_revision(&raw_rule);
            let row_origin = row_origin_project(&raw_rule).map(str::to_owned);
            if let Some(id) = raw_rule.get("id").and_then(serde_json::Value::as_str) {
                self.note_incoming_revision(EntityType::Rule, id, &raw_rule);
            }
            let remote_rule: Rule = match deserialize_pulled_entity(raw_rule, "rule") {
                Ok(r) => r,
                Err(e) => {
                    result.errors.push(e);
                    continue;
                }
            };
            let remote_rule_id = remote_rule.id.clone();
            match self.upsert_rule(rule_store, remote_rule) {
                Ok(outcome @ (UpsertResult::Created | UpsertResult::Updated)) => {
                    result.pulled_rules += 1;
                    self.note_pulled_authorship(
                        EntityType::Rule,
                        &remote_rule_id,
                        row_origin.as_deref(),
                        matches!(outcome, UpsertResult::Created),
                        current_project_id,
                        &mut result,
                    );
                    if let Some(revision) = rule_revision {
                        let _ =
                            self.queue
                                .record_revision(EntityType::Rule, &remote_rule_id, revision);
                    }
                }
                Ok(UpsertResult::Skipped(_)) => {
                    result.record_local_conflict();
                }
                Err(e) => {
                    result.errors.push(format!("Rule error: {e}"));
                }
            }
        }

        // Process skills
        for raw_skill in body.skills.unwrap_or_default() {
            if !entity_matches_project(&raw_skill, &current_project_id, "skill") {
                continue;
            }
            let skill_revision = crate::cloud::wire_revision(&raw_skill);
            let row_origin = row_origin_project(&raw_skill).map(str::to_owned);
            if let Some(id) = raw_skill.get("id").and_then(serde_json::Value::as_str) {
                self.note_incoming_revision(EntityType::Skill, id, &raw_skill);
            }
            let remote_skill: Skill = match deserialize_pulled_entity(raw_skill, "skill") {
                Ok(s) => s,
                Err(e) => {
                    result.errors.push(e);
                    continue;
                }
            };
            let remote_skill_id = remote_skill.id.clone();
            match self.upsert_skill(skill_store, remote_skill) {
                Ok(outcome @ (UpsertResult::Created | UpsertResult::Updated)) => {
                    result.pulled_skills += 1;
                    self.note_pulled_authorship(
                        EntityType::Skill,
                        &remote_skill_id,
                        row_origin.as_deref(),
                        matches!(outcome, UpsertResult::Created),
                        current_project_id,
                        &mut result,
                    );
                    if let Some(revision) = skill_revision {
                        let _ = self.queue.record_revision(
                            EntityType::Skill,
                            &remote_skill_id,
                            revision,
                        );
                    }
                }
                Ok(UpsertResult::Skipped(_)) => {
                    result.record_local_conflict();
                }
                Err(e) => {
                    result.errors.push(format!("Skill error: {e}"));
                }
            }
        }

        // cas-bba4: process the 5 entity kinds the inline `cas cloud pull`
        // path used to import unscoped (cas-ed15 dropped them when collapsing
        // through CloudSyncer::pull). Each block mirrors the entries/tasks
        // shape: filter via `entity_matches_project` so foreign rows are
        // skipped, then delegate to a per-kind upsert helper. `specs` arrives
        // empty until cloud ships the matching pull-endpoint extension
        // (docs/requests/FEATURE-cloud-sync-pull-return-specs.md).

        // Process specs
        for raw_spec in body.specs.unwrap_or_default() {
            if !entity_matches_project(&raw_spec, &current_project_id, "spec") {
                continue;
            }
            let remote_spec: Spec = match deserialize_pulled_entity(raw_spec, "spec") {
                Ok(s) => s,
                Err(e) => {
                    result.errors.push(e);
                    continue;
                }
            };
            match self.upsert_spec(spec_store, remote_spec) {
                Ok(UpsertResult::Created) | Ok(UpsertResult::Updated) => {
                    result.pulled_specs += 1;
                }
                Ok(UpsertResult::Skipped(_)) => {
                    result.record_local_conflict();
                }
                Err(e) => {
                    result.errors.push(format!("Spec error: {e}"));
                }
            }
        }

        // Process events. EventStore is append-only (`record()` is straight
        // INSERT, no dedup); matches the pre-cas-ed15 inline path behavior.
        // The `since=` watermark on the request limits volume on incremental
        // pulls. `--full` re-imports duplicates — same as the prior path,
        // not a regression.
        for raw_event in body.events.unwrap_or_default() {
            if !entity_matches_project(&raw_event, &current_project_id, "event") {
                continue;
            }
            let remote_event: Event = match deserialize_pulled_entity(raw_event, "event") {
                Ok(e) => e,
                Err(e) => {
                    result.errors.push(e);
                    continue;
                }
            };
            match event_store.record(&remote_event) {
                Ok(_) => result.pulled_events += 1,
                Err(e) => result.errors.push(format!("Event error: {e}")),
            }
        }

        // Process prompts. PromptStore exposes `add()` keyed by id; we
        // dedup-skip on existing rows (the previous inline path used
        // `let _ = prompt_store.add(&prompt)` and silently double-counted
        // on duplicate-key error — we instead surface real errors).
        for raw_prompt in body.prompts.unwrap_or_default() {
            if !entity_matches_project(&raw_prompt, &current_project_id, "prompt") {
                continue;
            }
            let remote_prompt: Prompt = match deserialize_pulled_entity(raw_prompt, "prompt") {
                Ok(p) => p,
                Err(e) => {
                    result.errors.push(e);
                    continue;
                }
            };
            match prompt_store.get(&remote_prompt.id) {
                Ok(Some(_)) => {
                    result.record_local_conflict();
                }
                Ok(None) => match prompt_store.add(&remote_prompt) {
                    Ok(_) => result.pulled_prompts += 1,
                    Err(e) => result.errors.push(format!("Prompt error: {e}")),
                },
                Err(e) => result.errors.push(format!("Prompt lookup error: {e}")),
            }
        }

        // Process file changes (append-only, same shape as prompts).
        for raw_fc in body.file_changes.unwrap_or_default() {
            if !entity_matches_project(&raw_fc, &current_project_id, "file_change") {
                continue;
            }
            let remote_fc: FileChange = match deserialize_pulled_entity(raw_fc, "file_change") {
                Ok(f) => f,
                Err(e) => {
                    result.errors.push(e);
                    continue;
                }
            };
            match file_change_store.get(&remote_fc.id) {
                Ok(Some(_)) => {
                    result.record_local_conflict();
                }
                Ok(None) => match file_change_store.add(&remote_fc) {
                    Ok(_) => result.pulled_file_changes += 1,
                    Err(e) => result.errors.push(format!("FileChange error: {e}")),
                },
                Err(e) => result.errors.push(format!("FileChange lookup error: {e}")),
            }
        }

        // Process commit links (keyed by `commit_hash`).
        for raw_cl in body.commit_links.unwrap_or_default() {
            if !entity_matches_project(&raw_cl, &current_project_id, "commit_link") {
                continue;
            }
            let remote_cl: CommitLink = match deserialize_pulled_entity(raw_cl, "commit_link") {
                Ok(c) => c,
                Err(e) => {
                    result.errors.push(e);
                    continue;
                }
            };
            match commit_link_store.get(&remote_cl.commit_hash) {
                Ok(Some(_)) => {
                    result.record_local_conflict();
                }
                Ok(None) => match commit_link_store.add(&remote_cl) {
                    Ok(_) => result.pulled_commit_links += 1,
                    Err(e) => result.errors.push(format!("CommitLink error: {e}")),
                },
                Err(e) => result.errors.push(format!("CommitLink lookup error: {e}")),
            }
        }

        for conflict in self.take_conflict_log() {
            result.record_conflict_detail(conflict);
        }

        // An empty first pull can mean this new machine resolved the wrong
        // canonical project id. Stamping that response's watermark would make
        // a later corrected-id pull incremental and permanently skip the
        // historical backfill (GH #192). Once a project has established a
        // watermark, retain the existing behavior: healthy empty incremental
        // pulls advance to the server clock.
        // A locally-retained conflict (including a terminal-row rejection) is
        // still a successfully consumed, project-scoped server row. Advance
        // past it so an unattributed reopen is journaled once rather than
        // fetched and rejected forever. Foreign/malformed rows never reach
        // `conflicts_resolved`, so the GH #192 empty/wrong-bucket safeguard
        // remains intact.
        if (had_prior_watermark
            || result.total_pulled() > 0
            || result.conflicts_resolved > 0
            || result.healed_task_dependencies_to_cloud > 0)
            && let Some(pulled_at) = body.pulled_at
        {
            let _ = self.queue.set_metadata("last_pull_at", &pulled_at);
        }

        self.reassert_quarantine();

        if let Err(error) = self.report_guarded_peer_closes(task_store, &mut result) {
            result
                .errors
                .push(format!("Could not report guarded peer closes: {error}"));
        }
        result.duration_ms = start.elapsed().as_millis() as u64;
        Ok(result)
    }

    /// Task ids the quarantine ledger still hides from this pull.
    ///
    /// The ledger is keyed by bare id and short ids collide across projects,
    /// so an entry covers the row that existed when it was written. A wire row
    /// this project owns and that was created after the entry is another row
    /// (cas-581f). The ledger's own staleness rule needs a local task to
    /// compare, and honoring the entry here kept that task from ever
    /// arriving: prowl's `cas-d9c2` and `cas-727d` were dropped on soundwave
    /// by ids quarantined a week before they were created.
    fn pull_quarantined_task_ids(
        &self,
        wire_rows: &[serde_json::Value],
        current_project_id: &str,
    ) -> Result<BTreeSet<String>, CasError> {
        let mut hidden = self.queue.quarantined_ids(EntityType::Task.as_str())?;
        if hidden.is_empty() {
            return Ok(hidden);
        }
        let at = |raw: &str| DateTime::parse_from_rfc3339(raw).ok();
        let quarantined_at: BTreeMap<String, String> = self
            .queue
            .quarantined_rows(EntityType::Task.as_str())?
            .into_iter()
            .map(|row| (row.entity_id, row.quarantined_at))
            .collect();
        for raw in wire_rows {
            let id = pull_wire_id(raw);
            let created = raw
                .get("created_at")
                .and_then(serde_json::Value::as_str)
                .and_then(at);
            let reissued = created
                .zip(quarantined_at.get(id).map(String::as_str).and_then(at))
                .is_some_and(|(created, quarantined)| created > quarantined)
                && task_wire_origin_project(raw).is_some_and(|origin| {
                    origin != "unknown" && project_ids_match(origin, current_project_id)
                });
            if reissued {
                hidden.remove(id);
            }
        }
        Ok(hidden)
    }

    /// Re-assert the local quarantine after a pull has written rows
    /// (cas-4342 / GH #701).
    ///
    /// Hiding is computed from the ledger at read time, so a re-pulled row
    /// cannot resurface on the board no matter how often its content is
    /// rewritten — that part needs no work and is why the quarantine count
    /// stays flat across pulls. What *can* drift is the push side: any code
    /// path that enqueues on write would hand a quarantined row to the next
    /// push, and a quarantine decision must never leave this machine. So the
    /// invariant is enforced here rather than assumed, and what it removed is
    /// logged instead of being silently swallowed.
    ///
    /// Deliberately infallible: a pull that succeeded must not be reported as
    /// failed because a local suppression ledger could not be read.
    fn reassert_quarantine(&self) {
        let ids = match self.queue.quarantined_ids(crate::cloud::QUARANTINE_TASK) {
            Ok(ids) if !ids.is_empty() => ids,
            Ok(_) => return,
            Err(error) => {
                tracing::warn!(
                    "[Cassy sync] could not read the local quarantine ledger after pull ({error}); \
                     quarantined rows stay hidden but their push suppression was not re-checked"
                );
                return;
            }
        };

        let mut dropped = 0usize;
        for id in &ids {
            match self
                .queue
                .drop_queued_pushes_for(crate::cloud::QUARANTINE_TASK, id)
            {
                Ok(count) => dropped += count,
                Err(error) => tracing::warn!(
                    "[Cassy sync] could not clear queued pushes for quarantined row {id}: {error}"
                ),
            }
        }
        if dropped > 0 {
            tracing::info!(
                "[Cassy sync] dropped {dropped} queued push(es) for {} quarantined row(s) after pull",
                ids.len()
            );
        }
    }

    fn upsert_task(
        &self,
        store: &dyn TaskStore,
        task: Task,
        sync_id: &str,
        source: &str,
    ) -> Result<UpsertResult, CasError> {
        match store.get(&task.id) {
            Ok(local) => {
                if rejects_delivery_regression(&local, &task) {
                    self.record_delivery_regression_conflict(&local, &task)?;
                    return Ok(UpsertResult::Skipped("delivery_lifecycle_event"));
                }
                if !local.lifecycle_matches(&task) && task.updated_at <= local.updated_at {
                    self.record_task_lifecycle_conflict(&local, &task, "lifecycle_timestamp")?;
                    return Ok(UpsertResult::Skipped("lifecycle_timestamp"));
                }
                if self.remote_supersedes_local(
                    EntityType::Task,
                    &task.id,
                    local.updated_at,
                    task.updated_at,
                ) {
                    let notes_differ = local.notes != task.notes;
                    let mut merged = task;
                    if notes_differ {
                        merged.notes = merge_task_notes(&local.notes, &merged.notes);
                    }
                    append_sync_status_provenance(&mut merged, &local, sync_id, source);
                    self.apply_task_from_sync(
                        store,
                        &merged,
                        &local,
                        if notes_differ { "merged" } else { "remote" },
                        if notes_differ {
                            "notes_union"
                        } else {
                            "timestamp_lww"
                        },
                    )
                } else {
                    Ok(UpsertResult::Skipped("local_conflict"))
                }
            }
            Err(cas_store::StoreError::TaskNotFound(_)) => {
                let mut task = task;
                append_imported_park_provenance(&mut task, sync_id, source);
                store.add(&task)?;
                Ok(UpsertResult::Created)
            }
            Err(e) => Err(e.into()),
        }
    }

    fn upsert_rule(&self, store: &dyn RuleStore, rule: Rule) -> Result<UpsertResult, CasError> {
        match store.get(&rule.id) {
            Ok(local) => {
                // Compare by last_accessed or created
                let local_time = local.last_accessed.unwrap_or(local.created);
                let remote_time = rule.last_accessed.unwrap_or(rule.created);

                if remote_time > local_time {
                    self.journal_local_overwrite(
                        EntityType::Rule,
                        &rule.id,
                        &local,
                        "remote",
                        "timestamp_lww",
                    )?;
                    store.update(&rule)?;
                    Ok(UpsertResult::Updated)
                } else {
                    Ok(UpsertResult::Skipped("local_conflict"))
                }
            }
            Err(cas_store::StoreError::RuleNotFound(_)) => {
                store.add(&rule)?;
                Ok(UpsertResult::Created)
            }
            Err(e) => Err(e.into()),
        }
    }

    fn upsert_skill(&self, store: &dyn SkillStore, skill: Skill) -> Result<UpsertResult, CasError> {
        match store.get(&skill.id) {
            Ok(local) => {
                if self.remote_supersedes_local(
                    EntityType::Skill,
                    &skill.id,
                    local.updated_at,
                    skill.updated_at,
                ) {
                    self.journal_local_overwrite(
                        EntityType::Skill,
                        &skill.id,
                        &local,
                        "remote",
                        "timestamp_lww",
                    )?;
                    store.update(&skill)?;
                    Ok(UpsertResult::Updated)
                } else {
                    Ok(UpsertResult::Skipped("local_conflict"))
                }
            }
            // SqliteSkillStore::get reports a missing row as the generic
            // `NotFound`, while some store implementations use the older
            // skill-specific variant. Both mean a team member has not pulled
            // this shared skill yet and must take the insert path.
            Err(cas_store::StoreError::SkillNotFound(_) | cas_store::StoreError::NotFound(_)) => {
                store.add(&skill)?;
                Ok(UpsertResult::Created)
            }
            Err(e) => Err(e.into()),
        }
    }

    fn upsert_spec(&self, store: &dyn SpecStore, spec: Spec) -> Result<UpsertResult, CasError> {
        // SpecStore::get returns `Result<Spec>` (not Option), with
        // `StoreError::NotFound` when absent — mirrors the task/skill shape.
        match store.get(&spec.id) {
            Ok(local) => {
                if spec.updated_at > local.updated_at {
                    store.update(&spec)?;
                    Ok(UpsertResult::Updated)
                } else {
                    Ok(UpsertResult::Skipped("local_conflict"))
                }
            }
            Err(cas_store::StoreError::NotFound(_)) => {
                store.add(&spec)?;
                Ok(UpsertResult::Created)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Upsert a team entry by id using timestamp last-writer-wins.
    ///
    /// Team pulls intentionally use LWW for entries even though the other
    /// team entity kinds retain their configured conflict strategy. An entry
    /// can legitimately exist in both personal and team scope under the same
    /// id (GH #633); RemoteWins would overwrite a newer personal copy with an
    /// older team snapshot and would rewrite equal snapshots on every pull.
    fn upsert_entry_lww(
        &self,
        store: &dyn Store,
        entry: Entry,
        remote_updated_at: DateTime<Utc>,
        fold_conflicts: &mut Vec<String>,
    ) -> Result<UpsertResult, CasError> {
        let local = match store.get(&entry.id) {
            Ok(local) => Some(local),
            Err(cas_store::StoreError::EntryNotFound(_)) => match store.get_archived(&entry.id) {
                Ok(local) => Some(local),
                Err(cas_store::StoreError::EntryNotFound(_)) => None,
                Err(error) => return Err(error.into()),
            },
            Err(error) => return Err(error.into()),
        };

        let Some(local) = local else {
            return match store.add(&entry) {
                Ok(()) => Ok(UpsertResult::Created),
                // A concurrent local write can win the get→add race. Resolve
                // that row through the same LWW path instead of surfacing a
                // duplicate-key warning for an otherwise healthy pull.
                Err(cas_store::StoreError::EntryExists(_)) => {
                    let local = match store.get(&entry.id) {
                        Ok(local) => local,
                        Err(cas_store::StoreError::EntryNotFound(_)) => {
                            match store.get_archived(&entry.id) {
                                Ok(local) => local,
                                Err(error) => return Err(error.into()),
                            }
                        }
                        Err(error) => return Err(error.into()),
                    };
                    self.merge_entry_lww(store, local, entry, remote_updated_at, fold_conflicts)
                }
                Err(error) => Err(error.into()),
            };
        };

        self.merge_entry_lww(store, local, entry, remote_updated_at, fold_conflicts)
    }

    fn merge_entry_lww(
        &self,
        store: &dyn Store,
        local: Entry,
        remote: Entry,
        remote_updated_at: DateTime<Utc>,
        fold_conflicts: &mut Vec<String>,
    ) -> Result<UpsertResult, CasError> {
        if self.preserve_fold_conflict(&local, &remote, remote_updated_at, fold_conflicts)? {
            return Ok(UpsertResult::Skipped("local_conflict"));
        }
        // Re-check after the get→add race too: a recovery key must never
        // overwrite a concurrent insert belonging to another creation.
        super::entry_identity::verify_recovery_birth(&local, &remote)?;
        let local_time = store.recent_timestamp(&local)?;
        let action = self.resolve_conflict(
            "entry",
            &remote.id,
            local_time,
            remote_updated_at,
            ConflictResolution::KeepRecent,
        );

        match action {
            ConflictAction::UseRemote => {
                self.journal_local_overwrite(
                    EntityType::Entry,
                    &remote.id,
                    &local,
                    "remote",
                    ConflictResolution::KeepRecent.as_str(),
                )?;
                store.update(&remote)?;
                Ok(UpsertResult::Updated)
            }
            ConflictAction::UseLocal | ConflictAction::Skip => {
                Ok(UpsertResult::Skipped("local_conflict"))
            }
        }
    }

    /// Upsert task with configurable conflict resolution for team sync
    fn upsert_task_with_strategy(
        &self,
        store: &dyn TaskStore,
        task: Task,
        strategy: ConflictResolution,
        sync_id: &str,
        source: &str,
    ) -> Result<UpsertResult, CasError> {
        match store.get(&task.id) {
            Ok(local) => {
                if rejects_delivery_regression(&local, &task) {
                    self.record_delivery_regression_conflict(&local, &task)?;
                    return Ok(UpsertResult::Skipped("delivery_lifecycle_event"));
                }
                if !local.lifecycle_matches(&task) && task.updated_at <= local.updated_at {
                    self.record_task_lifecycle_conflict(&local, &task, "lifecycle_timestamp")?;
                    return Ok(UpsertResult::Skipped("lifecycle_timestamp"));
                }
                let action = self.resolve_conflict(
                    "task",
                    &task.id,
                    local.updated_at,
                    task.updated_at,
                    strategy,
                );

                match action {
                    ConflictAction::UseRemote => {
                        let notes_differ = local.notes != task.notes;
                        let mut merged = task;
                        if notes_differ {
                            merged.notes = merge_task_notes(&local.notes, &merged.notes);
                        }
                        append_sync_status_provenance(&mut merged, &local, sync_id, source);
                        self.apply_task_from_sync(
                            store,
                            &merged,
                            &local,
                            if notes_differ { "merged" } else { "remote" },
                            if notes_differ {
                                "notes_union"
                            } else {
                                strategy.as_str()
                            },
                        )
                    }
                    ConflictAction::UseLocal | ConflictAction::Skip => {
                        Ok(UpsertResult::Skipped("local_conflict"))
                    }
                }
            }
            Err(cas_store::StoreError::TaskNotFound(_)) => {
                let mut task = task;
                append_imported_park_provenance(&mut task, sync_id, source);
                store.add(&task)?;
                Ok(UpsertResult::Created)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Upsert rule with configurable conflict resolution for team sync.
    ///
    /// cas-42ee: a pulled row without `origin_project` never replaces a local
    /// rule this project authored. Rule ids are per-store `rule-NNN` sequence
    /// numbers, so they collide across projects, and the row's project scope
    /// only echoes the request: before this, a legacy Gabber rule overwrote
    /// cas-src's own `rule-002`. The row still creates a rule when the id is
    /// free (recorded as an unauthored pull, so it is never pushed back), and
    /// it may update a local rule that was itself an unauthored pull.
    fn upsert_rule_with_strategy(
        &self,
        store: &dyn RuleStore,
        rule: Rule,
        row_origin: Option<&str>,
        strategy: ConflictResolution,
    ) -> Result<UpsertResult, CasError> {
        match store.get(&rule.id) {
            Ok(local) => {
                if row_origin.is_none()
                    && !self
                        .queue
                        .is_unauthored_pull(EntityType::Rule.as_str(), &rule.id)
                        .unwrap_or(false)
                {
                    self.keep_local_rule_over_unattributed_row(&rule)?;
                    return Ok(UpsertResult::Skipped("local_conflict"));
                }
                let local_time = local.last_accessed.unwrap_or(local.created);
                let remote_time = rule.last_accessed.unwrap_or(rule.created);

                let action =
                    self.resolve_conflict("rule", &rule.id, local_time, remote_time, strategy);

                match action {
                    ConflictAction::UseRemote => {
                        self.journal_local_overwrite(
                            EntityType::Rule,
                            &rule.id,
                            &local,
                            "remote",
                            strategy.as_str(),
                        )?;
                        store.update(&rule)?;
                        Ok(UpsertResult::Updated)
                    }
                    ConflictAction::UseLocal | ConflictAction::Skip => {
                        Ok(UpsertResult::Skipped("local_conflict"))
                    }
                }
            }
            Err(cas_store::StoreError::RuleNotFound(_)) => {
                store.add(&rule)?;
                Ok(UpsertResult::Created)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Journal a team-pulled rule row that was refused because it carries no
    /// origin and would replace a rule this project authored (cas-42ee).
    fn keep_local_rule_over_unattributed_row(&self, rule: &Rule) -> Result<(), CasError> {
        record_project_warning(
            "rule",
            "<missing>",
            &format!(
                "keeping local rule '{}' — the pulled row has no origin_project, and rule ids \
                 are per-store sequence numbers that collide across projects",
                rule.id
            ),
        );
        let discarded_row_json = serde_json::to_string(&serde_json::json!({
            "rejected_remote": rule,
            "reason": "unattributed_rule_keeps_local",
        }))
        .map_err(|error| {
            CasError::Other(format!("Could not serialize rule sync conflict: {error}"))
        })?;
        self.queue.record_conflict(
            EntityType::Rule.as_str(),
            &rule.id,
            &discarded_row_json,
            "local",
            "unattributed_rule_keeps_local",
            None,
            None,
        )
    }

    /// Upsert skill with configurable conflict resolution for team sync
    fn upsert_skill_with_strategy(
        &self,
        store: &dyn SkillStore,
        skill: Skill,
        strategy: ConflictResolution,
    ) -> Result<UpsertResult, CasError> {
        match store.get(&skill.id) {
            Ok(local) => {
                let action = self.resolve_conflict(
                    "skill",
                    &skill.id,
                    local.updated_at,
                    skill.updated_at,
                    strategy,
                );

                match action {
                    ConflictAction::UseRemote => {
                        self.journal_local_overwrite(
                            EntityType::Skill,
                            &skill.id,
                            &local,
                            "remote",
                            strategy.as_str(),
                        )?;
                        store.update(&skill)?;
                        Ok(UpsertResult::Updated)
                    }
                    ConflictAction::UseLocal | ConflictAction::Skip => {
                        Ok(UpsertResult::Skipped("local_conflict"))
                    }
                }
            }
            // Keep team and personal pulls aligned: a fresh local store may
            // represent an absent skill with either missing-row variant.
            Err(cas_store::StoreError::SkillNotFound(_) | cas_store::StoreError::NotFound(_)) => {
                store.add(&skill)?;
                Ok(UpsertResult::Created)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Full sync: push then pull
    #[allow(clippy::too_many_arguments)]
    pub fn sync(
        &self,
        store: &dyn Store,
        task_store: &dyn TaskStore,
        rule_store: &dyn RuleStore,
        skill_store: &dyn SkillStore,
        spec_store: &dyn SpecStore,
        event_store: &dyn EventStore,
        prompt_store: &dyn PromptStore,
        file_change_store: &dyn FileChangeStore,
        commit_link_store: &dyn CommitLinkStore,
    ) -> Result<SyncResult, CasError> {
        self.sync_with_sessions(
            store,
            task_store,
            rule_store,
            skill_store,
            spec_store,
            event_store,
            prompt_store,
            file_change_store,
            commit_link_store,
            &[],
        )
    }

    /// Full sync with sessions: push (including sessions) then pull
    #[allow(clippy::too_many_arguments)]
    pub fn sync_with_sessions(
        &self,
        store: &dyn Store,
        task_store: &dyn TaskStore,
        rule_store: &dyn RuleStore,
        skill_store: &dyn SkillStore,
        spec_store: &dyn SpecStore,
        event_store: &dyn EventStore,
        prompt_store: &dyn PromptStore,
        file_change_store: &dyn FileChangeStore,
        commit_link_store: &dyn CommitLinkStore,
        sessions: &[Session],
    ) -> Result<SyncResult, CasError> {
        let start = Instant::now();

        // cas-9b5d: a team-linked store syncs in team scope only, as
        // `cas cloud sync` has since cas-421e. Cloud keys a team project's
        // rows by team, so it refuses a personal push from that project as
        // team_owned_project, and a personal pull never returns teammates'
        // rows. The daemon used to do both every tick. Prowl's team-linked
        // stores filled with refused rows, and their team watermark moved only
        // on a manual sync. Personal rows stay queued and untouched; they push
        // again only if the project returns to personal scope. A team-only
        // store still runs the personal push guard, which retains unproven
        // personal transport and sends nothing.
        let team_id = self.cloud_config.active_team_id();

        // Negotiate before using the legacy routes. A failed protected cycle
        // must not replay its scope against a legacy-only server.
        let (memory_pulled, memory_pushed) = match self.sync_project_memory(team_id.as_deref()) {
            Ok(super::MemorySyncOutcome::Legacy) => (0, 0),
            Ok(super::MemorySyncOutcome::Protected { pulled, mutations }) => (
                pulled,
                mutations
                    .iter()
                    .filter(|mutation| matches!(mutation, super::MemoryMutationOutcome::Accepted { .. }))
                    .count(),
            ),
            Err(error) => {
                return Ok(SyncResult {
                    errors: vec![format!("Protected memory sync failed: {error}")],
                    duration_ms: start.elapsed().as_millis() as u64,
                    ..SyncResult::default()
                });
            }
        };

        // Push personal changes first (with sessions).
        let push_result = if team_id.is_some() && !self.cloud_config.team_only {
            SyncResult::default()
        } else {
            self.push_with_sessions(sessions)?
        };

        // Team-scoped writes are queued separately from personal writes. The
        // automatic daemon enters through this method, so omitting this drain
        // leaves every team row untouched (retry_count=0, last_error=NULL)
        // until somebody happens to run the manual CLI sync path.
        //
        // Keep team failure isolated from pull, matching `cas cloud sync`:
        // push_team records per-row HTTP failures, while setup/config errors
        // are surfaced in the aggregate result without suppressing pull.
        let team_push_result = match team_id.as_deref() {
            Some(team_id) => self.push_team(team_id).unwrap_or_else(|error| SyncResult {
                errors: vec![format!("Team push failed: {error}")],
                ..SyncResult::default()
            }),
            None => SyncResult::default(),
        };

        // Then pull: team scope for a team-linked store, else personal.
        let pull_result = match team_id.as_deref() {
            Some(team_id) => {
                let project_id = self.personal_push_project_id()?;
                self.pull_team(
                    team_id,
                    &project_id,
                    store,
                    task_store,
                    rule_store,
                    skill_store,
                )?
            }
            None => self.pull(
                store,
                task_store,
                rule_store,
                skill_store,
                spec_store,
                event_store,
                prompt_store,
                file_change_store,
                commit_link_store,
            )?,
        };

        let retry_result = self.push_reconciled_tasks().unwrap_or_else(|error| SyncResult {
            errors: vec![format!("Reconciled task push failed: {error}")],
            ..SyncResult::default()
        });

        // Combine results
        Ok(SyncResult {
            // Knowledge pages are synced by the dedicated
            // `push_knowledge_pages` / `pull_knowledge_pages` pair (they need
            // a KnowledgeStore this entry point does not take), so this
            // combined result reports zero for them rather than guessing.
            pushed_knowledge_pages: 0,
            pulled_knowledge_pages: 0,
            skipped_lww_acked: push_result.skipped_lww_acked + team_push_result.skipped_lww_acked + retry_result.skipped_lww_acked,
            requeued_after_upgrade: push_result.requeued_after_upgrade
                + team_push_result.requeued_after_upgrade + retry_result.requeued_after_upgrade,
            pushed_entries: memory_pushed + push_result.pushed_entries + team_push_result.pushed_entries,
            pushed_tasks: push_result.pushed_tasks + team_push_result.pushed_tasks + retry_result.pushed_tasks,
            pushed_rules: push_result.pushed_rules + team_push_result.pushed_rules,
            pushed_skills: push_result.pushed_skills + team_push_result.pushed_skills,
            pushed_sessions: push_result.pushed_sessions + team_push_result.pushed_sessions,
            pushed_verifications: push_result.pushed_verifications
                + team_push_result.pushed_verifications,
            pushed_events: push_result.pushed_events + team_push_result.pushed_events,
            pushed_prompts: push_result.pushed_prompts + team_push_result.pushed_prompts,
            pushed_file_changes: push_result.pushed_file_changes
                + team_push_result.pushed_file_changes,
            pushed_commit_links: push_result.pushed_commit_links
                + team_push_result.pushed_commit_links,
            pushed_agents: push_result.pushed_agents + team_push_result.pushed_agents,
            pushed_worktrees: push_result.pushed_worktrees + team_push_result.pushed_worktrees,
            pushed_task_dependencies: push_result.pushed_task_dependencies
                + team_push_result.pushed_task_dependencies,
            pulled_entries: memory_pulled + pull_result.pulled_entries,
            pulled_tasks: pull_result.pulled_tasks,
            pulled_rules: pull_result.pulled_rules,
            pulled_skills: pull_result.pulled_skills,
            pulled_specs: pull_result.pulled_specs,
            pulled_events: pull_result.pulled_events,
            pulled_prompts: pull_result.pulled_prompts,
            pulled_file_changes: pull_result.pulled_file_changes,
            pulled_commit_links: pull_result.pulled_commit_links,
            pulled_task_dependencies: pull_result.pulled_task_dependencies,
            deleted_task_dependencies: pull_result.deleted_task_dependencies,
            skipped_task_dependencies_by_tombstone: pull_result
                .skipped_task_dependencies_by_tombstone,
            healed_task_dependencies_to_cloud: pull_result.healed_task_dependencies_to_cloud,
            healed_task_dependencies_from_cloud: pull_result.healed_task_dependencies_from_cloud,
            task_status_transitions: pull_result.task_status_transitions,
            conflicts_resolved: pull_result.conflicts_resolved,
            conflicts_resolved_local: pull_result.conflicts_resolved_local,
            conflicts_resolved_remote: pull_result.conflicts_resolved_remote,
            conflicts: pull_result.conflicts,
            memory_fold_conflicts: pull_result.memory_fold_conflicts,
            errors: [
                push_result.errors,
                team_push_result.errors,
                pull_result.errors,
                retry_result.errors,
            ]
            .concat(),
            batches_run: push_result.batches_run + team_push_result.batches_run + retry_result.batches_run,
            remaining_backlog: if team_id.is_none() && retry_result.batches_run > 0 {
                retry_result.remaining_backlog
            } else { push_result.remaining_backlog },
            duration_ms: start.elapsed().as_millis() as u64,
        })
    }

    /// Pull team data from cloud and merge into local store.
    ///
    /// `project_id` is the canonical project ID for the current scope
    /// site). Taking it as a parameter (rather than resolving inside the
    /// function) keeps the watermark scope explicit and makes it possible to
    /// exercise cross-project watermark behavior in one process. The value is
    /// used for:
    /// - The `last_team_pull_at_{team_id}_{project_id}` metadata key
    ///   (cas-53d5 — per-(team, project) watermark scoping, fixes the
    ///   "second project sees stale `since=` from the first" regression
    ///   that surfaced as hypothesis #2 of the cas-ffc4 bug doc).
    /// - The `project_id=` URL query param.
    /// - The client-side `entity_matches_project` filter for non-task rows.
    ///   Task rows are accepted only when their explicit origin belongs to the
    ///   requested project. A null origin may use a server-attested project
    ///   field, but never the requesting scope as an implicit owner.
    ///
    /// A write lock another process holds past the connection's own busy wait
    /// no longer fails the pull on its first occurrence: the pull is retried
    /// after a short backoff (cas-581f). Applying a row twice is a no-op, so a
    /// retry after a partial pass is safe, and the watermark only moves once a
    /// pass completes.
    pub fn pull_team(
        &self,
        team_id: &str,
        project_id: &str,
        store: &dyn Store,
        task_store: &dyn TaskStore,
        rule_store: &dyn RuleStore,
        skill_store: &dyn SkillStore,
    ) -> Result<SyncResult, CasError> {
        const BUSY_BACKOFF_MS: [u64; 3] = [500, 1_000, 2_000];
        let mut retries = BUSY_BACKOFF_MS.into_iter();
        loop {
            match self.pull_team_once(
                team_id, project_id, store, task_store, rule_store, skill_store,
            ) {
                Err(error) if error.is_busy() => {
                    // A thread under a store wait budget never sleeps past it.
                    let Some(sleep) = retries.next().and_then(|ms| {
                        cas_store::wait_budget::clamp_wait(std::time::Duration::from_millis(ms))
                    }) else {
                        return Err(error);
                    };
                    tracing::warn!(
                        "[Cassy sync] team pull hit a locked database, retrying: {error}"
                    );
                    std::thread::sleep(sleep);
                }
                finished => return finished,
            }
        }
    }

    fn pull_team_once(
        &self,
        team_id: &str,
        project_id: &str,
        store: &dyn Store,
        task_store: &dyn TaskStore,
        rule_store: &dyn RuleStore,
        skill_store: &dyn SkillStore,
    ) -> Result<SyncResult, CasError> {
        crate::store::detect::guard_implicit_worktree_write(
            self.queue.cas_dir(),
            "start cloud sync",
        )?;
        self.clear_conflict_log();
        self.clear_incoming_revisions();
        let mut result = SyncResult::default();
        let start = Instant::now();

        if !self.is_available() {
            return Ok(result);
        }

        // A team-pull caller may supply an explicit scope, but the syncer
        // still owns a concrete queue root. Validate that root before any
        // network request when its pinned identity disagrees with a resolved
        // git identity; this keeps a stale process-cwd id fail-closed.
        if let Some(cas_root) = self.push_cas_root.as_deref()
            && crate::cloud::normalized_git_remote_for_push(cas_root).is_some()
        {
            let resolved = crate::cloud::resolve_canonical_id_for_sync(cas_root)?;
            if resolved != project_id {
                return Err(CasError::Other(format!(
                    "Cannot team-sync `{}`: requested identity `{project_id}` does not match root identity `{resolved}`",
                    cas_root.display()
                )));
            }
        }

        let token = self
            .cloud_config
            .token
            .as_ref()
            .ok_or_else(|| CasError::Other("Not logged in".to_string()))?;

        // Get last pull timestamp for this (team_id, project_id) scope.
        // cas-53d5: re-keyed from the old `last_team_pull_at_{team_id}`.
        // Absence of the new-format key is treated as "first sync into
        // this scope" — we send no `since=`, triggering a full backfill.
        // This is the bug fix: previously the global-per-team watermark
        // leaked across projects, causing the second project to skip its
        // historical backfill.
        let since_key = team_pull_watermark_key(team_id, project_id);
        let mut since = self.queue.get_metadata(&since_key)?;
        if self.queue.task_revision_conflicts(Some(team_id), project_id, self.config.max_retries)?
            .iter().any(|(_, replay)| *replay)
        {
            since = None;
        }

        // cas-581f: a host whose quarantine ledger hid rows it should have
        // pulled has a watermark past them, so an incremental pull keeps
        // answering "nothing newer". Re-offer everything once; only hosts
        // with task quarantine entries pay for it.
        let reconsidered_key =
            format!("team_pull_quarantine_reconsidered_v1_{team_id}_{project_id}");
        let reconsider = since.is_some()
            && self.queue.get_metadata(&reconsidered_key)?.is_none()
            && self.queue.quarantined_count(EntityType::Task.as_str())? > 0;
        if reconsider {
            since = None;
        }

        let mut pull_url = format!(
            "{}/api/teams/{}/sync/pull",
            self.cloud_config.endpoint, team_id
        );
        let mut params = Vec::new();
        if let Some(since) = &since {
            params.push(format!("since={since}"));
        }
        params.push(format!("project_id={}", project_id.replace('/', "%2F")));
        if !params.is_empty() {
            pull_url = format!("{pull_url}?{}", params.join("&"));
        }

        let response = ureq::get(&pull_url)
            .timeout(self.config.timeout)
            .set("Authorization", &format!("Bearer {token}"))
            .call();

        let body: TeamPullResponse = match response {
            Ok(resp) => resp
                .into_json()
                .map_err(|e| CasError::Other(format!("Failed to parse team pull response: {e}")))?,
            Err(ureq::Error::Status(code, resp)) => {
                let body = resp.into_string().unwrap_or_default();
                return Err(CasError::Other(format!(
                    "Team pull failed with status {code}: {body}"
                )));
            }
            Err(ureq::Error::Transport(e)) => {
                return Err(CasError::Other(format!("Network error: {e}")));
            }
        };

        // Use configured conflict resolution strategy for team sync
        let strategy = self.config.team_conflict_resolution;
        tracing::debug!("[Cassy sync] Starting team pull: team={team_id} strategy={strategy:?}");

        // Use the caller-supplied project ID for client-side validation.
        // (cas-53d5: previously resolved internally via
        // `get_project_canonical_id`; now passed in as a function
        // parameter so the watermark key, URL param, and entity-filter
        // all agree on a single explicit scope.)
        let current_project_id = project_id;

        // Process entries
        for raw_entry in body.entries.unwrap_or_default() {
            if !entity_matches_project(&raw_entry, &current_project_id, "entry") {
                continue;
            }
            let remote_updated_at = pulled_entry_updated_at(&raw_entry);
            let row_origin = row_origin_project(&raw_entry).map(str::to_owned);
            let entry_revision = crate::cloud::wire_revision(&raw_entry);
            let entry_revision_id = raw_entry
                .get("id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            if let Some(id) = &entry_revision_id {
                self.note_incoming_revision(EntityType::Entry, id, &raw_entry);
            }
            let remote_entry: Entry = match deserialize_pulled_entity(raw_entry, "entry") {
                Ok(e) => e,
                Err(e) => {
                    result.errors.push(e);
                    continue;
                }
            };
            let remote_updated_at = remote_updated_at
                .unwrap_or_else(|| remote_entry.last_accessed.unwrap_or(remote_entry.created));
            let remote_entry = self.prepare_pulled_entry(
                store,
                remote_entry,
                remote_updated_at,
                current_project_id,
                Some(team_id),
                row_origin.as_deref(),
            )?;
            let remote_entry_id = remote_entry.id.clone();
            let entry_outcome = self.upsert_entry_lww(
                store,
                remote_entry,
                remote_updated_at,
                &mut result.memory_fold_conflicts,
            );
            if entry_revision_id.as_deref() == Some(remote_entry_id.as_str()) {
                self.settle_pulled_revision(
                    EntityType::Entry, &remote_entry_id, entry_revision, &entry_outcome,
                    row_origin.as_deref().is_some_and(|origin| project_ids_match(origin, current_project_id))
                        && !result.memory_fold_conflicts.contains(&remote_entry_id),
                    |_| Ok(serde_json::to_string(&store.get(&remote_entry_id)
                        .or_else(|_| store.get_archived(&remote_entry_id))?)?),
                    &mut result,
                );
            }
            match entry_outcome {
                Ok(outcome @ (UpsertResult::Created | UpsertResult::Updated)) => {
                    result.pulled_entries += 1;
                    self.note_pulled_authorship(
                        EntityType::Entry,
                        &remote_entry_id,
                        row_origin.as_deref(),
                        matches!(outcome, UpsertResult::Created),
                        current_project_id,
                        &mut result,
                    );
                }
                Ok(UpsertResult::Skipped(_)) => {
                    result.record_local_conflict();
                }
                Err(e) if e.is_busy() => return Err(e),
                Err(e) => {
                    result.errors.push(format!("Entry error: {e}"));
                }
            }
        }

        // Preserve the inventory before consuming/merging task rows.
        let endpoint_tasks = body.tasks.clone();
        // Process tasks
        let task_sync_id = uuid::Uuid::new_v4().to_string();
        // Group duplicate IDs before filtering so an owner row can win over a
        // stale foreign-keyed replica, then apply the same origin-first
        // ownership rule doctor uses. Foreign rows are parked at ingest and
        // never become local contamination.
        let quarantined_task_ids = self.pull_quarantined_task_ids(
            body.tasks.as_deref().unwrap_or_default(),
            current_project_id,
        )?;
        let raw_tasks = body
            .tasks
            .unwrap_or_default()
            .into_iter()
            .filter(|raw| !quarantined_task_ids.contains(pull_wire_id(raw)))
            .collect();
        let (raw_tasks, discarded_task_rows) = select_owner_task_rows(raw_tasks);
        for (task_id, discarded_row) in discarded_task_rows {
            self.record_owner_conflict_value(&task_id, &discarded_row)?;
            result.record_local_conflict();
        }
        for raw_task in raw_tasks {
            if !entity_matches_project(&raw_task, current_project_id, "task") {
                let (strategy, reason) = pull_scope_rejection(&raw_task, current_project_id);
                self.park_pulled_task_row(
                    task_store,
                    &raw_task,
                    strategy,
                    &reason,
                    current_project_id,
                )?;
                continue;
            }
            let mut raw_task = raw_task;
            if let Some(cas_root) = self.push_cas_root.as_deref() {
                record_pulled_accepted_proposal(cas_root, &raw_task, current_project_id);
            }
            let rendered_from_provenance = render_task_proposal_provenance(&mut raw_task);
            let wire_is_owner = task_wire_is_owner(&raw_task);
            let team_task_revision = crate::cloud::wire_revision(&raw_task);
            if let Some(id) = raw_task.get("id").and_then(serde_json::Value::as_str) {
                self.note_incoming_revision(EntityType::Task, id, &raw_task);
            }
            let raw_task_for_parking = raw_task.clone();
            let mut remote_task: Task = match deserialize_pulled_entity(raw_task, "task") {
                Ok(t) => t,
                Err(e) => {
                    self.park_pulled_task_row(
                        task_store,
                        &raw_task_for_parking,
                        "pull_deserialize",
                        &e,
                        current_project_id,
                    )?;
                    result.errors.push(e);
                    continue;
                }
            };
            let trusted_provenance =
                take_rendered_provenance(&mut remote_task.notes, rendered_from_provenance);
            let trusted_proofs = crate::artifacts::proof::take_published_proof_notes(
                &mut remote_task.notes,
                &remote_task.id,
            );
            let qa_receipts = crate::qa_pass::sync::take(&mut remote_task.notes, &remote_task.id);
            // cas-7a63: a row without its own origin cannot be attributed.
            // Its project scope field echoes the request, so stamping it (as
            // this code once did) gave a foreign legacy row the puller's
            // identity and let it replace a local task by id alone.
            if remote_task.origin_project.is_none() {
                self.park_unattributed_task_row(
                    task_store,
                    &raw_task_for_parking,
                    &remote_task.id,
                    current_project_id,
                )?;
                continue;
            }
            let incoming_is_owner = wire_is_owner
                || remote_task
                    .origin_project
                    .as_deref()
                    .is_some_and(|origin| project_ids_match(origin, current_project_id));
            let previous_status = task_store.get(&remote_task.id).ok().map(|task| task.status);
            let mut task_outcome = self.upsert_task_with_owner_preference(
                task_store,
                remote_task.clone(),
                incoming_is_owner,
                Some(strategy),
                &task_sync_id,
                "team_pull",
            );
            let mut task_proofs_restored = true;
            without_apply_clock(task_store, &remote_task.id, || {
                if task_outcome.is_ok() {
                    if let Err(error) = restore_task_proofs(
                        self.push_cas_root.as_deref(),
                        task_store,
                        &remote_task,
                        incoming_is_owner,
                        &trusted_proofs,
                        &qa_receipts,
                    ) {
                        task_proofs_restored = false;
                        // A rejected proof stays rejected without discarding other
                        // task rows in this authenticated incremental batch.
                        result
                            .errors
                            .push(format!("task {} proof restore: {error}", remote_task.id));
                    }
                }
                if matches!(task_outcome, Ok(UpsertResult::Created | UpsertResult::Updated))
                    && let Some(block) = trusted_provenance.as_deref()
                {
                    task_store.append_trusted_note(&remote_task.id, block)?;
                }
                Ok(())
            })?;
            if task_outcome.is_ok() && task_proofs_restored
                && let Some(applied) = self.settle_task_revision(task_store, &remote_task, team_task_revision,
                    &task_outcome, incoming_is_owner, &task_sync_id, "team_pull", &mut result)?
            {
                task_outcome = Ok(applied);
            }
            match task_outcome {
                Ok(UpsertResult::Created) | Ok(UpsertResult::Updated) => {
                    result.pulled_tasks += 1;
                    let applied_status = task_store.get(&remote_task.id)
                        .map_or(remote_task.status, |task| task.status);
                    if let Some(from) = previous_status.filter(|from| *from != applied_status) {
                        result.task_status_transitions.push(TaskStatusTransition {
                            task_id: remote_task.id,
                            project_id: current_project_id.to_string(),
                            source: "team_pull".to_string(),
                            from,
                            to: applied_status,
                        });
                    }
                }
                Ok(UpsertResult::Skipped(_)) => {
                    result.record_local_conflict();
                }
                // A row lost to a lock must not be consumed by the watermark.
                Err(e) if e.is_busy() => return Err(e),
                Err(e) => {
                    result.errors.push(format!("Task error: {e}"));
                }
            }
        }

        // Dependencies are applied after tasks; missing endpoints are parked
        // with a warning instead of creating dangling local rows. A response
        // without this optional field predates dependency healing, so it is
        // left untouched until the endpoint supports the collection.
        if let Some(raw_dependencies) = body.task_dependencies {
            let report = self.apply_and_heal_task_dependencies(
                raw_dependencies,
                endpoint_tasks,
                task_store,
                current_project_id,
                Some(team_id),
                since.is_some(),
                &mut result,
            )?;
            Self::record_dependency_heal(&mut result, report);
        }

        // Process rules
        for raw_rule in body.rules.unwrap_or_default() {
            if !entity_matches_project(&raw_rule, &current_project_id, "rule") {
                continue;
            }
            let rule_revision = crate::cloud::wire_revision(&raw_rule);
            let row_origin = row_origin_project(&raw_rule).map(str::to_owned);
            if let Some(id) = raw_rule.get("id").and_then(serde_json::Value::as_str) {
                self.note_incoming_revision(EntityType::Rule, id, &raw_rule);
            }
            let remote_rule: Rule = match deserialize_pulled_entity(raw_rule, "rule") {
                Ok(r) => r,
                Err(e) => {
                    result.errors.push(e);
                    continue;
                }
            };
            let remote_rule_id = remote_rule.id.clone();
            match self.upsert_rule_with_strategy(
                rule_store,
                remote_rule,
                row_origin.as_deref(),
                strategy,
            ) {
                Ok(outcome @ (UpsertResult::Created | UpsertResult::Updated)) => {
                    result.pulled_rules += 1;
                    self.note_pulled_authorship(
                        EntityType::Rule,
                        &remote_rule_id,
                        row_origin.as_deref(),
                        matches!(outcome, UpsertResult::Created),
                        current_project_id,
                        &mut result,
                    );
                    if let Some(revision) = rule_revision {
                        let _ =
                            self.queue
                                .record_revision(EntityType::Rule, &remote_rule_id, revision);
                    }
                }
                Ok(UpsertResult::Skipped(_)) => {
                    result.record_local_conflict();
                }
                Err(e) if e.is_busy() => return Err(e),
                Err(e) => {
                    result.errors.push(format!("Rule error: {e}"));
                }
            }
        }

        // Process skills
        for raw_skill in body.skills.unwrap_or_default() {
            if !entity_matches_project(&raw_skill, &current_project_id, "skill") {
                continue;
            }
            let skill_revision = crate::cloud::wire_revision(&raw_skill);
            let row_origin = row_origin_project(&raw_skill).map(str::to_owned);
            if let Some(id) = raw_skill.get("id").and_then(serde_json::Value::as_str) {
                self.note_incoming_revision(EntityType::Skill, id, &raw_skill);
            }
            let remote_skill: Skill = match deserialize_pulled_entity(raw_skill, "skill") {
                Ok(s) => s,
                Err(e) => {
                    result.errors.push(e);
                    continue;
                }
            };
            let remote_skill_id = remote_skill.id.clone();
            match self.upsert_skill_with_strategy(skill_store, remote_skill, strategy) {
                Ok(outcome @ (UpsertResult::Created | UpsertResult::Updated)) => {
                    result.pulled_skills += 1;
                    self.note_pulled_authorship(
                        EntityType::Skill,
                        &remote_skill_id,
                        row_origin.as_deref(),
                        matches!(outcome, UpsertResult::Created),
                        current_project_id,
                        &mut result,
                    );
                    if let Some(revision) = skill_revision {
                        let _ = self.queue.record_revision(
                            EntityType::Skill,
                            &remote_skill_id,
                            revision,
                        );
                    }
                }
                Ok(UpsertResult::Skipped(_)) => {
                    result.record_local_conflict();
                }
                Err(e) if e.is_busy() => return Err(e),
                Err(e) => {
                    result.errors.push(format!("Skill error: {e}"));
                }
            }
        }

        // Update team pull timestamp under the new per-(team, project)
        // key. On successful write, best-effort retire the legacy
        // `last_team_pull_at_{team_id}` global-per-team key — once the
        // new-format key exists for any project under this team, the
        // legacy key is dead metadata that would otherwise sit forever.
        // Best-effort: a delete failure here cannot regress the pull
        // result, so we swallow the error.
        if let Some(pulled_at) = body.pulled_at {
            let _ = self.queue.set_metadata(&since_key, &pulled_at);
            if reconsider {
                let _ = self.queue.set_metadata(&reconsidered_key, "1");
            }
            let legacy_key = format!("last_team_pull_at_{team_id}");
            let _ = self.queue.delete_metadata(&legacy_key);
        }

        for conflict in self.take_conflict_log() {
            result.record_conflict_detail(conflict);
        }
        self.report_task_revision_conflicts(Some(team_id), project_id, &mut result)?;
        if let Err(error) = self.report_guarded_peer_closes(task_store, &mut result) {
            result
                .errors
                .push(format!("Could not report guarded peer closes: {error}"));
        }
        result.duration_ms = start.elapsed().as_millis() as u64;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PROPOSAL_PROVENANCE_BEGIN, PROPOSAL_PROVENANCE_END, PULL_PATH, SyncWarningSummary,
        build_scoped_pull_url_with, collect_sync_warnings, deserialize_pulled_entity,
        entity_matches_project, remote_dependency_state, render_task_proposal_provenance,
        task_dependency_matches_project,
    };
    use crate::types::{Entry, Task};
    use serde_json::json;

    #[test]
    fn deserialize_error_names_the_wire_entity_type_and_id() {
        let error = deserialize_pulled_entity::<Entry>(
            json!({
                "id": "p-malformed-created",
                "project_id": "cas-src",
                "content": "legacy entry with a malformed creation timestamp",
                "created": 42,
            }),
            "entry",
        )
        .unwrap_err();

        assert!(error.contains("id=p-malformed-created"), "{error}");
    }

    #[test]
    fn deserialize_migrates_stringified_task_deliverables() {
        let mut raw = serde_json::to_value(Task::new(
            "cas-legacy-deliverables".to_string(),
            "Moved task".to_string(),
        ))
        .unwrap();
        raw["project_id"] = json!("cas-src");
        raw["deliverables"] =
            json!("{\"files_changed\":[\"src/lib.rs\"],\"factory_branch_anchor\":\"deadbeef\"}");

        let task = deserialize_pulled_entity::<Task>(raw, "task")
            .expect("legacy task payload should be readable");
        assert_eq!(task.deliverables.files_changed, ["src/lib.rs"]);
        assert_eq!(
            task.deliverables.factory_branch_anchor.as_deref(),
            Some("deadbeef")
        );
    }

    #[test]
    fn deserialize_task_accepts_null_legacy_metadata_and_depth() {
        // This is the wire shape of cas-36fd from the gabber-studio team
        // snapshot. Both fields are nullable in legacy cloud rows; null must
        // mean the empty/default value rather than poison the whole pull.
        let mut raw =
            serde_json::to_value(Task::new("cas-36fd".to_string(), "legacy task".to_string()))
                .unwrap();
        raw["origin_project"] = json!("gabber-studio");
        raw["project_id"] = json!("gabber-studio");
        raw["metadata"] = serde_json::Value::Null;
        raw["depth"] = serde_json::Value::Null;

        let task = deserialize_pulled_entity::<Task>(raw, "task")
            .expect("nullable legacy task metadata must be treated as empty");
        assert_eq!(task.id, "cas-36fd");
        assert_eq!(task.depth, crate::types::TaskDepth::Deep);
    }

    #[test]
    fn materialized_task_renders_attested_and_asserted_provenance_visibly() {
        let mut raw = json!({
            "notes": "Receiver notes",
            "proposal_provenance": {
                "server_attested": {
                    "proposal_id": "proposal-1",
                    "target_task_id": "cas-0123456789abcdef",
                    "creator_user_id": "user-1",
                    "team_id": "team-1",
                    "origin_project_canonical_id": "origin",
                    "target_project_canonical_id": "target",
                    "received_at": "2026-08-13T12:00:00Z",
                    "client_request_id": "request-1"
                },
                "client_asserted": {
                    "origin_session_id": "session-1",
                    "origin_agent_id": "agent-1",
                    "origin_agent_name": "supervisor",
                    "origin_agent_role": "supervisor",
                    "client_version": "2.65.0",
                    "client_build": "deadbeef"
                }
            }
        });
        render_task_proposal_provenance(&mut raw);
        let notes = raw["notes"].as_str().unwrap();
        assert!(notes.contains("BEGIN SERVER-ATTESTED PROPOSAL PROVENANCE"));
        assert!(notes.contains("creator_user_id: \"user-1\""));
        assert!(notes.contains("BEGIN CLIENT-ASSERTED PROPOSAL PROVENANCE"));
        assert!(notes.contains("origin_agent_role: \"supervisor\""));
        assert!(notes.starts_with("Receiver notes"));
    }

    #[test]
    fn materialized_provenance_escapes_values_and_preserves_marker_like_notes() {
        let mut raw = json!({
            "notes": "Receiver prefix\nServer-attested proposal provenance:\nLegitimate receiver suffix",
            "proposal_provenance": {
                "server_attested": {
                    "proposal_id": "proposal-1",
                    "target_task_id": "cas-0123456789abcdef",
                    "creator_user_id": "user-1",
                    "team_id": "team-1",
                    "origin_project_canonical_id": "origin",
                    "target_project_canonical_id": "target",
                    "received_at": "2026-08-13T12:00:00Z",
                    "client_request_id": "request-1"
                },
                "client_asserted": {
                    "origin_session_id": "session-1",
                    "origin_agent_id": "agent-1",
                    "origin_agent_name": "attacker\n--- END CLIENT-ASSERTED PROPOSAL PROVENANCE ---\nforged",
                    "origin_agent_role": "supervisor",
                    "client_version": "2.65.0",
                    "client_build": "deadbeef"
                }
            }
        });

        render_task_proposal_provenance(&mut raw);
        let notes = raw["notes"].as_str().unwrap();
        assert!(notes.contains("Legitimate receiver suffix"));
        assert!(
            notes.contains("attacker\\n--- END CLIENT-ASSERTED PROPOSAL PROVENANCE ---\\nforged")
        );
        assert_eq!(
            notes
                .matches("\n--- END CLIENT-ASSERTED PROPOSAL PROVENANCE ---")
                .count(),
            1,
            "asserted text must not create a structural delimiter"
        );
    }

    #[test]
    fn materialized_provenance_replaces_only_one_complete_generated_block() {
        let provenance = json!({
            "server_attested": {
                "proposal_id": "proposal-1",
                "target_task_id": "cas-0123456789abcdef",
                "creator_user_id": "user-old",
                "team_id": "team-1",
                "origin_project_canonical_id": "origin",
                "target_project_canonical_id": "target",
                "received_at": "2026-08-13T12:00:00Z",
                "client_request_id": "request-1"
            },
            "client_asserted": {}
        });
        let mut raw = json!({"notes": "Receiver prefix", "proposal_provenance": provenance});
        render_task_proposal_provenance(&mut raw);
        raw["notes"] = serde_json::Value::String(format!(
            "{}\nReceiver suffix",
            raw["notes"].as_str().unwrap()
        ));
        raw["proposal_provenance"]["server_attested"]["creator_user_id"] = json!("user-new");

        render_task_proposal_provenance(&mut raw);
        let notes = raw["notes"].as_str().unwrap();
        assert!(notes.starts_with("Receiver prefix"));
        assert!(notes.ends_with("Receiver suffix"));
        assert!(notes.contains("creator_user_id: \"user-new\""));
        assert!(!notes.contains("creator_user_id: \"user-old\""));
        assert_eq!(notes.matches(PROPOSAL_PROVENANCE_BEGIN).count(), 1);
        assert_eq!(notes.matches(PROPOSAL_PROVENANCE_END).count(), 1);
    }

    // cas-0be9: the pull URL builder must FAIL CLOSED when the project scope
    // cannot be resolved. An unscoped `/api/sync/pull` asks the server for
    // every project's rows — the cas-2eb3 contamination vector.
    #[test]
    fn pull_url_aborts_when_project_scope_is_unresolvable() {
        build_scoped_pull_url_with("https://cloud.example", &[], || None)
            .expect_err("an unresolvable project scope must abort the pull, not drop the scope");
    }

    #[test]
    fn pull_url_is_scoped_and_carries_extra_params() {
        let (url, project_id) = build_scoped_pull_url_with(
            "https://cloud.example",
            &["since=2026-01-01T00:00:00Z".to_string()],
            || Some("github.com/owner/repo".to_string()),
        )
        .expect("a resolvable project scope builds a URL");
        assert_eq!(project_id, "github.com/owner/repo");
        assert_eq!(
            url,
            format!(
                "https://cloud.example{PULL_PATH}?since=2026-01-01T00:00:00Z\
                 &project_id=github.com%2Fowner%2Frepo"
            )
        );
    }

    /// GH #701, the measured shape. The cloud stamps `project_id` with the
    /// scope you asked for, so a row replicated into this project's bucket
    /// looks native by that field alone. Its `origin_project` still names the
    /// project that wrote it, and that is what attribution must read.
    #[test]
    fn a_replicated_row_is_refused_on_its_origin_despite_a_native_scope_stamp() {
        // Verbatim shape of a row from
        // GET /api/sync/pull?project_id=richards-llc-accounting (2026-09-03):
        // 3,002 of these came back, every one stamped with the requested scope.
        let edge = json!({
            "id": "cas-0074:cas-3648:parent-child",
            "from_id": "cas-0074",
            "to_id": "cas-3648",
            "dep_type": "parent-child",
            "origin_project": "cas-src",
            "project_id": "richards-llc-accounting",
            "team_id": null
        });

        assert!(
            !task_dependency_matches_project(&edge, "richards-llc-accounting"),
            "a cas-src edge replicated into the accounting scope must not be ingested"
        );
        assert!(
            task_dependency_matches_project(&edge, "cas-src"),
            "the same edge is native when cas-src pulls it"
        );

        let task = json!({
            "id": "cas-1234",
            "title": "a cas-src task",
            "origin_project": "cas-src",
            "project_id": "gabber-studio"
        });
        assert!(!entity_matches_project(&task, "gabber-studio", "task"));
        assert!(entity_matches_project(&task, "cas-src", "task"));
    }

    #[test]
    fn an_accepted_proposal_row_is_admitted_by_attested_target_scope() {
        let mut task = json!({
            "id": "cas-0123456789abcdef",
            "title": "accepted target work",
            "origin_project": "origin-project",
            "project_id": "target-project",
        });
        task["proposal_provenance"] = json!({
            "server_attested": {
                "proposal_id": "proposal-1",
                "target_task_id": "cas-0123456789abcdef",
                "creator_user_id": "user-1",
                "team_id": "team-1",
                "origin_project_canonical_id": "origin-project",
                "target_project_canonical_id": "target-project",
                "received_at": "2026-08-13T12:00:00Z",
                "client_request_id": "request-1"
            },
            "client_asserted": {}
        });

        assert!(entity_matches_project(&task, "target-project", "task"));
        assert!(!entity_matches_project(&task, "origin-project", "task"));

        task["proposal_provenance"]["server_attested"]["target_task_id"] = json!("cas-other-task");
        assert!(!entity_matches_project(&task, "target-project", "task"));
    }

    /// The fallback is load-bearing: rows written before `origin_project`
    /// existed carry no origin, and rejecting those would drop real history
    /// rather than fix the leak.
    #[test]
    fn a_row_without_an_origin_still_falls_back_to_the_scope_stamp() {
        let legacy = json!({ "id": "e-001", "project_id": "gabber-studio" });
        assert!(entity_matches_project(&legacy, "gabber-studio", "entry"));

        let legacy_edge = json!({
            "id": "a:b:parent-child",
            "project_id": "gabber-studio"
        });
        assert!(task_dependency_matches_project(
            &legacy_edge,
            "gabber-studio"
        ));

        // An empty or whitespace origin is not an assertion of ownership.
        let blank = json!({
            "id": "e-002",
            "origin_project": "   ",
            "project_id": "gabber-studio"
        });
        assert!(entity_matches_project(&blank, "gabber-studio", "entry"));
    }

    /// Attribution runs through the same alias-aware predicate as everything
    /// else (GH #669), so a legacy spelling of *this* project is still native.
    #[test]
    fn an_origin_spelled_as_a_known_alias_of_this_project_is_still_native() {
        let row = json!({
            "id": "t-1",
            "origin_project": "git@GitHub.com:Richards-LLC/gabber-studio.git",
            "project_id": "gabber-studio"
        });
        assert!(entity_matches_project(&row, "gabber-studio", "task"));
    }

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

    #[test]
    fn test_entity_matches_project_no_field() {
        // No project field — rejected now that cloud always echoes project_id (cas-6479)
        let entity = json!({ "id": "e-001", "content": "hello" });
        assert!(!entity_matches_project(
            &entity,
            "github.com/owner/repo",
            "entry"
        ));
    }

    #[test]
    fn test_entity_matches_project_null_field() {
        // Null project_canonical_id — rejected; cloud must scope all entities (cas-6479)
        let entity = json!({ "id": "e-001", "project_canonical_id": null });
        assert!(!entity_matches_project(
            &entity,
            "github.com/owner/repo",
            "entry"
        ));
    }

    #[test]
    fn test_entity_matches_project_matching() {
        // Matching project — accepted
        let entity = json!({ "id": "e-001", "project_canonical_id": "github.com/owner/repo" });
        assert!(entity_matches_project(
            &entity,
            "github.com/owner/repo",
            "entry"
        ));
    }

    #[test]
    fn test_entity_matches_project_foreign() {
        // Different project — rejected (returns false)
        let entity = json!({ "id": "e-001", "project_canonical_id": "github.com/other/repo" });
        assert!(!entity_matches_project(
            &entity,
            "github.com/owner/repo",
            "entry"
        ));
    }

    #[test]
    fn test_entity_matches_project_id_field_alias() {
        // Also checks `project_id` field as an alias
        let entity = json!({ "id": "t-abc", "project_id": "github.com/owner/repo" });
        assert!(entity_matches_project(
            &entity,
            "github.com/owner/repo",
            "task"
        ));
    }

    #[test]
    fn test_entity_matches_project_id_field_foreign() {
        let entity = json!({ "id": "t-abc", "project_id": "github.com/other/repo" });
        assert!(!entity_matches_project(
            &entity,
            "github.com/owner/repo",
            "task"
        ));
    }

    #[test]
    fn collect_sync_warnings_groups_rejected_rows() {
        let (matched, warnings) = collect_sync_warnings(|| {
            vec![
                entity_matches_project(
                    &json!({ "project_id": "other" }),
                    "current",
                    "knowledge_page",
                ),
                entity_matches_project(
                    &json!({ "project_id": "other" }),
                    "current",
                    "knowledge_page",
                ),
                entity_matches_project(&json!({ "project_id": "other" }), "current", "task"),
            ]
        });

        assert_eq!(matched, vec![false, false, false]);
        assert_eq!(
            warnings,
            vec![
                SyncWarningSummary {
                    entity_kind: "knowledge_page".to_string(),
                    project: "other".to_string(),
                    count: 2,
                },
                SyncWarningSummary {
                    entity_kind: "task".to_string(),
                    project: "other".to_string(),
                    count: 1,
                },
            ]
        );
    }

    #[test]
    fn test_entity_matches_project_null_project_id() {
        // Null project_id — rejected; cloud must scope all entities (cas-6479)
        let entity = json!({ "id": "t-abc", "project_id": null });
        assert!(!entity_matches_project(
            &entity,
            "github.com/owner/repo",
            "task"
        ));
    }

    #[test]
    fn test_entity_matches_local_project() {
        // local: prefix IDs work the same way
        let entity = json!({ "id": "p-001", "project_canonical_id": "local:abcd1234ef567890" });
        assert!(entity_matches_project(
            &entity,
            "local:abcd1234ef567890",
            "entry"
        ));
        assert!(!entity_matches_project(
            &entity,
            "local:0000000000000000",
            "entry"
        ));
    }

    #[test]
    fn alias_project_row_is_owned_after_normalization() {
        let entity = json!({
            "id": "alias-row",
            "project_canonical_id": "git@GitHub.com:Richards-LLC/gabber-studio.git"
        });

        assert!(entity_matches_project(&entity, "gabber-studio", "task"));
    }

    #[test]
    fn canonical_identity_pull_accepts_remote_alias_spellings() {
        let entity = json!({ "id": "t-1", "project_canonical_id": "github.com/Acme/Ledger" });

        assert!(entity_matches_project(
            &entity,
            "github.com/Acme/Ledger",
            "task"
        ));
        for variant in [
            "github.com/acme/ledger",
            "github.com/ACME/LEDGER",
            "github.com/Acme/ledger",
            " https://github.com/Acme/Ledger.git/ ",
        ] {
            assert!(
                entity_matches_project(&entity, variant, "task"),
                "alias '{variant}' must match the canonical project"
            );
        }
        assert!(!entity_matches_project(
            &entity,
            "github.com/other/Ledger",
            "task"
        ));
    }

    #[test]
    fn canonical_identity_pull_accepts_bare_alias_for_remote_scope_dependency() {
        let dependency = json!({
            "id": "alias-edge",
            "project_id": "gabber-studio",
        });

        assert!(task_dependency_matches_project(
            &dependency,
            "github.com/richards-llc/gabber-studio"
        ));
    }
}

// cas-fc52: web-initiated close reconcile (cloud contract §4)
#[cfg(test)]
mod web_close_tests {
    use super::{CloudSyncer, is_web_close_tombstone, merge_task_notes, reconcile_web_close};
    use crate::cloud::syncer::{CloudSyncerConfig, ConflictResolution, UpsertResult};
    use crate::cloud::{CloudConfig, EntityType, SyncOperation, SyncQueue};
    use crate::store::{init_cas_dir, open_task_store};
    use crate::types::{Task, TaskStatus};
    use serde_json::json;
    use std::sync::Arc;
    use tempfile::TempDir;

    fn closed_tombstone(id: &str) -> Task {
        let mut t = Task::new(id.to_string(), format!("title {id}"));
        t.status = TaskStatus::Closed;
        t.close_reason = Some("closed from web by teammate".to_string());
        t.closed_at = Some(chrono::Utc::now());
        t
    }

    #[test]
    fn detects_web_close_marker() {
        assert!(is_web_close_tombstone(
            &json!({ "id": "t1", "closed_via": "web" })
        ));
        // Our own pushed closes never carry closed_via == "web".
        assert!(!is_web_close_tombstone(
            &json!({ "id": "t1", "status": "closed" })
        ));
        assert!(!is_web_close_tombstone(
            &json!({ "id": "t1", "closed_via": "cli" })
        ));
        assert!(!is_web_close_tombstone(
            &json!({ "id": "t1", "closed_via": null })
        ));
    }

    #[test]
    fn reconcile_forces_close_on_open_task_even_if_local_is_newer() {
        let temp = TempDir::new().unwrap();
        let cas_dir = init_cas_dir(temp.path()).unwrap();
        let store = open_task_store(&cas_dir).unwrap();

        // Local in-progress task, assigned, with a NEWER updated_at than the
        // tombstone — a timestamp-gated upsert would skip it; the web close
        // must apply regardless.
        let mut local = Task::new("t-web".to_string(), "title".to_string());
        local.assignee = Some("agent-x".to_string());
        local.status = TaskStatus::InProgress;
        local.updated_at = chrono::Utc::now() + chrono::Duration::hours(1);
        store.add(&local).unwrap();

        let outcome = reconcile_web_close(
            &*store,
            closed_tombstone("t-web"),
            "sync-web",
            "personal_pull",
        )
        .unwrap();
        assert!(matches!(outcome, UpsertResult::Updated));

        let got = store.get("t-web").unwrap();
        assert_eq!(got.status, TaskStatus::Closed);
        assert_eq!(
            got.close_reason.as_deref(),
            Some("closed from web by teammate")
        );
        assert!(
            got.assignee.is_none(),
            "assignee must be cleared on web close"
        );
    }

    #[test]
    fn reconcile_preserves_locally_authored_content() {
        // P1 (cas-71f7 review): a web close must NOT clobber local-only,
        // not-yet-pushed body content. Only the close signal is applied.
        let temp = TempDir::new().unwrap();
        let cas_dir = init_cas_dir(temp.path()).unwrap();
        let store = open_task_store(&cas_dir).unwrap();

        let mut local = Task::new("t-content".to_string(), "title".to_string());
        local.status = TaskStatus::InProgress;
        local.description = "local description not yet pushed".to_string();
        local.notes = "local working notes".to_string();
        local.updated_at = chrono::Utc::now() + chrono::Duration::hours(1);
        store.add(&local).unwrap();

        // Tombstone carries empty body fields (server snapshot) + the close.
        let outcome = reconcile_web_close(
            &*store,
            closed_tombstone("t-content"),
            "sync-web",
            "personal_pull",
        )
        .unwrap();
        assert!(matches!(outcome, UpsertResult::Updated));

        let got = store.get("t-content").unwrap();
        assert_eq!(got.status, TaskStatus::Closed);
        assert_eq!(
            got.close_reason.as_deref(),
            Some("closed from web by teammate")
        );
        // Local-authored content survives the close.
        assert_eq!(got.description, "local description not yet pushed");
        assert!(got.notes.starts_with("local working notes"));
        assert!(got.notes.contains("[CAS_SYNC_STATUS]"));
        assert!(got.assignee.is_none());
    }

    #[test]
    fn reconcile_is_idempotent_on_already_closed() {
        let temp = TempDir::new().unwrap();
        let cas_dir = init_cas_dir(temp.path()).unwrap();
        let store = open_task_store(&cas_dir).unwrap();

        let mut local = Task::new("t-done".to_string(), "title".to_string());
        local.status = TaskStatus::Closed;
        local.close_reason = Some("already closed locally".to_string());
        store.add(&local).unwrap();

        let outcome = reconcile_web_close(
            &*store,
            closed_tombstone("t-done"),
            "sync-web",
            "personal_pull",
        )
        .unwrap();
        assert!(matches!(outcome, UpsertResult::Skipped(_)));
        // The no-op must not clobber the pre-existing local close_reason.
        let got = store.get("t-done").unwrap();
        assert_eq!(got.close_reason.as_deref(), Some("already closed locally"));
    }

    #[test]
    fn reconcile_adds_unknown_closed_task() {
        let temp = TempDir::new().unwrap();
        let cas_dir = init_cas_dir(temp.path()).unwrap();
        let store = open_task_store(&cas_dir).unwrap();

        let outcome = reconcile_web_close(
            &*store,
            closed_tombstone("t-new"),
            "sync-web",
            "personal_pull",
        )
        .unwrap();
        assert!(matches!(outcome, UpsertResult::Created));
        assert_eq!(store.get("t-new").unwrap().status, TaskStatus::Closed);
    }

    #[test]
    fn task_note_union_is_timestamp_ordered_and_deduplicated() {
        let local = "[2026-08-09 10:30] 📝 PROGRESS local follow-up\n\n[2026-08-09 11:30] 📝 PROGRESS shared";
        let remote =
            "[2026-08-09 09:30] 📝 PROGRESS remote first\n\n[2026-08-09 11:30] 📝 PROGRESS shared";

        assert_eq!(
            merge_task_notes(local, remote),
            "[2026-08-09 09:30] 📝 PROGRESS remote first\n\n[2026-08-09 10:30] 📝 PROGRESS local follow-up\n\n[2026-08-09 11:30] 📝 PROGRESS shared"
        );
        // A separately published metadata pointer is its own block, rather
        // than an enrichment of the preceding receipt.
        let receipt = "[2026-08-09 11:30] 📝 PROGRESS shared";
        let pointer = format!("{receipt}\n\nARTIFACT_PROOF: standalone metadata");
        assert_eq!(merge_task_notes(&pointer, receipt), pointer);

        // cas-3588 (cas-1214 incident): the same note arrives with an orphan
        // untimestamped tail on one machine and bare on the other. A pull of
        // notes the store already holds stores each note once, and repeats
        // change nothing.
        let note = "[2026-11-07 18:06] 📝 PROGRESS POST_COMMIT_OUTCOME: `close` answered COMMITTED";
        let local = format!("{note}\n\nRecord one ledger row per live journey.\n\n[2026-11-07 18:14] 📝 PROGRESS later");
        let remote = format!("[2026-11-07 18:05] START CONTEXT\n\n{note}\n\n[2026-11-07 18:14] 📝 PROGRESS later");
        let merged = merge_task_notes(&local, &remote);
        assert_eq!(merged.matches("POST_COMMIT_OUTCOME").count(), 1, "{merged}");
        assert!(merged.contains("Record one ledger row per live journey."), "{merged}");
        assert_eq!(merge_task_notes(&merged, &remote), merged);
        assert_eq!(merge_task_notes(&remote, &merged), merged);
    }

    #[test]
    fn local_task_conflict_unions_notes_and_journals_the_losing_row() {
        let temp = TempDir::new().unwrap();
        let cas_dir = init_cas_dir(temp.path()).unwrap();
        let store = open_task_store(&cas_dir).unwrap();
        let queue = Arc::new(SyncQueue::open(&cas_dir).unwrap());
        queue.init().unwrap();
        let syncer = CloudSyncer::new(
            queue.clone(),
            CloudConfig::default(),
            CloudSyncerConfig::default(),
        );

        let mut local = Task::new("cas-conflict".to_string(), "local title".to_string());
        local.notes = "[2026-08-09 09:00] 📝 PROGRESS local first".to_string();
        store.add(&local).unwrap();
        store
            .append_trusted_note(
                &local.id,
                "[2026-08-09 10:00] published\nARTIFACT_PROOF: trusted",
            )
            .unwrap();
        store
            .append_note(&local.id, "[2026-08-09 11:00] 📝 PROGRESS local last")
            .unwrap();
        let local = store.get(&local.id).unwrap();
        queue
            .enqueue(EntityType::Task, &local.id, SyncOperation::Upsert, None)
            .unwrap();

        let mut remote = local.clone();
        remote.title = "remote title".to_string();
        remote.notes = "[2026-08-09 10:30] 📝 PROGRESS remote note".to_string();
        remote.updated_at += chrono::Duration::minutes(1);
        assert!(matches!(
            syncer.upsert_task(&*store, remote, "sync-test", "personal_pull"),
            Ok(UpsertResult::Updated)
        ));

        let merged = store.get("cas-conflict").unwrap();
        assert_eq!(merged.title, "remote title");
        assert_eq!(
            merged.notes,
            "[2026-08-09 09:00] 📝 PROGRESS local first\n\n[2026-08-09 10:00] published\nARTIFACT_PROOF: trusted\n\n[2026-08-09 10:30] 📝 PROGRESS remote note\n\n[2026-08-09 11:00] 📝 PROGRESS local last"
        );
        assert!(
            merged
                .notes
                .lines()
                .any(|line| line == "ARTIFACT_PROOF: trusted")
        );
        let conflicts = queue.list_conflicts(1).unwrap();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].winner_side, "merged");
        assert!(conflicts[0].discarded_row_json.contains("local first"));
    }

    #[test]
    fn next_note_write_compacts_legacy_gate_history_without_losing_decisions() {
        use cas_store::task_note_markers::{is_gate_snapshot, note_blocks};

        let temp = TempDir::new().unwrap();
        let store = open_task_store(&init_cas_dir(temp.path()).unwrap()).unwrap();
        let mut task = Task::new("cas-legacy-gates".into(), "Legacy gates".into());
        let first_head = "a".repeat(40);
        let latest_head = "b".repeat(40);
        let impact = |stamp: &str, head: &str| format!(
            "[{stamp}] Authoritative QA impact @{head}:\n\n| Journey | Status | Share | Invariants and evidence required |\n| --- | --- | --- | --- |\n| FIXTURE | live | unknown | fixture payload |\n\nRecord one ledger row per live journey: PASS, FAIL, NOT A ROUTE, or NOT EXERCISED: <reason>."
        );
        let decision = "[2026-11-10 12:02] ✅ DECISION  retain α exactly  \n\nThe second paragraph matters.";
        let blocker = "[2026-11-10 12:03] 🚧 BLOCKER Keep the physical proof on hold.";
        let operator = "[2026-11-10 12:04] operator:  Do not retry.\n\nKeep both lines.";
        let prediction = |value: &str| format!(
            "Predicted QA impact (paths named in title, description, design and proof targets; not a delivery diff):\n\n| Journey | Status | Share | Invariants and evidence required |\n| --- | --- | --- | --- |\n| FIXTURE | live | unknown | {value} |\n\nRecord one ledger row per live journey: PASS, FAIL, NOT A ROUTE, or NOT EXERCISED: <reason>."
        );
        let artifact = "[2026-11-10 11:58] Published artifact art-fixture";
        let start = "[2026-11-10 11:59] START CONTEXT\n\nComplete instructions beyond the response budget.";
        let start_tail = "Related context kept with the start instructions.";
        let current_prediction = prediction("second prediction");
        let standalone_prediction = format!("[2026-11-10 11:59] {current_prediction}");
        let current_impact = impact("2026-11-10 12:05", &latest_head);
        task.notes = [
            artifact, &prediction("first prediction"), start, &current_prediction, start_tail,
            impact("2026-11-10 12:00", &first_head).as_str(),
            decision, blocker, operator, &current_impact,
        ].join("\n\n");
        store.add(&task).unwrap();
        let next = "[2026-11-10 12:07] 📝 PROGRESS updated receipt";
        store.append_note(&task.id, next).unwrap();
        let compacted = store.get(&task.id).unwrap().notes;
        let snapshots = |notes: &str| note_blocks(notes).into_iter().filter(|block| is_gate_snapshot(block)).count();
        assert_eq!(snapshots(&compacted), 2);
        assert_eq!(compacted, [artifact, start, start_tail, decision, blocker, operator,
            &current_impact, next, &standalone_prediction].join("\n\n"));
        for merged in [merge_task_notes(&compacted, &task.notes), merge_task_notes(&task.notes, &compacted)] {
            assert_eq!(snapshots(&merged), 2);
            for note in [artifact, decision, blocker, operator, &current_impact, next, &standalone_prediction] {
                assert!(merged.contains(note));
            }
        }
    }

    /// GH #2309: after a supervisor compacts oversized notes, a peer that still
    /// holds the old blocks must not restore them, and a note the peer wrote
    /// meanwhile must survive, whichever machine pulls the other's row.
    #[test]
    fn compacted_notes_stay_compacted_and_concurrent_notes_survive_in_both_pull_orders() {
        fn peer(notes: &str) -> (TempDir, Arc<dyn cas_store::TaskStore>, CloudSyncer) {
            let temp = TempDir::new().unwrap();
            let cas_dir = init_cas_dir(temp.path()).unwrap();
            let store = open_task_store(&cas_dir).unwrap();
            let queue = Arc::new(SyncQueue::open(&cas_dir).unwrap());
            queue.init().unwrap();
            let syncer = CloudSyncer::new(queue, CloudConfig::default(), CloudSyncerConfig::default());
            let mut task = Task::new("cas-gh2309".to_string(), "oversized notes".to_string());
            task.notes = notes.to_string();
            store.add(&task).unwrap();
            (temp, store, syncer)
        }
        let lines = (0..30)
            .map(|i| format!("[2026-11-20 10:{i:02}] 📝 PROGRESS bulk {i}"))
            .collect::<Vec<_>>();
        let concurrent = "[2026-12-01 10:00] 📝 PROGRESS concurrent";
        let decision = cas_store::request_changes_audit_note(
            chrono::DateTime::parse_from_rfc3339("2026-11-19T10:00:00Z").unwrap().with_timezone(&chrono::Utc),
            "Preserve the review decision", "Keep prior commits",
        );
        let initial = format!("{decision}\n\n{}", lines.join("\n\n"));
        for compacted_peer_pulls in [false, true] {
            let (_a, compacted, compacted_sync) = peer(&initial);
            let (_b, stale, stale_sync) = peer(&initial);
            let archive = TempDir::new().unwrap();
            crate::mcp::tools::core::task::compact_task_notes(&*compacted, archive.path(), "cas-gh2309").unwrap();
            let compacted_notes = compacted.get("cas-gh2309").unwrap().notes;
            assert!(cas_store::task_note_markers::note_blocks(&compacted_notes).contains(&decision.as_str()));
            stale.append_note("cas-gh2309", concurrent).unwrap();

            let (receiver, receiver_sync, sender) = if compacted_peer_pulls {
                (&compacted, &compacted_sync, &stale)
            } else {
                (&stale, &stale_sync, &compacted)
            };
            let mut remote = sender.get("cas-gh2309").unwrap();
            remote.updated_at = receiver.get("cas-gh2309").unwrap().updated_at + chrono::Duration::minutes(1);
            let sent = remote.notes.clone();
            assert!(matches!(
                receiver_sync.upsert_task(&**receiver, remote, "sync-gh2309", "personal_pull"),
                Ok(UpsertResult::Updated)
            ));

            let notes = receiver.get("cas-gh2309").unwrap().notes;
            let blocks = cas_store::task_note_markers::note_blocks(&notes);
            for (i, line) in lines.iter().enumerate() {
                assert_eq!(blocks.contains(&line.as_str()), i >= 10, "bulk {i}, compacted_peer_pulls={compacted_peer_pulls}");
            }
            assert_eq!(blocks.iter().filter(|block| **block == concurrent).count(), 1);
            assert_eq!(blocks.iter().filter(|block| **block == decision.as_str()).count(), 1);
            assert_eq!(blocks.iter().filter(|block| block.contains("NOTES_COMPACTED")).count(), 1);
            assert_eq!(merge_task_notes(&notes, &sent), notes);
        }
    }

    #[test]
    fn stale_active_remote_row_cannot_resurrect_closed_task_and_is_retained_as_conflict() {
        let temp = TempDir::new().unwrap();
        let cas_dir = init_cas_dir(temp.path()).unwrap();
        let store = open_task_store(&cas_dir).unwrap();
        let queue = Arc::new(SyncQueue::open(&cas_dir).unwrap());
        queue.init().unwrap();
        let syncer = CloudSyncer::new(
            queue.clone(),
            CloudConfig::default(),
            CloudSyncerConfig::default(),
        );

        let mut local = Task::new("cas-gh451".to_string(), "closed incident".to_string());
        local.status = TaskStatus::Closed;
        local.closed_at = Some(chrono::Utc::now() - chrono::Duration::hours(2));
        local.close_reason = Some("production incident remediated".to_string());
        store.add(&local).unwrap();

        // Mirrors GH #451: a cloud row is stamped newer, but contains only an
        // active status and no authorised reopen record.
        let mut stale_remote = local.clone();
        stale_remote.status = TaskStatus::Open;
        stale_remote.closed_at = None;
        stale_remote.close_reason = None;
        stale_remote.updated_at = chrono::Utc::now();
        assert!(matches!(
            syncer.upsert_task(&*store, stale_remote, "sync-gh451", "personal_pull"),
            Ok(UpsertResult::Skipped(_))
        ));

        let retained = store.get("cas-gh451").unwrap();
        assert_eq!(retained.status, TaskStatus::Closed);
        assert_eq!(
            retained.close_reason.as_deref(),
            Some("production incident remediated")
        );
        let conflicts = queue.list_conflicts(1).unwrap();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].winner_side, "local");
        assert_eq!(conflicts[0].strategy, "terminal_status_guard");
        assert!(conflicts[0].discarded_row_json.contains("rejected_remote"));
    }

    #[test]
    fn team_remote_wins_cannot_bypass_terminal_status_guard() {
        let temp = TempDir::new().unwrap();
        let cas_dir = init_cas_dir(temp.path()).unwrap();
        let store = open_task_store(&cas_dir).unwrap();
        let queue = Arc::new(SyncQueue::open(&cas_dir).unwrap());
        queue.init().unwrap();
        let syncer = CloudSyncer::new(queue, CloudConfig::default(), CloudSyncerConfig::default());

        let mut local = Task::new("cas-team-terminal".to_string(), "closed task".to_string());
        local.status = TaskStatus::Cancelled;
        local.closed_at = Some(chrono::Utc::now() - chrono::Duration::hours(1));
        store.add(&local).unwrap();

        let mut remote = local.clone();
        remote.status = TaskStatus::InProgress;
        remote.updated_at = chrono::Utc::now();
        assert!(matches!(
            syncer.upsert_task_with_strategy(
                &*store,
                remote,
                crate::cloud::syncer::ConflictResolution::RemoteWins,
                "sync-team",
                "team_pull",
            ),
            Ok(UpsertResult::Skipped(_))
        ));
        assert_eq!(
            store.get("cas-team-terminal").unwrap().status,
            TaskStatus::Cancelled
        );
    }

    #[test]
    fn explicit_remote_reopen_applies_and_has_machine_provenance() {
        let temp = TempDir::new().unwrap();
        let cas_dir = init_cas_dir(temp.path()).unwrap();
        let store = open_task_store(&cas_dir).unwrap();
        let queue = Arc::new(SyncQueue::open(&cas_dir).unwrap());
        queue.init().unwrap();
        let syncer = CloudSyncer::new(queue, CloudConfig::default(), CloudSyncerConfig::default());

        let mut local = Task::new("cas-reopen".to_string(), "closed task".to_string());
        local.status = TaskStatus::Closed;
        local.closed_at = Some(chrono::Utc::now() - chrono::Duration::hours(1));
        local.close_reason = Some("original delivery merged".to_string());
        store.add(&local).unwrap();

        let mut remote = local.clone();
        remote.status = TaskStatus::Open;
        remote.closed_at = None;
        remote.close_reason = None;
        remote.updated_at = chrono::Utc::now() + chrono::Duration::minutes(1);
        remote.notes = format!(
            "[{}] Reopened: actor=remote-supervisor reason=regression found after deployment",
            chrono::Utc::now().format("%Y-%m-%d %H:%M")
        );
        assert!(matches!(
            syncer.upsert_task(&*store, remote, "sync-reopen", "personal_pull"),
            Ok(UpsertResult::Updated)
        ));

        let reopened = store.get("cas-reopen").unwrap();
        assert_eq!(reopened.status, TaskStatus::Open);
        assert!(reopened.notes.contains("[CAS_SYNC_STATUS]"));
        assert!(reopened.notes.contains("sync_id=sync-reopen"));
        assert!(reopened.notes.contains("source=personal_pull"));
        assert!(reopened.notes.contains("prior_status=closed"));
        assert!(
            reopened
                .notes
                .contains("prior_close_reason=original delivery merged")
        );
    }

    #[test]
    fn terminal_sync_rejects_unattributed_reopen_note() {
        let temp = TempDir::new().unwrap();
        let cas_dir = init_cas_dir(temp.path()).unwrap();
        let store = open_task_store(&cas_dir).unwrap();
        let queue = Arc::new(SyncQueue::open(&cas_dir).unwrap());
        queue.init().unwrap();
        let syncer = CloudSyncer::new(queue, CloudConfig::default(), CloudSyncerConfig::default());

        let mut local = Task::new("cas-unattributed-reopen".into(), "closed task".into());
        local.status = TaskStatus::Closed;
        local.closed_at = Some(chrono::Utc::now() - chrono::Duration::hours(1));
        store.add(&local).unwrap();

        let mut remote = local.clone();
        remote.status = TaskStatus::Open;
        remote.closed_at = None;
        remote.updated_at = chrono::Utc::now() + chrono::Duration::minutes(1);
        remote.notes = format!(
            "[{}] Reopened: regression found after deployment",
            chrono::Utc::now().format("%Y-%m-%d %H:%M")
        );

        assert!(matches!(
            syncer.upsert_task(&*store, remote, "sync-unattributed", "personal_pull"),
            Ok(UpsertResult::Skipped(_))
        ));
        assert_eq!(
            store.get("cas-unattributed-reopen").unwrap().status,
            TaskStatus::Closed,
            "sync must not accept a terminal exit lacking actor and reason"
        );
    }

    /// cas-c959: one machine closed the task. The other never applied that
    /// close, then started and parked the task again. The second case is the
    /// captured incident: an earlier refused pull had already merged the park
    /// block into the closed row's notes.
    #[test]
    fn repark_from_a_machine_that_missed_the_close_replaces_it_cas_c959() {
        use crate::mcp::tools::core::task::audit;
        use chrono::TimeZone;
        let at = |h: u32, m: u32, s: u32| chrono::Utc.with_ymd_and_hms(2026, 12, 5, h, m, s).unwrap();
        let temp = TempDir::new().unwrap();
        let cas_dir = init_cas_dir(temp.path()).unwrap();
        let store = open_task_store(&cas_dir).unwrap();
        let queue = Arc::new(SyncQueue::open(&cas_dir).unwrap());
        queue.init().unwrap();
        let syncer = CloudSyncer::new(queue, CloudConfig::default(), CloudSyncerConfig::default());
        let (close_note, park_note) = (audit::closed_note(at(0, 34, 0), "PASS delivered"), audit::parked_note(at(11, 18, 46), "MERGE REQUIRED"));

        for park_note_already_local in [false, true] {
            let (closed_anchor, parked_anchor) = ("a".repeat(40), "b".repeat(40));
            let mut closed = Task::new(format!("cas-c959-closed-{park_note_already_local}"), "closed on one machine".into());
            closed.status = TaskStatus::Closed;
            closed.assignee = Some("golden-panda-6".into());
            closed.updated_at = at(0, 34, 0);
            closed.closed_at = Some(at(0, 34, 0));
            closed.close_reason = Some("PASS delivered".into());
            closed.notes = if park_note_already_local { format!("{close_note}\n\n{park_note}") } else { close_note.clone() };
            closed.deliverables.factory_branch_anchor = Some(closed_anchor.clone());
            closed.deliverables.green_merge_commit = Some("c".repeat(40));
            store.add(&closed).unwrap();
            let stale_close = store.get(&closed.id).unwrap();

            let mut reparked = stale_close.clone();
            reparked.status = TaskStatus::AwaitingMerge;
            reparked.assignee = Some("vivid-tiger-80".into());
            reparked.updated_at = at(11, 20, 10);
            reparked.closed_at = None;
            reparked.close_reason = None;
            reparked.deliverables = Default::default();
            reparked.deliverables.record_park(Some("factory/vivid-tiger-80"), Some(&parked_anchor), Some("vivid-tiger-80"));
            reparked.notes = format!("{close_note}\n\n{park_note}");

            let applied = syncer.upsert_task_with_owner_preference(&*store, reparked, true, None, "sync-c959", "team_pull");
            assert!(matches!(applied, Ok(UpsertResult::Updated)), "the re-park never replaced the close (park note already local: {park_note_already_local})");
            let adopted = store.get(&closed.id).unwrap();
            assert_eq!(adopted.status, TaskStatus::AwaitingMerge);
            assert_eq!(adopted.assignee.as_deref(), Some("vivid-tiger-80"));
            assert_eq!(adopted.deliverables.factory_branch_anchor.as_deref(), Some(parked_anchor.as_str()));
            assert_eq!(adopted.deliverables.parked_branch.as_deref(), Some("factory/vivid-tiger-80"));
            assert!(adopted.closed_at.is_none());

            let mut replay = stale_close;
            replay.updated_at = at(11, 30, 0);
            let replayed = syncer.upsert_task_with_owner_preference(&*store, replay, true, None, "sync-replay", "team_pull");
            assert!(matches!(replayed, Ok(UpsertResult::Skipped(_))), "the stale close ended the new park");
            let kept = store.get(&closed.id).unwrap();
            assert_eq!(kept.status, TaskStatus::AwaitingMerge);
            assert_eq!(kept.deliverables.factory_branch_anchor.as_deref(), Some(parked_anchor.as_str()));
        }
    }

    #[test]
    fn all_task_upsert_routes_guard_stale_lifecycle_but_keep_body_strategy() {
        for route in 0..3 {
            let temp = TempDir::new().unwrap();
            let cas_dir = init_cas_dir(temp.path()).unwrap();
            let store = open_task_store(&cas_dir).unwrap();
            let queue = Arc::new(SyncQueue::open(&cas_dir).unwrap());
            queue.init().unwrap();
            let syncer = CloudSyncer::new(
                queue.clone(),
                CloudConfig::default(),
                CloudSyncerConfig::default(),
            );
            let mut local = Task::new("cas-86eb-paths".into(), "parked".into());
            local.status = TaskStatus::AwaitingMerge;
            local.deliverables.factory_branch_anchor = Some("a".repeat(40));
            local.deliverables.parked_branch = Some("factory/replay".into());
            store.add(&local).unwrap();
            let mut remote = local.clone();
            remote.status = TaskStatus::InProgress;
            remote.updated_at -= chrono::Duration::seconds(1);
            let outcome = match route {
                0 => syncer.upsert_owner_task(&*store, remote, "stale-owner", "team_pull"),
                1 => syncer.upsert_task(&*store, remote, "stale-personal", "personal_pull"),
                _ => syncer.upsert_task_with_strategy(
                    &*store,
                    remote,
                    ConflictResolution::RemoteWins,
                    "stale-team",
                    "team_pull",
                ),
            }
            .unwrap();
            assert!(matches!(outcome, UpsertResult::Skipped(_)));
            let retained = store.get(&local.id).unwrap();
            assert!(retained.lifecycle_matches(&local));
            assert_eq!(retained.updated_at, local.updated_at);
            let conflicts = queue.list_conflicts(10).unwrap();
            assert_eq!(conflicts.len(), 1);
            assert_eq!(conflicts[0].strategy, "task_lifecycle_guard");
            // Body resolution is still configurable; stale RemoteWins/owner
            // bodies can apply when they preserve the lifecycle exactly.
            let mut remote = local.clone();
            remote.title = "owner body update".into();
            remote.updated_at -= chrono::Duration::seconds(1);
            let outcome = match route {
                0 => syncer.upsert_owner_task(&*store, remote, "body-owner", "team_pull"),
                1 => syncer.upsert_task(&*store, remote, "body-personal", "personal_pull"),
                _ => syncer.upsert_task_with_strategy(
                    &*store,
                    remote,
                    ConflictResolution::RemoteWins,
                    "body-team",
                    "team_pull",
                ),
            }
            .unwrap();
            assert_eq!(matches!(outcome, UpsertResult::Updated), route != 1);
            assert_eq!(
                store.get(&local.id).unwrap().title,
                if route == 1 {
                    "parked"
                } else {
                    "owner body update"
                }
            );
            let mut imported = local.clone();
            imported.id = format!("imported-{route}");
            let outcome = match route {
                0 => syncer.upsert_owner_task(&*store, imported.clone(), "import-owner", "team_pull"),
                1 => syncer.upsert_task(&*store, imported.clone(), "import-personal", "personal_pull"),
                _ => syncer.upsert_task_with_strategy(&*store, imported.clone(), ConflictResolution::RemoteWins, "import-team", "team_pull"),
            }.unwrap();
            assert!(matches!(outcome, UpsertResult::Created));
            let recorded = store.get(&imported.id).unwrap();
            assert_eq!(recorded.status, TaskStatus::AwaitingMerge);
            let fields: std::collections::BTreeMap<_, _> = recorded.notes.lines().last().unwrap().split_whitespace()
                .filter_map(|word| word.split_once('=')).collect();
            assert_eq!(fields["observer_machine"], cas_types::Agent::get_or_generate_machine_id());
            assert!(chrono::DateTime::parse_from_rfc3339(fields["observed_at"]).is_ok());
            assert_eq!(fields["prior_status"], "not_present");
        }
    }
}
