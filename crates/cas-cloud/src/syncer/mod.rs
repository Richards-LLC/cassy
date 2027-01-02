//! Cloud synchronization logic
//!
//! Handles pushing queued changes to cloud and pulling updates from cloud.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::{CloudConfig, EntityType, SyncQueue};
use crate::error::CasError;
use crate::types::{Entry, Rule, Skill};

mod knowledge;
mod memory;
pub use memory::{MemoryChange, MemoryMutation, MemoryMutationOutcome, MemorySyncOutcome, VersionedMemorySync};
mod entry_identity;
pub use knowledge::{
    KNOWLEDGE_ENTITY, KnowledgePageRecord, KnowledgePullReport, knowledge_share_scope,
};
pub mod pull;
pub use pull::{
    PullOutcome, PullPreview, PullPreviewCopy, PullPreviewRow, PullStores,
    SyncWarningSummary, collect_sync_warnings, entity_matches_project,
    contains_proposal_provenance_marker, record_pulled_accepted_proposal,
    render_task_proposal_provenance, take_rendered_provenance,
};
mod push;
pub use push::{publish_task, set_client_build};
pub mod quality_events;
mod team_push;

#[cfg(test)]
mod tests;
/// Memory sync fixtures, shared with the CLI's sync integration tests.
#[cfg(any(test, feature = "test-support"))]
pub use memory::tests as memory_fixtures;
/// Task pull fixtures, shared with the CLI's sync integration tests.
#[cfg(any(test, feature = "test-support"))]
#[path = "tests/fixtures.rs"]
pub mod task_fixtures;
#[cfg(test)]
mod entry_collision_tests;

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct PushBacklog {
    /// Rows still eligible for a push attempt.
    pub pending: usize,
    /// Rows retained after reaching the retry limit (including parked rows).
    pub failed: usize,
    /// Operator-facing diagnostics from retained failed rows.
    pub failed_errors: Vec<String>,
    /// Terminal rows the cloud explicitly rejected, grouped by its reason.
    /// These are a subset of `failed`: the remainder are transport or payload
    /// failures that never received a per-row verdict.
    pub rejected_by_reason: BTreeMap<String, usize>,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct SyncResult {
    /// Number of entries pushed
    pub pushed_entries: usize,
    /// Number of tasks pushed
    pub pushed_tasks: usize,
    /// Number of rules pushed
    pub pushed_rules: usize,
    /// Number of skills pushed
    pub pushed_skills: usize,
    /// Number of sessions pushed
    pub pushed_sessions: usize,
    /// Number of verifications pushed
    pub pushed_verifications: usize,
    /// Number of events pushed
    pub pushed_events: usize,
    /// Number of prompts pushed
    pub pushed_prompts: usize,
    /// Number of file changes pushed
    pub pushed_file_changes: usize,
    /// Number of commit links pushed
    pub pushed_commit_links: usize,
    /// Number of agents pushed
    pub pushed_agents: usize,
    /// Number of worktrees pushed
    pub pushed_worktrees: usize,
    /// Number of task dependency edges pushed
    pub pushed_task_dependencies: usize,
    /// Number of distilled knowledge pages pushed (T5)
    pub pushed_knowledge_pages: usize,
    /// Rows the cloud kept a newer version of and the client therefore removed
    /// from the queue. These are successful outcomes, not failures: reporting
    /// them separately is what stops a benign LWW loss reading as "rows
    /// failed".
    pub skipped_lww_acked: usize,
    /// Terminal rows requeued because this client meets the cloud's recorded
    /// minimum version.
    pub requeued_after_upgrade: usize,
    /// Number of entries pulled
    pub pulled_entries: usize,
    /// Number of tasks pulled
    pub pulled_tasks: usize,
    /// Number of rules pulled
    pub pulled_rules: usize,
    /// Number of skills pulled
    pub pulled_skills: usize,
    /// Number of specs pulled
    pub pulled_specs: usize,
    /// Number of events pulled
    pub pulled_events: usize,
    /// Number of prompts pulled
    pub pulled_prompts: usize,
    /// Number of file changes pulled
    pub pulled_file_changes: usize,
    /// Number of commit links pulled
    pub pulled_commit_links: usize,
    /// Number of task dependency edges pulled
    pub pulled_task_dependencies: usize,
    /// Number of local dependency edges removed by a cloud deletion tombstone.
    pub deleted_task_dependencies: usize,
    /// Number of local edges a tombstone kept out of the push queue. These are
    /// edges another machine deleted; re-pushing them is the resurrection this
    /// client exists to prevent.
    pub skipped_task_dependencies_by_tombstone: usize,
    /// Number of local task dependency edges queued for cloud healing.
    pub healed_task_dependencies_to_cloud: usize,
    /// Number of task dependency edges materialized from the cloud during
    /// healing. This is separate from `pulled_task_dependencies` so callers
    /// can distinguish ordinary pull application from reconciliation.
    pub healed_task_dependencies_from_cloud: usize,
    /// Number of distilled knowledge pages pulled (T5)
    pub pulled_knowledge_pages: usize,
    /// Number of conflicts resolved
    pub conflicts_resolved: usize,
    /// Number of conflicts resolved in favor of the local row.
    pub conflicts_resolved_local: usize,
    /// Number of conflicts resolved in favor of the remote row.
    pub conflicts_resolved_remote: usize,
    /// Conflict decisions retained for verbose human-facing output.
    pub conflicts: Vec<SyncConflict>,
    /// Contested Cloud fold IDs whose incoming copies were retained in the journal.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub memory_fold_conflicts: Vec<String>,
    /// Errors encountered during sync
    pub errors: Vec<String>,
    /// Number of personal queue batches fetched and attempted.
    pub batches_run: usize,
    /// Personal queue rows that remain after this push invocation.
    pub remaining_backlog: PushBacklog,
    /// Duration of sync in milliseconds
    pub duration_ms: u64,
    /// Task lifecycle changes actually applied by a pull. These are kept
    /// separately from `pulled_tasks`: an unchanged task body is not a
    /// lifecycle transition and must not make the operator think work was
    /// reopened or closed.
    pub task_status_transitions: Vec<TaskStatusTransition>,
}

/// An auditable task lifecycle transition applied from a cloud pull.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskStatusTransition {
    pub task_id: String,
    pub project_id: String,
    pub source: String,
    pub from: crate::types::TaskStatus,
    pub to: crate::types::TaskStatus,
}

/// Entity selection for a personal queue-driven push.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PushScope {
    All,
    EntriesOnly,
    TasksOnly,
}

impl PushScope {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::EntriesOnly => "entries_only",
            Self::TasksOnly => "tasks_only",
        }
    }

    fn entity_type(self) -> Option<EntityType> {
        match self {
            Self::All => None,
            Self::EntriesOnly => Some(EntityType::Entry),
            Self::TasksOnly => Some(EntityType::Task),
        }
    }

    fn planned_keys(self) -> &'static [&'static str] {
        match self {
            Self::EntriesOnly => &["entries"],
            Self::TasksOnly => &["tasks"],
            Self::All => &[
                "entries",
                "tasks",
                "rules",
                "skills",
                "sessions",
                "verifications",
                "events",
                "prompts",
                "file_changes",
                "commit_links",
                "agents",
                "worktrees",
                "task_dependencies",
            ],
        }
    }
}

/// Read-only description of the next queue batch a push would attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PushPlan {
    pub source: &'static str,
    pub scope: PushScope,
    pub counts: BTreeMap<String, usize>,
    pub total_in_next_batch: usize,
    /// Total eligible personal rows in the selected scope.
    pub total_matching: usize,
    pub batch_limit: usize,
    /// Conservative saturation marker. At exactly the query limit the queue
    /// read cannot prove whether more matching rows exist, so callers must not
    /// present the selected count as the complete backlog size.
    pub batch_limit_reached: bool,
}

impl SyncResult {
    /// Retain one conflict decision and update its aggregate counters.
    pub fn record_conflict(&mut self, conflict: SyncConflict) {
        self.conflicts_resolved += 1;
        match conflict.action {
            ConflictAction::UseRemote => self.conflicts_resolved_remote += 1,
            ConflictAction::UseLocal | ConflictAction::Skip => {
                self.conflicts_resolved_local += 1;
            }
        }
        self.conflicts.push(conflict);
    }

    /// Retain a resolver-produced detail. Resolver calls that keep the local
    /// row are counted by their pull loop's `Skipped` branch; remote winners
    /// are counted here because their pull loop reports an applied update.
    pub fn record_conflict_detail(&mut self, conflict: SyncConflict) {
        if conflict.action == ConflictAction::UseRemote {
            self.conflicts_resolved += 1;
            self.conflicts_resolved_remote += 1;
        }
        self.conflicts.push(conflict);
    }

    /// Record a conflict where the local row was retained without a detailed
    /// remote timestamp (for example an append-only duplicate or terminal
    /// status guard).
    pub fn record_local_conflict(&mut self) {
        self.conflicts_resolved += 1;
        self.conflicts_resolved_local += 1;
    }

    /// Render the one-line dependency healing receipt when reconciliation did
    /// work. A quiet no-op is intentional for steady-state pulls.
    pub fn dependency_heal_summary(&self) -> Option<String> {
        (self.healed_task_dependencies_to_cloud > 0
            || self.healed_task_dependencies_from_cloud > 0
            || self.deleted_task_dependencies > 0
            || self.skipped_task_dependencies_by_tombstone > 0)
            .then(|| {
                let mut parts = vec![format!(
                    "healed {} edge(s) to cloud, {} from cloud",
                    self.healed_task_dependencies_to_cloud,
                    self.healed_task_dependencies_from_cloud
                )];
                if self.deleted_task_dependencies > 0 {
                    parts.push(format!(
                        "{} deleted by tombstone",
                        self.deleted_task_dependencies
                    ));
                }
                if self.skipped_task_dependencies_by_tombstone > 0 {
                    parts.push(format!(
                        "{} skipped by tombstone",
                        self.skipped_task_dependencies_by_tombstone
                    ));
                }
                parts.join(", ")
            })
    }

    pub fn total_pushed(&self) -> usize {
        self.pushed_entries
            + self.pushed_tasks
            + self.pushed_rules
            + self.pushed_skills
            + self.pushed_sessions
            + self.pushed_verifications
            + self.pushed_events
            + self.pushed_prompts
            + self.pushed_file_changes
            + self.pushed_commit_links
            + self.pushed_agents
            + self.pushed_worktrees
            + self.pushed_task_dependencies
            + self.pushed_knowledge_pages
    }

    pub fn total_pulled(&self) -> usize {
        self.pulled_entries
            + self.pulled_tasks
            + self.pulled_rules
            + self.pulled_skills
            + self.pulled_specs
            + self.pulled_events
            + self.pulled_prompts
            + self.pulled_file_changes
            + self.pulled_commit_links
            + self.pulled_task_dependencies
            + self.pulled_knowledge_pages
    }

    pub fn has_errors(&self) -> bool {
        !self.errors.is_empty()
    }

    /// Render errors for human-facing commands without repeating raw server
    /// JSON for every rejected row. Permanent ownership refusals are grouped
    /// by reason and retain a few IDs for queue drill-down.
    pub fn concise_errors(&self) -> Vec<String> {
        let mut parked: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        let mut other: BTreeMap<String, usize> = BTreeMap::new();

        for error in &self.errors {
            let Some(fields) = error.strip_prefix("permanent cloud rejection: ") else {
                let concise = error
                    .split("; server response:")
                    .next()
                    .unwrap_or(error)
                    .to_string();
                *other.entry(concise).or_default() += 1;
                continue;
            };
            let reason = fields
                .split("; ")
                .find_map(|field| field.strip_prefix("reason="));
            let id = fields
                .split("; ")
                .find_map(|field| field.strip_prefix("id="));
            match (reason, id) {
                (Some(reason), Some(id)) => parked.entry(reason).or_default().push(id),
                _ => *other.entry(error.clone()).or_default() += 1,
            }
        }

        let mut summaries = parked
            .into_iter()
            .map(|(reason, ids)| {
                let samples = ids.iter().take(3).copied().collect::<Vec<_>>().join(", ");
                format!(
                    "{reason}: {} item(s) parked (sample IDs: {samples}); inspect with `cas cloud queue --verbose`",
                    ids.len()
                )
            })
            .collect::<Vec<_>>();
        summaries.extend(other.into_iter().map(|(error, count)| {
            if count == 1 {
                error
            } else {
                format!("{error} ({count} occurrences)")
            }
        }));
        summaries
    }
}

/// Strategy for resolving sync conflicts
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictResolution {
    /// Remote version wins
    RemoteWins,
    /// Local version wins
    LocalWins,
    /// Keep the more recent version, and an edit not sent yet (the default);
    /// the rule is on `CloudSyncer::resolve_conflict_with_revisions`
    #[default]
    KeepRecent,
}

impl ConflictResolution {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RemoteWins => "remote_wins",
            Self::LocalWins => "local_wins",
            Self::KeepRecent => "timestamp_lww",
        }
    }
}

/// Journal strategy of a newer Cloud copy that lost to an edit not sent yet.
pub const UNSENT_EDIT_KEPT: &str = "unsent_edit_kept";

/// The local and the Cloud revision of a row whose unsent edit was kept.
type KeptRevisions = (Option<i64>, Option<i64>);

/// Action to take after conflict resolution
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictAction {
    UseRemote,
    UseLocal,
    Skip,
}

/// A sync conflict that was resolved
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyncConflict {
    /// Type of entity (entry, task, rule, skill)
    pub entity_type: String,
    /// ID of the entity
    pub entity_id: String,
    /// Local timestamp
    pub local_updated: chrono::DateTime<chrono::Utc>,
    /// Remote timestamp
    pub remote_updated: chrono::DateTime<chrono::Utc>,
    /// Server revision this client last observed for the local row.
    pub local_revision: Option<i64>,
    /// Server revision carried by the incoming row.
    pub remote_revision: Option<i64>,
    /// How it was resolved
    pub resolution: ConflictResolution,
    /// Action taken
    pub action: ConflictAction,
}

impl SyncConflict {
    /// Log this conflict for debugging without writing directly to stderr.
    pub fn log(&self) {
        // Name the revisions when they exist: with revisions in play the
        // timestamps alone can look like the wrong side won, and that is
        // exactly the reading this feature exists to correct.
        let render = |revision: Option<i64>| {
            revision.map_or_else(|| "-".to_string(), |revision| revision.to_string())
        };
        tracing::debug!(
            "[Cassy sync] Conflict resolved: {} {} local={} remote={} rev_local={} rev_remote={} strategy={:?} action={:?}",
            self.entity_type,
            self.entity_id,
            self.local_updated.format("%H:%M:%S"),
            self.remote_updated.format("%H:%M:%S"),
            render(self.local_revision),
            render(self.remote_revision),
            self.resolution,
            self.action,
        );
    }

    /// Whether the winner was chosen by revision rather than by clock.
    pub fn decided_by_revision(&self) -> bool {
        matches!(
            (self.local_revision, self.remote_revision),
            // Any other outcome is decided on the times.
            (Some(local), Some(remote))
                if remote > local && self.action == ConflictAction::UseRemote
        ) && self.resolution == ConflictResolution::KeepRecent
    }

    /// Journal strategy label, so an audit can tell the two regimes apart.
    pub fn strategy_label(&self) -> &'static str {
        if self.decided_by_revision() {
            "revision"
        } else {
            self.resolution.as_str()
        }
    }
}

/// Configuration for CloudSyncer
#[derive(Debug, Clone)]
pub struct CloudSyncerConfig {
    /// HTTP request timeout
    pub timeout: Duration,
    /// Maximum retry attempts per item
    pub max_retries: i32,
    /// Base backoff duration in milliseconds for exponential backoff
    pub backoff_base_ms: u64,
    /// Maximum items to sync per batch
    pub batch_size: usize,
    /// Maximum serialized (pre-gzip) payload size per HTTP request.
    /// The 4 MiB default is conservative against the cloud's 4 MiB compressed
    /// request cap; the personal path also checks the actual gzip size.
    pub max_payload_bytes: usize,
    /// Default conflict resolution strategy for team sync
    pub team_conflict_resolution: ConflictResolution,
    /// Pull this collection only. The pull position covers every collection, so
    /// such a pull reads it but never moves or clears it.
    pub pull_only: Option<PullOnly>,
    /// Ask for every row, whatever the pull position, and leave that position.
    pub pull_full: bool,
}

/// The collection that `cas cloud pull --tasks-only` or `--entries-only` asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PullOnly {
    Tasks,
    Entries,
}

impl PullOnly {
    /// The collection's name on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tasks => "tasks",
            Self::Entries => "entries",
        }
    }
}

impl Default for CloudSyncerConfig {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(30),
            max_retries: 5,
            backoff_base_ms: 1000,
            batch_size: 50,
            max_payload_bytes: 4 * 1024 * 1024,
            team_conflict_resolution: ConflictResolution::KeepRecent,
            pull_only: None,
            pull_full: false,
        }
    }
}

impl CloudSyncerConfig {
    /// Calculate backoff duration for a given retry attempt using exponential backoff
    pub fn backoff_duration(&self, attempt: u32) -> Duration {
        // Exponential backoff: base_ms * 2^attempt
        let base = self.backoff_base_ms * (1 << attempt.min(6)); // Cap at 2^6 = 64x
        // Simple jitter using system time
        let jitter = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_millis() as u64 % (base / 10 + 1))
            .unwrap_or(0);
        Duration::from_millis(base + jitter)
    }
}

/// Cloud synchronization service
pub struct CloudSyncer {
    config: CloudSyncerConfig,
    queue: Arc<SyncQueue>,
    cloud_config: CloudConfig,
    /// Explicit project scope for callers that already own a concrete Cassy
    /// root. When absent, the queue root is resolved at operation time.
    push_project_canonical_id: Option<String>,
    /// Optional normalized `origin` identity sent with personal pushes.
    /// Missing/non-git remotes deliberately remain absent from the envelope.
    personal_push_git_remote: Option<String>,
    /// The `.cas` root this syncer pushes for (cas-ee57 ephemeral guard): the
    /// explicit root for `new_for_project`, the queue's own directory for `new`.
    push_cas_root: Option<std::path::PathBuf>,
    pull_hooks: &'static dyn pull::PullHooks,
    /// Conflict decisions are collected during pull application and folded
    /// into the returned `SyncResult` after the operation completes.
    conflict_log: Arc<Mutex<Vec<SyncConflict>>>,
    /// Server revisions carried by the rows of the pull currently being
    /// applied, keyed by (entity type, id).
    ///
    /// The revision travels on the raw wire row, but conflict resolution
    /// happens deep inside typed upsert helpers. Staging it here lets every
    /// entity kind consult it without threading an extra argument through six
    /// upsert signatures — and, more importantly, without one of them being
    /// forgotten and silently falling back to clock comparison.
    incoming_revisions: Arc<Mutex<HashMap<(String, String), i64>>>,
    /// The team whose rows are being applied; `None` in a personal pull.
    pulled_team: Arc<Mutex<Option<String>>>,
}

impl CloudSyncer {
    /// Fill a legacy queued payload only from its persisted row, never from
    /// the project performing this push. Returns false for missing or unknown
    /// provenance so callers can park it permanently.
    pub(super) fn restore_queued_origin(
        &self,
        value: &mut serde_json::Value,
        entity_type: EntityType,
        entity_id: &str,
        expected_project: &str,
    ) -> Result<bool, CasError> {
        if value.get("scope").and_then(serde_json::Value::as_str) == Some("global") {
            return Ok(true);
        }
        let payload_origin = value
            .get("origin_project")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        let stored = self.queue.stored_origin_project(entity_type, entity_id)?;
        let Some(origin) = stored.or(payload_origin).filter(|origin| {
            origin.as_str() != "unknown"
                && crate::project_ids_match(origin, expected_project)
        }) else {
            return Ok(false);
        };
        if let Some(object) = value.as_object_mut() {
            object.insert("origin_project".into(), serde_json::Value::String(origin));
            return Ok(true);
        }
        Ok(false)
    }

    /// Create a syncer whose pulls run no host hooks: no task proof or QA
    /// restore, and every parked-source check fails closed. Use it where a
    /// syncer only pushes, or where the host has no hooks to offer.
    pub fn new_without_hooks(
        queue: Arc<SyncQueue>,
        cloud_config: CloudConfig,
        config: CloudSyncerConfig,
    ) -> Self {
        Self::new_with_pull_hooks(queue, cloud_config, config, None, &())
    }

    /// This crate's unit tests build hookless syncers under the CLI names.
    #[cfg(test)]
    pub(crate) fn new(
        queue: Arc<SyncQueue>,
        cloud_config: CloudConfig,
        config: CloudSyncerConfig,
    ) -> Self {
        Self::new_without_hooks(queue, cloud_config, config)
    }

    #[cfg(test)]
    pub(crate) fn new_for_project(
        queue: Arc<SyncQueue>,
        cloud_config: CloudConfig,
        config: CloudSyncerConfig,
        project_canonical_id: String,
        cas_root: &std::path::Path,
    ) -> Self {
        Self::new_with_pull_hooks(
            queue,
            cloud_config,
            config,
            Some((project_canonical_id, cas_root)),
            &(),
        )
    }

    /// Create a syncer that applies `pull_hooks` to pulled tasks. With
    /// `project_scope`, personal push envelopes are pinned to that project
    /// id and root; otherwise to the root that owns `queue`.
    pub fn new_with_pull_hooks(
        queue: Arc<SyncQueue>,
        cloud_config: CloudConfig,
        config: CloudSyncerConfig,
        project_scope: Option<(String, &std::path::Path)>,
        pull_hooks: &'static dyn pull::PullHooks,
    ) -> Self {
        // The queue lives in the project's own .cas, so every identity and
        // guard must judge that root rather than whatever project the process
        // happens to run inside.
        let (push_project_canonical_id, cas_root) = match project_scope {
            Some((project_id, cas_root)) => (Some(project_id), cas_root),
            None => (None, queue.cas_dir()),
        };
        let personal_push_git_remote = crate::normalized_git_remote_for_push(cas_root);
        let push_cas_root = Some(cas_root.to_path_buf());
        Self {
            config,
            queue,
            cloud_config,
            push_project_canonical_id,
            personal_push_git_remote,
            push_cas_root,
            pull_hooks,
            conflict_log: Arc::new(Mutex::new(Vec::new())),
            incoming_revisions: Arc::new(Mutex::new(HashMap::new())),
            pulled_team: Arc::default(),
        }
    }

    fn personal_push_project_id(&self) -> Result<String, crate::error::CasError> {
        let Some(cas_root) = self.push_cas_root.as_deref() else {
            return Err(crate::error::CasError::Other(
                "Cannot sync: not inside a Cassy project directory".to_string(),
            ));
        };
        if let Some(explicit) = &self.push_project_canonical_id {
            // Existing isolated callers may intentionally provide a synthetic
            // identity for a non-git temp root. A real checkout has a remote,
            // so validate the explicit scope there before allowing a request.
            if crate::normalized_git_remote_for_push(cas_root).is_some() {
                let resolved = crate::resolve_canonical_id_for_sync(cas_root)?;
                if explicit != &resolved {
                    return Err(crate::error::CasError::Other(format!(
                        "Cannot sync `{}`: requested identity `{explicit}` does not match root identity `{resolved}`",
                        cas_root.display()
                    )));
                }
            }
            return Ok(explicit.clone());
        }
        crate::resolve_canonical_id_for_sync(cas_root)
    }

    /// Check if cloud sync is available (user logged in)
    pub fn is_available(&self) -> bool {
        self.cloud_config.is_logged_in()
    }

    /// The cloud config (endpoint, login) this syncer was built from.
    pub fn cloud_config(&self) -> &CloudConfig {
        &self.cloud_config
    }

    /// Requeue terminal cloud failures whose version gate is satisfied by the
    /// current client before either personal or team push reads the queue.
    pub fn requeue_version_gated_items(&self) -> Result<usize, CasError> {
        let requeued = self
            .queue
            .requeue_version_gated_failures(cas_types::CAS_VERSION, self.config.max_retries)?;
        if requeued > 0 {
            tracing::debug!("requeued {requeued} version-gated item(s)");
        }
        Ok(requeued)
    }

    /// Get the sync queue
    pub fn queue(&self) -> &SyncQueue {
        &self.queue
    }

    /// Resolve a pulled row against the local one and journal a Cloud copy that
    /// loses to an unsent edit; see [`Self::decide_conflict`].
    #[allow(clippy::too_many_arguments)]
    fn resolve_conflict<T: Serialize>(
        &self,
        entity: EntityType,
        entity_id: &str,
        local_time: chrono::DateTime<chrono::Utc>,
        remote_time: chrono::DateTime<chrono::Utc>,
        remote: &T,
        remote_differs: bool,
        strategy: ConflictResolution,
    ) -> Result<ConflictAction, CasError> {
        let (action, unsent) = self.decide_conflict(
            entity, entity_id, local_time, remote_time, remote_differs, strategy,
        )?;
        if let Some(revisions) = unsent {
            self.journal_unsent_edit(entity, entity_id, remote, revisions)?;
        }
        Ok(action)
    }

    /// Decide between a pulled row and the local one, without writing: the only
    /// place that decides it, for tasks, rules, skills and entries of either
    /// scope. The rule is on [`Self::resolve_conflict_with_revisions`].
    /// `remote_differs` says that the two rows differ although their times may
    /// be equal.
    ///
    /// A Cloud copy that loses to an unsent edit goes to the conflict journal
    /// when it is later than the edit, or newer than what this machine last
    /// saw: the next push replaces it on Cloud. The revisions to journal it
    /// with are returned.
    fn decide_conflict(
        &self,
        entity: EntityType,
        entity_id: &str,
        mut local_time: chrono::DateTime<chrono::Utc>,
        remote_time: chrono::DateTime<chrono::Utc>,
        remote_differs: bool,
        strategy: ConflictResolution,
    ) -> Result<(ConflictAction, Option<KeptRevisions>), CasError> {
        let keep_recent = strategy == ConflictResolution::KeepRecent;
        let local_revision = match self.queue.revision(entity, entity_id) {
            Ok(revision) => revision,
            // Reading "unreadable" as "none" would let the clock pick the
            // winner. The explicit strategies never consult revisions.
            Err(error) if keep_recent => return Err(error),
            Err(_) => None,
        };
        let remote_revision = self.incoming_revisions.lock().ok().and_then(|revisions| {
            revisions
                .get(&(entity.as_str().to_string(), entity_id.to_string()))
                .copied()
        });
        let team = self.pulled_team();
        let waiting = if keep_recent {
            self.queue.waiting_since(entity, entity_id, team.as_deref())?
        } else {
            None
        };
        // Editing a rule moves no clock of the rule; its place in the queue
        // says when it was edited.
        if let Some(edited) = waiting.filter(|_| entity == EntityType::Rule) {
            local_time = local_time.max(edited);
        }
        let action = self.resolve_conflict_with_revisions(
            entity.as_str(), entity_id, local_time, remote_time, local_revision, remote_revision,
            waiting.is_some(), remote_differs, strategy,
        );
        let replaces_newer = waiting.is_some() && action != ConflictAction::UseRemote
            && (remote_revision > local_revision || remote_time > local_time);
        Ok((action, replaces_newer.then_some((local_revision, remote_revision))))
    }

    fn journal_unsent_edit<T: Serialize>(
        &self,
        entity: EntityType,
        entity_id: &str,
        remote: &T,
        (local_revision, remote_revision): KeptRevisions,
    ) -> Result<(), CasError> {
        let rejected = serde_json::json!({ "rejected_remote": remote, "reason": UNSENT_EDIT_KEPT });
        self.queue.record_conflict(
            entity.as_str(), entity_id, &rejected.to_string(), "local", UNSENT_EDIT_KEPT,
            local_revision, remote_revision,
        )
    }

    /// Stage the server revision carried by a row about to be applied.
    pub fn note_incoming_revision(
        &self,
        entity_type: EntityType,
        entity_id: &str,
        raw: &serde_json::Value,
    ) {
        let Some(revision) = crate::wire_revision(raw) else {
            return;
        };
        if let Ok(mut revisions) = self.incoming_revisions.lock() {
            revisions.insert(
                (entity_type.as_str().to_string(), entity_id.to_string()),
                revision,
            );
        }
    }

    /// The team whose rows the current pull reads; `None` in a personal one.
    fn pulled_team(&self) -> Option<String> {
        self.pulled_team.lock().ok().and_then(|team| team.clone())
    }

    /// Forget the previous pull's rows and start one of `team`'s, or a personal one.
    fn begin_pull(&self, team: Option<&str>) {
        if let Ok(mut pulled) = self.pulled_team.lock() {
            *pulled = team.map(str::to_owned);
        }
        if let Ok(mut revisions) = self.incoming_revisions.lock() {
            revisions.clear();
        }
    }

    /// Which copy a pull keeps (cas-54da7697).
    ///
    /// Within one scope a revision never goes down. A Cloud revision below the
    /// one last seen here means that one came from the other scope (the ledger
    /// keeps no scope), so the two are not compared: it counts as no revision.
    ///
    /// `KeepRecent`, an edit is `waiting`: the pulled scope has not received it
    /// (also when its upload failed or was given up). The local copy stays,
    /// unless Cloud's has a revision this machine has not seen and a later time
    /// than the edit.
    ///
    /// `KeepRecent`, nothing waiting: Cloud's higher revision wins, whatever the
    /// clocks say. With equal revisions, or without two, the later time wins. At
    /// equal times the local copy stays, except that without two revisions a
    /// Cloud copy that differs is taken: a teammate's rule edit moves no clock.
    ///
    /// `RemoteWins`/`LocalWins` are explicit operator choices and stay
    /// authoritative.
    #[allow(clippy::too_many_arguments)]
    fn resolve_conflict_with_revisions(
        &self,
        entity_type: &str,
        entity_id: &str,
        local_time: chrono::DateTime<chrono::Utc>,
        remote_time: chrono::DateTime<chrono::Utc>,
        local_revision: Option<i64>,
        remote_revision: Option<i64>,
        waiting: bool,
        remote_differs: bool,
        strategy: ConflictResolution,
    ) -> ConflictAction {
        let action = match strategy {
            ConflictResolution::RemoteWins => ConflictAction::UseRemote,
            ConflictResolution::LocalWins => ConflictAction::UseLocal,
            ConflictResolution::KeepRecent => {
                use std::cmp::Ordering::{Equal, Greater, Less};
                let revisions = local_revision.zip(remote_revision).map(|(local, remote)| remote.cmp(&local));
                match (revisions, remote_time.cmp(&local_time)) {
                    (None | Some(Greater | Less), Greater) if waiting => ConflictAction::UseRemote,
                    _ if waiting => ConflictAction::UseLocal,
                    (Some(Greater), _) | (_, Greater) => ConflictAction::UseRemote,
                    (_, Less) => ConflictAction::UseLocal,
                    (None | Some(Less), Equal) if remote_differs => ConflictAction::UseRemote,
                    // Same state, skip to avoid unnecessary writes
                    (_, Equal) => ConflictAction::Skip,
                }
            }
        };

        // Log the conflict for debugging
        let conflict = SyncConflict {
            entity_type: entity_type.to_string(),
            entity_id: entity_id.to_string(),
            local_updated: local_time,
            remote_updated: remote_time,
            local_revision,
            remote_revision,
            resolution: strategy,
            action,
        };
        conflict.log();
        if let Ok(mut conflicts) = self.conflict_log.lock() {
            conflicts.push(conflict);
        }

        action
    }

    pub fn clear_conflict_log(&self) {
        if let Ok(mut conflicts) = self.conflict_log.lock() {
            conflicts.clear();
        }
    }

    pub fn take_conflict_log(&self) -> Vec<SyncConflict> {
        self.conflict_log
            .lock()
            .map(|mut conflicts| std::mem::take(&mut *conflicts))
            .unwrap_or_default()
    }
}

#[derive(Clone, Copy)]
enum UpsertResult {
    Created,
    Updated,
    Skipped(&'static str),
}

/// Response from pull endpoint
///
/// Entities are kept as raw JSON values so that per-entity project filtering can be applied
/// before deserialization. This lets us reject entities from foreign projects even if the
/// strongly-typed structs don't carry a `project_canonical_id` field.
#[derive(Debug, Default, Deserialize)]
struct PullResponse {
    #[serde(default)]
    entries: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    tasks: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    rules: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    skills: Option<Vec<serde_json::Value>>,
    // cas-bba4: re-added entity kinds, formerly imported unscoped by the
    // inline `cas cloud pull` path that cas-ed15 collapsed. Each is
    // `Option<Vec<_>>` with `#[serde(default)]` so a cloud build that
    // omits the field deserializes cleanly (zero rows). `specs` is not
    // yet returned by the cloud as of 2026-05-12 — tracked in
    // `docs/requests/FEATURE-cloud-sync-pull-return-specs.md`.
    #[serde(default)]
    specs: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    events: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    prompts: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    file_changes: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    commit_links: Option<Vec<serde_json::Value>>,
    /// T5: distilled knowledge pages. Consumed by the dedicated
    /// `pull_knowledge_pages` path (which needs a `KnowledgeStore` the generic
    /// pull does not carry), declared here so the field is part of one
    /// documented response contract rather than two.
    #[serde(default)]
    #[allow(dead_code)]
    knowledge_pages: Option<Vec<serde_json::Value>>,
    /// Task dependency edges are opaque cloud blobs but use a dedicated
    /// envelope key so the pull path can materialize them after tasks.
    #[serde(default)]
    task_dependencies: Option<Vec<serde_json::Value>>,
    /// Cloud's flag for a project a team owns: the envelope is deliberately
    /// empty and names the owning team. It holds no personal inventory.
    #[serde(default)]
    team_owned_project: Option<serde_json::Value>,
    pulled_at: Option<String>,
}

impl PullResponse {
    /// Drop what a filtered pull did not ask for, in case Cloud sent it
    /// anyway, and the position, which such a pull must not move.
    fn keep_only(&mut self, only: PullOnly) {
        let (tasks, entries) = (self.tasks.take(), self.entries.take());
        *self = Self {
            team_owned_project: self.team_owned_project.take(),
            ..Default::default()
        };
        match only {
            PullOnly::Tasks => self.tasks = tasks,
            PullOnly::Entries => self.entries = entries,
        }
    }
}

/// Response from team pull endpoint
///
/// Entities are kept as raw JSON values for the same reason as `PullResponse`.
#[derive(Debug, Default, Deserialize)]
struct TeamPullResponse {
    #[serde(default)]
    entries: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    tasks: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    rules: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    skills: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    task_dependencies: Option<Vec<serde_json::Value>>,
    pulled_at: Option<String>,
    #[allow(dead_code)]
    team_id: Option<String>,
    #[allow(dead_code)]
    status: Option<String>,
}

impl TeamPullResponse {
    /// Drop what a filtered pull did not ask for, in case Cloud sent it
    /// anyway, and the position, which such a pull must not move.
    fn keep_only(&mut self, only: PullOnly) {
        let (tasks, entries) = (self.tasks.take(), self.entries.take());
        *self = Self::default();
        match only {
            PullOnly::Tasks => self.tasks = tasks,
            PullOnly::Entries => self.entries = entries,
        }
    }
}

/// Response from team projects endpoint
#[derive(Debug, Deserialize)]
pub struct TeamProjectsResponse {
    pub projects: Vec<TeamProject>,
}

/// A project within a team
#[derive(Debug, Deserialize, Serialize)]
pub struct TeamProject {
    pub id: String,
    pub canonical_id: String,
    pub name: String,
    pub contributor_count: u32,
    pub memory_count: u32,
}

/// Response from team push endpoint
#[derive(Debug, Deserialize)]
struct TeamPushResponse {
    /// Legacy servers returned integer counts per entity. The live server
    /// returns `{inserted, updated, skipped}` objects instead. Keep the wire
    /// value raw so the team path can recognize both and fail closed on a
    /// malformed-but-present skip signal.
    #[serde(default)]
    synced: serde_json::Value,
    /// Newer cloud builds may return complete per-row outcomes at the top
    /// level. Keep this alongside `synced` so the team path can consume both
    /// response generations without changing the aggregate contract.
    #[serde(default)]
    rows: Option<Vec<PushRowResult>>,
    /// cas-8ca5 / contract §5: the canonical project id the server's resolver
    /// mapped this push to. `None` on older cloud builds that predate the
    /// resolver echo — the client then leaves its local pin untouched.
    #[serde(default)]
    canonical_id: Option<String>,
    /// cas-8ca5 / contract §5: the normalized git remote the server matched us
    /// to. Compared (case-insensitively) against our local remote before we
    /// adopt `canonical_id`, so a shared machine is never silently re-homed.
    #[serde(default)]
    git_remote: Option<String>,
    #[serde(skip)]
    raw_body: String,
}

/// A row the cloud accepted at HTTP level but refused to write because the
/// existing row belongs to another owner or has a different revision.
///
/// The client deliberately keeps this wire type strict.  An itemized response
/// is useful only when it names a unique local queue row; malformed itemization
/// must therefore retain the whole sub-batch for retry rather than guessing.
#[derive(Debug, Clone, Deserialize)]
pub struct PushRejection {
    pub id: String,
    pub reason: PushRejectionReason,
    #[serde(default)]
    pub existing_canonical_id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PushRejectionReason {
    ProjectMismatch,
    ScopeMismatch,
    RevisionConflict,
}

impl PushRejectionReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ProjectMismatch => "project_mismatch",
            Self::ScopeMismatch => "scope_mismatch",
            Self::RevisionConflict => "revision_conflict",
        }
    }

    /// These identify an immutable ownership collision in the old global-key
    /// server identity model. Retrying cannot change the outcome.
    pub fn is_permanent(&self) -> bool {
        matches!(self, Self::ProjectMismatch | Self::ScopeMismatch)
    }
}

/// A row the cloud excluded because its revision cannot be accepted.
///
/// Unlike ownership or stale-base rejections, this identifies malformed
/// submitted revision bytes. The server returns
/// these under the optional per-entity `invalid` sibling so clients can name
/// the precise queue row instead of reducing it to an aggregate skip count.
#[derive(Debug, Clone, Deserialize)]
pub struct PushInvalid {
    pub id: String,
    pub reason: PushInvalidReason,
    /// Server-provided explanation; preserved as JSON so future cloud builds
    /// can enrich it without making an otherwise actionable row opaque.
    pub detail: serde_json::Value,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PushInvalidReason {
    InvalidRevision,
}

impl PushInvalidReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::InvalidRevision => "invalid_revision",
        }
    }
}

/// A server-itemized row that must remain visible in the local sync queue.
#[derive(Debug, Clone)]
pub enum PushItemizedFailure {
    Rejection(PushRejection),
    Invalid(PushInvalid),
}

/// Outcome for one row in a push response. The server may include these rows
/// in addition to aggregate counts so the client can distinguish a benign LWW
/// loss from a rejected write without retrying or parking neighboring rows.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PushRowOutcome {
    Inserted,
    Updated,
    SkippedLww,
    Rejected,
}

/// A complete per-row push result returned by newer cloud builds.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct PushRowResult {
    pub id: String,
    pub outcome: PushRowOutcome,
    #[serde(default)]
    pub reason: Option<String>,
    /// Owning project for a collision. Older servers omit this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_canonical_id: Option<String>,
}

impl PushRowResult {
    /// Keep ownership visible even when the raw server response is hidden.
    pub fn rejection_context(&self) -> String {
        let reason = self.reason.as_deref().unwrap_or("unspecified");
        match self.existing_canonical_id.as_deref() {
            Some(owner) if !owner.is_empty() => format!("{reason}; existing_project={owner}"),
            _ => reason.to_string(),
        }
    }

    pub fn acknowledges(&self) -> bool {
        matches!(
            self.outcome,
            PushRowOutcome::Inserted | PushRowOutcome::Updated | PushRowOutcome::SkippedLww
        )
    }

    /// Rejection reasons which describe a temporary server-side condition.
    /// Unknown rejection reasons remain parked: losing a diagnostic row is
    /// worse than requiring an operator to explicitly requeue it.
    pub fn rejection_is_retryable(&self) -> bool {
        self.reason.as_deref().is_some_and(push_rejection_is_retryable)
    }
}

/// Share the queue's retry policy with operator advice so parked rejections
/// never receive an immediate retry instruction from another surface.
pub fn push_rejection_is_retryable(reason: &str) -> bool {
    matches!(
        reason.to_ascii_lowercase().as_str(),
        // A stale revision needs a pull and payload reconciliation, not a
        // blind retry. Only transient failures are immediately retryable.
        "retryable"
            | "temporary"
            | "transient"
            | "server_error"
            | "internal_error"
            | "service_unavailable"
            | "rate_limited"
            | "timeout"
    )
}

/// The operator-facing next step for one cloud rejection reason.
///
/// When a remote fix makes a rejected payload retryable, keep its content
/// unchanged and point the operator at a reason-specific retry. Unknown
/// reasons are named honestly rather than guessed at.
pub fn push_reason_hint(reason: &str) -> &'static str {
    match reason.trim().to_ascii_lowercase().as_str() {
        "unattributed_origin" => "retained locally: authoring project is unknown; supply creation provenance before requeueing",
        "dependency_endpoint_unavailable" | "dependency_endpoint_deleted" | "dependency_endpoint_moved" | "dependency_endpoint_foreign" => "retained locally: an endpoint is deleted, unavailable, moved or foreign; repair endpoint ownership before requeueing",
        "orphan_dependency" => "endpoint tasks are absent in this cloud project; pull repairs eligible local endpoints before retrying the edge",
        "team_owned_project" => {
            "team ownership is policy, not proof of an equivalent remote copy; retain unproven personal rows; preview `cas cloud queue --purge-team-owned --dry-run`; cleanup requires --ids and matching team delivery proof"
        }
        "project_mismatch" => {
            "the cloud project identity conflicts; inspect `cas cloud projects`, then pin with `cas cloud project set <registered-canonical-id>` or have the cloud owner register the remote alias, run `cas cloud project --adopt-aliases` to merge server aliases without dropping local entries, `cas cloud queue --retry --retry-reason project_mismatch`, and `cas cloud push`"
        }
        "duplicate_of_other_project" => {
            "the same row already belongs to another cloud project; if these are the same project, have the cloud owner register and fold the alias, then run `cas cloud project --adopt-aliases`, `cas cloud queue --retry --retry-reason duplicate_of_other_project`, and `cas cloud sync`; otherwise retire the local duplicate"
        }
        "project_identity_conflict" => {
            "the git remote alias is not registered server-side; inspect `cas cloud projects`, have the cloud owner register it, run `cas cloud project --adopt-aliases` to merge server aliases without dropping local entries, `cas cloud queue --retry --retry-reason project_identity_conflict`, and `cas cloud push`"
        }
        "scope_mismatch" => {
            "the cloud row belongs to a different sync scope (personal vs team); push it from the owning scope, then `cas cloud queue --retry-reason scope_mismatch`"
        }
        "revision_conflict" | "invalid_revision" => {
            "revision_reconciliation_required: the cloud holds a newer revision; pull to reconcile the row and rebuild its queued payload before retrying"
        }
        "invalid_json_nul" => {
            "U+0000 in task notes now round-trips losslessly; queued payload retained unchanged. Retry with `cas cloud queue --retry --retry-reason invalid_json_nul`"
        }
        "version_gate" => {
            "this build is below the cloud's minimum client version; upgrade cas — the rows requeue themselves on the first push after the upgrade"
        }
        "sync_limit_exceeded" => {
            "the plan entity quota is exhausted; raise the plan limit or prune synced entities, then `cas cloud queue --retry`"
        }
        _ => {
            "unrecognized cloud reason; inspect `cas cloud queue --verbose` and report the diagnostic"
        }
    }
}

/// Recover a structured permanent rejection from a batch-level HTTP error.
///
/// Older cloud responses reject the whole batch with HTTP 409 instead of
/// returning per-row results. Keep the reason on every affected queue row so
/// doctor can report the same actionable identity failure as newer responses.
pub fn push_reason_from_error(error: &CasError) -> Option<String> {
    let rendered = error.to_string();
    let lower = rendered.to_ascii_lowercase();
    [
        "team_owned_project",
        "project_identity_conflict",
        "duplicate_of_other_project",
        "project_mismatch",
        "scope_mismatch",
    ]
    .into_iter()
    .find(|reason| lower.contains(reason))
    .map(str::to_string)
}

/// Parse and validate a complete per-row result list for one entity response.
/// A present list must cover exactly the submitted queue rows so an omitted
/// result can never be mistaken for an acknowledgement.
pub fn row_results_for(
    entity: &serde_json::Value,
    location: &str,
    queued_ids: impl Iterator<Item = String>,
) -> Result<Option<HashMap<String, PushRowResult>>, String> {
    let Some(detail) = entity.as_object() else {
        return Ok(None);
    };
    let Some(value) = detail.get("rows") else {
        return Ok(None);
    };
    let rows: Vec<PushRowResult> = serde_json::from_value(value.clone())
        .map_err(|error| format!("unrecognized {location}.rows: {error}"))?;
    let queued_ids = queued_ids.collect::<std::collections::HashSet<_>>();
    let mut by_id = HashMap::with_capacity(rows.len());
    for row in rows {
        if !queued_ids.contains(&row.id) {
            return Err(format!(
                "{location}.rows names row {} that was not in this sub-batch",
                row.id
            ));
        }
        if by_id.insert(row.id.clone(), row).is_some() {
            return Err(format!("{location}.rows contains a duplicate id"));
        }
    }
    for id in queued_ids {
        if !by_id.contains_key(&id) {
            return Err(format!("{location}.rows missing row {id}"));
        }
    }
    Ok(Some(by_id))
}

impl PushItemizedFailure {
    pub fn id(&self) -> &str {
        match self {
            Self::Rejection(rejection) => &rejection.id,
            Self::Invalid(invalid) => &invalid.id,
        }
    }
}

/// Parse and validate the server's optional per-row rejection list.
///
/// `None` preserves the aggregate-only server contract. `Some` may itemize a
/// subset of skipped rows: the server also counts benign same-scope stale/no-op
/// writes as skipped, but only identity collisions have actionable rejection
/// details. Callers can safely fail the named rows and settle the remainder.
pub fn itemized_rejections_for(
    entity: &serde_json::Value,
    location: &str,
    skipped: usize,
    queued_ids: impl Iterator<Item = String>,
) -> Result<Option<HashMap<String, PushRejection>>, String> {
    let detail = entity
        .as_object()
        .ok_or_else(|| format!("{location} is not an object: {entity}"))?;
    let Some(value) = detail.get("rejected") else {
        return Ok(None);
    };
    let rejected: Vec<PushRejection> = serde_json::from_value(value.clone())
        .map_err(|error| format!("unrecognized {location}.rejected: {error}"))?;

    if rejected.len() > skipped {
        return Err(format!(
            "{location}.rejected count {} exceeds skipped count {skipped}",
            rejected.len()
        ));
    }

    let queued_ids = queued_ids.collect::<std::collections::HashSet<_>>();
    let mut by_id = HashMap::with_capacity(rejected.len());
    for rejection in rejected {
        if rejection.reason.is_permanent() && rejection.existing_canonical_id.is_empty() {
            return Err(format!("{location}.rejected ownership collision lacks existing_canonical_id"));
        }
        if !queued_ids.contains(&rejection.id) {
            return Err(format!(
                "{location}.rejected names row {} that was not in this sub-batch",
                rejection.id
            ));
        }
        if by_id.insert(rejection.id.clone(), rejection).is_some() {
            return Err(format!("{location}.rejected contains a duplicate id"));
        }
    }
    Ok(Some(by_id))
}

/// Parse and validate optional per-row malformed-revision diagnostics.
///
/// As with rejections, malformed itemization fails closed: accepting a 2xx
/// without a unique local queue mapping would silently discard a row.
pub fn itemized_invalids_for(
    entity: &serde_json::Value,
    location: &str,
    skipped: usize,
    queued_ids: impl Iterator<Item = String>,
) -> Result<Option<HashMap<String, PushInvalid>>, String> {
    let detail = entity
        .as_object()
        .ok_or_else(|| format!("{location} is not an object: {entity}"))?;
    let Some(value) = detail.get("invalid") else {
        return Ok(None);
    };
    let invalid: Vec<PushInvalid> = serde_json::from_value(value.clone())
        .map_err(|error| format!("unrecognized {location}.invalid: {error}"))?;

    if invalid.len() > skipped {
        return Err(format!(
            "{location}.invalid count {} exceeds skipped count {skipped}",
            invalid.len()
        ));
    }

    let queued_ids = queued_ids.collect::<std::collections::HashSet<_>>();
    let mut by_id = HashMap::with_capacity(invalid.len());
    for invalid in invalid {
        if !queued_ids.contains(&invalid.id) {
            return Err(format!(
                "{location}.invalid names row {} that was not in this sub-batch",
                invalid.id
            ));
        }
        if by_id.insert(invalid.id.clone(), invalid).is_some() {
            return Err(format!("{location}.invalid contains a duplicate id"));
        }
    }
    Ok(Some(by_id))
}

/// Parse all optional itemized failure siblings for one entity response.
///
/// `rejected[]` keeps its existing ownership-collision contract. `invalid[]`
/// is an independent sibling for malformed revisions; the combined list must
/// still be a subset of the server's aggregate skipped count and every id must
/// map uniquely to this local sub-batch.
pub fn itemized_failures_for(
    entity: &serde_json::Value,
    location: &str,
    skipped: usize,
    queued_ids: impl Iterator<Item = String>,
) -> Result<Option<HashMap<String, PushItemizedFailure>>, String> {
    let queued_ids = queued_ids.collect::<Vec<_>>();
    let rejections =
        itemized_rejections_for(entity, location, skipped, queued_ids.iter().cloned())?;
    let invalids = itemized_invalids_for(entity, location, skipped, queued_ids.into_iter())?;

    if rejections.is_none() && invalids.is_none() {
        return Ok(None);
    }

    let mut failures = HashMap::new();
    for rejection in rejections.unwrap_or_default().into_values() {
        failures.insert(
            rejection.id.clone(),
            PushItemizedFailure::Rejection(rejection),
        );
    }
    for invalid in invalids.unwrap_or_default().into_values() {
        if failures
            .insert(invalid.id.clone(), PushItemizedFailure::Invalid(invalid))
            .is_some()
        {
            return Err(format!(
                "{location}.rejected and {location}.invalid contain a duplicate id"
            ));
        }
    }

    if failures.len() > skipped {
        return Err(format!(
            "{location}.rejected plus {location}.invalid count {} exceeds skipped count {skipped}",
            failures.len()
        ));
    }
    Ok(Some(failures))
}

/// Response shape from the personal push endpoint (`POST /api/sync/push`).
///
/// Backward-compatible contract: every field is `#[serde(default)]` so a
/// JSON body that omits one or all of them still deserializes cleanly to
/// `PushResponse::default()`. Older cloud builds that do not yet emit
/// `skipped` will be observed as `skipped: None`, and the client falls back
/// to legacy "trust the 200" behavior.
///
/// # `skipped` semantics (paired with cas-d656 server change)
///
/// When the cloud server's push route encounters a row whose
/// `project_canonical_id` does not match the existing row at the same primary
/// key, Postgres `ON CONFLICT DO UPDATE ... WHERE false ... RETURNING`
/// silently excludes that row from the result set. The server tallies the
/// excluded count per entity type and surfaces it here so the client can:
///
/// 1. Emit a structured warning to ops/users.
/// 2. Consume rows named by per-row rejection results and park or retry them
///    according to the supplied reason; aggregate-only skips are acknowledged
///    under the server's LWW semantics because their row identities are absent.
///
/// Both the proposed top-level map and the live per-entity result objects are
/// accepted so the wire format can evolve without silently losing skips.
///
/// See cas-f645 for the client defensive read; cas-d656 for the server.
#[derive(Debug, Default, Deserialize)]
pub struct PushResponse {
    /// Forward-looking top-level per-entity skip map. Kept as raw JSON so a
    /// malformed-but-present skip signal cannot deserialize away into the
    /// legacy "no skip report" path.
    #[serde(default)]
    pub skipped: Option<serde_json::Value>,

    /// Current cloud responses report counts inside each entity object, for
    /// example `{"tasks":{"inserted":0,"updated":0,"skipped":1}}`.
    /// Flattening preserves that shape alongside the older top-level map.
    #[serde(flatten)]
    pub fields: HashMap<String, serde_json::Value>,
    #[serde(skip)]
    pub raw_body: String,
}

impl PushResponse {
    /// Number of rows the server reported skipped for `entity_type`.
    ///
    /// Both the older proposed top-level map and the live nested entity shape
    /// are accepted. Absence remains backward-compatible (`Ok(0)`), but a
    /// present skip signal with an unknown type or contradictory counts is an
    /// error. Callers must then retain the affected queue rows for retry.
    pub fn skipped_count_for(&self, entity_type: &str) -> Result<usize, String> {
        fn count(value: &serde_json::Value, location: &str) -> Result<usize, String> {
            value
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(|| format!("unrecognized cloud skip count at {location}: {value}"))
        }

        let top_level = match self.skipped.as_ref() {
            None => None,
            Some(serde_json::Value::Object(by_entity)) => by_entity
                .get(entity_type)
                .map(|value| count(value, &format!("skipped.{entity_type}")))
                .transpose()?,
            Some(value) => {
                return Err(format!(
                    "unrecognized cloud skip report at skipped: {value}"
                ));
            }
        };

        let nested = self
            .fields
            .get(entity_type)
            .and_then(serde_json::Value::as_object)
            .and_then(|entity| entity.get("skipped"))
            .map(|value| count(value, &format!("{entity_type}.skipped")))
            .transpose()?;

        match (top_level, nested) {
            (Some(top), Some(nested)) if top != nested => Err(format!(
                "conflicting cloud skip counts for {entity_type}: top-level={top}, nested={nested}"
            )),
            (Some(value), _) | (_, Some(value)) => Ok(value),
            (None, None) => Ok(0),
        }
    }

    pub fn itemized_failures_for(
        &self,
        entity_type: &str,
        skipped: usize,
        queued_ids: impl Iterator<Item = String>,
    ) -> Result<Option<HashMap<String, PushItemizedFailure>>, String> {
        let Some(entity) = self.fields.get(entity_type) else {
            return Ok(None);
        };
        itemized_failures_for(entity, entity_type, skipped, queued_ids)
    }

    /// Locate the per-type detail object for `entity_type`.
    ///
    /// The personal route puts per-type keys at the top level; the team route
    /// nests them under `synced`. Both are checked so revision handling works
    /// on either envelope.
    fn entity_detail(&self, entity_type: &str) -> Option<&serde_json::Value> {
        self.fields.get(entity_type).or_else(|| {
            self.fields
                .get("synced")
                .and_then(serde_json::Value::as_object)
                .and_then(|synced| synced.get(entity_type))
        })
    }

    /// Server revisions echoed for rows this push accepted.
    ///
    /// Shape: `<type>.accepted[<id>] = {revision, canonical_id}`. Storing these
    /// keeps the client's base revision current without a follow-up pull; the
    /// next push for the row then declares a base the server will accept.
    pub fn accepted_revisions_for(&self, entity_type: &str) -> HashMap<String, i64> {
        let mut revisions = HashMap::new();
        let Some(accepted) = self
            .entity_detail(entity_type)
            .and_then(serde_json::Value::as_object)
            .and_then(|entity| entity.get("accepted"))
            .and_then(serde_json::Value::as_object)
        else {
            return revisions;
        };
        for (id, receipt) in accepted {
            if let Some(revision) = crate::parse_wire_revision(receipt.get("revision")) {
                revisions.insert(id.clone(), revision);
            }
        }
        revisions
    }

    pub fn row_results_for(
        &self,
        entity_type: &str,
        queued_ids: impl Iterator<Item = String>,
    ) -> Result<Option<HashMap<String, PushRowResult>>, String> {
        let queued_ids = queued_ids.collect::<Vec<_>>();
        if let Some(entity) = self.fields.get(entity_type) {
            if let Some(rows) = row_results_for(entity, entity_type, queued_ids.iter().cloned())? {
                return Ok(Some(rows));
            }
        }
        if let Some(rows) = self.fields.get("rows") {
            let wrapped = serde_json::json!({"rows": rows});
            return row_results_for(&wrapped, "rows", queued_ids.into_iter());
        }
        Ok(None)
    }
}
