use std::{path::Path, time::Instant};

use chrono::{DateTime, Utc};

use super::{
    CloudSyncer, ConflictAction, ConflictResolution, PullResponse, SyncResult, TaskStatusTransition,
    TeamPullResponse, UpsertResult,
};
use crate::{EntityType, SyncQueue};
use crate::error::CasError;
use crate::store::{
    CommitLinkStore, EventStore, FileChangeStore, PromptStore, RuleStore, SkillStore, SpecStore,
    Store, TaskStore,
};
use crate::types::{CommitLink, Entry, Event, FileChange, Prompt, Rule, Session, Skill, Spec, Task};

mod dependencies;
mod scope;
mod tasks;

pub use scope::{
    SyncWarningSummary, collect_sync_warnings, contains_proposal_provenance_marker,
    deserialize_pulled_entity, entity_matches_project, record_pulled_accepted_proposal,
    render_task_proposal_provenance, take_rendered_provenance, task_dependency_matches_project,
};
pub use tasks::{
    TaskLifecycleConflict, lifecycle_audit_note, merge_task_notes, parked_retarget_projection,
    peer_park_projection,
};

use super::entry_identity::saved_entry_payload;
use scope::{
    project_ids_match, pull_scope_rejection, pull_wire_id, record_project_warning, row_origin_project,
};
use tasks::{
    is_web_close_tombstone, reconcile_web_close, select_owner_task_rows, task_wire_is_owner,
    without_apply_clock,
};

#[derive(Default)]
pub struct TaskProofs {
    pub published: Vec<String>,
    pub qa_receipts: Vec<String>,
}

/// Host integrations for pulling task evidence and verifying parked branches.
pub trait PullHooks: Sync {
    fn take_task_proofs(&self, _task: &mut Task) -> TaskProofs {
        TaskProofs::default()
    }

    fn restore_task_qa(
        &self,
        _root: Option<&Path>,
        _store: &dyn TaskStore,
        _local: &Task,
        _remote: &Task,
        _receipts: &[String],
    ) -> Result<(), CasError> {
        Ok(())
    }

    fn verify_live_parked_source(&self, _root: &Path, _task: &Task) -> anyhow::Result<()> {
        anyhow::bail!("No host verifier for the parked source")
    }
}

impl PullHooks for () {}

/// Path of the cloud sync pull endpoint.
///
/// Single source of truth: this is the only place in shipped source where the
/// pull path literal is written. Every production caller must build its URL
/// through [`build_scoped_pull_url`], which is what keeps the pull scoped to
/// the current project (cas-2eb3 / cas-ed15).
pub const PULL_PATH: &str = "/api/sync/pull";

/// Build a project-scoped `/api/sync/pull` URL, **failing closed** when the
/// supplied project scope cannot be resolved. The resolver parameter is kept
/// as a small test seam for the unresolvable (`None`) branch.
pub fn build_scoped_pull_url_with(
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
    let entity_id = &*pull_wire_id(raw);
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
        crate::wire_revision(raw),
    )?;
    if entity_type == EntityType::Task.as_str() && entity_id != "<missing-id>" {
        queue.quarantine_row(EntityType::Task.as_str(), entity_id, reason)?;
    }
    Ok(())
}

/// The error for a pulled row whose upsert failed. The saved position still
/// moves past the row, so this line is what tells the user which row it was.
fn unsaved_row_error(kind: &str, id: &str, error: &dyn std::fmt::Display) -> String {
    format!(
        "{kind} error: {id}: {error}\n      Cassy could not confirm that it was saved. \
         `cas cloud pull --full` asks for it again, but can replace local edits that Cloud \
         does not have. Copy those edits first."
    )
}

/// Whether the row's own `origin_project` is this project.
fn is_ours(row_origin: Option<&str>, current_project_id: &str) -> bool {
    row_origin.is_some_and(|origin| project_ids_match(origin, current_project_id))
}

/// How [`name_unsaved_row`] calls a row that carries a Cloud revision.
fn row_kind(entity: EntityType) -> &'static str {
    match entity {
        EntityType::Entry => "Entry",
        EntityType::Task => "Task",
        EntityType::Rule => "Rule",
        EntityType::Skill => "Skill",
        other => other.as_str(),
    }
}

/// Name a pulled row that failed and let the pull go on to the next one. A
/// busy database ends the pull instead, before its position moves.
fn name_unsaved_row(
    result: &mut SyncResult,
    kind: &str,
    id: &str,
    error: CasError,
) -> Result<(), CasError> {
    if error.is_busy() {
        return Err(error);
    }
    result.errors.push(unsaved_row_error(kind, id, &error));
    Ok(())
}

/// Read a local row, or `None` when it cannot be read. A busy database is
/// neither: taken for a missing row, it drops what the pull was about to do.
fn unless_busy<T>(read: cas_store::Result<T>) -> Result<Option<T>, CasError> {
    match read.map_err(CasError::from) {
        Err(error) if error.is_busy() => Err(error),
        read => Ok(read.ok()),
    }
}

/// Run a pull again when another process holds the write lock past the
/// connection's own busy wait (cas-581f). Applying a row twice is a no-op and
/// the position only moves once a pass completes, so a repeat is safe. Events
/// would be stored twice, so from there on a busy row is reported instead.
fn retry_busy(
    mut pull: impl FnMut() -> Result<SyncResult, CasError>,
) -> Result<SyncResult, CasError> {
    const BUSY_BACKOFF_MS: [u64; 3] = [500, 1_000, 2_000];
    let mut retries = BUSY_BACKOFF_MS.into_iter();
    loop {
        match pull() {
            Err(error) if error.is_busy() => {
                // A thread under a store wait budget never sleeps past it.
                let Some(sleep) = retries.next().and_then(|ms| {
                    cas_store::wait_budget::clamp_wait(std::time::Duration::from_millis(ms))
                }) else {
                    return Err(error);
                };
                tracing::warn!("[Cassy sync] pull hit a locked database, retrying: {error}");
                std::thread::sleep(sleep);
            }
            finished => return finished,
        }
    }
}

/// The error for a pulled event that was not stored. Events have no identity
/// the local store could match, so asking again also repeats the stored ones.
fn unsaved_event_error(id: i64, error: &dyn std::fmt::Display) -> String {
    format!(
        "Event error: {id}: {error}\n      Cassy could not confirm that it was saved. \
         `cas cloud pull --full` asks for it again, but imports the events already here a \
         second time and can replace local edits that Cloud does not have. Copy those edits first."
    )
}

/// Metadata key of a team scope's last completed pull (cas-53d5).
fn team_pull_watermark_key(team_id: &str, project_id: &str) -> String {
    format!("last_team_pull_at_{team_id}_{project_id}")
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

fn revision_reconciliation_required(entity: &str, id: &str) -> String {
    format!("revision_reconciliation_required: {entity} {id}; inspect cas cloud conflicts --json and cas cloud queue --verbose; resolve the lifecycle or missing Cloud row before retrying")
}

impl CloudSyncer {
    /// Fetch the cloud's complete dependency-edge set for this project.
    ///
    /// `types=task_dependencies` (the plural wire key) with no `since` is the
    /// only supported full-snapshot request; the cloud has no `full=1` flag and
    /// no per-entity count/hash endpoint to diff against instead.
    pub fn fetch_dependency_snapshot(
        &self,
        team_id: Option<&str>,
        project_id: &str,
    ) -> Result<Vec<serde_json::Value>, CasError> {
        self.fetch_collection_snapshot(team_id, project_id, "task_dependencies", None)
    }
    pub fn fetch_task_snapshot(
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
    pub fn fetch_changes_since_last_pull(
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

    /// Create a pulled entry, rule or skill, first recording a row with no
    /// `origin_project` as not authored here (cas-3a90, GH #909).
    ///
    /// Such a row can only be attributed by the project scope field, which
    /// echoes the request, so pushes must never publish it under this project.
    /// The marker goes first (cas-575b): without it the row is not created, so
    /// no row is ever left publishable by a failed marker. If the row fails,
    /// the marker this call added is taken back, because a rule created here
    /// later can be given the same id. If that fails too, the error says so.
    ///
    /// Another pull may create the same row at the same time. A marker is not
    /// taken back from a row that exists, and is recorded again after the row,
    /// in case the other pull took it back before this one saved the row.
    fn create_pulled_row(
        &self,
        entity_type: EntityType,
        entity_id: &str,
        row_origin: Option<&str>,
        add: impl FnOnce() -> cas_store::Result<()>,
    ) -> Result<(), CasError> {
        if row_origin.is_some() {
            return Ok(add()?);
        }
        let mark = || {
            self.queue.record_unauthored_pull(
                entity_type.as_str(),
                entity_id,
                "pulled without origin_project; the project scope echoes the request",
            )
        };
        let marked = mark()?;
        let Err(error) = add() else {
            return mark().map(drop).map_err(|marker| {
                CasError::Other(format!(
                    "could not confirm that it is marked as not authored here, so an edit to it \
                     may be pushed as this project's: {marker}"
                ))
            });
        };
        let error = CasError::from(error);
        if marked && let Err(marker) = self.queue.take_back_unauthored_pull(entity_type, entity_id) {
            // A repeated pull uses the marker again.
            if error.is_busy() {
                return Err(error);
            }
            return Err(CasError::Other(format!(
                "{error}; it is still marked as not authored here, so edits to it are not \
                 pushed: {marker}"
            )));
        }
        Err(error)
    }

    /// Settle a saved row whose store is outside `cas.db` (Markdown files), so
    /// [`SyncQueue::pulled_row_step`] could not run with the save.
    fn settle_saved_row(
        &self,
        entity_type: EntityType,
        entity_id: &str,
        revision: Option<i64>,
        ours: bool,
        result: &mut SyncResult,
    ) -> Result<(), CasError> {
        let settle = || {
            if ours {
                self.queue.forget_unauthored_pull(entity_type.as_str(), entity_id)?;
            }
            match revision {
                Some(revision) => self.queue.record_revision(entity_type, entity_id, revision),
                None => Ok(()),
            }
        };
        settle().or_else(|error| name_unsaved_row(result, row_kind(entity_type), entity_id, error))
    }

    /// A pulled revision authorizes a retry only with the reconciled local
    /// body, never with the old serialized queue entry. Unsafe skips remain
    /// visible conflicts; they do not silently consume the retry budget.
    /// `rebase`: see [`SyncQueue::reconcile_pulled_revision`]. A failure is
    /// handled by [`name_unsaved_row`].
    #[allow(clippy::too_many_arguments)]
    fn settle_pulled_revision(
        &self,
        entity: EntityType,
        id: &str,
        revision: Option<i64>,
        outcome: &Result<UpsertResult, CasError>,
        can_reconcile_skip: bool,
        rebase: bool,
        read_payload: impl FnMut(Option<&str>) -> Result<String, CasError>,
        result: &mut SyncResult,
    ) -> Result<(), CasError> {
        let Some(revision) = revision else { return Ok(()) };
        let settlement = match outcome {
            Ok(UpsertResult::Created | UpsertResult::Updated) => true,
            Ok(UpsertResult::Skipped(_)) => can_reconcile_skip,
            Err(_) => false,
        };
        let settled = if settlement {
            self.queue.reconcile_pulled_revision(
                entity, id, revision, self.config.max_retries, rebase, read_payload,
            )
        } else {
            self.queue.park_revision_conflicts(entity, id, self.config.max_retries)
                .map(|count| {
                    if count > 0 {
                        result.errors.push(revision_reconciliation_required(entity.as_str(), id));
                    }
                })
        };
        settled.or_else(|error| name_unsaved_row(result, row_kind(entity), id, error))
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
    pub fn pull_raw(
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
        match crate::refresh_project_alias_record(
            &cas_root,
            &self.cloud_config.endpoint,
            token,
            &project_id,
            team_id.as_deref(),
            self.config.timeout,
        ) {
            Ok(aliases) if !aliases.is_empty() => {
                crate::invalidate_cached_project_alias_class();
                tracing::debug!(
                    "[Cassy sync] project `{project_id}` has {} registered alias(es): {}",
                    aliases.len(),
                    aliases.join(", ")
                );
            }
            Ok(_) => crate::invalidate_cached_project_alias_class(),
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
        retry_busy(|| {
            self.pull_once(
                store, task_store, rule_store, skill_store, spec_store, event_store,
                prompt_store, file_change_store, commit_link_store,
            )
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn pull_once(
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
        let started_from = self.queue.get_metadata("last_pull_at")?;
        let mut since = started_from.clone();
        if self.queue.revision_conflicts(EntityType::Task, None, &self.personal_push_project_id()?, self.config.max_retries)?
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
            let entry_revision = crate::wire_revision(&raw_entry);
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
            let wire_id = remote_entry.id.clone();
            let remote_entry = match self.prepare_pulled_entry(
                store,
                remote_entry,
                remote_updated_at,
                current_project_id,
                None,
                row_origin.as_deref(),
            ) {
                Ok(entry) => entry,
                Err(e) => {
                    name_unsaved_row(&mut result, "Entry", &wire_id, e)?;
                    continue;
                }
            };
            let remote_entry_id = remote_entry.id.clone();
            let ours = is_ours(row_origin.as_deref(), current_project_id);
            // Its revision is settled below, for a skipped row too.
            let saving = store.with_commit_step(
                &self.queue.db_path(),
                SyncQueue::pulled_row_step(EntityType::Entry, None, ours),
            );
            let entry_outcome = self.upsert_entry_lww(
                saving.as_deref().unwrap_or(store),
                remote_entry,
                remote_updated_at,
                row_origin.as_deref(),
                &mut result.memory_fold_conflicts,
            );
            if entry_revision_id.as_deref() == Some(remote_entry_id.as_str()) {
                self.settle_pulled_revision(
                    EntityType::Entry, &remote_entry_id, entry_revision, &entry_outcome,
                    ours && !result.memory_fold_conflicts.contains(&remote_entry_id),
                    false,
                    |_| saved_entry_payload(store, &remote_entry_id),
                    &mut result,
                )?;
            }
            match entry_outcome {
                Ok(UpsertResult::Created | UpsertResult::Updated) => {
                    result.pulled_entries += 1;
                    if saving.is_none() {
                        self.settle_saved_row(
                            EntityType::Entry, &remote_entry_id, None, ours, &mut result,
                        )?;
                    }
                }
                Ok(UpsertResult::Skipped(_)) => {
                    result.record_local_conflict();
                }
                Err(e) => name_unsaved_row(&mut result, "Entry", entry_revision_id.as_deref().unwrap_or(&remote_entry_id), e)?,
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
            if quarantined_task_ids.contains(&*pull_wire_id(&raw_task)) {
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
            let task_revision = crate::wire_revision(&raw_task);
            if let Some(id) = raw_task.get("id").and_then(serde_json::Value::as_str) {
                self.note_incoming_revision(EntityType::Task, id, &raw_task);
            }
            if let Some(cas_root) = self.push_cas_root.as_deref() {
                record_pulled_accepted_proposal(cas_root, &raw_task, &current_project_id)?;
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
            let proofs = self.pull_hooks.take_task_proofs(&mut remote_task);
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
            if self.park_task_id_clash(task_store, &raw_task_for_parking, &remote_task, current_project_id)? {
                continue;
            }
            let incoming_is_owner = remote_task
                .origin_project
                .as_deref()
                .is_some_and(|origin| project_ids_match(origin, &current_project_id));
            let previous_status = unless_busy(task_store.get(&remote_task.id))?.map(|task| task.status);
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
            let mut busy = None;
            without_apply_clock(task_store, &remote_task.id, || {
                if task_outcome.is_ok() {
                    if let Err(error) = self.restore_task_proofs(
                        self.push_cas_root.as_deref(),
                        task_store,
                        &remote_task,
                        incoming_is_owner,
                        &proofs,
                    ) {
                        task_proofs_restored = false;
                        if error.is_busy() {
                            busy = Some(error);
                        } else {
                            // A rejected proof stays rejected without discarding other
                            // task rows in this authenticated incremental batch.
                            result.errors.push(format!(
                                "task {} proof restore: {error}\n      The task was saved without \
                                 this proof. `cas cloud pull --full` asks for it again, but can \
                                 replace local edits that Cloud does not have. Copy those edits first.",
                                remote_task.id
                            ));
                        }
                    }
                }
                // A repeated pull finds the task saved and skips this note.
                if matches!(task_outcome, Ok(UpsertResult::Created | UpsertResult::Updated))
                    && let Some(block) = trusted_provenance.as_deref()
                {
                    task_store.append_trusted_note(&remote_task.id, block)?;
                }
                busy.map_or(Ok(()), Err)
            })?;
            if task_outcome.is_ok() && task_proofs_restored {
                match self.settle_task_revision(task_store, &remote_task, task_revision,
                    &task_outcome, incoming_is_owner, &task_sync_id, "personal_pull", &mut result)
                {
                    Ok(Some(applied)) => task_outcome = Ok(applied),
                    Ok(None) => {}
                    Err(e) => name_unsaved_row(&mut result, "Task", &remote_task.id, e)?,
                }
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
                Err(e) => name_unsaved_row(&mut result, "Task", &remote_task.id, e)?,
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
            let rule_revision = crate::wire_revision(&raw_rule);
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
            let ours = is_ours(row_origin.as_deref(), current_project_id);
            let saving = rule_store.with_commit_step(
                &self.queue.db_path(),
                SyncQueue::pulled_row_step(EntityType::Rule, rule_revision, ours),
            );
            let store = saving.as_deref().unwrap_or(rule_store);
            match self.upsert_rule(store, remote_rule, row_origin.as_deref()) {
                Ok(UpsertResult::Created | UpsertResult::Updated) => {
                    result.pulled_rules += 1;
                    if saving.is_none() {
                        self.settle_saved_row(
                            EntityType::Rule, &remote_rule_id, rule_revision, ours, &mut result,
                        )?;
                    }
                }
                Ok(UpsertResult::Skipped(_)) => {
                    result.record_local_conflict();
                }
                Err(e) => name_unsaved_row(&mut result, "Rule", &remote_rule_id, e)?,
            }
        }

        // Process skills
        for raw_skill in body.skills.unwrap_or_default() {
            if !entity_matches_project(&raw_skill, &current_project_id, "skill") {
                continue;
            }
            let skill_revision = crate::wire_revision(&raw_skill);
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
            let ours = is_ours(row_origin.as_deref(), current_project_id);
            let saving = skill_store.with_commit_step(
                &self.queue.db_path(),
                SyncQueue::pulled_row_step(EntityType::Skill, skill_revision, ours),
            );
            let store = saving.as_deref().unwrap_or(skill_store);
            match self.upsert_skill(store, remote_skill, row_origin.as_deref()) {
                Ok(UpsertResult::Created | UpsertResult::Updated) => {
                    result.pulled_skills += 1;
                    if saving.is_none() {
                        self.settle_saved_row(
                            EntityType::Skill, &remote_skill_id, skill_revision, ours, &mut result,
                        )?;
                    }
                }
                Ok(UpsertResult::Skipped(_)) => {
                    result.record_local_conflict();
                }
                Err(e) => name_unsaved_row(&mut result, "Skill", &remote_skill_id, e)?,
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
            let remote_spec_id = remote_spec.id.clone();
            match self.upsert_spec(spec_store, remote_spec) {
                Ok(UpsertResult::Created) | Ok(UpsertResult::Updated) => {
                    result.pulled_specs += 1;
                }
                Ok(UpsertResult::Skipped(_)) => {
                    result.record_local_conflict();
                }
                Err(e) => name_unsaved_row(&mut result, "Spec", &remote_spec_id, e)?,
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
                Err(e) => result.errors.push(unsaved_event_error(remote_event.id, &e)),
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
                    Err(e) => result.errors.push(unsaved_row_error("Prompt", &remote_prompt.id, &e)),
                },
                Err(e) => result.errors.push(unsaved_row_error("Prompt lookup", &remote_prompt.id, &e)),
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
                    Err(e) => result.errors.push(unsaved_row_error("FileChange", &remote_fc.id, &e)),
                },
                Err(e) => result.errors.push(unsaved_row_error("FileChange lookup", &remote_fc.id, &e)),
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
                    Err(e) => result.errors.push(unsaved_row_error("CommitLink", &remote_cl.commit_hash, &e)),
                },
                Err(e) => result.errors.push(unsaved_row_error("CommitLink lookup", &remote_cl.commit_hash, &e)),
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
        if (started_from.is_some()
            || result.total_pulled() > 0
            || result.conflicts_resolved > 0
            || result.healed_task_dependencies_to_cloud > 0)
            && let Some(pulled_at) = body.pulled_at
            && let Err(error) =
                self.queue.save_pull_position("last_pull_at", started_from.as_deref(), &pulled_at)
        {
            result.errors.push(format!(
                "Could not save the pull position: {error}. The next pull asks for these rows \
                 again and imports their events a second time."
            ));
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

    fn upsert_rule(
        &self,
        store: &dyn RuleStore,
        rule: Rule,
        row_origin: Option<&str>,
    ) -> Result<UpsertResult, CasError> {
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
                self.create_pulled_row(EntityType::Rule, &rule.id, row_origin, || store.add(&rule))?;
                Ok(UpsertResult::Created)
            }
            Err(e) => Err(e.into()),
        }
    }

    fn upsert_skill(
        &self,
        store: &dyn SkillStore,
        skill: Skill,
        row_origin: Option<&str>,
    ) -> Result<UpsertResult, CasError> {
        match store.get(&skill.id) {
            Ok(local) => {
                if self.remote_supersedes_local(
                    EntityType::Skill,
                    &skill.id,
                    local.updated_at,
                    skill.updated_at,
                )? {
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
                self.create_pulled_row(EntityType::Skill, &skill.id, row_origin, || store.add(&skill))?;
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
        row_origin: Option<&str>,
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
            let created = self.create_pulled_row(EntityType::Entry, &entry.id, row_origin, || {
                store.add(&entry)
            });
            return match created {
                Ok(()) => Ok(UpsertResult::Created),
                // A concurrent local write can win the get→add race. Resolve
                // that row through the same LWW path instead of surfacing a
                // duplicate-key warning for an otherwise healthy pull.
                Err(CasError::StoreErr(cas_store::StoreError::EntryExists(_))) => {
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
        let local_time = store.conflict_timestamp(&local)?;
        let action = self.resolve_conflict(
            "entry",
            &remote.id,
            local_time,
            remote_updated_at,
            ConflictResolution::KeepRecent,
        )?;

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
                        .is_unauthored_pull(EntityType::Rule.as_str(), &rule.id)?
                {
                    self.keep_local_rule_over_unattributed_row(&rule)?;
                    return Ok(UpsertResult::Skipped("local_conflict"));
                }
                let local_time = local.last_accessed.unwrap_or(local.created);
                let remote_time = rule.last_accessed.unwrap_or(rule.created);

                let action =
                    self.resolve_conflict("rule", &rule.id, local_time, remote_time, strategy)?;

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
                self.create_pulled_row(EntityType::Rule, &rule.id, row_origin, || store.add(&rule))?;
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
        row_origin: Option<&str>,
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
                )?;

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
                self.create_pulled_row(EntityType::Skill, &skill.id, row_origin, || store.add(&skill))?;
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
            Ok(outcome) => outcome.transfer_counts(),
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
    pub fn pull_team(
        &self,
        team_id: &str,
        project_id: &str,
        store: &dyn Store,
        task_store: &dyn TaskStore,
        rule_store: &dyn RuleStore,
        skill_store: &dyn SkillStore,
    ) -> Result<SyncResult, CasError> {
        retry_busy(|| {
            self.pull_team_once(team_id, project_id, store, task_store, rule_store, skill_store)
        })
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
            && crate::normalized_git_remote_for_push(cas_root).is_some()
        {
            let resolved = crate::resolve_canonical_id_for_sync(cas_root)?;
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
        let started_from = self.queue.get_metadata(&since_key)?;
        let mut since = started_from.clone();
        if self.queue.revision_conflicts(EntityType::Task, Some(team_id), project_id, self.config.max_retries)?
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
            self.apply_team_entry(raw_entry, store, team_id, current_project_id, false, &mut result)?;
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
            .filter(|raw| !quarantined_task_ids.contains(&*pull_wire_id(raw)))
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
                record_pulled_accepted_proposal(cas_root, &raw_task, current_project_id)?;
            }
            let rendered_from_provenance = render_task_proposal_provenance(&mut raw_task);
            let wire_is_owner = task_wire_is_owner(&raw_task);
            let team_task_revision = crate::wire_revision(&raw_task);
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
            let proofs = self.pull_hooks.take_task_proofs(&mut remote_task);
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
            if self.park_task_id_clash(task_store, &raw_task_for_parking, &remote_task, current_project_id)? {
                continue;
            }
            let incoming_is_owner = wire_is_owner
                || remote_task
                    .origin_project
                    .as_deref()
                    .is_some_and(|origin| project_ids_match(origin, current_project_id));
            let previous_status = unless_busy(task_store.get(&remote_task.id))?.map(|task| task.status);
            let mut task_outcome = self.upsert_task_with_owner_preference(
                task_store,
                remote_task.clone(),
                incoming_is_owner,
                Some(strategy),
                &task_sync_id,
                "team_pull",
            );
            let mut task_proofs_restored = true;
            let mut busy = None;
            without_apply_clock(task_store, &remote_task.id, || {
                if task_outcome.is_ok() {
                    if let Err(error) = self.restore_task_proofs(
                        self.push_cas_root.as_deref(),
                        task_store,
                        &remote_task,
                        incoming_is_owner,
                        &proofs,
                    ) {
                        task_proofs_restored = false;
                        if error.is_busy() {
                            busy = Some(error);
                        } else {
                            // A rejected proof stays rejected without discarding other
                            // task rows in this authenticated incremental batch.
                            result.errors.push(format!(
                                "task {} proof restore: {error}\n      The task was saved without \
                                 this proof. `cas cloud pull --full` asks for it again, but can \
                                 replace local edits that Cloud does not have. Copy those edits first.",
                                remote_task.id
                            ));
                        }
                    }
                }
                // A repeated pull finds the task saved and skips this note.
                if matches!(task_outcome, Ok(UpsertResult::Created | UpsertResult::Updated))
                    && let Some(block) = trusted_provenance.as_deref()
                {
                    task_store.append_trusted_note(&remote_task.id, block)?;
                }
                busy.map_or(Ok(()), Err)
            })?;
            if task_outcome.is_ok() && task_proofs_restored {
                match self.settle_task_revision(task_store, &remote_task, team_task_revision,
                    &task_outcome, incoming_is_owner, &task_sync_id, "team_pull", &mut result)
                {
                    Ok(Some(applied)) => task_outcome = Ok(applied),
                    Ok(None) => {}
                    Err(e) => name_unsaved_row(&mut result, "Task", &remote_task.id, e)?,
                }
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
                Err(e) => name_unsaved_row(&mut result, "Task", &remote_task.id, e)?,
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
            let rule_revision = crate::wire_revision(&raw_rule);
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
            let ours = is_ours(row_origin.as_deref(), current_project_id);
            let saving = rule_store.with_commit_step(
                &self.queue.db_path(),
                SyncQueue::pulled_row_step(EntityType::Rule, rule_revision, ours),
            );
            let store = saving.as_deref().unwrap_or(rule_store);
            match self.upsert_rule_with_strategy(
                store,
                remote_rule,
                row_origin.as_deref(),
                strategy,
            ) {
                Ok(UpsertResult::Created | UpsertResult::Updated) => {
                    result.pulled_rules += 1;
                    if saving.is_none() {
                        self.settle_saved_row(
                            EntityType::Rule, &remote_rule_id, rule_revision, ours, &mut result,
                        )?;
                    }
                }
                Ok(UpsertResult::Skipped(_)) => {
                    result.record_local_conflict();
                }
                Err(e) => name_unsaved_row(&mut result, "Rule", &remote_rule_id, e)?,
            }
        }

        // Process skills
        for raw_skill in body.skills.unwrap_or_default() {
            if !entity_matches_project(&raw_skill, &current_project_id, "skill") {
                continue;
            }
            let skill_revision = crate::wire_revision(&raw_skill);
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
            let ours = is_ours(row_origin.as_deref(), current_project_id);
            let saving = skill_store.with_commit_step(
                &self.queue.db_path(),
                SyncQueue::pulled_row_step(EntityType::Skill, skill_revision, ours),
            );
            let store = saving.as_deref().unwrap_or(skill_store);
            match self.upsert_skill_with_strategy(
                store,
                remote_skill,
                row_origin.as_deref(),
                strategy,
            ) {
                Ok(UpsertResult::Created | UpsertResult::Updated) => {
                    result.pulled_skills += 1;
                    if saving.is_none() {
                        self.settle_saved_row(
                            EntityType::Skill, &remote_skill_id, skill_revision, ours, &mut result,
                        )?;
                    }
                }
                Ok(UpsertResult::Skipped(_)) => {
                    result.record_local_conflict();
                }
                Err(e) => name_unsaved_row(&mut result, "Skill", &remote_skill_id, e)?,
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
            match self.queue.save_pull_position(&since_key, started_from.as_deref(), &pulled_at) {
                Ok(()) => {
                    if reconsider {
                        let _ = self.queue.set_metadata(&reconsidered_key, "1");
                    }
                    let legacy_key = format!("last_team_pull_at_{team_id}");
                    let _ = self.queue.delete_metadata(&legacy_key);
                }
                Err(error) => result.errors.push(format!(
                    "Could not save the team pull position: {error}. The next pull asks for \
                     these rows again."
                )),
            }
        }

        // The position has moved. An Err from here on would drop every error
        // collected above, and a busy one would restart the pull past the rows
        // they name.
        if let Err(error) = self.recover_team_entry_conflicts(team_id, project_id, store, &mut result)
        {
            result.errors.push(format!(
                "Rejected team entries were not all reconciled: {error}; inspect cas cloud queue --verbose"
            ));
        }
        for conflict in self.take_conflict_log() {
            result.record_conflict_detail(conflict);
        }
        if let Err(error) =
            self.report_task_revision_conflicts(Some(team_id), project_id, &mut result)
        {
            result.errors.push(format!(
                "Could not list the rejected task writes: {error}; inspect cas cloud queue --verbose"
            ));
        }
        if let Err(error) = self.report_guarded_peer_closes(task_store, &mut result) {
            result
                .errors
                .push(format!("Could not report guarded peer closes: {error}"));
        }
        result.duration_ms = start.elapsed().as_millis() as u64;
        Ok(result)
    }

    /// Apply one team entry row. `rebase` marks a fresh scoped read of a row
    /// whose queued base Cloud refuted while this ledger holds a higher one:
    /// that base proves nothing about which body is newer, so the merge falls
    /// back to timestamps and the read's revision becomes the base.
    fn apply_team_entry(
        &self,
        raw_entry: serde_json::Value,
        store: &dyn Store,
        team_id: &str,
        current_project_id: &str,
        rebase: bool,
        result: &mut SyncResult,
    ) -> Result<(), CasError> {
        if !entity_matches_project(&raw_entry, current_project_id, "entry") {
            return Ok(());
        }
        let remote_updated_at = pulled_entry_updated_at(&raw_entry);
        let row_origin = row_origin_project(&raw_entry).map(str::to_owned);
        let entry_revision = crate::wire_revision(&raw_entry);
        let entry_revision_id = raw_entry
            .get("id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        if let Some(id) = &entry_revision_id {
            if rebase {
                if let Ok(mut revisions) = self.incoming_revisions.lock() {
                    revisions.remove(&(EntityType::Entry.as_str().to_string(), id.clone()));
                }
            } else {
                self.note_incoming_revision(EntityType::Entry, id, &raw_entry);
            }
        }
        let remote_entry: Entry = match deserialize_pulled_entity(raw_entry, "entry") {
            Ok(e) => e,
            Err(e) => {
                result.errors.push(e);
                return Ok(());
            }
        };
        let remote_updated_at = remote_updated_at
            .unwrap_or_else(|| remote_entry.last_accessed.unwrap_or(remote_entry.created));
        let wire_id = remote_entry.id.clone();
        let remote_entry = match self.prepare_pulled_entry(
            store,
            remote_entry,
            remote_updated_at,
            current_project_id,
            Some(team_id),
            row_origin.as_deref(),
        ) {
            Ok(entry) => entry,
            Err(e) => return name_unsaved_row(result, "Entry", &wire_id, e),
        };
        let remote_entry_id = remote_entry.id.clone();
        let ours = is_ours(row_origin.as_deref(), current_project_id);
        // Its revision is settled below, for a skipped row too.
        let saving = store.with_commit_step(
            &self.queue.db_path(),
            SyncQueue::pulled_row_step(EntityType::Entry, None, ours),
        );
        let entry_outcome = self.upsert_entry_lww(
            saving.as_deref().unwrap_or(store),
            remote_entry,
            remote_updated_at,
            row_origin.as_deref(),
            &mut result.memory_fold_conflicts,
        );
        if entry_revision_id.as_deref() == Some(remote_entry_id.as_str()) {
            self.settle_pulled_revision(
                EntityType::Entry, &remote_entry_id, entry_revision, &entry_outcome,
                ours && !result.memory_fold_conflicts.contains(&remote_entry_id),
                rebase,
                |_| saved_entry_payload(store, &remote_entry_id),
                result,
            )?;
        }
        match entry_outcome {
            Ok(UpsertResult::Created | UpsertResult::Updated) => {
                result.pulled_entries += 1;
                if saving.is_none() {
                    self.settle_saved_row(
                        EntityType::Entry, &remote_entry_id, None, ours, result,
                    )?;
                }
            }
            Ok(UpsertResult::Skipped(_)) => {
                result.record_local_conflict();
            }
            Err(e) => name_unsaved_row(result, "Entry", entry_revision_id.as_deref().unwrap_or(&remote_entry_id), e)?,
        }
        Ok(())
    }

    /// GH #2920: Cloud rejected these team entry writes as revision conflicts,
    /// but the incremental cursor can already be past their rows, so every
    /// pull answers "nothing newer". Read this project's team entries once
    /// without `since` and settle only the rejected IDs. The read is partial
    /// (entries only), so it never moves a pull watermark. A row Cloud omits
    /// (`omitted_rows`), no longer returns, or sends without a revision stays
    /// parked and reported, as does any row the merge could not settle.
    fn recover_team_entry_conflicts(
        &self,
        team_id: &str,
        project_id: &str,
        store: &dyn Store,
        result: &mut SyncResult,
    ) -> Result<(), CasError> {
        let max_retries = self.config.max_retries;
        let replay: std::collections::HashSet<String> = self
            .queue
            .revision_conflicts(EntityType::Entry, Some(team_id), project_id, max_retries)?
            .into_iter()
            .filter_map(|(id, replay)| replay.then_some(id))
            .collect();
        if !replay.is_empty() {
            match self.fetch_collection_snapshot(Some(team_id), project_id, "entries", None) {
                Ok(rows) => {
                    for raw in rows {
                        let Some(id) = raw.get("id").and_then(serde_json::Value::as_str) else {
                            continue;
                        };
                        let Some(revision) = crate::wire_revision(&raw) else {
                            continue;
                        };
                        if !replay.contains(id) {
                            continue;
                        }
                        let id = id.to_owned();
                        let applied = self.queue.revision(EntityType::Entry, &id).and_then(|base| {
                            let rebase = base.is_some_and(|base| base > revision);
                            self.apply_team_entry(raw, store, team_id, project_id, rebase, result)
                        });
                        if let Err(error) = applied {
                            result.errors.push(unsaved_row_error("Entry", &id, &error));
                        }
                    }
                }
                Err(error) => result
                    .errors
                    .push(format!("Team entry revision recovery could not read Cloud: {error}")),
            }
        }
        for (id, _) in self
            .queue
            .revision_conflicts(EntityType::Entry, Some(team_id), project_id, max_retries)?
        {
            self.queue.park_revision_conflicts(EntityType::Entry, &id, max_retries)?;
            let diagnostic = revision_reconciliation_required(EntityType::Entry.as_str(), &id);
            if !result.errors.contains(&diagnostic) {
                result.errors.push(diagnostic);
            }
        }
        Ok(())
    }
}
