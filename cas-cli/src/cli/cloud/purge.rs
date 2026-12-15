//! Foreign-row purge and provenance repair.

use std::collections::BTreeSet;
use std::io;
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::cli::Cli;
use crate::cloud::{CloudConfig, SyncQueue};
use crate::store::{
    open_commit_link_store, open_event_store, open_file_change_store, open_prompt_store,
    open_rule_store_local, open_skill_store_local, open_spec_store, open_store_local,
    open_task_store_local,
};
use crate::ui::components::Formatter;
use crate::ui::theme::ActiveTheme;

use super::knowledge::LAST_KNOWLEDGE_PUSH_PROJECT_KEY;
use super::status::pull_watermark_key;
use super::sync::execute_sync_with_output;
use super::{CloudAdoptUnknownArgs, CloudPurgeForeignArgs, CloudSyncArgs, project_ids_match};
use crate::cloud::CloudSyncerExt;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct ForeignIdentityMetadataCleanup {
    pub(super) team_watermarks: usize,
    pub(super) team_registrations: usize,
    pub(super) knowledge_project: usize,
}

impl ForeignIdentityMetadataCleanup {
    fn total(self) -> usize {
        self.team_watermarks + self.team_registrations + self.knowledge_project
    }
}

/// Return the metadata keys that belong to another cloud identity. The
/// watermark prefix is intentionally broad: purge-foreign must invalidate
/// every team pull watermark after deleting local content.
pub(super) fn foreign_identity_metadata_keys(
    metadata: &[(String, String)],
    current_project: &str,
) -> Vec<String> {
    let current_suffix = format!("_{current_project}");
    metadata
        .iter()
        .filter(|(key, value)| {
            (key.starts_with("last_team_pull_at_")
                || (key.starts_with("team_project_registered_") && !key.ends_with(&current_suffix)))
                || (key == LAST_KNOWLEDGE_PUSH_PROJECT_KEY && value != current_project)
        })
        .map(|(key, _)| key.clone())
        .collect()
}

pub(super) fn metadata_cleanup_counts(
    metadata: &[(String, String)],
    current_project: &str,
) -> ForeignIdentityMetadataCleanup {
    foreign_identity_metadata_keys(metadata, current_project)
        .into_iter()
        .fold(
            ForeignIdentityMetadataCleanup::default(),
            |mut counts, key| {
                if key.starts_with("last_team_pull_at_") {
                    counts.team_watermarks += 1;
                } else if key.starts_with("team_project_registered_") {
                    counts.team_registrations += 1;
                } else if key == LAST_KNOWLEDGE_PUSH_PROJECT_KEY {
                    counts.knowledge_project += 1;
                }
                counts
            },
        )
}

/// Clear local identity markers after the foreign content rows have been
/// removed. Keep the prefix delete for team watermarks so newly introduced
/// team scopes cannot survive a purge merely because this code does not know
/// their full key shape yet.
pub(super) fn clear_foreign_identity_metadata(
    queue: &crate::cloud::SyncQueue,
    current_project: &str,
) -> anyhow::Result<ForeignIdentityMetadataCleanup> {
    let team_watermarks = queue.delete_metadata_with_prefix("last_team_pull_at_")?;
    let metadata = queue.list_metadata()?;
    let mut counts = ForeignIdentityMetadataCleanup {
        team_watermarks,
        ..Default::default()
    };
    for key in foreign_identity_metadata_keys(&metadata, current_project) {
        if key.starts_with("last_team_pull_at_") {
            continue;
        }
        queue.delete_metadata(&key)?;
        if key.starts_with("team_project_registered_") {
            counts.team_registrations += 1;
        } else if key == LAST_KNOWLEDGE_PUSH_PROJECT_KEY {
            counts.knowledge_project += 1;
        }
    }
    Ok(counts)
}

/// Default age (in days) beyond which the active pull scope is considered stale and a
/// destructive purge is refused. A purge on a machine that has not pulled
/// recently re-pulls an out-of-date snapshot over freshly deleted local rows.
pub const PURGE_STALE_THRESHOLD_DAYS: i64 = 7;

/// Maximum rows printed per entity kind in the human-readable dry-run listing.
/// The full set is always available via `--json`.
const PURGE_DRY_RUN_PRINT_LIMIT: usize = 50;

/// One row that `cas cloud purge-foreign` would delete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurgeEntity {
    /// Entity kind: "entry" | "task" | "rule" | "skill".
    pub kind: &'static str,
    pub id: String,
    /// Human label (title/name/first content line) — may be empty.
    pub label: String,
    /// Evidence that made this row purgeable. This is rendered in dry-run
    /// output so a destructive preview names the classifier it relied on.
    pub evidence: PurgeEvidence,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurgeEvidence {
    /// Persisted origin, session cwd, peer evidence, or an explicitly included
    /// unknown row.
    pub source: &'static str,
    /// Stored origin project, or the peer project whose activity proves the
    /// row's home.
    pub project: String,
}

impl PurgeEntity {
    pub fn with_evidence(
        kind: &'static str,
        id: impl Into<String>,
        label: impl Into<String>,
        source: &'static str,
        project: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            id: id.into(),
            label: label.into(),
            evidence: PurgeEvidence {
                source,
                project: project.into(),
            },
        }
    }

    fn evidence_label(&self) -> String {
        match self.evidence.source {
            "peer-evidence" => format!("peer-evidence + home project: {}", self.evidence.project),
            "session_cwd" => format!("session cwd: {}", self.evidence.project),
            "unknown" => "unknown provenance (explicitly included)".to_string(),
            _ => format!("origin_project: {}", self.evidence.project),
        }
    }
}

/// The concrete set of rows a purge would delete.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PurgeDeleteSet {
    pub entries: Vec<PurgeEntity>,
    pub tasks: Vec<PurgeEntity>,
    pub rules: Vec<PurgeEntity>,
    pub skills: Vec<PurgeEntity>,
    /// Dependency edges attached to deleted foreign tasks; they have no
    /// user-facing title.
    pub dependencies: usize,
}

impl PurgeDeleteSet {
    pub fn total(&self) -> usize {
        self.entries.len() + self.tasks.len() + self.rules.len() + self.skills.len()
    }

    fn groups(&self) -> [(&'static str, &Vec<PurgeEntity>); 4] {
        [
            ("entries", &self.entries),
            ("tasks", &self.tasks),
            ("rules", &self.rules),
            ("skills", &self.skills),
        ]
    }

    pub(crate) fn to_json(&self) -> serde_json::Value {
        let render = |rows: &Vec<PurgeEntity>| {
            rows.iter()
                .map(|e| {
                    serde_json::json!({
                        "id": e.id,
                        "label": e.label,
                        "evidence": {
                            "source": e.evidence.source,
                            "project": e.evidence.project,
                        },
                    })
                })
                .collect::<Vec<_>>()
        };
        serde_json::json!({
            "entries": render(&self.entries),
            "tasks": render(&self.tasks),
            "rules": render(&self.rules),
            "skills": render(&self.skills),
            "dependencies": self.dependencies,
            "total": self.total(),
        })
    }
}

/// A foreign row found by doctor but intentionally retained by purge because
/// the classifier cannot safely decide ownership (for example, an id
/// collision or an unattributed replica).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurgeRetainedTask {
    pub id: String,
    pub title: String,
    pub reason: String,
    /// Home project from the cross-database classifier, when known. This is
    /// used only to print a scoped, operator-confirmed remote DELETE command.
    pub home_project: Option<String>,
}

impl PurgeRetainedTask {
    /// A collision cannot be auto-deleted because the short task id may name
    /// two different tasks. Give the operator the safe, explicit reassignment
    /// path after they confirm the local `(id, title)` owner.
    fn operator_command_with_endpoint(&self, endpoint: &str) -> Option<String> {
        if self.reason.starts_with("id collision") {
            return Some(format!(
                "task action=show id={}; then task action=update id={} origin_project=<confirmed canonical id>",
                self.id, self.id
            ));
        }
        if self.reason.starts_with("accepted proposal") {
            return None;
        }
        let home_project = self.home_project.as_deref()?.trim();
        if home_project.is_empty() {
            return None;
        }
        Some(remote_task_delete_command(
            endpoint,
            &self.id,
            &self.title,
            home_project,
        ))
    }
}

/// Render a deliberately manual remote deletion command for a task that the
/// local purge cannot safely classify. The operator must confirm the exact
/// `(id, title)` in the task's home project before running it.
pub(crate) fn remote_task_delete_command(
    endpoint: &str,
    id: &str,
    title: &str,
    home_project: &str,
) -> String {
    let home_project = home_project.trim();
    let encoded_id = urlencoding::encode(id);
    let encoded_project = urlencoding::encode(home_project);
    format!(
        "confirm (id={id}, title={title:?}) in home project `{home_project}`, then run: curl -fsS -X DELETE '{}/api/sync/task/{encoded_id}?project_id={encoded_project}' -H 'Authorization: Bearer $CAS_TOKEN'",
        endpoint.trim_end_matches('/')
    )
}

/// The shared result consumed by purge and doctor's cross-project check. The
/// report count is the doctor's peer/evidence count; the delete set is the
/// concrete, safety-filtered set purge can actually reach.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurgeForeignAnalysis {
    pub delete_set: PurgeDeleteSet,
    pub foreign_task_count: usize,
    pub retained_foreign_tasks: Vec<PurgeRetainedTask>,
    pub unattributed_task_count: usize,
    pub collision_count: usize,
}

/// Canonical attribution fields accepted by old and new local content stores.
/// An absent field remains ineligible for default purge classification.
const PURGE_PROJECT_COLUMNS: &[&str] = &[
    "origin_project",
    "project_canonical_id",
    "origin_project_id",
    "project_id",
];

fn first_existing_project_column(
    conn: &rusqlite::Connection,
    table: &str,
    preferred: &[&'static str],
) -> anyhow::Result<Option<&'static str>> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let columns = stmt.query_map([], |row| row.get::<_, String>(1))?;
    let existing: BTreeSet<String> = columns.collect::<Result<_, _>>()?;
    Ok(preferred
        .iter()
        .copied()
        .find(|column| existing.contains(*column)))
}

/// Read ids + labels only when a row explicitly carries a project attribution
/// different from the current canonical id. Missing tables or attribution
/// columns are treated as empty: legacy rows are not safe to call foreign.
fn attributed_rows(
    conn: &rusqlite::Connection,
    kind: &'static str,
    table: &str,
    label_sql: &str,
    current_project: &str,
) -> anyhow::Result<Vec<PurgeEntity>> {
    let Some(project_column) = first_existing_project_column(
        conn,
        table,
        if table == "tasks" {
            &[
                "origin_project",
                "project_canonical_id",
                "origin_project_id",
                "project_id",
            ]
        } else {
            PURGE_PROJECT_COLUMNS
        },
    )?
    else {
        return Ok(Vec::new());
    };

    let sql = format!(
        "SELECT id, {label_sql}, {project_column} FROM {table}
         WHERE NULLIF(trim({project_column}), '') IS NOT NULL
         ORDER BY id"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mapped = stmt.query_map([], |row| {
        Ok((
            (
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?.unwrap_or_default(),
            ),
            row.get::<_, String>(2)?,
        ))
    })?;
    let rows = mapped.collect::<Result<Vec<_>, _>>()?;
    Ok(rows
        .into_iter()
        .filter(|(_, stored_project)| {
            !stored_project.trim().eq_ignore_ascii_case("unknown")
                && !project_ids_match(stored_project, current_project)
        })
        .map(|((id, label), stored_project)| {
            PurgeEntity::with_evidence(kind, id, label, "origin_project", stored_project)
        })
        .collect())
}

/// A task materialized by an accepted cross-project proposal is intentionally
/// retained in the target project even though its origin belongs to a peer.
/// Only the local acceptance record says so (cas-11ba): the accept path and
/// the sync pull of a server-attested proposal write `accepted_proposal_targets`,
/// while task notes are free text a close or cancel reason can fill.
fn is_accepted_proposal_task(
    conn: &rusqlite::Connection,
    task_id: &str,
    current_project: &str,
) -> anyhow::Result<bool> {
    let has_table = conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM sqlite_master
             WHERE type = 'table' AND name = 'accepted_proposal_targets'
         )",
        [],
        |row| row.get::<_, bool>(0),
    )?;
    if !has_table {
        return Ok(false);
    }
    use rusqlite::OptionalExtension;
    let target: Option<String> = conn
        .query_row(
            "SELECT target_project_canonical_id FROM accepted_proposal_targets WHERE task_id = ?1",
            [task_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(target.is_some_and(|target| project_ids_match(&target, current_project)))
}

/// A task with a local external-blocker projection is deliberately retained:
/// `blocks_origin_task_id` created this origin-side row and the projection is
/// the local model for that cross-project handoff.
fn has_external_task_dependency(
    conn: &rusqlite::Connection,
    task_id: &str,
) -> anyhow::Result<bool> {
    let result = conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM sqlite_master
             WHERE type = 'table' AND name = 'external_task_dependencies'
         )",
        [],
        |row| row.get::<_, bool>(0),
    )?;
    if !result {
        return Ok(false);
    }
    Ok(conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM external_task_dependencies
             WHERE origin_task_id = ?1
         )",
        [task_id],
        |row| row.get(0),
    )?)
}

fn count_proven_attributed_rules(
    conn: &rusqlite::Connection,
    delete_set: &PurgeDeleteSet,
) -> anyhow::Result<usize> {
    if first_existing_project_column(conn, "rules", &["status"])?.is_none() {
        return Ok(0);
    }
    let mut count = 0;
    for row in &delete_set.rules {
        if conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM rules WHERE id = ?1 AND lower(status) = 'proven')",
            [&row.id],
            |result| result.get::<_, bool>(0),
        )? {
            count += 1;
        }
    }
    Ok(count)
}

fn count_purge_dependencies(
    conn: &rusqlite::Connection,
    foreign_tasks: &[PurgeEntity],
) -> anyhow::Result<usize> {
    let foreign_ids: BTreeSet<&str> = foreign_tasks.iter().map(|task| task.id.as_str()).collect();
    if foreign_ids.is_empty() {
        return Ok(0);
    }

    let mut stmt = match conn.prepare("SELECT from_id, to_id FROM dependencies") {
        Ok(stmt) => stmt,
        Err(error) if error.to_string().contains("no such table") => return Ok(0),
        Err(error) => return Err(error.into()),
    };
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut count = 0;
    for row in rows {
        let (from_id, to_id) = row?;
        if foreign_ids.contains(from_id.as_str()) || foreign_ids.contains(to_id.as_str()) {
            count += 1;
        }
    }
    Ok(count)
}

/// Read the ids + labels of every row a purge would delete.
///
/// Missing tables are treated as empty rather than fatal: a database that
/// predates one of these stores must still be previewable. Rows without an
/// explicit project attribution remain local legacy data and are retained.
pub(super) fn collect_purge_delete_set(
    conn: &rusqlite::Connection,
    current_project: &str,
) -> anyhow::Result<PurgeDeleteSet> {
    let mut tasks = Vec::new();
    for task in attributed_rows(conn, "task", "tasks", "title", current_project)? {
        // Fail closed if a safety lookup cannot be completed. The caller gets
        // the database error rather than a misleadingly smaller delete set.
        if !is_accepted_proposal_task(conn, &task.id, current_project)?
            && !has_external_task_dependency(conn, &task.id)?
        {
            tasks.push(task);
        }
    }
    Ok(PurgeDeleteSet {
        entries: attributed_rows(
            conn,
            "entry",
            "entries",
            "COALESCE(NULLIF(title, ''), substr(content, 1, 80))",
            current_project,
        )?,
        tasks: tasks.clone(),
        rules: attributed_rows(
            conn,
            "rule",
            "rules",
            "substr(content, 1, 80)",
            current_project,
        )?,
        skills: attributed_rows(conn, "skill", "skills", "name", current_project)?,
        dependencies: count_purge_dependencies(conn, &tasks)?,
    })
}

/// Combine the explicit project-column classifier with doctor's read-only
/// cross-database activity evidence. Peer evidence may only expand the task
/// set for rows whose persisted `origin_project` says this is the current
/// project; missing provenance, id collisions, and unattributed replicas are
/// never promoted to deletions.
pub(crate) fn collect_purge_delete_set_with_report(
    conn: &rusqlite::Connection,
    current_project: &str,
    report: &crate::cli::foreign_rows::ForeignRowReport,
) -> anyhow::Result<PurgeForeignAnalysis> {
    collect_purge_delete_set_with_report_options(conn, current_project, report, false)
}

pub(super) fn collect_purge_delete_set_with_report_options(
    conn: &rusqlite::Connection,
    current_project: &str,
    report: &crate::cli::foreign_rows::ForeignRowReport,
    include_unknown: bool,
) -> anyhow::Result<PurgeForeignAnalysis> {
    let mut delete_set = collect_purge_delete_set(conn, current_project)?;
    let collision_ids = report
        .collisions
        .iter()
        .map(|collision| collision.id.as_str())
        .collect::<BTreeSet<_>>();
    let unattributed_ids = report
        .unattributed
        .iter()
        .map(|row| row.id.as_str())
        .collect::<BTreeSet<_>>();
    // An explicit origin value cannot override the doctor's safety verdict for
    // a collision or an unattributed replica. Both categories are retained.
    delete_set.tasks.retain(|task| {
        !collision_ids.contains(task.id.as_str()) && !unattributed_ids.contains(task.id.as_str())
    });
    let mut known_task_ids = delete_set
        .tasks
        .iter()
        .map(|task| task.id.clone())
        .collect::<BTreeSet<_>>();

    for foreign in &report.foreign {
        if known_task_ids.contains(&foreign.id) {
            continue;
        }
        if collision_ids.contains(foreign.id.as_str())
            || unattributed_ids.contains(foreign.id.as_str())
        {
            continue;
        }
        let origin_is_current = foreign
            .origin_project
            .as_deref()
            .is_some_and(|origin| project_ids_match(origin, current_project));
        if !origin_is_current {
            continue;
        }
        if is_accepted_proposal_task(conn, &foreign.id, current_project)?
            || has_external_task_dependency(conn, &foreign.id)?
        {
            continue;
        }
        delete_set.tasks.push(PurgeEntity::with_evidence(
            "task",
            foreign.id.clone(),
            foreign.title.clone(),
            "peer-evidence",
            foreign.home_project.clone(),
        ));
        known_task_ids.insert(foreign.id.clone());
    }
    for row in &report.provenance {
        let (source, project) = match &row.state {
            crate::cli::foreign_rows::ProvenanceState::Foreign { project, source } =>
                (*source, project.as_str()),
            crate::cli::foreign_rows::ProvenanceState::Unknown if include_unknown =>
                ("unknown", "unknown"),
            _ => continue,
        };
        let (rows, kind) = match row.kind {
            "task" => (&mut delete_set.tasks, "task"),
            "entry" => (&mut delete_set.entries, "entry"),
            "rule" => (&mut delete_set.rules, "rule"),
            _ => continue,
        };
        if rows.iter().any(|existing| existing.id == row.id) {
            continue;
        }
        if kind == "task"
            && (collision_ids.contains(row.id.as_str())
                || is_accepted_proposal_task(conn, &row.id, current_project)?
                || has_external_task_dependency(conn, &row.id)?)
        {
            continue;
        }
        rows.push(PurgeEntity::with_evidence(kind, &row.id, &row.label, source, project));
    }
    delete_set
        .tasks
        .sort_by(|left, right| left.id.cmp(&right.id));
    delete_set.entries.sort_by(|left, right| left.id.cmp(&right.id));
    delete_set.rules.sort_by(|left, right| left.id.cmp(&right.id));
    delete_set.dependencies = count_purge_dependencies(conn, &delete_set.tasks)?;

    let mut retained_foreign_tasks = Vec::new();
    for foreign in &report.foreign {
        if delete_set
            .tasks
            .iter()
            .any(|task| task.id == foreign.id && task.label.trim() == foreign.title.trim())
        {
            continue;
        }
        let reason = if collision_ids.contains(foreign.id.as_str()) {
            "id collision across peer rows; purge fails closed".to_string()
        } else if unattributed_ids.contains(foreign.id.as_str()) {
            "unattributed replica; purge fails closed".to_string()
        } else if is_accepted_proposal_task(conn, &foreign.id, current_project)? {
            "accepted proposal materialized for this project".to_string()
        } else if has_external_task_dependency(conn, &foreign.id)? {
            "blocks_origin external dependency is retained locally".to_string()
        } else if foreign.origin_project.is_none() {
            "origin_project is missing; peer evidence is advisory and purge fails closed"
                .to_string()
        } else {
            "row is not explicitly attributed to the current project".to_string()
        };
        retained_foreign_tasks.push(PurgeRetainedTask {
            id: foreign.id.clone(),
            title: foreign.title.clone(),
            reason,
            home_project: Some(foreign.home_project.clone()),
        });
    }

    Ok(PurgeForeignAnalysis {
        delete_set,
        foreign_task_count: report.foreign.len(),
        retained_foreign_tasks,
        unattributed_task_count: report.unattributed.len(),
        collision_count: report.collisions.len(),
    })
}

/// Build the same purge analysis used by the destructive command from an
/// already-collected doctor report. The database remains read-only.
pub fn purge_analysis_for_report(
    cas_root: &Path,
    current_project: &str,
    report: &crate::cli::foreign_rows::ForeignRowReport,
) -> anyhow::Result<PurgeForeignAnalysis> {
    let db_path = cas_root.join("cas.db");
    let conn = rusqlite::Connection::open_with_flags(
        db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    collect_purge_delete_set_with_report(&conn, current_project, report)
}

/// A named reason the purge refuses to run destructively.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PurgeRefusal {
    /// No successful cloud pull is recorded at all.
    NeverPulled,
    /// The last successful pull is older than the configured threshold.
    StalePull {
        last_pull_at: String,
        age_days: i64,
        threshold_days: i64,
    },
    /// The active pull timestamp exists but cannot be parsed — treated as unknown, and
    /// unknown is not safe.
    UnreadablePullTimestamp { last_pull_at: String },
    /// Local rows are still queued for push: deleting them loses work the
    /// cloud has never seen, and the re-pull cannot restore it.
    UnpushedRows { pending: usize, sample: Vec<String> },
    /// More than half of all local tasks would be removed. This is a hard
    /// stop because a project-scoped classifier has likely lost attribution.
    TooManyForeignTasks { foreign: usize, total: usize },
    /// A proven rule would be removed. Proven rules are never force-deletable.
    ProvenRule { count: usize },
}

impl PurgeRefusal {
    /// Single-sentence, self-explaining reason (AC2: "the refusal names the reason").
    pub fn reason(&self) -> String {
        match self {
            PurgeRefusal::NeverPulled => {
                "no successful cloud pull recorded for the active sync scope \
— a purge would delete local rows and re-pull from an unverified baseline"
                    .to_string()
            }
            PurgeRefusal::StalePull {
                last_pull_at,
                age_days,
                threshold_days,
            } => format!(
                "stale cloud sync: last successful pull was {age_days} days ago ({last_pull_at}), \
threshold is {threshold_days} days — the re-pull would restore an out-of-date snapshot over \
everything deleted since"
            ),
            PurgeRefusal::UnreadablePullTimestamp { last_pull_at } => format!(
                "cannot read the active pull timestamp ({last_pull_at:?}); sync freshness is unknown and \
unknown is not safe for a destructive purge"
            ),
            PurgeRefusal::UnpushedRows { pending, sample } => format!(
                "{pending} local change(s) are still queued for push and have never reached the \
cloud (e.g. {}) — the purge would delete them and the re-pull cannot bring them back",
                sample.join(", ")
            ),
            PurgeRefusal::TooManyForeignTasks { foreign, total } => crate::gates::tag("G-145",format!(
                "refusing to purge foreign tasks: {foreign} of {total} local tasks exceed the 50% \
safety limit — review project attribution before deleting anything"
            )),
            PurgeRefusal::ProvenRule { count } => format!(
                "refusing to purge {count} proven rule{} — proven rules are protected even with --force",
                if *count == 1 { "" } else { "s" }
            ),
        }
    }

    /// Stable machine-readable code for --json consumers.
    pub fn code(&self) -> &'static str {
        match self {
            PurgeRefusal::NeverPulled => "never_pulled",
            PurgeRefusal::StalePull { .. } => "stale_pull",
            PurgeRefusal::UnreadablePullTimestamp { .. } => "unreadable_pull_timestamp",
            PurgeRefusal::UnpushedRows { .. } => "unpushed_rows",
            PurgeRefusal::TooManyForeignTasks { .. } => "too_many_foreign_tasks",
            PurgeRefusal::ProvenRule { .. } => "proven_rule",
        }
    }

    pub(super) fn is_hard(&self) -> bool {
        matches!(
            self,
            PurgeRefusal::TooManyForeignTasks { .. } | PurgeRefusal::ProvenRule { .. }
        )
    }
}

/// Safety limits that are intrinsic to the classifier and cannot be bypassed
/// by `--force`. `proven_rule_count` is computed from the same attribution
/// predicate as the delete set, so a proven local rule never trips this guard.
#[cfg(test)]
pub(super) fn evaluate_purge_hard_guards(
    delete_set: &PurgeDeleteSet,
    total_tasks: usize,
    proven_rule_count: usize,
) -> Vec<PurgeRefusal> {
    evaluate_purge_hard_guards_with_options(delete_set, total_tasks, proven_rule_count, false)
}

// gate[G-145 purge]: Majority-foreign task preservation
// gate-audit[allow_majority_foreign]: bypass G-145 CLI purge tags the accepted majority-foreign deletion decision.
// gate-audit[accepted_by]: execute_purge_foreign_with_output
// gate-audit[forward]: G-145 Pure purge-policy classification; execute_purge_foreign_with_output emits the refusal code.
pub(super) fn evaluate_purge_hard_guards_with_options(
    delete_set: &PurgeDeleteSet,
    total_tasks: usize,
    proven_rule_count: usize,
    allow_majority_foreign: bool,
) -> Vec<PurgeRefusal> {
    let mut refusals = Vec::new();
    if !allow_majority_foreign
        && total_tasks > 0
        && delete_set.tasks.len().saturating_mul(2) > total_tasks
    {
        refusals.push(PurgeRefusal::TooManyForeignTasks {
            foreign: delete_set.tasks.len(),
            total: total_tasks,
        });
    }
    if proven_rule_count > 0 {
        refusals.push(PurgeRefusal::ProvenRule {
            count: proven_rule_count,
        });
    }
    refusals
}

// gate-audit[allow_majority_foreign]: input Validates the required --yes pairing; this helper accepts no deletion or policy waiver.
pub(super) fn validate_majority_foreign_override(
    allow_majority_foreign: bool,
    yes: bool,
) -> anyhow::Result<()> {
    if allow_majority_foreign && !yes {
        anyhow::bail!(
            "--allow-majority-foreign requires --yes; review a fresh --dry-run before applying"
        );
    }
    Ok(())
}

/// Apply a previously classified delete set atomically. This function accepts
/// only concrete row ids from `PurgeDeleteSet`; it never re-runs an unscoped
/// `DELETE FROM <table>` predicate.
pub(super) fn delete_purge_rows(
    conn: &mut rusqlite::Connection,
    delete_set: &PurgeDeleteSet,
) -> anyhow::Result<usize> {
    let tx = conn.transaction()?;
    let mut deleted = 0;
    for (table, rows) in [
        ("entries", &delete_set.entries),
        ("tasks", &delete_set.tasks),
        ("rules", &delete_set.rules),
        ("skills", &delete_set.skills),
    ] {
        for row in rows {
            let sql = if table == "tasks" {
                format!("DELETE FROM {table} WHERE id = ?1 AND trim(title) = trim(?2)")
            } else {
                format!("DELETE FROM {table} WHERE id = ?1")
            };
            let result = if table == "tasks" {
                tx.execute(&sql, rusqlite::params![&row.id, &row.label])
            } else {
                tx.execute(&sql, [&row.id])
            };
            match result {
                Ok(count) => deleted += count,
                Err(error) if error.to_string().contains("no such table") => break,
                Err(error) => return Err(error.into()),
            }
        }
    }

    // Remove only dependency edges attached to a foreign task. Edges between
    // retained local/legacy tasks must survive the purge.
    for task in &delete_set.tasks {
        match tx.execute(
            "DELETE FROM dependencies WHERE from_id = ?1 OR to_id = ?1",
            [&task.id],
        ) {
            Ok(_) => {}
            Err(error) if error.to_string().contains("no such table") => break,
            Err(error) => return Err(error.into()),
        }
    }

    // Reset last_pull_at only when rows were actually removed so a no-op
    // cleanup does not force an unnecessary full pull.
    if delete_set.total() > 0 {
        match tx.execute("DELETE FROM sync_metadata WHERE key = 'last_pull_at'", []) {
            Ok(_) => {}
            Err(error) if error.to_string().contains("no such table") => {}
            Err(error) => return Err(error.into()),
        }
    }
    verify_purge_deleted_count(delete_set.total(), deleted)?;
    tx.commit()?;
    Ok(deleted)
}

/// Peer evidence identifies a task replica whose persisted origin still names
/// this project. A scoped pull would otherwise accept that row immediately
/// after the local delete. Keep the concrete plan row in the local quarantine
/// ledger so the follow-up pull cannot re-admit it or enqueue it for push.
pub(super) fn quarantine_peer_evidence_rows(
    queue: &SyncQueue,
    delete_set: &PurgeDeleteSet,
    delete_set_hash: &str,
) -> anyhow::Result<usize> {
    let mut quarantined = 0;
    for row in &delete_set.tasks {
        if row.evidence.source != "peer-evidence" {
            continue;
        }
        let reason =
            format!("purge-foreign peer-evidence row from verified delete-set {delete_set_hash}");
        if queue.quarantine_row(crate::cloud::QUARANTINE_TASK, &row.id, &reason)? {
            quarantined += 1;
        }
    }
    Ok(quarantined)
}

/// Confirm that every row in the verified plan was removed before reporting a
/// successful purge. A changed title, missing table, or other store mutation
/// must become a non-zero failure rather than a silent partial cleanup.
fn verify_purge_deleted_count(planned: usize, deleted: usize) -> anyhow::Result<()> {
    if deleted != planned {
        anyhow::bail!(
            "refusing purge: verified delete set planned {planned} row(s), but only {deleted} were removed; run --dry-run again"
        );
    }
    Ok(())
}

/// Check the post-pull store for rows that belonged to the applied plan. This
/// catches a cloud response that reintroduces a planned row through a path not
/// covered by the local quarantine or scope guard.
fn count_remaining_purge_rows(
    conn: &rusqlite::Connection,
    delete_set: &PurgeDeleteSet,
) -> anyhow::Result<usize> {
    let mut remaining = 0;
    for (table, rows) in [
        ("entries", &delete_set.entries),
        ("tasks", &delete_set.tasks),
        ("rules", &delete_set.rules),
        ("skills", &delete_set.skills),
    ] {
        for row in rows {
            let sql = format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE id = ?1)");
            match conn.query_row(&sql, [&row.id], |result| result.get::<_, bool>(0)) {
                Ok(true) => remaining += 1,
                Ok(false) => {}
                Err(error) if error.to_string().contains("no such table") => break,
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(remaining)
}

/// Parse a `last_pull_at` value. Accepts RFC3339 (what the syncer writes) and
/// the naive `%Y-%m-%d %H:%M:%S` shape older rows may carry.
pub(super) fn parse_sync_timestamp(raw: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    let raw = raw.trim();
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(raw) {
        return Some(dt.with_timezone(&chrono::Utc));
    }
    for fmt in ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S%.f"] {
        if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(raw, fmt) {
            return Some(naive.and_utc());
        }
    }
    None
}

/// Decide whether a destructive purge is safe. Pure — takes the observed state,
/// returns every reason to refuse (empty = safe). Pending pushes must represent
/// work the concrete plan would lose, not a generic backlog. The foreign-row
/// classifier exempts intentional replicas and preserves every other queue row,
/// so its inspection passes an empty at-risk list.
pub(super) fn evaluate_purge_safety(
    last_pull_at: Option<&str>,
    pending_pushes: &[(String, String)],
    now: chrono::DateTime<chrono::Utc>,
    threshold_days: i64,
) -> Vec<PurgeRefusal> {
    let mut refusals = Vec::new();

    match last_pull_at.map(str::trim).filter(|s| !s.is_empty()) {
        None => refusals.push(PurgeRefusal::NeverPulled),
        Some(raw) => match parse_sync_timestamp(raw) {
            None => refusals.push(PurgeRefusal::UnreadablePullTimestamp {
                last_pull_at: raw.to_string(),
            }),
            Some(ts) => {
                let age_days = (now - ts).num_days();
                if age_days > threshold_days {
                    refusals.push(PurgeRefusal::StalePull {
                        last_pull_at: raw.to_string(),
                        age_days,
                        threshold_days,
                    });
                }
            }
        },
    }

    if !pending_pushes.is_empty() {
        refusals.push(PurgeRefusal::UnpushedRows {
            pending: pending_pushes.len(),
            sample: pending_pushes
                .iter()
                .take(5)
                .map(|(kind, id)| format!("{kind}:{id}"))
                .collect(),
        });
    }

    refusals
}

/// Content backlog counted by doctor, independently of purge safety.
///
/// Entry access reinforcement is observational metadata written by
/// `SessionStart` through `SyncingEntryStore`; it is not a content mutation
/// that doctor can classify from the queue row alone. Tasks, rules and skills
/// remain in this content-only count; purge uses the full reader below and
/// reports surviving rows of every kind as information.
///
/// Fails CLOSED. Only an absent `sync_queue` table is "no pending pushes";
/// every other read failure (schema drift, corruption, a row that will not
/// decode) is propagated so the purge refuses loudly. Silently returning zero
/// here would conceal an unreadable queue before a destructive purge.
pub(crate) fn pending_content_pushes(
    conn: &rusqlite::Connection,
) -> anyhow::Result<Vec<(String, String)>> {
    Ok(queued_purge_changes(conn)?
        .into_iter()
        .filter(|(kind, _)| {
            matches!(
                kind.to_ascii_lowercase().as_str(),
                "task" | "rule" | "skill"
            )
        })
        .collect())
}

/// Read every queue kind before applying informational purge exclusions. Even
/// an unrelated row that cannot decode must fail closed, never vanish from the
/// preview. Doctor's content-only count shares this reader through the filter
/// above, while purge reports all surviving queue rows.
fn queued_purge_changes(conn: &rusqlite::Connection) -> anyhow::Result<Vec<(String, String)>> {
    let mut stmt = match conn.prepare(
        "SELECT entity_type, entity_id FROM sync_queue
         ORDER BY id",
    ) {
        Ok(s) => s,
        // Table absent (older database) — there is genuinely nothing queued.
        Err(e) if e.to_string().contains("no such table") => return Ok(Vec::new()),
        Err(e) => {
            return Err(anyhow::anyhow!(
                "cannot read the sync queue to check for unpushed local changes: {e}"
            ));
        }
    };
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(|e| {
            anyhow::anyhow!("cannot read the sync queue to check for unpushed local changes: {e}")
        })?;

    let mut out = Vec::new();
    for row in rows {
        // No .flatten(): a row that fails to decode must not vanish into a
        // shorter "pending" list that reads as safe.
        let (entity_type, entity_id) = row.map_err(|e| {
            anyhow::anyhow!("unreadable row in the sync queue while checking unpushed changes: {e}")
        })?;
        out.push((entity_type, entity_id));
    }
    Ok(out)
}

/// Queued rows of any kind that would survive the purge. A foreign replica may
/// still have a local queue row because an older client pushed it before the
/// origin guard existed; deleting that replica is the cleanup itself, not a
/// loss of user work. Queue rows outside the concrete delete set are preserved
/// and reported as information; they cannot make the purge lose local work and
/// therefore never activate the unpushed-work refusal.
pub(crate) fn queued_changes_outside_purge(
    conn: &rusqlite::Connection,
    delete_set: &PurgeDeleteSet,
) -> anyhow::Result<Vec<(String, String)>> {
    let doomed = delete_set
        .groups()
        .into_iter()
        .flat_map(|(kind, rows)| rows.iter().map(move |row| (kind, row.id.as_str())))
        .map(|(kind, id)| {
            let queue_kind = match kind {
                "entries" => "entry",
                "tasks" => "task",
                "rules" => "rule",
                "skills" => "skill",
                _ => kind,
            };
            (queue_kind.to_string(), id.to_string())
        })
        .collect::<BTreeSet<_>>();

    let deleted_tasks = delete_set
        .tasks
        .iter()
        .map(|row| row.id.as_str())
        .collect::<BTreeSet<_>>();
    Ok(queued_purge_changes(conn)?
        .into_iter()
        .filter(|(kind, id)| {
            let kind = kind.to_ascii_lowercase();
            if doomed.contains(&(kind.clone(), id.clone())) {
                return false;
            }
            // SyncingTaskStore uses from_id:to_id:dep_type for both upserts
            // and deletes. These edges are removed with either endpoint;
            // inspect the queued identity even when the local edge is absent.
            if matches!(kind.as_str(), "task_dependency" | "task_dependencies") {
                let mut parts = id.splitn(3, ':');
                if let (Some(from), Some(to), Some(_)) = (parts.next(), parts.next(), parts.next())
                {
                    return !deleted_tasks.contains(from) && !deleted_tasks.contains(to);
                }
            }
            true
        })
        .collect())
}

/// Crash-safe backup of a live WAL database.
///
/// `std::fs::copy` of `cas.db` silently omits `-wal`/`-shm`, so every committed
/// transaction still sitting in the WAL is missing from the "backup" — the one
/// artifact a destructive purge depends on. `VACUUM INTO` asks SQLite itself to
/// materialise a consistent snapshot (WAL content included) into a new file.
pub(super) fn backup_database_crash_safe(db_path: &Path, backup_path: &Path) -> anyhow::Result<()> {
    if backup_path.exists() {
        anyhow::bail!(
            "refusing to overwrite existing backup at {}",
            backup_path.display()
        );
    }
    let conn = rusqlite::Connection::open(db_path)?;
    // VACUUM INTO requires the destination not to exist (checked above).
    conn.execute("VACUUM INTO ?1", [backup_path.to_string_lossy().as_ref()])
        .map_err(|e| {
            anyhow::anyhow!(
                "failed to write crash-safe backup to {}: {e}",
                backup_path.display()
            )
        })?;
    Ok(())
}

/// Hash the complete, ordered dry-run payload. The hash binds ids, labels, and
/// classifier evidence, so an apply cannot silently switch to a changed
/// classification between its preview and destructive phase.
pub(super) fn purge_delete_set_hash(delete_set: &PurgeDeleteSet) -> String {
    format!(
        "sha256:{:x}",
        Sha256::digest(delete_set.to_json().to_string().as_bytes())
    )
}

fn purge_task_ratio(foreign_tasks: usize, total_tasks: usize) -> f64 {
    if total_tasks == 0 {
        0.0
    } else {
        (foreign_tasks as f64 / total_tasks as f64) * 100.0
    }
}

pub(super) fn verify_purge_delete_set_hash(
    expected: &str,
    fresh_delete_set: &PurgeDeleteSet,
) -> anyhow::Result<()> {
    let actual = purge_delete_set_hash(fresh_delete_set);
    if actual != expected {
        anyhow::bail!(
            "refusing majority-foreign purge: the store changed after the fresh dry-run (delete-set hash {expected} != {actual}); run --dry-run again"
        );
    }
    Ok(())
}

pub(super) struct PurgeInspection {
    pub(super) analysis: PurgeForeignAnalysis,
    pub(super) refusals: Vec<PurgeRefusal>,
    pub(super) non_overlapping_queued_changes: usize,
}

pub(super) fn purge_queue_info(non_overlapping_queued_changes: usize) -> String {
    format!("  Info: {non_overlapping_queued_changes} unrelated queued change(s) preserved")
}

pub(super) fn inspect_purge_state(
    cas_root: &Path,
    project_id: &str,
    total_tasks: usize,
    stale_days: i64,
    allow_majority_foreign: bool,
    include_unknown: bool,
) -> anyhow::Result<PurgeInspection> {
    use rusqlite::OptionalExtension;

    let db_path = cas_root.join("cas.db");
    let conn = rusqlite::Connection::open(&db_path)?;
    // Use doctor's cross-DB classifier so a legacy backfill that stamped
    // foreign rows with this project cannot make purge under-delete them.
    // A failed read is fatal to the purge preview: an incomplete peer scan
    // must not be presented as a complete delete set.
    let doctor_report = crate::cli::foreign_rows::scan(cas_root)?;
    let analysis = collect_purge_delete_set_with_report_options(
        &conn,
        project_id,
        &doctor_report,
        include_unknown,
    )?;
    let proven_rule_count = count_proven_attributed_rules(&conn, &analysis.delete_set)?;
    // cas-7e38: team-linked sync writes only the team+project watermark.
    // Never let a frozen (or freshly unrelated) personal pull authorize this
    // scope. Missing keys remain unknown; config/schema/read failures abort.
    let cloud = CloudConfig::load_from_cas_dir(cas_root)?;
    cloud.validate_team_only().map_err(anyhow::Error::msg)?;
    let key = pull_watermark_key(cloud.active_team_id().as_deref(), project_id);
    let last_pull_at: Option<String> = conn
        .query_row(
            "SELECT value FROM sync_metadata WHERE key = ?1",
            [&key],
            |r| r.get(0),
        )
        .optional()?;
    let pending = queued_changes_outside_purge(&conn, &analysis.delete_set)?;
    // The concrete delete set already exempts intentional replica cleanup.
    // Every remaining queue row survives the purge; its count is information,
    // not evidence of unrecoverable loss. Keep the read above fail-closed.
    let mut refusals =
        evaluate_purge_safety(last_pull_at.as_deref(), &[], chrono::Utc::now(), stale_days);
    refusals.extend(evaluate_purge_hard_guards_with_options(
        &analysis.delete_set,
        total_tasks,
        proven_rule_count,
        allow_majority_foreign,
    ));
    Ok(PurgeInspection {
        analysis,
        refusals,
        non_overlapping_queued_changes: pending.len(),
    })
}

pub(crate) fn execute_purge_foreign(
    args: &CloudPurgeForeignArgs,
    cli: &Cli,
    cas_root: &Path,
) -> anyhow::Result<()> {
    execute_purge_foreign_with_output(args, cli, cas_root, true)
}

pub(super) fn execute_adopt_unknown(
    args: &CloudAdoptUnknownArgs,
    cli: &Cli,
    cas_root: &Path,
) -> anyhow::Result<()> {
    use crate::cli::foreign_rows::ProvenanceState;

    let project = crate::cloud::resolve_canonical_id(cas_root)
        .ok_or_else(|| anyhow::anyhow!("cannot resolve this project's canonical id"))?;
    let db_path = cas_root.join("cas.db");
    let mut conn = rusqlite::Connection::open(&db_path)?;
    let unknown = crate::cli::foreign_rows::read_provenance(&conn, cas_root, &project)?
        .into_iter()
        .filter(|row| matches!(&row.state, ProvenanceState::Unknown))
        .collect::<Vec<_>>();
    if !args.dry_run && !unknown.is_empty() {
        let timestamp = chrono::Utc::now().format("%Y%m%d_%H%M%S");
        let backup = cas_root.join(format!("cas.db.pre-adopt-unknown-{timestamp}"));
        backup_database_crash_safe(&db_path, &backup)?;
        let tx = conn.transaction()?;
        let mut changed = 0;
        for row in &unknown {
            let table = match row.kind {
                "task" => "tasks",
                "entry" => "entries",
                "rule" => "rules",
                _ => continue,
            };
            anyhow::ensure!(
                first_existing_project_column(&tx, table, &["origin_project"])?.is_some(),
                "{table} has no origin_project column; run `cas update --schema-only` first"
            );
            changed += tx.execute(
                &format!("UPDATE {table} SET origin_project = ?1 WHERE id = ?2 AND (origin_project IS NULL OR trim(origin_project) = '' OR lower(trim(origin_project)) = 'unknown')"),
                rusqlite::params![project, row.id],
            )?;
        }
        anyhow::ensure!(changed == unknown.len(), "unknown rows changed during adoption; transaction rolled back");
        tx.commit()?;
    }
    let counts = ["task", "entry", "rule"].map(|kind| unknown.iter().filter(|row| row.kind == kind).count());
    if cli.json {
        println!("{}", serde_json::json!({
            "dry_run": args.dry_run,
            "project": project,
            "unknown": {"tasks": counts[0], "entries": counts[1], "rules": counts[2]},
            "claimed": if args.dry_run { 0 } else { unknown.len() },
        }));
    } else {
        println!(
            "{} {} unknown task(s), {} entry(s), {} rule(s) for project `{project}`.",
            if args.dry_run { "Would claim" } else { "Claimed" },
            counts[0], counts[1], counts[2]
        );
        if args.dry_run { println!("Run `cas cloud adopt-unknown` to claim these rows."); }
    }
    Ok(())
}

/// Execute a foreign-row purge while optionally leaving rendering to the
/// caller. Doctor embeds this operation in its checks array, so a nested
/// purge must not print a second JSON document (or a second human report).
// gate[G-144 purge]: Destructive cloud purge safety state
// gate-audit[force]: bypass G-144 Explicitly accepts recoverability safety refusals; proven-rule and majority limits remain enforced.
// gate-audit[allow_majority_foreign]: bypass G-145 Explicitly accepts deleting a measured majority of foreign task rows.
// gate-audit[bypass_tags]: selector Accumulates already accepted G-144/G-145 response tags; not an independent admission input.
// gate-audit[emit_output]: selector Controls printing after purge; safety policy always runs.
fn execute_purge_foreign_with_output(
    args: &CloudPurgeForeignArgs,
    cli: &Cli,
    cas_root: &Path,
    emit_output: bool,
) -> anyhow::Result<()> {
    use std::sync::Arc;

    use crate::cloud::{CloudSyncer, CloudSyncerConfig, SyncQueue, resolve_canonical_id_for_sync};

    validate_majority_foreign_override(args.allow_majority_foreign, args.yes)?;

    let config = CloudConfig::load_from_cas_dir_inheriting_user_credentials(cas_root)?;
    if config.token.is_none() {
        anyhow::bail!("Not logged in. Run 'cas login' first");
    }

    let project_id = resolve_canonical_id_for_sync(cas_root)
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;

    // cas-7fbb: delete + re-pull must use local openers so the re-pull does
    // not re-feed SyncQueue.
    let store = open_store_local(cas_root)?;
    let task_store = open_task_store_local(cas_root)?;
    let rule_store = open_rule_store_local(cas_root)?;
    let skill_store = open_skill_store_local(cas_root)?;
    // cas-bba4: extra stores required by the extended `CloudSyncer::pull`
    // signature. purge-foreign only deletes content entities (entries/tasks/
    // rules/skills), so these are passed through purely to satisfy the
    // scoped pull contract — the 5 new entity kinds are repopulated from
    // cloud after the local content wipe.
    let spec_store = open_spec_store(cas_root)?;
    let event_store = open_event_store(cas_root)?;
    let prompt_store = open_prompt_store(cas_root)?;
    let file_change_store = open_file_change_store(cas_root)?;
    let commit_link_store = open_commit_link_store(cas_root)?;

    // Count entities before purge
    let entries_before = store.list().map(|v| v.len()).unwrap_or(0);
    let tasks_before = task_store.list(None).map(|v| v.len()).unwrap_or(0);
    let rules_before = rule_store.list().map(|v| v.len()).unwrap_or(0);
    let skills_before = skill_store.list(None).map(|v| v.len()).unwrap_or(0);
    let total_before = entries_before + tasks_before + rules_before + skills_before;

    let db_path = cas_root.join("cas.db");
    let metadata_before = SyncQueue::open_read_only(cas_root)
        .ok()
        .and_then(|queue| queue.list_metadata().ok())
        .unwrap_or_default();
    let metadata_would_clear = metadata_cleanup_counts(&metadata_before, &project_id);

    // cas-a034 / GH #132: resolve the concrete delete set and the safety state
    // BEFORE anything destructive happens, so --dry-run can show exactly what
    // would be lost and a real run can refuse when losing it is unrecoverable.
    let PurgeInspection {
        mut analysis,
        mut refusals,
        mut non_overlapping_queued_changes,
    } = inspect_purge_state(
        cas_root,
        &project_id,
        tasks_before,
        args.stale_days,
        args.allow_majority_foreign,
        args.include_unknown,
    )?;
    let mut delete_set_hash = purge_delete_set_hash(&analysis.delete_set);

    if !args.dry_run {
        // The first inspection is the required dry-run plan. Recompute the
        // complete state immediately before any backup or delete and bind every
        // destructive operation to the first set's hash. A concurrent edit or
        // classifier change therefore fails closed instead of being purged.
        let fresh_total_tasks = task_store.list(None)?.len();
        let fresh = inspect_purge_state(
            cas_root,
            &project_id,
            fresh_total_tasks,
            args.stale_days,
            args.allow_majority_foreign,
            args.include_unknown,
        )?;
        if fresh_total_tasks != tasks_before {
            anyhow::bail!(
                "refusing purge: the store task count changed after the verified dry-run plan ({} != {}); run --dry-run again",
                tasks_before,
                fresh_total_tasks
            );
        }
        verify_purge_delete_set_hash(&delete_set_hash, &fresh.analysis.delete_set)?;
        analysis = fresh.analysis;
        refusals = fresh.refusals;
        non_overlapping_queued_changes = fresh.non_overlapping_queued_changes;
        delete_set_hash = purge_delete_set_hash(&analysis.delete_set);
    }

    let delete_set = &analysis.delete_set;

    if emit_output && cli.json {
        if args.dry_run {
            println!(
                "{}",
                serde_json::json!({
                    "dry_run": true,
                    "include_unknown": args.include_unknown,
                    "project_id": project_id,
                    "entities_before": {
                        "entries": entries_before,
                        "tasks": tasks_before,
                        "rules": rules_before,
                        "skills": skills_before,
                        "total": total_before,
                    },
                    "delete_set": delete_set.to_json(),
                    "delete_set_hash": delete_set_hash,
                    "non_overlapping_queued_changes": non_overlapping_queued_changes,
                    "task_ratio": {
                        "foreign_tasks": delete_set.tasks.len(),
                        "total_tasks": tasks_before,
                        "percent": purge_task_ratio(delete_set.tasks.len(), tasks_before),
                    },
                    "foreign_task_evidence_count": analysis.foreign_task_count,
                    "doctor_exclusions": {
                        "unattributed_tasks": analysis.unattributed_task_count,
                        "id_collisions": analysis.collision_count,
                        "retained_foreign_tasks": analysis.retained_foreign_tasks.len(),
                    },
                    "identity_metadata": {
                        "would_clear": metadata_would_clear.total(),
                        "team_watermarks": metadata_would_clear.team_watermarks,
                        "team_project_registrations": metadata_would_clear.team_registrations,
                        "last_knowledge_push_project_id": metadata_would_clear.knowledge_project,
                    },
                    "retained_foreign_tasks": analysis
                        .retained_foreign_tasks
                        .iter()
                        .map(|row| serde_json::json!({
                            "id": row.id,
                            "title": row.title,
                            "reason": row.reason,
                            "operator_command": row.operator_command_with_endpoint(&config.endpoint),
                        }))
                        .collect::<Vec<_>>(),
                    "refusals": refusals.iter()
                        .map(|r| serde_json::json!({"code": r.code(), "reason": r.reason()}))
                        .collect::<Vec<_>>(),
                "would_refuse": refusals.iter().any(|refusal| {
                        refusal.is_hard() || !args.force
                    }),
                })
            );
            return Ok(());
        }
    } else if emit_output {
        let theme = ActiveTheme::default();
        let mut out = io::stdout();
        let mut fmt = Formatter::stdout(&mut out, theme);
        fmt.newline()?;
        fmt.write_accent("  Purge Foreign Entities")?;
        fmt.newline()?;
        fmt.newline()?;
        fmt.write_muted("  Project: ")?;
        fmt.write_raw(&project_id)?;
        fmt.newline()?;
        if args.include_unknown {
            fmt.write_raw("  Unknown provenance: included by --include-unknown")?;
            fmt.newline()?;
        }
        fmt.write_muted("  Before:  ")?;
        fmt.write_raw(&format!(
            "{} entries, {} tasks, {} rules, {} skills ({} total)",
            entries_before, tasks_before, rules_before, skills_before, total_before,
        ))?;
        fmt.newline()?;
        fmt.write_raw(&purge_queue_info(non_overlapping_queued_changes))?;
        fmt.newline()?;

        if args.dry_run {
            // AC1: show the concrete delete set, not just before-counts.
            fmt.newline()?;
            fmt.write_muted("  Would delete:")?;
            fmt.newline()?;
            for (label, rows) in delete_set.groups() {
                fmt.write_raw(&format!("    {} {}", rows.len(), label))?;
                fmt.newline()?;
                for row in rows.iter().take(PURGE_DRY_RUN_PRINT_LIMIT) {
                    fmt.write_muted("      - ")?;
                    fmt.write_raw(&format!(
                        "{}  {} [{}]",
                        row.id,
                        row.label,
                        row.evidence_label()
                    ))?;
                    fmt.newline()?;
                }
                if rows.len() > PURGE_DRY_RUN_PRINT_LIMIT {
                    fmt.write_muted(&format!(
                        "      … {} more (use --json for the full set)",
                        rows.len() - PURGE_DRY_RUN_PRINT_LIMIT
                    ))?;
                    fmt.newline()?;
                }
            }
            if analysis.foreign_task_count != delete_set.tasks.len() {
                fmt.write_muted(&format!(
                    "    doctor evidence: {} foreign task row(s); purge delete set: {} task row(s)",
                    analysis.foreign_task_count,
                    delete_set.tasks.len()
                ))?;
                fmt.newline()?;
            }
            if analysis.unattributed_task_count > 0 || analysis.collision_count > 0 {
                fmt.write_muted(&format!(
                    "    doctor exclusions: {} unattributed task row(s), {} id collision(s) (never deleted)",
                    analysis.unattributed_task_count,
                    analysis.collision_count
                ))?;
                fmt.newline()?;
                for retained in &analysis.retained_foreign_tasks {
                    let Some(operator_command) =
                        retained.operator_command_with_endpoint(&config.endpoint)
                    else {
                        continue;
                    };
                    fmt.write_muted("      - ")?;
                    fmt.write_raw(&format!(
                        "{}  {} [{}]",
                        retained.id, retained.title, retained.reason
                    ))?;
                    fmt.newline()?;
                    fmt.write_raw(&format!("        operator: {operator_command}"))?;
                    fmt.newline()?;
                }
            }
            fmt.write_muted("    task ratio: ")?;
            fmt.write_raw(&format!(
                "{}/{} ({:.1}%)",
                delete_set.tasks.len(),
                tasks_before,
                purge_task_ratio(delete_set.tasks.len(), tasks_before)
            ))?;
            fmt.newline()?;
            fmt.write_muted("    delete-set hash: ")?;
            fmt.write_raw(&delete_set_hash)?;
            fmt.newline()?;
            fmt.write_raw(&format!("    {} dependency edges", delete_set.dependencies))?;
            fmt.newline()?;
            if metadata_would_clear.total() > 0 {
                fmt.write_raw(&format!(
                    "    {} foreign identity metadata marker(s) would be cleared ({} team watermarks, {} project registrations, {} knowledge project id)",
                    metadata_would_clear.total(),
                    metadata_would_clear.team_watermarks,
                    metadata_would_clear.team_registrations,
                    metadata_would_clear.knowledge_project,
                ))?;
                fmt.newline()?;
            }

            if !refusals.is_empty() {
                fmt.newline()?;
                let warning_color = fmt.theme().palette.status_warning;
                fmt.write_colored("  \u{26A0} ", warning_color)?;
                fmt.write_raw("A real run would REFUSE:")?;
                fmt.newline()?;
                for refusal in &refusals {
                    fmt.write_muted("    - ")?;
                    fmt.write_raw(&refusal.reason())?;
                    fmt.newline()?;
                }
            }

            fmt.newline()?;
            fmt.write_muted("  (dry run — no changes made)")?;
            fmt.newline()?;
            fmt.write_raw("  Run without --dry-run to purge and re-pull.")?;
            fmt.newline()?;
            return Ok(());
        }
    }

    // AC2: refuse destructive runs whose loss would be unrecoverable, naming
    // the reason. --force is the explicit, documented override.
    if !refusals.is_empty() {
        let reasons = refusals
            .iter()
            .map(|r| format!("  - {}", r.reason()))
            .collect::<Vec<_>>()
            .join("\n");
        if refusals.iter().any(PurgeRefusal::is_hard) {
            anyhow::bail!(crate::gates::tag("G-144",format!(
                "Refusing to purge {} local rows:\n{reasons}\n\
These classifier safety limits cannot be overridden with --force.",
                delete_set.total()
            )));
        }
        if !args.force {
            anyhow::bail!(crate::gates::tag("G-144",format!(
                "Refusing to purge {} local rows:\n{reasons}\n\
Re-run 'cas cloud pull' first, or pass --force to purge anyway (destructive).",
                delete_set.total()
            )));
        }
        eprintln!("warning: purging despite safety refusal (--force):\n{reasons}");
    }

    // Step 1: Back up the database (AC3: crash-safe — never fs::copy a live WAL DB)
    let timestamp = chrono::Utc::now().format("%Y%m%d_%H%M%S");
    let backup_path = cas_root.join(format!("cas.db.pre-purge-{timestamp}"));
    if db_path.exists() {
        backup_database_crash_safe(&db_path, &backup_path)?;
    }

    // Step 2: Delete only the classified foreign rows via direct SQL. The
    // classifier is deliberately resolved before the backup, and this phase
    // consumes its concrete ids rather than repeating a broader predicate.
    // (Preserves: sync_queue, sync_metadata, agents, sessions, verifications,
    // events, prompts, file_changes, commit_links, worktrees and local rows.)
    let deleted = {
        let mut conn = rusqlite::Connection::open(&db_path)?;
        let deleted = delete_purge_rows(&mut conn, &delete_set)?;
        verify_purge_deleted_count(delete_set.total(), deleted)?;
        deleted
    };

    let mut bypass_tags=String::new();
    if args.force && !refusals.is_empty(){bypass_tags=crate::gates::override_tag("G-144",bypass_tags);}
    if args.allow_majority_foreign && tasks_before>0 && delete_set.tasks.len().saturating_mul(2)>tasks_before {
        bypass_tags=crate::gates::override_tag("G-145",bypass_tags);
    }
    if !bypass_tags.is_empty(){crate::gates::facts::observe_cli_output(cas_root,&bypass_tags);eprintln!("{bypass_tags}");}
    // Step 3: Re-pull from cloud with project-scoped filtering
    let queue = SyncQueue::open(cas_root)?;
    queue.init()?;
    let peer_evidence_tasks_quarantined =
        quarantine_peer_evidence_rows(&queue, delete_set, &delete_set_hash)?;
    // Purge removes the local evidence used by team-pull watermarks. Clear
    // every scoped watermark so the next team pull cannot skip the rows that
    // need to be re-evaluated under the same ownership rule as doctor.
    let cleared_identity_metadata = clear_foreign_identity_metadata(&queue, &project_id)?;
    let syncer = CloudSyncer::new_for_project(
        Arc::new(queue),
        config,
        CloudSyncerConfig::default(),
        project_id.clone(),
        cas_root,
    );

    let pull_result = syncer.pull(
        store.as_ref(),
        task_store.as_ref(),
        rule_store.as_ref(),
        skill_store.as_ref(),
        spec_store.as_ref(),
        event_store.as_ref(),
        prompt_store.as_ref(),
        file_change_store.as_ref(),
        commit_link_store.as_ref(),
    )?;

    // Count entities after re-pull
    let entries_after = store.list().map(|v| v.len()).unwrap_or(0);
    let tasks_after = task_store.list(None).map(|v| v.len()).unwrap_or(0);
    let rules_after = rule_store.list().map(|v| v.len()).unwrap_or(0);
    let skills_after = skill_store.list(None).map(|v| v.len()).unwrap_or(0);
    let total_after = entries_after + tasks_after + rules_after + skills_after;

    let remaining_planned_rows =
        count_remaining_purge_rows(&rusqlite::Connection::open(&db_path)?, delete_set)?;
    if remaining_planned_rows > 0 {
        anyhow::bail!(
            "refusing purge completion: {remaining_planned_rows} row(s) from verified delete set reappeared during pull; restore the backup or run --dry-run again"
        );
    }

    let purged = deleted;

    if emit_output && cli.json {
        println!(
            "{}",
            serde_json::json!({
                "project_id": project_id,
                "backup": backup_path,
                "delete_set_hash": delete_set_hash,
                "task_ratio": {
                    "foreign_tasks": delete_set.tasks.len(),
                    "total_tasks": tasks_before,
                    "percent": purge_task_ratio(delete_set.tasks.len(), tasks_before),
                },
                "operator_decision": if args.allow_majority_foreign {
                    "allow-majority-foreign (--yes; fresh delete-set hash reverified)"
                } else {
                    "default purge safety guards"
                },
                "fresh_delete_set_hash_verified": !args.dry_run,
                "non_overlapping_queued_changes": non_overlapping_queued_changes,
                "peer_evidence_tasks_quarantined": peer_evidence_tasks_quarantined,
                "entities_before": {
                    "entries": entries_before,
                    "tasks": tasks_before,
                    "rules": rules_before,
                    "skills": skills_before,
                    "total": total_before,
                },
                "entities_after": {
                    "entries": entries_after,
                    "tasks": tasks_after,
                    "rules": rules_after,
                    "skills": skills_after,
                    "total": total_after,
                },
                "purged": purged,
                "team_watermarks_cleared": cleared_identity_metadata.team_watermarks,
                "team_registrations_cleared": cleared_identity_metadata.team_registrations,
                "knowledge_project_cleared": cleared_identity_metadata.knowledge_project,
                "pull_errors": pull_result.errors,
            })
        );
    } else if emit_output {
        let theme = ActiveTheme::default();
        let mut out = io::stdout();
        let mut fmt = Formatter::stdout(&mut out, theme);
        fmt.write_muted("  After:   ")?;
        fmt.write_raw(&format!(
            "{} entries, {} tasks, {} rules, {} skills ({} total)",
            entries_after, tasks_after, rules_after, skills_after, total_after,
        ))?;
        fmt.newline()?;
        fmt.write_muted("  Purged:  ")?;
        fmt.write_raw(&format!("{} foreign entities removed", purged))?;
        fmt.newline()?;
        fmt.write_muted("  Team pull watermarks cleared: ")?;
        fmt.write_raw(&format!(
            "{} team watermarks, {} project registrations, {} knowledge project id",
            cleared_identity_metadata.team_watermarks,
            cleared_identity_metadata.team_registrations,
            cleared_identity_metadata.knowledge_project,
        ))?;
        fmt.newline()?;
        fmt.write_muted("  Backup:  ")?;
        fmt.write_raw(&backup_path.to_string_lossy())?;
        fmt.newline()?;
        fmt.write_muted("  Task ratio: ")?;
        fmt.write_raw(&format!(
            "{}/{} ({:.1}%)",
            delete_set.tasks.len(),
            tasks_before,
            purge_task_ratio(delete_set.tasks.len(), tasks_before)
        ))?;
        fmt.newline()?;
        fmt.write_muted("  Operator decision: ")?;
        fmt.write_raw(if args.allow_majority_foreign {
            "allow-majority-foreign (--yes; fresh delete-set hash reverified)"
        } else {
            "default purge safety guards"
        })?;
        fmt.newline()?;

        if !pull_result.errors.is_empty() {
            fmt.newline()?;
            let warning_color = fmt.theme().palette.status_warning;
            fmt.write_colored("  \u{26A0} ", warning_color)?;
            fmt.write_raw(&format!("{} pull errors:", pull_result.errors.len()))?;
            fmt.newline()?;
            for err in &pull_result.errors {
                fmt.write_muted("    - ")?;
                fmt.write_raw(err)?;
                fmt.newline()?;
            }
        }

        fmt.newline()?;
        let success_color = fmt.theme().palette.status_success;
        fmt.write_colored("  \u{2713} ", success_color)?;
        fmt.write_raw("Purge complete. Pending local changes in sync queue are preserved.")?;
        fmt.newline()?;
    }

    Ok(())
}

/// Doctor's consent-fix entry point for foreign cloud scopes. A doctor apply
/// always executes the same purge dry run first and independently recomputes
/// the safety refusals before deleting anything. A refusal is returned as
/// `false`, so callers cannot accidentally continue to `cas cloud sync` after
/// a failed or unsafe preview.
// gate-audit[apply]: selector Chooses dry-run versus performing the requested repair; execute_purge_foreign_with_output still enforces G-144/G-145.
pub(crate) fn doctor_purge_foreign(
    cli: &Cli,
    cas_root: &Path,
    apply: bool,
) -> anyhow::Result<bool> {
    let dry_run = CloudPurgeForeignArgs {
        dry_run: true,
        include_unknown: false,
        force: false,
        allow_majority_foreign: false,
        yes: false,
        stale_days: PURGE_STALE_THRESHOLD_DAYS,
    };
    execute_purge_foreign_with_output(&dry_run, cli, cas_root, false)?;

    let project_id = crate::cloud::resolve_canonical_id_for_sync(cas_root)
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    let tasks_before = open_task_store_local(cas_root)?.list(None)?.len();
    let inspection = inspect_purge_state(
        cas_root,
        &project_id,
        tasks_before,
        PURGE_STALE_THRESHOLD_DAYS,
        false,
        false,
    )?;
    if !inspection.refusals.is_empty() || !apply {
        return Ok(false);
    }

    let apply_args = CloudPurgeForeignArgs {
        dry_run: false,
        include_unknown: false,
        force: false,
        allow_majority_foreign: false,
        yes: true,
        stale_days: PURGE_STALE_THRESHOLD_DAYS,
    };
    execute_purge_foreign_with_output(&apply_args, cli, cas_root, false)?;
    execute_sync_with_output(
        &CloudSyncArgs {
            dry_run: false,
            full: false,
            rehome: false,
            background: false,
        },
        cli,
        cas_root,
        None,
    )?;
    Ok(true)
}
