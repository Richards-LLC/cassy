use std::path::Path;

use cas_types::{TaskStatus, TaskType};

use super::super::integration::is_pushed_task_delivery;
use crate::git_evidence::{
    BoundedFetch, KnownUnmergedCount, fetch_parent_branch_result, known_unmerged_factory_commits,
    resolve_ref_commit_sha,
};

use super::{Prompt, prompt_is_still_deliverable};
use super::super::data::{ActiveLeaseSummary, DirectorData, MergePipelineState};
use super::super::events::{self, DirectorEvent};

/// cas-6883: send-time freshness re-check for MERGE REQUIRED alerts.
/// Uses real git repos (same style as `close_ops.rs`'s
/// `run_factory_branch_merge_gate` tests) since
/// `check_merge_alert_freshness` shells out to the same
/// `count_unmerged_factory_commits` helper the close-time gate and
/// `epic_status` use.
#[cfg(any(test, feature = "test-support"))]
pub mod merge_alert_freshness_tests;

/// True when a WorkerIdle active-task payload is the merge-gate park path
/// (cas-c145): the task's CURRENT status is `AwaitingMerge`.
///
/// cas-6883: this used to also match when `close_rejected_reason` merely
/// *named* MERGE REQUIRED, even if `task_status` had since moved off
/// `AwaitingMerge`. Traced against `run_factory_branch_merge_gate` /
/// `park_task_awaiting_merge` (close_ops.rs): a MERGE REQUIRED rejection
/// ALWAYS parks the task to `AwaitingMerge` in the same call, so
/// `task_status != AwaitingMerge` while `close_rejected_reason` still says
/// MERGE REQUIRED can only mean the reason string is a stale echo of an
/// older activity event (`close_rejections` in `director.rs` scans the last
/// 50 activity rows and never expires an entry) — the task was reset or
/// reopened since. Gating strictly on live `task_status` stops that stale
/// echo from re-triggering the actionable merge-queue framing; the alert
/// falls back to the honest, generic idle wording instead (which still
/// surfaces `close_rejected_reason` for context — see
/// `BUG-stale-merge-required-alerts-refire-after-merge.md`, AC1).
pub(super) fn is_merge_required_idle(task: &ActiveLeaseSummary) -> bool {
    task.task_status == TaskStatus::AwaitingMerge
}

/// Live evidence backing a MERGE REQUIRED idle alert, computed at send time
/// (cas-6883) so the alert is self-verifying instead of asserting stale
/// state. `epic_sha` is the epic branch's tip at the moment the unmerged
/// count was computed — if a supervisor's own `epic_status` shows a
/// different SHA, the branch has moved and this alert may already be
/// out of date again.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MergeAlertEvidence {
    pub task_id: String,
    pub factory_branch: String,
    pub factory_tip: String,
    pub unmerged_count: u32,
    pub epic_sha: String,
    /// Exact local or remote-tracking epic ref used for the count.
    pub checked_epic_ref: String,
    /// Present when local and remote-tracking refs both resolved but did
    /// not describe the same tip/count.
    pub ref_disagreement: Option<String>,
    /// The local epic already contains the factory work, but the authoritative
    /// origin epic does not. The supervisor should push the epic, not repeat
    /// the local merge.
    pub push_required: bool,
}

/// Outcome of the cas-6883 send-time freshness re-check for a MERGE
/// REQUIRED / AwaitingMerge idle alert.
#[derive(Debug)]
pub enum MergeAlertFreshness {
    /// Not a merge-required idle signal (wrong event shape, task no longer
    /// AwaitingMerge, or the epic branch can't be resolved from this
    /// snapshot). Caller falls back to the pre-cas-6883 path unaffected.
    NotApplicable,
    /// Confirmed stale: the factory branch already carries zero unmerged
    /// commits vs the epic branch. Drop the alert entirely (AC1).
    Stale,
    /// The target could not be refreshed; cached refs cannot justify a merge demand.
    Unavailable,
    /// Confirmed live: evidence to embed in the alert text (AC2).
    Fresh(MergeAlertEvidence),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MergeRefObservation {
    epic_ref: String,
    commit_id: Option<String>,
    count: KnownUnmergedCount,
}

fn observe_merge_ref(
    repo_root: &Path,
    factory_commit: Option<&str>,
    epic_ref: &str,
) -> MergeRefObservation {
    let commit_id = resolve_ref_commit_sha(repo_root, epic_ref);
    let count = match (factory_commit, commit_id.as_deref()) {
        (Some(factory_commit), Some(epic_commit)) => {
            known_unmerged_factory_commits(repo_root, factory_commit, epic_commit)
        }
        _ => KnownUnmergedCount::Unknown,
    };
    MergeRefObservation {
        epic_ref: epic_ref.to_string(),
        commit_id,
        count,
    }
}

fn known_count(count: KnownUnmergedCount) -> Option<u32> {
    match count {
        KnownUnmergedCount::KnownZero => Some(0),
        KnownUnmergedCount::KnownPositive(count) => Some(count),
        KnownUnmergedCount::Unknown => None,
    }
}

fn short_commit_id(commit_id: &str) -> String {
    commit_id.chars().take(7).collect()
}

/// Classify one immutable local/origin observation pair. A known origin result
/// is authoritative; only when origin is Unknown do we fall back to local.
fn classify_merge_alert_observations(
    task_id: &str,
    factory_branch: &str,
    local: MergeRefObservation,
    origin: MergeRefObservation,
) -> MergeAlertFreshness {
    let chosen = match origin.count {
        KnownUnmergedCount::KnownZero => return MergeAlertFreshness::Stale,
        KnownUnmergedCount::KnownPositive(_) => &origin,
        KnownUnmergedCount::Unknown => match local.count {
            KnownUnmergedCount::KnownZero => return MergeAlertFreshness::Stale,
            KnownUnmergedCount::KnownPositive(_) => &local,
            KnownUnmergedCount::Unknown => return MergeAlertFreshness::NotApplicable,
        },
    };

    let KnownUnmergedCount::KnownPositive(unmerged_count) = chosen.count else {
        unreachable!("zero and unknown observations return before evidence construction");
    };
    let Some(epic_commit) = chosen.commit_id.as_deref() else {
        return MergeAlertFreshness::NotApplicable;
    };
    let push_required = local.count == KnownUnmergedCount::KnownZero
        && matches!(origin.count, KnownUnmergedCount::KnownPositive(_));

    let ref_disagreement = match (known_count(local.count), known_count(origin.count)) {
        (Some(local_count), Some(origin_count))
            if local.commit_id != origin.commit_id || local_count != origin_count =>
        {
            let local_sha = local
                .commit_id
                .as_deref()
                .map(short_commit_id)
                .unwrap_or_else(|| "<unknown>".to_string());
            let origin_sha = origin
                .commit_id
                .as_deref()
                .map(short_commit_id)
                .unwrap_or_else(|| "<unknown>".to_string());
            Some(format!(
                "{} at {} reports {} unmerged commit(s); {} at {} reports {} unmerged commit(s)",
                local.epic_ref, local_sha, local_count, origin.epic_ref, origin_sha, origin_count,
            ))
        }
        _ => None,
    };

    MergeAlertFreshness::Fresh(MergeAlertEvidence {
        task_id: task_id.to_string(),
        factory_branch: factory_branch.to_string(),
        factory_tip: String::new(),
        unmerged_count,
        epic_sha: short_commit_id(epic_commit),
        checked_epic_ref: chosen.epic_ref.clone(),
        ref_disagreement,
        push_required,
    })
}

/// Fetch and re-read both the local epic ref and `origin/<epic>`, then
/// classify the factory branch against immutable commit IDs. Unknown Git
/// state never masquerades as zero.
fn staged_integration_batch(repo_root: &Path, task_id: &str) -> bool {
    // Freshness checks must not initialize a Cassy database in another target repo.
    if !repo_root.join(".cas/cas.db").is_file() { return false; }
    crate::store::open_task_store_cached(&repo_root.join(".cas"))
        .and_then(|store| Ok(store.get(task_id)?))
        .is_ok_and(|task| task.status == TaskStatus::AwaitingMerge && task.deliverables.integration_batch.is_some())
}

fn fresh_merge_alert_git_evidence(
    repo_root: &Path,
    task_id: &str,
    factory_branch: &str,
    epic_branch: &str,
) -> MergeAlertFreshness {
    fresh_merge_alert_tip_evidence(repo_root, task_id, factory_branch, epic_branch, None)
}

pub fn fresh_merge_alert_tip_evidence(
    repo_root: &Path,
    task_id: &str,
    factory_branch: &str,
    epic_branch: &str,
    delivery_tip: Option<&str>,
) -> MergeAlertFreshness {
    let epic_branch = epic_branch.strip_prefix("origin/").unwrap_or(epic_branch);
    let has_origin = crate::bounded_process::Command::new("git")
        .args(["config", "--get", "remote.origin.url"]).current_dir(repo_root)
        .output().is_ok_and(|output| output.status.success());
    if has_origin && fetch_parent_branch_result(repo_root, epic_branch) != BoundedFetch::Succeeded {
        return MergeAlertFreshness::Unavailable;
    }

    // Pin all three movable refs once. Every merge-base/rev-list below uses
    // these immutable IDs, so a concurrent fetch/branch update cannot combine
    // a SHA from one instant with a count from another.
    let factory_commit = delivery_tip.map(str::to_owned).or_else(|| resolve_ref_commit_sha(repo_root, factory_branch))
        .or_else(|| resolve_ref_commit_sha(repo_root, &format!("origin/{factory_branch}")));
    let local = observe_merge_ref(repo_root, factory_commit.as_deref(), epic_branch);
    let origin_ref = format!("origin/{epic_branch}");
    let origin = observe_merge_ref(repo_root, factory_commit.as_deref(), &origin_ref);
    let mut result = classify_merge_alert_observations(task_id, factory_branch, local, origin);
    if let MergeAlertFreshness::Fresh(evidence) = &mut result {
        evidence.factory_tip = factory_commit.unwrap_or_default();
    }
    result
}

fn merge_alert_evidence_line(e: &MergeAlertEvidence, target: &str) -> String {
    let disagreement = e
        .ref_disagreement
        .as_deref()
        .map(|details| {
            format!(
                "Git ref disagreement detected: {details}. Using {} after re-reading both refs.\n",
                e.checked_epic_ref
            )
        })
        .unwrap_or_default();
    format!(
        "Live evidence: {} unmerged commit(s) on {} vs {} (checked {} at {}).\n{}",
        e.unmerged_count, e.factory_branch, target, e.checked_epic_ref, e.epic_sha, disagreement
    )
}

fn merge_alert_action_line(factory_branch: &str, target: &str, push_required: bool) -> String {
    let factory_label = crate::worktree::GitOperations::visible_git_label(factory_branch);
    let target_label = crate::worktree::GitOperations::visible_git_label(target);
    if push_required {
        return format!(
            "2. Push required: the local {target_label} already contains {factory_label}, \
             but origin does not; step 3 publishes it, so do not repeat the local merge."
        );
    }
    format!("2. Merge {factory_label} into {target_label} with step 3.")
}

/// Build the released signal from the original tip and live target/task state.
/// Called only from delivery jobs: all store/Git reads stay off the control lane.
pub fn refresh_ci_merge_signal(
    prompt: &mut Prompt,
    data: &DirectorData,
    cas_dir: &Path,
    repo_root: &Path,
) -> bool {
    let Some(original) = prompt.merge_alert.clone() else {
        return prompt_is_still_deliverable(prompt, data, repo_root);
    };
    if crate::phase_outcome::merge_hold(cas_dir, &original.task_id).is_some()
        || (prompt.is_merge_ready()
            && data
                .merge_pipeline_states
                .get(&original.task_id)
                .is_some_and(cas_factory::MergePipelineState::is_merge_in_flight))
    {
        return false;
    }
    let task = cas_dir
        .join("cas.db")
        .is_file()
        .then(|| {
            crate::store::open_task_store_local(cas_dir)
                .ok()
                .and_then(|store| store.get(&original.task_id).ok())
        })
        .flatten();
    if let Some(task) = &task {
        if task
            .deliverables
            .declined_factory_anchors()
            .contains(&original.factory_tip)
            || task
                .deliverables
                .factory_branch_anchor
                .as_ref()
                .is_some_and(|anchor| task.status == TaskStatus::AwaitingMerge && anchor != &original.factory_tip)
        {
            // cas-3e412: a declined or replaced tip asks nothing; drop it.
            tracing::info!(target: "cas::coordination", status = "superseded",
                task_id = %original.task_id, delivery_tip = %original.factory_tip,
                "CI-completed merge signal superseded before release");
            return false;
        }
        if !matches!(task.status, TaskStatus::AwaitingMerge | TaskStatus::InProgress | TaskStatus::Blocked) {
            return false;
        }
        if task.status != TaskStatus::AwaitingMerge {
            if !events::delivery_marked_ready(task, &original.factory_tip) {
                return false;
            }
            // A pre-park signal must still name the current pushed lane, never
            // an earlier green tip after the worker has committed again.
            let resolve = |branch: &str| crate::git_evidence::resolve_ref_commit_sha(repo_root, branch);
            if resolve(&original.factory_branch).as_deref() != Some(&original.factory_tip)
                || fetch_parent_branch_result(repo_root, &original.factory_branch) != BoundedFetch::Succeeded
                || resolve(&format!("origin/{}", original.factory_branch)).as_deref() != Some(&original.factory_tip)
                || !is_pushed_task_delivery(
                    repo_root, task, &original.factory_branch, &original.factory_tip,
                )
            { return false; }
        }
    }
    let (_, snapshot_target, _) = resolve_merge_target_for_task(data, &original.task_id);
    let target = task
        .as_ref()
        .and_then(|task| task.deliverables.work_target.as_ref())
        .map(|target| target.target_branch.as_str())
        .or(snapshot_target.as_deref());
    let Some(target) = target else {
        return true;
    };
    match fresh_merge_alert_tip_evidence(
        repo_root,
        &original.task_id,
        &original.factory_branch,
        target,
        Some(&original.factory_tip),
    ) {
        MergeAlertFreshness::Stale | MergeAlertFreshness::Unavailable => false,
        MergeAlertFreshness::Fresh(current) => {
            // Render every field derived from live Git and pipeline evidence together.
            // Preserve the CI identity, liveness and response instructions.
            let worker = task
                .as_ref()
                .and_then(|t| t.assignee.as_deref())
                .map(|assignee| {
                    data.agent_id_to_name
                        .get(assignee)
                        .map(String::as_str)
                        .unwrap_or(assignee)
                })
                .unwrap_or_else(|| {
                    current
                        .factory_branch
                        .strip_prefix("factory/")
                        .unwrap_or(&current.factory_branch)
                });
            let prefix = detected_tool_prefix(&prompt.text);
            let pipeline_render = data.merge_pipeline_states.get(&original.task_id).map(|pipeline| {
                (
                    merge_pipeline_state_summary(pipeline),
                    merge_pipeline_action_guidance(
                        pipeline,
                        &original.task_id,
                        worker,
                        target,
                        prefix,
                    ),
                )
            });
            let has_merge_pipeline_line = prompt
                .text
                .lines()
                .any(|line| line.starts_with("Merge pipeline: "));
            let had_pipeline_guidance = has_merge_pipeline_line
                || prompt.text.lines().any(|line| {
                    line.starts_with("2. Merge pipeline state: ")
                        || line.starts_with("Merge pipeline state: ")
                });
            let mut text = String::with_capacity(prompt.text.len());
            let mut replaced_local_merge_step = false;
            let mut restored_local_worktree_merge_step = false;
            for line in prompt.text.split_inclusive('\n') {
                let newline = if line.ends_with('\n') { "\n" } else { "" };
                if line.starts_with("Live evidence: ") {
                    text.push_str(&merge_alert_evidence_line(&current, target));
                } else if line.starts_with("Git ref disagreement detected: ") {
                    // Included above only when it is still true in current evidence.
                } else if let Some((summary, action)) = &pipeline_render {
                    if line.starts_with("Merge target: ")
                        && line.contains("(use the repository's PR admission path)")
                    {
                        text.push_str(&format!(
                            "Merge target: {target}\nMerge pipeline: {summary}{newline}"
                        ));
                    } else if line.starts_with("Merge target: ")
                        && !has_merge_pipeline_line
                        && !line.trim_end().ends_with('.')
                    {
                        text.push_str(&format!(
                            "Merge target: {target}\nMerge pipeline: {summary}{newline}"
                        ));
                    } else if line.starts_with("Merge pipeline: ") {
                        text.push_str(&format!("Merge pipeline: {summary}{newline}"));
                    } else if line.starts_with("2. Generate the body: ")
                        || line.starts_with("2. Merge pipeline state: ")
                    {
                        text.push_str(&format!("2. {action}{newline}"));
                    } else if line.starts_with("2. Push required: ")
                        || line.starts_with("2. Merge ")
                    {
                        replaced_local_merge_step = true;
                        text.push_str(&format!("2. {action}{newline}"));
                    } else if replaced_local_merge_step
                        && line.starts_with("3. Run `")
                        && line.contains("factory action=worktree_merge")
                    {
                        // Superseded by the live pipeline action above.
                    } else if replaced_local_merge_step
                        && let Some(rest) = line.strip_prefix("4. The merge verdict ")
                    {
                        text.push_str(&format!("3. The merge verdict {rest}"));
                    } else if replaced_local_merge_step
                        && let Some(rest) = line.strip_prefix("5. Then clear context ")
                    {
                        text.push_str(&format!("4. Then clear context {rest}"));
                    } else if line.starts_with("Generate the body: ")
                        || line.starts_with("Merge pipeline state: ")
                        || line.starts_with("Merge now: ")
                    {
                        text.push_str(&format!("{action}{newline}"));
                    } else if line.starts_with("Read `gh pr view ")
                        || line.starts_with("Once eligible, merge with ")
                        || line.contains("gh pr create")
                        || line.contains("gh pr merge")
                    {
                        // Strip manual PR instructions once a worktree_merge pipeline exists.
                    } else {
                        text.push_str(line);
                    }
                } else if line.starts_with("Merge pipeline: ") {
                    // Pipeline cleared (Some -> None): drop stale pipeline line.
                } else if had_pipeline_guidance
                    && target_is_protected_default(target)
                    && line.starts_with("Merge target: ")
                    && !line.trim_end().ends_with('.')
                    && !line.contains("(use the repository's PR admission path)")
                {
                    text.push_str(&format!(
                        "Merge target: {target} (use the repository's PR admission path){newline}"
                    ));
                } else if line.starts_with("2. Merge pipeline state: ") {
                    if target_is_protected_default(target) {
                        let pr_path = pr_publication_guidance(
                            &original.task_id,
                            &current.factory_branch,
                            target,
                            &current.factory_tip,
                        );
                        text.push_str(&format!("2. {pr_path}{newline}"));
                    } else {
                        restored_local_worktree_merge_step = true;
                        let merge_step = merge_alert_action_line(
                            &current.factory_branch,
                            target,
                            current.push_required,
                        );
                        text.push_str(&format!(
                            "{merge_step}\n3. Run `{prefix}factory action=worktree_merge id={worker} task_id={}`; it publishes {target}. `factory action=worktree_merge` is the only worker merge path.{newline}",
                            original.task_id
                        ));
                    }
                } else if line.starts_with("Merge pipeline state: ") {
                    if target_is_protected_default(target) {
                        let pr_path = pr_publication_guidance(
                            &original.task_id,
                            &current.factory_branch,
                            target,
                            &current.factory_tip,
                        );
                        text.push_str(&format!("{pr_path}{newline}"));
                    } else {
                        text.push_str(&format!(
                            "Merge now: `{prefix}factory action=worktree_merge id={worker} task_id={}` into {target}.{newline}",
                            original.task_id
                        ));
                    }
                } else if restored_local_worktree_merge_step
                    && let Some(rest) = line.strip_prefix("3. The merge verdict ")
                {
                    text.push_str(&format!("4. The merge verdict {rest}"));
                } else if restored_local_worktree_merge_step
                    && let Some(rest) = line.strip_prefix("4. Then clear context ")
                {
                    text.push_str(&format!("5. Then clear context {rest}"));
                } else if line.starts_with("2. Push required: ") || line.starts_with("2. Merge ") {
                    text.push_str(&merge_alert_action_line(
                        &current.factory_branch,
                        target,
                        current.push_required,
                    ));
                    text.push_str(newline);
                } else {
                    text.push_str(line);
                }
            }
            prompt.text = text;
            prompt.merge_alert = Some(current);
            true
        }
        MergeAlertFreshness::NotApplicable => true,
    }
}

/// Parked per-task branches survive worker reuse and must win over the worker's lane.
fn merge_delivery_branch(repo_root: &Path, task_id: &str, worker: &str) -> String {
    let cas_dir = repo_root.join(".cas");
    let parked = cas_dir.join("cas.db").is_file().then(|| {
        crate::store::open_task_store_cached(&cas_dir).ok()?.get(task_id).ok()?.deliverables.parked_branch
    }).flatten();
    parked.unwrap_or_else(|| events::task_delivery_ref(
        task_id, worker, None, None,
        |branch| resolve_ref_commit_sha(repo_root, branch)
            .or_else(|| resolve_ref_commit_sha(repo_root, &format!("origin/{branch}"))),
        |_, _| false,
    ).0)
}

/// Re-validate a MERGE REQUIRED / AwaitingMerge `WorkerIdle` signal against
/// live git state immediately before it would be sent (cas-6883).
///
/// See `docs/requests/BUG-stale-merge-required-alerts-refire-after-merge.md`:
/// the task-status snapshot backing this alert can be accurate (the task
/// really is still `AwaitingMerge` in the DB) while stale in the sense that
/// matters — the branch was already merged but verification has not closed the
/// task yet. The check uses the close gate's success-bearing
/// `known_unmerged_factory_commits` helper against immutable snapshots of
/// both the local epic ref and `origin/<epic>`, after a bounded exact-ref
/// fetch. A known origin result is authoritative: a pushed merge suppresses
/// a stale local alert, while origin-positive state keeps an alert actionable
/// even if the local epic already contains an unpushed merge. Unknown Git
/// failures cannot masquerade as zero.
pub fn check_merge_alert_freshness(
    event: &DirectorEvent,
    data: &DirectorData,
    repo_root: &Path,
) -> MergeAlertFreshness {
    let DirectorEvent::WorkerIdle {
        worker,
        active_task: Some(task),
    } = event
    else {
        return MergeAlertFreshness::NotApplicable;
    };
    if task.task_status != TaskStatus::AwaitingMerge {
        return MergeAlertFreshness::NotApplicable;
    }
    if staged_integration_batch(repo_root, &task.task_id) {
        return MergeAlertFreshness::Stale;
    }
    let factory_branch = merge_delivery_branch(repo_root, &task.task_id, worker);
    let (_, epic_branch, _) = resolve_merge_target_for_task(data, &task.task_id);
    let Some(epic_branch) = epic_branch else {
        // No resolvable epic link in this snapshot — can't verify either
        // way, so don't silently drop a possibly-valid alert over a
        // data-linking gap unrelated to git state (pre-cas-6883 behavior).
        return MergeAlertFreshness::NotApplicable;
    };
    fresh_merge_alert_git_evidence(repo_root, &task.task_id, &factory_branch, &epic_branch)
}

/// Re-validate a MERGE REQUIRED / `AwaitingMerge` alert already SITTING in
/// the supervisor's inbox, keyed by task id (cas-e48f, follow-on to
/// `check_merge_alert_freshness` above).
///
/// `check_merge_alert_freshness` re-checks a signal against live git state
/// at the instant its prompt is GENERATED — but the row can then sit
/// unread in the Teams inbox file for minutes (Claude Code only polls its
/// inbox at its own turn boundaries; `read` is never flipped to `true` by
/// production code). This is the sweep-time counterpart: given only a
/// `task_id` pulled from a queued row's `retract_task` tag, look the task
/// up fresh in the CURRENT snapshot and re-run the same success-bearing
/// check against the CURRENT local and remote-tracking epic refs — never
/// the tip captured when the row was written.
///
/// Returns `Stale` (retract the row) when:
/// - the task is no longer tracked in `data.in_progress_tasks` at all
///   (closed, reset, or otherwise resolved since the alert was written), or
/// - the task was reopened for changes and is no longer an active, blocked,
///   or parked delivery, or
/// - the task's factory branch now carries
///   zero unmerged commits against the live epic tip (the merge landed).
///
/// Returns `NotApplicable` (preserve the row; caller cannot verify either
/// way) when the task has no assignee or its epic branch can't be resolved
/// from this snapshot — the same "don't silently drop a possibly-valid
/// alert over a data-linking gap" stance `check_merge_alert_freshness`
/// takes.
///
/// Returns `Fresh` (preserve the row) when the merge is still genuinely
/// outstanding — this also covers the case where the epic tip moved for an
/// UNRELATED reason (another task's merge): the fresh evidence helper
/// re-diffs against whatever local/remote epic tips are visible now, so an
/// unrelated tip move that doesn't touch this task's commits still yields a
/// nonzero count and the alert correctly survives.
pub fn check_merge_alert_freshness_for_task(
    task_id: &str,
    data: &DirectorData,
    repo_root: &Path,
) -> MergeAlertFreshness {
    let Some(task) = data.in_progress_tasks.iter().chain(&data.ready_tasks).find(|t| t.id == task_id) else {
        // No longer tracked as in-progress/awaiting-merge in the current
        // snapshot at all — whatever happened (closed, reset elsewhere),
        // the alert's premise no longer holds.
        return MergeAlertFreshness::Stale;
    };
    if !matches!(task.status, TaskStatus::AwaitingMerge | TaskStatus::InProgress | TaskStatus::Blocked) {
        return MergeAlertFreshness::Stale;
    }
    if staged_integration_batch(repo_root, task_id) {
        return MergeAlertFreshness::Stale;
    }
    let Some(worker) = task.assignee.clone() else {
        return MergeAlertFreshness::NotApplicable;
    };
    let worker = data.agent_id_to_name.get(&worker).map(String::as_str).unwrap_or(&worker);
    let factory_branch = merge_delivery_branch(repo_root, task_id, worker);
    let (_, epic_branch, _) = resolve_merge_target_for_task(data, task_id);
    let Some(epic_branch) = epic_branch else {
        return MergeAlertFreshness::NotApplicable;
    };
    fresh_merge_alert_git_evidence(repo_root, task_id, &factory_branch, &epic_branch)
}

/// Resolve the delivery target for a parked task from the current director
/// snapshot. A task WorkTarget, projected into its summary branch, wins over
/// the parent epic; the parent remains only as the legacy fallback.
pub fn resolve_merge_target_for_task(
    data: &DirectorData,
    task_id: &str,
) -> (Option<String>, Option<String>, bool) {
    // AwaitingMerge tasks live in `in_progress_tasks` (DirectorData
    // waiting/active bucket). Ready/open rows are chained as a fallback.
    let task = data
        .in_progress_tasks
        .iter()
        .chain(data.ready_tasks.iter())
        .find(|t| t.id == task_id);
    let declared_target = task
        .filter(|task| task.task_type != TaskType::Epic)
        .and_then(|task| task.branch.as_deref())
        .map(str::trim)
        .filter(|branch| !branch.is_empty())
        .map(str::to_string);
    let epic_id = task.and_then(|task| task.epic.clone());
    if let Some(target_branch) = declared_target {
        return (epic_id, Some(target_branch), true);
    }
    let epic_branch = epic_id.as_ref().and_then(|eid| {
        data.epic_tasks
            .iter()
            .find(|e| e.id == *eid)
            .and_then(|e| e.branch.clone())
    });
    (epic_id, epic_branch, false)
}

/// Default branch names select the PR route rather than a local merge/push.
/// This routing policy is not evidence of GitHub protection or a merge queue.
pub fn target_is_protected_default(target: &str) -> bool {
    matches!(
        target.trim().trim_start_matches("origin/"),
        "main" | "master"
    )
}

fn detected_tool_prefix(text: &str) -> &'static str {
    for prefix in ["mcp__cas__", "mcp__cs__", "mcp_cas_", "cas__", "cas_"] {
        if text.contains(&format!("{prefix}task action="))
            || text.contains(&format!("{prefix}factory action="))
        {
            return prefix;
        }
    }
    ""
}

/// One-line description of the live verification dispatch / `worktree_merge`
/// pipeline state for a task (cas-3d12).
fn merge_pipeline_state_summary(pipeline: &MergePipelineState) -> String {
    match pipeline {
        MergePipelineState::VerificationDispatchActive {
            dispatch_id,
            state,
            queued_on_verdict: true,
        } => format!("queued_on_verdict (verification dispatch {dispatch_id} is {state})"),
        MergePipelineState::VerificationDispatchActive {
            dispatch_id,
            state,
            queued_on_verdict: false,
        } => format!("verification dispatch {dispatch_id} is {state}"),
        MergePipelineState::VerificationDispatchResolved {
            dispatch_id,
            verdict: Some(verdict),
        } => format!("verification dispatch {dispatch_id} resolved ({verdict})"),
        MergePipelineState::VerificationDispatchResolved {
            dispatch_id,
            verdict: None,
        } => format!("verification dispatch {dispatch_id} is resolved"),
        MergePipelineState::VerificationDispatchTimedOut { dispatch_id } => {
            format!("verification dispatch {dispatch_id} is timed_out")
        }
        MergePipelineState::MergeInFlight {
            state,
            detail: Some(detail),
        } => format!("worktree_merge pipeline is {state} ({detail})"),
        MergePipelineState::MergeInFlight {
            state,
            detail: None,
        } => format!("worktree_merge pipeline is {state}"),
    }
}

/// Action guidance when a `worktree_merge` verification dispatch or merge
/// pipeline state exists for the task (cas-3d12). Reports the live state and
/// points to `factory action=worktree_merge` — never manual `gh pr create` or
/// `gh pr merge` instructions.
pub fn merge_pipeline_action_guidance(
    pipeline: &MergePipelineState,
    task_id: &str,
    worker: &str,
    target: &str,
    supervisor_prefix: &str,
) -> String {
    let summary = merge_pipeline_state_summary(pipeline);
    let merge_cmd = format!(
        "`{supervisor_prefix}factory action=worktree_merge id={worker} task_id={task_id}`"
    );
    match pipeline {
        MergePipelineState::VerificationDispatchActive {
            queued_on_verdict: true,
            ..
        } => format!(
            "Merge pipeline state: {summary}. `worktree_merge` already queued this delivery on the verifier verdict; wait for the verdict to land or fail the merge automatically instead of opening a manual pull request. Only run {merge_cmd} if you need to reconcile after the dispatch finishes."
        ),
        MergePipelineState::VerificationDispatchActive {
            queued_on_verdict: false,
            ..
        } => format!(
            "Merge pipeline state: {summary}. Wait for the active verification dispatch to reach a verdict, then land or reconcile through {merge_cmd} (into {target}); do not open a manual pull request."
        ),
        MergePipelineState::VerificationDispatchResolved {
            verdict: Some(cas_types::VerificationStatus::Rejected),
            ..
        } => format!(
            "Merge pipeline state: {summary}. Verification rejected this delivery; do not merge or open a manual pull request. Review the rejection findings, return the task with `{supervisor_prefix}task action=request_changes id={task_id} reason=\"...\"`, and run {merge_cmd} only after a repaired delivery is pushed."
        ),
        MergePipelineState::VerificationDispatchResolved {
            verdict: Some(cas_types::VerificationStatus::Approved),
            ..
        } => format!(
            "Merge pipeline state: {summary}. Verification approved this delivery; land or reconcile it with {merge_cmd} (into {target}) instead of opening a manual pull request."
        ),
        MergePipelineState::VerificationDispatchResolved {
            verdict: Some(cas_types::VerificationStatus::SupervisorCall),
            ..
        } => format!(
            "Merge pipeline state: {summary}. Resolve the verifier's supervisor call first, then continue through {merge_cmd} (into {target}); do not open a manual pull request."
        ),
        MergePipelineState::VerificationDispatchResolved { .. }
        | MergePipelineState::VerificationDispatchTimedOut { .. } => format!(
            "Merge pipeline state: {summary}. Inspect the verification state and continue through {merge_cmd} (into {target}); do not open a manual pull request."
        ),
        MergePipelineState::MergeInFlight { state, .. }
            if matches!(
                state.as_str(),
                "preparing"
                    | "queued_on_verdict"
                    | "held"
                    | "merged"
                    | "ci_pending_retry_armed"
                    | "landing_candidate_admitted"
            ) =>
        {
            format!(
                "Merge pipeline state: {summary}. `worktree_merge` is already handling this delivery; wait for it to finish or reconcile through {merge_cmd} (into {target}) instead of opening a manual pull request."
            )
        }
        MergePipelineState::MergeInFlight { state, .. }
            if matches!(
                state.as_str(),
                "landing_candidate_proving" | "landing_candidate_queued"
            ) =>
        {
            format!(
                "Merge pipeline state: {summary}. This target uses the landing-candidate pipeline; run {merge_cmd} (into {target}) instead of opening a manual pull request."
            )
        }
        MergePipelineState::MergeInFlight { .. } => format!(
            "Merge pipeline state: {summary}. Inspect the pipeline failure and continue through {merge_cmd} (into {target}); do not open a manual pull request."
        ),
    }
}

/// PR routing does not establish hosted protection or a queue. Both active
/// readiness and parked relays require the repository's current-head policy.
pub fn pr_publication_guidance(task: &str, source: &str, target: &str, head: &str) -> String {
    format!(
        "Generate the body: `cas worktree pr-body --task {task} --base origin/{target} --head {source} --output pr-body.md`. Add observed --before/--after results and --evidence for the QA bundle or base-vs-change run. \
         Open a pull request: `gh pr create --base {target} --head {source} --title \"Review {source}\" --body-file pr-body.md`. Do not merge into or push {target} locally.\n\
         Read `gh pr view <number> --json headRefOid,statusCheckRollup`. Wait for the repository's configured PR gates on that exact head to succeed. Use its gate-backed queue or automerge label when configured; establish that policy from repository evidence. `--auto` alone does not guarantee CI will finish before publication.\n\
         Once eligible, merge with `gh pr merge <number> --merge --match-head-commit {head}`, or use the configured gate-backed queue/label."
    )
}


/// Actionable merge-queue prompt for MERGE REQUIRED / AwaitingMerge idle
/// signals (cas-c145). Carries task, source factory branch, merge target,
/// and next action. Explicitly push-based (no polling loop).
///
/// `supervisor_prefix` is used for MCP commands the supervisor must run.
/// The merge verdict owns completion; no second close command is relayed.
///
/// Wording constraint: must not contain "assign" — the AwaitingMerge idle
/// path is not "idle needing work" (cas-09d0 / cas-728b).
///
/// `evidence` (cas-6883) is the live git evidence this alert was validated
/// against (see `check_merge_alert_freshness`) — `None` only when the
/// caller skipped that check (e.g. no resolvable epic branch, or a caller
/// that intentionally doesn't run it, such as most tests). When present, it
/// is embedded inline (AC2) so the alert is dismissible at a glance without
/// a supervisor having to run `epic_status` themselves.
pub(super) fn merge_required_idle_prompt_text(
    worker: &str,
    task: &ActiveLeaseSummary,
    data: &DirectorData,
    supervisor_prefix: &str,
    evidence: Option<&MergeAlertEvidence>,
) -> String {
    let factory_branch = evidence.map(|e| e.factory_branch.clone()).unwrap_or_else(|| format!("factory/{worker}"));
    let (epic_id, epic_branch, declared_target) =
        resolve_merge_target_for_task(data, &task.task_id);
    let target = epic_branch
        .as_deref()
        .unwrap_or("the task's resolved merge target");
    let epic_status = if declared_target {
        format!("`{supervisor_prefix}task action=show id={}`", task.task_id)
    } else {
        match epic_id.as_deref() {
            Some(id) => format!("`{supervisor_prefix}factory action=epic_status id={id}`"),
            None => {
                format!("`{supervisor_prefix}factory action=epic_status id=<focused-epic>")
            }
        }
    };
    let list_awaiting = format!("`{supervisor_prefix}task action=list status=awaiting_merge`");
    let show = format!("`{supervisor_prefix}task action=show id={}`", task.task_id);
    let rejection = task
        .close_rejected_reason
        .as_deref()
        .unwrap_or("MERGE REQUIRED");
    let evidence_line = evidence
        .map(|e| merge_alert_evidence_line(e, target))
        .unwrap_or_default();
    // cas-3d12: when a worktree_merge verification dispatch or merge pipeline
    // state already exists for this task, report that live state and route
    // through worktree_merge — never emit manual gh pr create/merge commands.
    if let Some(pipeline) = data.merge_pipeline_states.get(&task.task_id) {
        let pipeline_summary = merge_pipeline_state_summary(pipeline);
        let pipeline_action = merge_pipeline_action_guidance(
            pipeline,
            &task.task_id,
            worker,
            target,
            supervisor_prefix,
        );
        return format!(
            "⚠️ MERGE REQUIRED — supervisor action needed (not a task completion).\n\
             Worker {worker} is idle while task {} ({}) is {} (close rejected: {rejection}).\n\
             {evidence_line}\
             Source branch: {factory_branch}\n\
             Merge target: {target}\n\
             Merge pipeline: {pipeline_summary}\n\
             Next action:\n\
             1. Confirm: {epic_status} and/or {list_awaiting}\n\
             2. {pipeline_action}\n\
             3. The merge verdict closes or reopens the task; wait for its result.\n\
             4. Then clear context / hand the worker their next task if more work is ready\n\
             Live task state: {show}\n\
             This is a push-based WorkerIdle close-rejected signal — do not poll or sleep.",
            task.task_id, task.task_title, task.task_status
        );
    }
    // Default targets use the PR route. Repository CI/queue evidence, not
    // the target's spelling, determines when GitHub may publish the merge.
    if target_is_protected_default(target) {
        let pr_path = pr_publication_guidance(
            &task.task_id, &factory_branch, target,
            evidence.map(|e| e.factory_tip.as_str()).unwrap_or("<approved-head>"),
        );
        return format!(
            "⚠️ MERGE REQUIRED — supervisor action needed (not a task completion).\n\
             Worker {worker} is idle while task {} ({}) is {} (close rejected: {rejection}).\n\
             {evidence_line}\
             Source branch: {factory_branch}\n\
             Merge target: {target} (use the repository's PR admission path)\n\
             Next action:\n\
             1. Confirm: {epic_status} and/or {list_awaiting}, and that {factory_branch} is on origin\n\
             2. {pr_path}\n\
             3. The merge verdict closes or reopens the task; wait for its result.\n\
             4. Then clear context / hand the worker their next task if more work is ready\n\
             Live task state: {show}\n\
             This is a push-based WorkerIdle close-rejected signal — do not poll or sleep.",
            task.task_id, task.task_title, task.task_status
        );
    }
    let merge_step = merge_alert_action_line(
        &factory_branch, target, evidence.is_some_and(|e| e.push_required),
    );

    format!(
        "⚠️ MERGE REQUIRED — supervisor action needed (not a task completion).\n\
         Worker {worker} is idle while task {} ({}) is {} (close rejected: {rejection}).\n\
         {evidence_line}\
         Source branch: {factory_branch}\n\
         Merge target: {target}\n\
         Next action:\n\
         1. Confirm: {epic_status} and/or {list_awaiting}\n\
         {merge_step}\n\
         3. Run `{supervisor_prefix}factory action=worktree_merge id={worker} task_id={}`; it publishes {target}. `factory action=worktree_merge` is the only worker merge path.\n\
         4. The merge verdict closes or reopens the task; wait for its result.\n\
         5. Then clear context / hand the worker their next task if more work is ready\n\
         Live task state: {show}\n\
         This is a push-based WorkerIdle close-rejected signal — do not poll or sleep.",
        task.task_id, task.task_title, task.task_status, task.task_id
    )
}
