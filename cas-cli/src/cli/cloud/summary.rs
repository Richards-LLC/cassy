//! Cloud sync receipts and their terminal rendering.

use std::collections::BTreeMap;
use std::io;

use crate::ui::components::Formatter;
use crate::ui::theme::Icons;

use super::knowledge::KnowledgeSyncSummary;

pub(super) fn push_result_counts(
    result: &crate::cloud::SyncResult,
    scope: crate::cloud::PushScope,
) -> std::collections::BTreeMap<&'static str, usize> {
    let all = [
        ("entries", result.pushed_entries),
        ("tasks", result.pushed_tasks),
        ("rules", result.pushed_rules),
        ("skills", result.pushed_skills),
        ("sessions", result.pushed_sessions),
        ("verifications", result.pushed_verifications),
        ("events", result.pushed_events),
        ("prompts", result.pushed_prompts),
        ("file_changes", result.pushed_file_changes),
        ("commit_links", result.pushed_commit_links),
        ("agents", result.pushed_agents),
        ("worktrees", result.pushed_worktrees),
    ];
    all.into_iter()
        .filter(|(key, count)| {
            *count > 0
                || matches!(scope, crate::cloud::PushScope::EntriesOnly if *key == "entries")
                || matches!(scope, crate::cloud::PushScope::TasksOnly if *key == "tasks")
        })
        .collect()
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct SkippedTeamBacklog {
    pub(super) team_id: String,
    pub(super) pending: usize,
    pub(super) failed: usize,
    pub(super) command: &'static str,
}

impl SkippedTeamBacklog {
    pub(super) fn total(&self) -> usize {
        self.pending + self.failed
    }
}

/// The display-ready result of one cloud push or pull operation.
///
/// Keeping the presentation data separate from [`crate::cloud::SyncResult`]
/// lets command handlers preserve their JSON wire shape while `cas update`
/// and the interactive cloud commands share one human renderer.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SyncSummary {
    pub kind: SyncSummaryKind,
    pub counts: BTreeMap<String, usize>,
    /// Counts produced by the team-side operation, kept separate from the
    /// current project's personal counts for a useful combined receipt.
    pub team_counts: BTreeMap<String, usize>,
    pub batches: usize,
    pub pending: usize,
    pub failed: usize,
    pub failures: Vec<String>,
    pub errors: Vec<String>,
    pub team_backlog_pending: usize,
    pub team_backlog_failed: usize,
    /// Safety parks retained locally, grouped separately from push failures.
    pub intentional_parks: BTreeMap<String, usize>,
    pub team_configured: bool,
    pub task_transition: Option<String>,
    pub knowledge_pushed: usize,
    pub knowledge_pulled: usize,
    pub knowledge_embedded: usize,
    /// cas-2c75: knowledge sync did not run; another round held its lock.
    pub knowledge_deferred: bool,
    /// Quality events did not sync; another round held their lock.
    pub quality_deferred: bool,
    pub conflicts_resolved: usize,
    pub conflicts_resolved_local: usize,
    pub conflicts_resolved_remote: usize,
    pub conflicts: Vec<crate::cloud::SyncConflict>,
    pub memory_fold_conflicts: Vec<String>,
    pub team_conflicts_resolved: usize,
    pub team_conflicts_resolved_local: usize,
    pub team_conflicts_resolved_remote: usize,
    pub team_conflicts: Vec<crate::cloud::SyncConflict>,
    pub healed_task_dependencies_to_cloud: usize,
    pub healed_task_dependencies_from_cloud: usize,
    pub team_healed_task_dependencies_to_cloud: usize,
    pub team_healed_task_dependencies_from_cloud: usize,
    /// Local edges removed because the cloud carried a deletion tombstone.
    pub deleted_task_dependencies: usize,
    /// Local edges a tombstone kept out of the push queue.
    pub skipped_task_dependencies_by_tombstone: usize,
    pub team_errors: Vec<String>,
    pub team_push_attention: usize,
    /// Rows the cloud kept a newer version of and the client acknowledged.
    /// Reported apart from failures: nothing is lost and nothing needs a retry.
    pub skipped_lww: usize,
    /// Terminal rows the cloud explicitly refused, grouped by its reason.
    pub rejected_by_reason: BTreeMap<String, usize>,
    /// Terminal rows this build requeued once because an older client parked them.
    pub requeued_after_upgrade: usize,
    /// cas-25c1: personal rows a team-linked sync leaves untouched (it pushes
    /// in team scope only). Reported so the receipt matches `cas cloud queue`
    /// instead of reading "0 failed" over a queue of parked rows.
    pub held_personal_pending: usize,
    pub held_personal_failed: usize,
    /// Held personal rows the cloud refused, grouped by its reason.
    pub held_personal_rejected: BTreeMap<String, usize>,
    /// Personal rows rejected as `team_owned_project` while `cloud.team_only`
    /// is off: the cloud record is team-owned but this checkout is not.
    pub team_only_mismatch: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncSummaryKind {
    Push,
    Pull,
}

impl SyncSummary {
    pub(super) fn push(
        result: &crate::cloud::SyncResult,
        scope: crate::cloud::PushScope,
        team_backlog: Option<SkippedTeamBacklog>,
    ) -> Self {
        let counts = push_result_counts(result, scope)
            .into_iter()
            .map(|(key, count)| (key.to_string(), count))
            .collect();
        let failures = if result.remaining_backlog.failed > 0
            && !result.remaining_backlog.failed_errors.is_empty()
        {
            result.remaining_backlog.failed_errors.clone()
        } else {
            result.errors.clone()
        };
        Self {
            kind: SyncSummaryKind::Push,
            counts,
            team_counts: BTreeMap::new(),
            batches: result.batches_run,
            pending: result.remaining_backlog.pending,
            failed: result.remaining_backlog.failed,
            failures,
            errors: result.errors.clone(),
            team_backlog_pending: team_backlog
                .as_ref()
                .map(|backlog| backlog.pending)
                .unwrap_or_default(),
            team_backlog_failed: team_backlog
                .as_ref()
                .map(|backlog| backlog.failed)
                .unwrap_or_default(),
            intentional_parks: BTreeMap::new(),
            team_configured: team_backlog.is_some(),
            task_transition: None,
            knowledge_pushed: result.pushed_knowledge_pages,
            knowledge_pulled: result.pulled_knowledge_pages,
            knowledge_embedded: 0,
            knowledge_deferred: false,
            quality_deferred: false,
            conflicts_resolved: result.conflicts_resolved,
            conflicts_resolved_local: result.conflicts_resolved_local,
            conflicts_resolved_remote: result.conflicts_resolved_remote,
            conflicts: result.conflicts.clone(),
            memory_fold_conflicts: result.memory_fold_conflicts.clone(),
            team_conflicts_resolved: 0,
            team_conflicts_resolved_local: 0,
            team_conflicts_resolved_remote: 0,
            team_conflicts: Vec::new(),
            healed_task_dependencies_to_cloud: result.healed_task_dependencies_to_cloud,
            healed_task_dependencies_from_cloud: result.healed_task_dependencies_from_cloud,
            team_healed_task_dependencies_to_cloud: 0,
            team_healed_task_dependencies_from_cloud: 0,
            deleted_task_dependencies: result.deleted_task_dependencies,
            skipped_task_dependencies_by_tombstone: result.skipped_task_dependencies_by_tombstone,
            team_errors: Vec::new(),
            team_push_attention: 0,
            skipped_lww: result.skipped_lww_acked,
            rejected_by_reason: result.remaining_backlog.rejected_by_reason.clone(),
            requeued_after_upgrade: result.requeued_after_upgrade,
            held_personal_pending: 0,
            held_personal_failed: 0,
            held_personal_rejected: BTreeMap::new(),
            team_only_mismatch: 0,
        }
    }

    pub(super) fn pull(result: &crate::cloud::SyncResult, team_configured: bool) -> Self {
        let counts = [
            ("entries", result.pulled_entries),
            ("tasks", result.pulled_tasks),
            ("rules", result.pulled_rules),
            ("skills", result.pulled_skills),
            ("specs", result.pulled_specs),
            ("events", result.pulled_events),
            ("prompts", result.pulled_prompts),
            ("file changes", result.pulled_file_changes),
            ("commit links", result.pulled_commit_links),
            ("task dependencies", result.pulled_task_dependencies),
        ]
        .into_iter()
        .filter(|(_, count)| *count > 0)
        .map(|(key, count)| (key.to_string(), count))
        .collect();
        Self {
            kind: SyncSummaryKind::Pull,
            counts,
            team_counts: BTreeMap::new(),
            batches: 0,
            pending: 0,
            failed: 0,
            failures: Vec::new(),
            errors: result.errors.clone(),
            team_backlog_pending: 0,
            team_backlog_failed: 0,
            intentional_parks: BTreeMap::new(),
            team_configured,
            task_transition: task_transition_summary(result),
            knowledge_pushed: result.pushed_knowledge_pages,
            knowledge_pulled: result.pulled_knowledge_pages,
            knowledge_embedded: 0,
            knowledge_deferred: false,
            quality_deferred: false,
            conflicts_resolved: result.conflicts_resolved,
            conflicts_resolved_local: result.conflicts_resolved_local,
            conflicts_resolved_remote: result.conflicts_resolved_remote,
            conflicts: result.conflicts.clone(),
            memory_fold_conflicts: result.memory_fold_conflicts.clone(),
            team_conflicts_resolved: 0,
            team_conflicts_resolved_local: 0,
            team_conflicts_resolved_remote: 0,
            team_conflicts: Vec::new(),
            healed_task_dependencies_to_cloud: result.healed_task_dependencies_to_cloud,
            healed_task_dependencies_from_cloud: result.healed_task_dependencies_from_cloud,
            team_healed_task_dependencies_to_cloud: 0,
            team_healed_task_dependencies_from_cloud: 0,
            deleted_task_dependencies: result.deleted_task_dependencies,
            skipped_task_dependencies_by_tombstone: result.skipped_task_dependencies_by_tombstone,
            team_errors: Vec::new(),
            team_push_attention: 0,
            skipped_lww: 0,
            rejected_by_reason: BTreeMap::new(),
            requeued_after_upgrade: 0,
            held_personal_pending: 0,
            held_personal_failed: 0,
            held_personal_rejected: BTreeMap::new(),
            team_only_mismatch: 0,
        }
    }

    pub(crate) fn is_push(&self) -> bool {
        self.kind == SyncSummaryKind::Push
    }

    pub(crate) fn is_pull(&self) -> bool {
        self.kind == SyncSummaryKind::Pull
    }

    pub(super) fn with_knowledge(mut self, knowledge: KnowledgeSyncSummary) -> Self {
        self.knowledge_pushed = knowledge.pushed;
        self.knowledge_pulled = knowledge.pulled;
        self.knowledge_embedded = knowledge.embedded;
        self.knowledge_deferred = knowledge.knowledge_deferred;
        self.quality_deferred = knowledge.quality_deferred;
        self.errors.extend(knowledge.errors);
        self
    }

    pub(super) fn add_memory_transfers(&mut self, team_linked: bool, count: usize) {
        if count > 0 {
            let counts = if team_linked {
                &mut self.team_counts
            } else {
                &mut self.counts
            };
            *counts.entry("entries".into()).or_default() += count;
        }
    }

    pub(super) fn merge_team_summary(&mut self, team: &SyncSummary) {
        self.team_counts.extend(team.counts.clone());
        self.team_conflicts_resolved += team.conflicts_resolved;
        self.team_conflicts_resolved_local += team.conflicts_resolved_local;
        self.team_conflicts_resolved_remote += team.conflicts_resolved_remote;
        self.team_conflicts.extend(team.conflicts.clone());
        self.memory_fold_conflicts
            .extend(team.memory_fold_conflicts.clone());
        self.memory_fold_conflicts.sort();
        self.memory_fold_conflicts.dedup();
        self.team_healed_task_dependencies_to_cloud += team.healed_task_dependencies_to_cloud;
        self.team_healed_task_dependencies_from_cloud += team.healed_task_dependencies_from_cloud;
        self.deleted_task_dependencies += team.deleted_task_dependencies;
        self.skipped_task_dependencies_by_tombstone += team.skipped_task_dependencies_by_tombstone;
        for error in &team.errors {
            if !self.errors.contains(error) && !self.team_errors.contains(error) {
                self.team_errors.push(error.clone());
            }
        }
        self.skipped_lww += team.skipped_lww;
        for (reason, count) in &team.rejected_by_reason {
            *self.rejected_by_reason.entry(reason.clone()).or_default() += count;
        }
        self.requeued_after_upgrade += team.requeued_after_upgrade;
        // A team settlement that cancelled, closed or held a task is a status
        // mutation the receipt must keep beside any personal one.
        self.task_transition = match (self.task_transition.take(), &team.task_transition) {
            (Some(own), Some(theirs)) => Some(format!("{own}; {theirs}")),
            (own, theirs) => own.or_else(|| theirs.clone()),
        };
        if team.is_push() {
            self.team_push_attention += team.errors.len();
        }
        self.team_configured = true;
    }

    #[cfg(test)]
    pub(super) fn merge_team_pull(&mut self, result: &crate::cloud::SyncResult) {
        let team = Self::pull(result, true);
        self.merge_team_summary(&team);
    }

    pub(super) fn push_complete(&self) -> bool {
        self.is_push()
            && self.errors.is_empty()
            && self.pending == 0
            && self.failed == 0
            && self.team_backlog_pending == 0
            && self.team_backlog_failed == 0
            && self.team_push_attention == 0
    }
}

fn pull_summary_label(key: &str, count: usize) -> String {
    let singular = match key {
        "entries" => "entry",
        "tasks" => "task",
        "rules" => "rule",
        "skills" => "skill",
        "specs" => "spec",
        "events" => "event",
        "prompts" => "prompt",
        "file changes" => "file change",
        "commit links" => "commit link",
        "task dependencies" => "task dependency",
        _ => key,
    };
    if count == 1 {
        format!("1 {singular}")
    } else {
        format!("{count} {key}")
    }
}

fn summary_count_labels(counts: &BTreeMap<String, usize>) -> Vec<String> {
    counts
        .iter()
        .map(|(key, count)| pull_summary_label(&key.replace('_', " "), *count))
        .collect()
}

pub(super) fn render_memory_fold_warning(fmt: &mut Formatter, count: usize) -> std::io::Result<()> {
    fmt.warning(&format!(
        "{count} folded memory conflict(s); both copies retained"
    ))?;
    fmt.write_raw("  Inspect: cas cloud conflicts --json")?;
    fmt.newline()
}

fn conflict_summary_line(conflict: &crate::cloud::SyncConflict) -> String {
    format!(
        "[Cassy sync] Conflict resolved: {} {} local={} remote={} strategy={:?} action={:?}",
        conflict.entity_type,
        conflict.entity_id,
        conflict.local_updated.format("%H:%M:%S"),
        conflict.remote_updated.format("%H:%M:%S"),
        conflict.resolution,
        conflict.action,
    )
}

fn concise_push_failure(error: &str) -> String {
    let mut message = error
        .split("; server response:")
        .next()
        .unwrap_or(error)
        .trim()
        .to_string();
    if let Some(fields) = message.strip_prefix("permanent cloud rejection: ") {
        if let Some(reason) = fields
            .split("; ")
            .find_map(|field| field.strip_prefix("reason="))
        {
            return reason.to_string();
        }
    }
    if let Some((_, suffix)) = message.split_once(": Push failed with status ") {
        message = format!("Push failed with status {suffix}");
    }
    if let Some((prefix, body)) = message.split_once(": {") {
        let json = format!("{{{body}");
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&json) {
            if let Some(server_error) = value.get("error").and_then(|value| value.as_str()) {
                return server_error.to_string();
            }
        }
        if prefix.ends_with("Push failed with status 400") {
            return message;
        }
    }
    message
}

/// Render the cloud's own rejection reasons, most frequent first.
///
/// A reason is the actionable half of a refusal; a bare count is not. The
/// label stays compact for the one-line receipt and the caller decides how
/// many remediation hints to spend space on.
fn rejection_reason_labels(summary: &SyncSummary) -> Vec<(String, usize)> {
    let mut reasons = summary
        .rejected_by_reason
        .iter()
        .map(|(reason, count)| (reason.clone(), *count))
        .collect::<Vec<_>>();
    reasons.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    reasons
}

fn rejected_total(summary: &SyncSummary) -> usize {
    summary.rejected_by_reason.values().sum()
}

fn grouped_push_failures(summary: &SyncSummary, verbose: bool) -> Vec<(String, usize)> {
    let mut groups = BTreeMap::<String, usize>::new();
    for error in &summary.failures {
        *groups.entry(concise_push_failure(error)).or_default() += 1;
    }
    if groups.is_empty() && summary.failed > 0 {
        groups.insert("unknown error".to_string(), summary.failed);
    }
    let mut groups = groups.into_iter().collect::<Vec<_>>();
    if !verbose {
        groups.truncate(3);
    }
    groups
}

/// Render one human-facing cloud sync result.
pub(crate) fn render_sync_summary(
    fmt: &mut Formatter,
    summary: &SyncSummary,
    verbose: bool,
) -> io::Result<()> {
    match summary.kind {
        SyncSummaryKind::Pull => {
            let count_details = [
                "entries",
                "tasks",
                "rules",
                "skills",
                "specs",
                "events",
                "prompts",
                "file changes",
                "commit links",
                "task dependencies",
            ]
            .into_iter()
            .filter_map(|key| {
                summary
                    .counts
                    .get(key)
                    .map(|count| pull_summary_label(key, *count))
            })
            .collect::<Vec<_>>();
            let mut details = Vec::new();
            if !count_details.is_empty() {
                details.push(count_details.join(", "));
            } else if summary.team_counts.is_empty()
                && summary.errors.is_empty()
                && summary.team_errors.is_empty()
            {
                details.push("nothing newer".to_string());
            }
            let conflicts = summary.conflicts_resolved + summary.team_conflicts_resolved;
            if conflicts > 0 {
                details.push(format!("{conflicts} conflicts resolved"));
            }
            let team_count_details = summary_count_labels(&summary.team_counts);
            if !team_count_details.is_empty() {
                details.push(format!("team {}", team_count_details.join(", ")));
            }
            // Name what actually happened to edges. "healed" alone read as
            // churn when the same thousands re-queued on every pull (cas-cf1f).
            let pushed_edges = summary.healed_task_dependencies_to_cloud
                + summary.team_healed_task_dependencies_to_cloud;
            let pulled_edges = summary.healed_task_dependencies_from_cloud
                + summary.team_healed_task_dependencies_from_cloud;
            let mut edge_details = Vec::new();
            if pushed_edges > 0 {
                edge_details.push(format!("{pushed_edges} pushed"));
            }
            if pulled_edges > 0 {
                edge_details.push(format!("{pulled_edges} pulled"));
            }
            if summary.deleted_task_dependencies > 0 {
                edge_details.push(format!("{} deleted", summary.deleted_task_dependencies));
            }
            if summary.skipped_task_dependencies_by_tombstone > 0 {
                edge_details.push(format!(
                    "{} skipped (tombstoned)",
                    summary.skipped_task_dependencies_by_tombstone
                ));
            }
            if !edge_details.is_empty() {
                details.push(format!("edges {}", edge_details.join(", ")));
            }
            if summary.knowledge_pushed > 0
                || summary.knowledge_pulled > 0
                || summary.knowledge_embedded > 0
            {
                let mut knowledge = Vec::new();
                if summary.knowledge_pushed > 0 {
                    knowledge.push(format!("{} pushed", summary.knowledge_pushed));
                }
                if summary.knowledge_pulled > 0 {
                    knowledge.push(format!("{} pulled", summary.knowledge_pulled));
                }
                if summary.knowledge_embedded > 0 {
                    knowledge.push(format!("{} embedded", summary.knowledge_embedded));
                }
                details.push(format!("knowledge {}", knowledge.join(", ")));
            }
            // cas-2c75: a deferred round is stale data, not "nothing new".
            if summary.knowledge_deferred {
                details.push("knowledge deferred (another sync is running)".to_string());
            }
            if summary.quality_deferred {
                details.push("quality events deferred (another sync is running)".to_string());
            }
            if let Some(transition) = &summary.task_transition {
                if !verbose {
                    details.push(transition.clone());
                }
            }
            details.push(if summary.team_configured {
                "team + personal".to_string()
            } else {
                "personal only".to_string()
            });
            let error_count = summary.errors.len() + summary.team_errors.len();
            let separator = format!(" {} ", Icons::separator_dot(fmt.unicode()));
            let details = details.join(&separator);
            let message = if error_count == 0 {
                format!("Pull complete{separator}{details}")
            } else {
                format!("Pull incomplete{separator}{error_count} errors{separator}{details}")
            };
            if error_count == 0 && !summary.memory_fold_conflicts.is_empty() {
                render_memory_fold_warning(fmt, summary.memory_fold_conflicts.len())?;
                // The warning replaces `message`, so keep the transition it carried.
                if let Some(transition) = summary.task_transition.as_ref().filter(|_| !verbose) {
                    fmt.write_raw(transition)?;
                    fmt.newline()?;
                }
            } else if error_count == 0 {
                fmt.success(&message)?;
            } else {
                fmt.warning(&message)?;
                if !verbose {
                    for error in summary.errors.iter().chain(summary.team_errors.iter()) {
                        fmt.write_muted("    - ")?;
                        fmt.write_raw(error)?;
                        fmt.newline()?;
                    }
                }
            }
            if error_count > 0 && !summary.memory_fold_conflicts.is_empty() {
                render_memory_fold_warning(fmt, summary.memory_fold_conflicts.len())?;
            }
            if verbose {
                for key in [
                    "entries",
                    "tasks",
                    "rules",
                    "skills",
                    "specs",
                    "events",
                    "prompts",
                    "file changes",
                    "commit links",
                    "task dependencies",
                ] {
                    let count = summary.counts.get(key).copied().unwrap_or_default();
                    fmt.write_raw(&format!("    {count} {key} synced"))?;
                    fmt.newline()?;
                }
                if let Some(transition) = &summary.task_transition {
                    fmt.write_raw(transition)?;
                    fmt.newline()?;
                }
                let conflict_count = summary.conflicts.len() + summary.team_conflicts.len();
                if conflict_count > 0 {
                    fmt.write_raw(&format!("    {conflict_count} conflict(s) resolved"))?;
                    fmt.newline()?;
                }
                for conflict in summary
                    .conflicts
                    .iter()
                    .chain(summary.team_conflicts.iter())
                {
                    fmt.write_raw(&format!("    {}", conflict_summary_line(conflict)))?;
                    fmt.newline()?;
                }
                for error in summary.errors.iter().chain(summary.team_errors.iter()) {
                    fmt.write_muted("    - ")?;
                    fmt.write_raw(error)?;
                    fmt.newline()?;
                }
            }
        }
        SyncSummaryKind::Push => {
            let separator = format!(" {} ", Icons::separator_dot(fmt.unicode()));
            let team_pending = summary.team_backlog_pending;
            let team_failed = summary.team_backlog_failed;
            let push_complete = summary.push_complete();
            let groups = grouped_push_failures(summary, verbose);
            if !summary.intentional_parks.is_empty() {
                let named=summary.intentional_parks.iter().map(|(reason,count)|format!("{reason} ×{count}")).collect::<Vec<_>>().join(", ");
                fmt.write_raw(&format!("Retained intentionally: {named}"))?;
                fmt.newline()?;
            }
            if !verbose {
                if push_complete {
                    let mut parts = vec![
                        format!("{} batches", summary.batches),
                        format!("{} pending", summary.pending),
                    ];
                    if summary.skipped_lww > 0 {
                        parts.push(format!("{} kept newer by cloud", summary.skipped_lww));
                    }
                    let team_counts = summary_count_labels(&summary.team_counts);
                    if !team_counts.is_empty() {
                        parts.push(format!("team {}", team_counts.join(", ")));
                    }
                    fmt.success(&format!("Push complete{separator}{}", parts.join(&separator)))?;
                } else {
                    let reasons = rejection_reason_labels(summary);
                    let rejected = rejected_total(summary);
                    // Rejected rows are a named subset of the terminal count;
                    // reporting both totals separately keeps "failed" honest
                    // about what the cloud never explained.
                    let failed = summary
                        .failed
                        .max(groups.iter().map(|(_, count)| *count).sum::<usize>())
                        .saturating_sub(rejected);
                    let mut parts = Vec::new();
                    if summary.skipped_lww > 0 {
                        parts.push(format!("{} kept newer by cloud", summary.skipped_lww));
                    }
                    if rejected > 0 {
                        let named = reasons
                            .iter()
                            .take(3)
                            .map(|(reason, count)| format!("{reason} ×{count}"))
                            .collect::<Vec<_>>()
                            .join(", ");
                        parts.push(format!("{rejected} rejected by cloud ({named})"));
                        if let Some((reason, _)) = reasons.first() {
                            parts.push(format!(
                                "{reason}: {}",
                                crate::cloud::push_reason_hint(reason)
                            ));
                        }
                    }
                    if failed > 0 {
                        let failures = groups
                            .iter()
                            .map(|(message, count)| {
                                if groups.len() == 1 {
                                    message.clone()
                                } else {
                                    format!("{message} ({count})")
                                }
                            })
                            .collect::<Vec<_>>()
                            .join(", ");
                        parts.push(format!("{failed} rows failed ({failures})"));
                    }
                    if summary.team_push_attention > 0 {
                        parts.push(format!(
                            "Team push needs attention: {} issue(s)",
                            summary.team_push_attention
                        ));
                    }
                    let pending = summary.pending + team_pending;
                    if pending > 0 {
                        parts.push(format!("{pending} pending"));
                    }
                    if parts.is_empty() {
                        parts.push("queued rows remain".to_string());
                    }
                    if reasons.iter().any(|(reason, _)| reason.eq_ignore_ascii_case("revision_conflict")) {
                        parts.push(crate::cloud::push_reason_hint("revision_conflict").to_string());
                    } else if reasons.is_empty()
                        || reasons
                            .iter()
                            .any(|(reason, _)| crate::cloud::push_rejection_is_retryable(reason))
                    {
                        parts.push("run cas cloud queue --retry".to_string());
                    }
                    fmt.warning(&format!("Push incomplete{separator}{}", parts.join(&separator)))?;
                }
                // cas-25c1: never let a clean team receipt stand alone over a
                // personal queue of parked or rejected rows.
                if let Some((true, line)) = held_personal_line(summary, &separator) {
                    fmt.warning(&line)?;
                }
            } else {
                if push_complete {
                    fmt.success("Push complete")?;
                } else {
                    fmt.warning("Push incomplete; queued rows remain")?;
                }
                fmt.write_raw(&format!("    batches: {}", summary.batches))?;
                fmt.newline()?;
                fmt.write_raw(&format!(
                    "    remaining: {} pending, {} failed/parked",
                    summary.pending + team_pending,
                    summary.failed + team_failed
                ))?;
                fmt.newline()?;
                if let Some((_, line)) = held_personal_line(summary, &separator) {
                    fmt.write_raw(&format!("    {line}"))?;
                    fmt.newline()?;
                }
                if summary.skipped_lww > 0 {
                    fmt.write_raw(&format!(
                        "    kept newer by cloud (acknowledged, removed from queue): {}",
                        summary.skipped_lww
                    ))?;
                    fmt.newline()?;
                }
                if summary.requeued_after_upgrade > 0 {
                    fmt.write_raw(&format!(
                        "    requeued after client upgrade: {}",
                        summary.requeued_after_upgrade
                    ))?;
                    fmt.newline()?;
                }
                for (reason, count) in rejection_reason_labels(summary) {
                    fmt.write_raw(&format!(
                        "    rejected by cloud: {count} row(s) reason={reason} — {}",
                        crate::cloud::push_reason_hint(&reason)
                    ))?;
                    fmt.newline()?;
                }
                for (key, count) in &summary.counts {
                    fmt.write_raw(&format!("    {key}: {count} pushed"))?;
                    fmt.newline()?;
                }
                for error in &summary.failures {
                    fmt.write_raw(&format!("    remaining error: {error}"))?;
                    fmt.newline()?;
                }
                for error in &summary.errors {
                    fmt.write_raw(&format!("    error: {error}"))?;
                    fmt.newline()?;
                }
                for key in summary.team_counts.keys() {
                    if let Some(count) = summary.team_counts.get(key) {
                        fmt.write_raw(&format!("    team {key}: {count} pushed"))?;
                        fmt.newline()?;
                    }
                }
                for error in &summary.team_errors {
                    fmt.write_raw(&format!("    team error: {error}"))?;
                    fmt.newline()?;
                }
                if team_pending > 0 || team_failed > 0 {
                    fmt.write_raw(&format!(
                        "    team backlog skipped: {} row(s); run `cas cloud sync`",
                        team_pending + team_failed
                    ))?;
                    fmt.newline()?;
                }
            }
        }
    }
    Ok(())
}

/// Render the lifecycle portion of a pull receipt. Kept separate from row
/// counts because operators need to spot a status mutation immediately, while
/// ordinary body/note updates are expected background sync traffic.
pub(super) fn task_transition_summary(result: &crate::cloud::SyncResult) -> Option<String> {
    if result.task_status_transitions.is_empty() {
        return None;
    }

    let mut groups = BTreeMap::<(String, String, String, String), usize>::new();
    for transition in &result.task_status_transitions {
        *groups
            .entry((
                transition.project_id.clone(),
                transition.source.clone(),
                transition.from.to_string(),
                transition.to.to_string(),
            ))
            .or_default() += 1;
    }
    let details = groups
        .into_iter()
        .map(|((project, source, from, to), count)| {
            format!("project={project} source={source} {from}→{to} ({count})")
        })
        .collect::<Vec<_>>()
        .join("; ");
    Some(format!(
        "Task status transitions: {} task(s) — {details}",
        result.task_status_transitions.len()
    ))
}

/// The held-personal line of a push receipt, and whether it needs attention.
fn held_personal_line(summary: &SyncSummary, separator: &str) -> Option<(bool, String)> {
    let held = summary.held_personal_pending + summary.held_personal_failed;
    if held == 0 && summary.team_only_mismatch == 0 {
        return None;
    }
    let mut text = format!(
        "Personal queue held (team-linked sync pushes team rows only): {} pending, {} failed/parked",
        summary.held_personal_pending, summary.held_personal_failed
    );
    if !summary.held_personal_rejected.is_empty() {
        let reasons = summary
            .held_personal_rejected
            .iter()
            .map(|(reason, count)| format!("{reason} \u{d7}{count}"))
            .collect::<Vec<_>>()
            .join(", ");
        text.push_str(&format!(" (rejected: {reasons})"));
    }
    if summary.team_only_mismatch > 0 {
        text.push_str(&format!(
            "{separator}cloud.team_only is off but {} row(s) were rejected as team_owned_project: {}",
            summary.team_only_mismatch,
            crate::cloud::push_reason_hint("team_owned_project")
        ));
    } else if summary.held_personal_failed > 0 {
        text.push_str(&format!("{separator}see `cas cloud queue`"));
    }
    Some((
        summary.held_personal_failed > 0 || summary.team_only_mismatch > 0,
        text,
    ))
}
