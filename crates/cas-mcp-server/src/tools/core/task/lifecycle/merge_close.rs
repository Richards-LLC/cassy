//! Cassy closes a parked delivery that it merged and published.
//!
//! Before this, a merged delivery waited for its worker to re-close, and a
//! verdict that approved it waited for a second worker re-close. Both turns
//! restated facts Cassy already held: the parked close reason and the merge.
//! This removes the handoff, not a gate: the close below is the ordinary
//! close, with every QA, verification, proof and merge gate; only the
//! supervisor's verification skip is withheld (see `as_cassy_merge_close`).

use crate::tools::core::imports::*;

use super::close_ops::{ALREADY_CLOSED_PREFIX, as_cassy_merge_close};

/// GH #2383: task-note marker for the gate holding Cassy's no-delivery close.
const NO_DELIVERY_CLOSE_HELD: &str = "CASSY NO-DELIVERY CLOSE HELD on dispatch";

/// The latest recorded gate holding Cassy's no-delivery close of `dispatch_id`.
pub(crate) fn no_delivery_close_hold<'a>(notes: &'a str, dispatch_id: &str) -> Option<&'a str> {
    let marker = format!("{NO_DELIVERY_CLOSE_HELD} {dispatch_id}: ");
    notes.lines().rev().find_map(|line| line.split_once(marker.as_str()).map(|(_, reason)| reason.trim()))
}

fn claim_in_close_lineage(
    agents: &dyn cas_store::AgentStore, holder: &str, requester: &str, assignee: Option<&str>,
) -> bool {
    if holder == requester {
        return true;
    }
    let Ok(holder) = agents.get(holder) else { return false };
    let requester_name = agents.get(requester).ok().map(|agent| agent.name);
    holder.parent_id.as_deref() == Some(requester)
        || [requester_name.as_deref(), assignee].into_iter().flatten()
            .any(|name| holder.name.eq_ignore_ascii_case(name))
}

/// Read-only admission shared by receipt close and release backfill preview.
/// `Some` retains the task's own ordinary review path; `None` lets the release
/// verdict authorize it. Neither result bypasses the remaining close gates.
// gate[G-89 close-after-merge integrity]: Release receipt close admission (CI_OVERRIDE / REQUEST_CHANGES / NOT_PARKED)
pub fn release_receipt_close_admission(
    root: &std::path::Path,
    task: &Task,
    repo: &std::path::Path,
) -> Result<Option<String>, String> {
    if task.deliverables.effective_merge_ci_admission() == cas_types::MergeCiAdmission::Override {
        return Err(crate::gates::tag("G-89", "CI_OVERRIDE: merged under a CI override; it needs its own close"));
    }
    if task.deliverables.factory_branch_anchor.is_none()
        && !task.deliverables.historical_factory_branch_anchors.is_empty()
    {
        return Err(crate::gates::tag("G-89", "REQUEST_CHANGES: request_changes moved the task out of its park; close the retired delivery with task close commit_receipt=<merged sha>"));
    }
    if task.status != TaskStatus::AwaitingMerge && task.deliverables.green_merge_commit.is_none() {
        return Err(crate::gates::tag("G-89", "NOT_PARKED: not parked; it needs its own close"));
    }
    Ok(super::review_tier::own_review(root, task, repo))
}

/// The delivery a `worktree_merge` just landed: the repository, the source
/// branch it merged and the exact source commit it merged.
pub(crate) struct MergedLane<'a> {
    pub repo: &'a std::path::Path,
    pub branch: &'a str,
    pub tip: &'a str,
}

tokio::task_local! {
    static PUBLISHED_LANE: (std::path::PathBuf, String, String);
}

pub(super) fn published_lane_tip(repo: &std::path::Path, branch: &str) -> Option<String> {
    PUBLISHED_LANE.try_with(|(source_repo, source_branch, tip)| {
        (source_repo == repo && source_branch == branch).then(|| tip.clone())
    }).ok().flatten()
}

/// A reused worker lane is not task identity. The recorded start excludes
/// preceding work, including a prior task's tip at exactly that boundary.
/// Legacy tasks need a durable task anchor or an explicitly named commit.
pub fn delivery_tip_belongs_to_task(
    repo: &std::path::Path,
    task: &Task,
    branch: &str,
    tip: &str,
) -> bool {
    let branch = branch.strip_prefix("origin/").unwrap_or(branch);
    // Older release paths retained the preceding holder's start. Like close
    // attribution, ignore an unusable binding and require explicit task commit
    // identity below; a stale record cannot veto the new holder's own work.
    if let Some(start) = task.deliverables.factory_branch_start.as_ref().filter(|start| {
        task.assignee.as_deref() == Some(start.assignee.as_str())
            && task.deliverables.work_target.as_ref() == Some(&start.work_target)
            && branch == start.branch
    }) {
        return tip != start.base_sha
            && super::close_ops::git_commit_is_ancestor(repo, &start.base_sha, tip);
    }
    let identity = super::close_ops::task_commit_identity(task, None);
    super::close_ops::commit_is_task_attributable(repo, tip, &identity)
        || identity.known_commits.iter().any(|anchor| {
            super::close_ops::git_commit_is_ancestor(repo, anchor, tip)
        })
}

/// cas-46ea: the one definition of a pushed delivery tip, shared with
/// merge-on-green (cas-20d3). `tip` qualifies when it is on the assignee's own
/// delivery branch for this task and origin already holds it, so the merge
/// carries the worker's pushed work rather than a supervisor-authored commit.
///
/// cas-e9d6: factory agents share one Git author identity, so authorship
/// cannot tell a worker's commit from a supervisor's. The worker's own local
/// branch can: only the worker commits to `refs/heads/<branch>`, while a
/// commit pushed straight to origin by anyone else exists only on the
/// remote-tracking ref. The tip must be on both.
// gate[G-91 close-after-merge integrity]: Pushed delivery tip ownership (merge-on-green close)
pub fn pushed_delivery_tip(
    repo: &std::path::Path,
    task: &Task,
    branch: &str,
    tip: &str,
) -> Result<(), String> {
    if task.task_type == TaskType::Epic {
        return Err(crate::gates::tag("G-91", "an epic closes through epic verification"));
    }
    let Some(worker) = task.assignee.as_deref() else {
        return Err(crate::gates::tag("G-91", "the task has no assignee"));
    };
    let branch = branch.strip_prefix("origin/").unwrap_or(branch);
    if !crate::tools::core::workflow::task_delivery_branch_matches(
        branch, worker, &task.id,
    ) {
        return Err(crate::gates::tag("G-91", format!("{branch} is not {worker}'s delivery branch for {}", task.id)));
    }
    let Some(pushed) = super::close_ops::resolve_branch_sha(repo, &format!("refs/remotes/origin/{branch}")) else {
        return Err(crate::gates::tag("G-91", format!("cached origin/{branch} does not resolve; live publication is unknown")));
    };
    if pushed != tip && !super::close_ops::git_commit_is_ancestor(repo, tip, &pushed) {
        return Err(crate::gates::tag("G-91", format!("{tip} is absent from cached origin/{branch}; live publication is unknown")));
    }
    let local = super::close_ops::resolve_branch_sha(repo, &format!("refs/heads/{branch}"));
    let remote = crate::store::find_cas_root_ignoring_env(repo).ok().is_some_and(|root|
        crate::cloud::peer_mailbox::train_parks::admitted(&root, task, branch, tip));
    if !local.is_some_and(|local| local == tip || super::close_ops::git_commit_is_ancestor(repo, tip, &local)) && !remote {
        return Err(crate::gates::tag("G-91", format!(
            "{tip} is on cached origin/{branch} but not on {worker}'s local {branch}; this does not establish the worker's own delivery"
        )));
    }
    Ok(())
}

/// What a verdict close lifted before closing, to record after the close
/// commits or to restore when it is held (cas-e9d6).
struct VerdictRelease {
    note: String,
    foreign_hold: Option<String>,
    was_blocked: bool,
    resumed_status: TaskStatus,
    hold: Option<serde_json::Value>,
}

/// What Cassy's own post-merge close did.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CassyMergeClose {
    /// The task does not carry a published merge Cassy may close for.
    NotEligible,
    /// This call closed the task; `notice` reports the worker notification.
    Closed { notice: String },
    /// Someone else (normally the worker) closed it first.
    AlreadyClosed,
    /// A gate still holds the task open; its text is the next action.
    Held(String),
}

/// A release member's close, in Cassy's own outcome.
impl From<cas_workflow::qa_batch::integration::MemberClose> for CassyMergeClose {
    fn from(outcome: cas_workflow::qa_batch::integration::MemberClose) -> Self {
        use cas_workflow::qa_batch::integration::MemberClose;
        match outcome {
            MemberClose::NotEligible => CassyMergeClose::NotEligible,
            MemberClose::Closed { notice } => CassyMergeClose::Closed { notice },
            MemberClose::AlreadyClosed => CassyMergeClose::AlreadyClosed,
            MemberClose::Held(reason) => CassyMergeClose::Held(reason),
        }
    }
}

/// Cassy's merge close, as the workflow's release member outcome.
impl From<CassyMergeClose> for cas_workflow::qa_batch::integration::MemberClose {
    fn from(outcome: CassyMergeClose) -> Self {
        use cas_workflow::qa_batch::integration::MemberClose;
        match outcome {
            CassyMergeClose::NotEligible => MemberClose::NotEligible,
            CassyMergeClose::Closed { notice } => MemberClose::Closed { notice },
            CassyMergeClose::AlreadyClosed => MemberClose::AlreadyClosed,
            CassyMergeClose::Held(reason) => MemberClose::Held(reason),
        }
    }
}

impl CassyMergeClose {
    /// One receipt line for the caller's response.
    /// cas-3fc8: what the post-commit note says this close concluded.
    pub(crate) fn followup(&self, task_id: &str) -> String {
        match self {
            Self::NotEligible => "not eligible for Cassy's close".to_string(),
            other => other.receipt(task_id),
        }
    }

    pub fn receipt(&self, task_id: &str) -> String {
        match self {
            Self::NotEligible => String::new(),
            Self::Closed { notice } => {
                format!("\nCassy closed task {task_id} after the published merge; {notice}.")
            }
            Self::AlreadyClosed => format!("\nTask {task_id} was already closed."),
            // cas-46ea: the verification gate is Cassy's own next hop, not a
            // worker turn; say so where the supervisor reads the merge.
            Self::Held(text) if text.contains("VERIFICATION REQUIRED") => format!(
                "\nCassy close of {task_id} is waiting on its verification dispatch. Run the verifier on it; \
                 a PASS closes {task_id} and a FAIL returns it to the worker. Do not message the worker.\n{text}"
            ),
            Self::Held(text) => format!("\nCassy close of {task_id} is waiting on a gate:\n{text}"),
        }
    }
}

/// One line of a gate's text for a report naming many deliveries.
fn summarize_gate(text: &str) -> String {
    const LIMIT: usize = 240;
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= LIMIT {
        return line;
    }
    format!("{}…", line.chars().take(LIMIT).collect::<String>())
}

fn record_batch_close_outcome(
    cas_root: &std::path::Path,
    store: &dyn cas_store::TaskStore,
    task_id: &str,
    receipt_id: &str,
    recorded_at: &str,
    outcome: &str,
) -> Result<String, String> {
    let summary = summarize_gate(outcome);
    let body = if summary == outcome {
        summary
    } else {
        // Preserve complete commands and original whitespace in the existing
        // immutable receipt channel; never truncate its detail pointer.
        let config = crate::config::Config::load(cas_root).map_err(|error| error.to_string())?;
        let brief: String = summary.chars().take(80).collect();
        super::close_ops::gate_text::compact_receipt(
            cas_root, config.factory().artifacts_root.as_deref(), task_id,
            "batch-close", &brief, outcome,
        )?.replace('\n', " ")
    };
    // The immutable receipt's timestamp makes a replay byte-identical. The
    // store's trusted append deduplicates atomically; neutralize gate text as
    // the ordinary append did before giving it that internal authority.
    let note = format!("[{recorded_at}] 📝 PROGRESS BATCH_CLOSE_OUTCOME {receipt_id}: {body}");
    let note = cas_store::task_note_markers::neutralize_new_markers(&note, None);
    store.append_trusted_note(task_id, &note).map_err(|error| error.to_string())?;
    Ok(note.into_owned())
}

/// One recorder-owned action after every member of this receipt has settled.
/// Full gate details remain on each task; replay cannot create another wake.
fn queue_batch_close_holds(
    root: &std::path::Path,
    receipt: &cas_store::QaBatchReceipt,
    outcomes: &std::collections::BTreeMap<String, CassyMergeClose>,
) -> Result<(), String> {
    if crate::release_reconcile::active() { return Ok(()); }
    #[derive(serde::Serialize)]
    struct Hold<'a> { task_id: &'a str, reason: &'a str, next_action: String }
    let mut groups = std::collections::BTreeMap::<String, Vec<Hold<'_>>>::new();
    for (id, outcome) in outcomes {
        let CassyMergeClose::Held(reason) = outcome else { continue; };
        let heading = reason.lines().find(|line| !line.trim().is_empty()).unwrap_or("OTHER");
        let kind = heading.split_once(':').map_or(heading, |(kind, _)| kind)
            .trim_start_matches(|c: char| !c.is_ascii_alphanumeric()).trim();
        let action = format!("task action=close id={id} commit_receipt={} reason=\"<gate proof>\"", receipt.task_heads[id]);
        groups.entry(kind.to_string()).or_default().push(Hold { task_id: id, reason, next_action: action });
    }
    if groups.is_empty() { return Ok(()); }
    let closed = outcomes.values().filter(|outcome| matches!(outcome, CassyMergeClose::Closed { .. })).count();
    let already = outcomes.values().filter(|outcome| matches!(outcome, CassyMergeClose::AlreadyClosed)).count();
    let held: usize = groups.values().map(Vec::len).sum();
    let mut detail = format!("Receipt {} at {}: {closed} closed, {already} already closed, {held} held.\n", receipt.id, receipt.staging_sha);
    for (kind, members) in &groups {
        detail.push_str(&format!("\n{kind} ({}):\n", members.len()));
        for member in members {
            detail.push_str(&format!("- {}: {}\nSupervisor action: resolve this gate, then {}.\n",
                member.task_id, member.reason, member.next_action));
        }
    }
    detail.push_str("\nPer-member details are retained in task notes. No worker re-close is required.");
    let agents = crate::store::open_agent_store(root).map_err(|error| error.to_string())?
        .list(None).map_err(|error| error.to_string())?;
    let recipient = crate::supervisor_notices::resolve(&agents, Some(&receipt.recorder_agent_id), None);
    crate::supervisor_notices::enqueue_keyed(root, &recipient, "batch_close_hold", &detail,
        &format!("supervisor-notice:batch_close_hold:{}", receipt.id),
        Some(serde_json::json!({"receipt_id": receipt.id, "closed_count": closed,
            "already_closed_count": already, "held_by_kind": groups})))
        .map_err(|error| error.to_string())
}

/// The shared, delivery-bound return path for synchronous close and durable QA decisions.
pub(crate) fn return_merged_delivery_for_source_fix(
    cas_root: &std::path::Path, actor: &str, task: &Task,
    repo: &std::path::Path, target: &str, gate: &str,
) -> Result<String, String> {
    let (Some(anchor), Some(merge), Some(branch)) = (
        task.deliverables.factory_branch_anchor.as_deref(),
        task.deliverables.green_merge_commit.as_deref(),
        task.deliverables.parked_branch.as_deref(),
    ) else { return Ok(String::new()); };
    if task.status != TaskStatus::AwaitingMerge || task.assignee.is_none() {
        return Ok(String::new());
    }
    let target = target.strip_prefix("origin/").unwrap_or(target);
    let target_tip = super::close_ops::resolve_branch_sha(repo, &format!("origin/{target}"))
        .or_else(|| super::close_ops::resolve_branch_sha(repo, target));
    let Some(target_tip) = target_tip.filter(|tip| {
        super::close_ops::git_commit_is_ancestor(repo, anchor, tip)
            && super::close_ops::git_commit_is_ancestor(repo, merge, tip)
    }) else { return Ok(String::new()); };
    let reason = format!("post_merge_close_gate: delivery {anchor} landed at {merge} (target {target_tip}); source correction required.\n{gate}");
    (|| -> Result<String, String> {
        let store = crate::store::open_task_store(cas_root).map_err(|error| error.to_string())?;
        let current = store.get(&task.id).map_err(|error| error.to_string())?;
        if current.status != TaskStatus::AwaitingMerge
            || current.assignee != task.assignee
            || current.deliverables.factory_branch_anchor != task.deliverables.factory_branch_anchor
            || current.deliverables.green_merge_commit != task.deliverables.green_merge_commit
            || current.deliverables.parked_branch != task.deliverables.parked_branch
            || current.deliverables.work_target != task.deliverables.work_target
        {
            return Ok("delivery changed during close; no task transition attempted".into());
        }
        // Retire the old auto-close intent before the worker may start a
        // correction, so recovery cannot re-park the already declined tip.
        let (_, reason) = super::super::repeat_review::repair_transition(cas_root, &task.id, &reason, |reason, reviewed| {
            cas_store::request_changes_for_observed_delivery(cas_root, &task.id, actor, reason, (branch, target, anchor), reviewed)
                .map_err(|error| super::super::repeat_review::transition_error(cas_root, &task.id, error))
        }).map_err(|error| error.message.into_owned())?;
        let _ = crate::store::publish_direct_task_write(cas_root, &task.id);
        let returned = store.get(&task.id).map_err(|error| error.to_string())?;
        let notice = match super::supervisor_push::queue_source_fix_reopen_notice(
            cas_root, &returned, anchor, merge, &reason,
        ) {
            Ok(Some(id)) => format!("worker notified (prompt {id})"),
            Ok(None) => "no live assigned worker to notify".into(),
            Err(error) => format!("worker notice failed: {error}"),
        };
        Ok(format!("Cassy returned task {} Open to its assignee for the source fix; {notice}. Start task {} and re-deliver after fixing the gate; no supervisor request_changes is needed.", task.id, task.id))
    })()
}

impl CasCore {
    /// A close gate after landing belongs to the supervisor. Keep its parked
    /// delivery authority; only an explicit correction decision reopens work.
    pub(super) fn return_merged_delivery_for_source_fix(
        &self, task: &Task, repo: &std::path::Path, target: &str, gate: &str,
    ) -> String {
        let recover = || -> Result<Option<String>, String> {
            let (Some(anchor), Some(merge)) = (
                task.deliverables.factory_branch_anchor.as_deref(),
                task.deliverables.green_merge_commit.as_deref(),
            ) else { return Ok(None) };
            if task.status != TaskStatus::AwaitingMerge
                || !super::close_ops::commit_is_merged_into_parent(repo, anchor, target)
                || !super::close_ops::commit_is_merged_into_parent(repo, merge, target)
            {
                return Ok(None);
            }
            let tasks = crate::store::open_task_store(&self.cas_root).map_err(|e| e.to_string())?;
            let current = tasks.get(&task.id).map_err(|e| e.to_string())?;
            if current.status != task.status
                || current.deliverables.factory_branch_anchor != task.deliverables.factory_branch_anchor
                || current.deliverables.green_merge_commit != task.deliverables.green_merge_commit
                || current.deliverables.work_target != task.deliverables.work_target
            {
                return Ok(None);
            }
            let agents = crate::store::open_agent_store(&self.cas_root).map_err(|e| e.to_string())?;
            let session = super::supervisor_push::resolve_lifecycle_factory_session(
                agents.as_ref(), task.assignee.as_deref().unwrap_or("cassy"));
            // GH #2485: a peer's delivery is its own supervisor's notice.
            let Some(recipient) = crate::supervisor_notices::delivery_recovery_recipient(
                &self.cas_root, task, session.as_deref(),
            ).map_err(|e| e.to_string())? else { return Ok(None) };
            let detail = format!("Post-merge close recovery for {}: delivery {anchor} landed at {merge}. The supervisor owns this gate; the delivery remains parked. Resolve the gate and retry supervisor close. The worker has no new source delivery or close action.\n{gate}", task.id);
            crate::supervisor_notices::enqueue_with_context(
                &self.cas_root, &recipient, "post_merge_close_recovery", &detail,
                &format!("{}:{anchor}:{merge}", task.id),
                Some(serde_json::json!({"task_id":task.id, "delivery":anchor, "merge":merge, "target":target, "owner":"supervisor"})),
            ).map_err(|e| e.to_string())?;
            Ok(Some(format!("Supervisor close recovery queued for {}; delivery remains parked.", task.id)))
        };
        match recover() {
            Ok(None) => String::new(),
            Ok(Some(detail)) => format!("\n\n{detail}"),
            Err(error) => format!("\n\nSupervisor owns post-merge close recovery for {}; notice could not be queued: {error}", task.id),
        }
    }

    /// Record that `worktree_merge` published this parked delivery, then close
    /// it as Cassy. The legacy green_merge_commit field records the merge tip
    /// with a separate CI admission state, including explicit override merges.
    pub(crate) async fn close_after_published_merge(
        &self,
        task_id: &str,
        merge_commit: &str,
        admission: cas_types::MergeCiAdmission,
        lane: Option<MergedLane<'_>>,
    ) -> CassyMergeClose {
        let source = lane.as_ref().map(|lane| (lane.repo.to_path_buf(), lane.branch.to_string(), lane.tip.to_string()));
        let close = async {
            let Ok(store) = self.open_task_store() else {
                return CassyMergeClose::NotEligible;
            };
            if admission != cas_types::MergeCiAdmission::Override
                && let Some(lane) = lane
                && let Err(error) = self.park_merged_lane(store.as_ref(), task_id, merge_commit, &lane)
            {
                return CassyMergeClose::Held(error);
            }
            match store.record_merge_admission(task_id, merge_commit, admission) {
                Ok(true) => {
                    if admission == cas_types::MergeCiAdmission::Override {
                        return CassyMergeClose::NotEligible;
                    }
                    if admission == cas_types::MergeCiAdmission::Advisory {
                        let note = format!(
                            "CI unconfirmed at merge {merge_commit}; the merge was recorded under advisory CI policy (worktree_merge, or a landing Cassy observed on the target)."
                        );
                        if let Err(error) = store.append_trusted_note(task_id, &note) {
                            return CassyMergeClose::Held(format!(
                                "the advisory CI close note could not be recorded ({error}); retry task close."
                            ));
                        }
                    }
                    self.close_green_merged_delivery(task_id).await
                }
                Ok(false) => match store.get(task_id) {
                    Ok(task) if task.status == TaskStatus::Closed => CassyMergeClose::AlreadyClosed,
                    _ => CassyMergeClose::NotEligible,
                },
                Err(error) => CassyMergeClose::Held(format!(
                    "the published merge could not be recorded ({error}); retry task close."
                )),
            }
        };
        match source {
            Some(source) => PUBLISHED_LANE.scope(source, close).await,
            None => close.await,
        }
    }

    /// cas-46ea: a supervisor may merge a pushed lane tip before its worker
    /// parks (merge on green). Record the park the worker would have made, at
    /// the exact merged tip, so the post-merge close below applies unchanged.
    /// A task that is not InProgress/Blocked, or whose merged commit is not
    /// its assignee's pushed delivery tip, is left as it was.
    fn park_merged_lane(
        &self,
        store: &dyn cas_store::TaskStore,
        task_id: &str,
        merge_commit: &str,
        lane: &MergedLane<'_>,
    ) -> Result<(), String> {
        let Ok(task) = store.get(task_id) else {
            return Ok(());
        };
        if !matches!(task.status, TaskStatus::InProgress | TaskStatus::Blocked)
            || task.deliverables.merge_conflicted
            || pushed_delivery_tip(lane.repo, &task, lane.branch, lane.tip).is_err()
            || !super::close_ops::git_commit_is_ancestor(lane.repo, lane.tip, merge_commit)
        {
            return Ok(());
        }
        self.park_observed_delivery(store, &task, merge_commit, lane.branch, lane.tip)
    }

    pub(crate) fn park_observed_delivery(
        &self,
        store: &dyn cas_store::TaskStore,
        task: &Task,
        merge_commit: &str,
        branch: &str,
        tip: &str,
    ) -> Result<(), String> {
        let task_id = &task.id;
        let mut parked = task.clone();
        parked.status = TaskStatus::AwaitingMerge;
        if parked.deliverables.factory_branch_anchor.as_deref() != Some(tip) {
            parked.deliverables.retain_factory_branch_anchor_as_history();
            parked.deliverables.mint_or_append(tip);
        }
        parked.deliverables.parked_branch =
            Some(branch.strip_prefix("origin/").unwrap_or(branch).to_string());
        parked.pending_verification = false;
        parked.pending_worktree_merge = false;
        let note = format!(
            "[{}] Cassy parked this task at its delivery tip {tip} on {branch} (checked against cached origin refs) after merge {merge_commit}; no worker re-close is needed.",
            chrono::Utc::now().format("%Y-%m-%d %H:%M"),
        );
        parked.notes = if parked.notes.is_empty() { note } else { format!("{}\n\n{note}", parked.notes) };
        parked.updated_at = chrono::Utc::now();
        store
            .update_if_current(&parked, task)
            .map_err(|error| format!("the merged lane could not be parked ({error}); retry task close."))?;
        if let Ok(agents) = self.open_agent_store()
            && let Err(error) = agents.release_lease_for_task(task_id, "Merged delivery parked by Cassy")
        {
            tracing::warn!(%task_id, %error, "lease release after Cassy lane park failed");
        }
        // cas-e9d6: the worker just lost its lease; tell it why, once.
        if let Err(error) = super::supervisor_push::queue_merged_lane_parked_notice(
            &self.cas_root,
            &parked,
            tip,
            merge_commit,
        ) {
            tracing::warn!(%task_id, %error, "merged-lane park notice not queued");
        }
        Ok(())
    }

    /// Resume only the explicit close saved with this proof cycle. The ordinary
    /// close remeasures absence of delivery and enforces every existing gate.
    pub(crate) async fn close_no_delivery_after_verdict(
        &self, task_id: &str, dispatch_id: &str,
    ) -> Result<Option<String>, McpError> {
        let store = self.open_task_store()?;
        let task = store.get(task_id).map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
        let Some(intent) = task.deliverables.no_delivery_close_intent.as_ref() else { return Ok(None); };
        // A retired attempt cannot change the behavior of a newer ordinary
        // close. Only this dispatch owns the no-delivery declaration.
        if intent.dispatch_id != dispatch_id { return Ok(None); }
        // A saved intent never falls back to a forbidden worker retry, even
        // when a successor or independent hold now prevents its completion.
        let held = |reason: &str| Some(self.hold_no_delivery_close(store.as_ref(), task_id, dispatch_id, reason));
        let latest = cas_store::get_latest_verification_dispatch(&self.cas_root, task_id)
            .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
        let approved = cas_store::get_verification_for_dispatch(&self.cas_root, dispatch_id)
            .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?
            .is_some_and(|verdict| verdict.task_id == task_id
                && verdict.status == cas_types::VerificationStatus::Approved
                && verdict.verification_type == cas_types::VerificationType::Task);
        if !approved || intent.assignee != task.assignee
            || intent.no_code_proof.as_ref().is_some_and(|proof|
                task.execution_note.as_deref() != Some("no-code") || task.external_ref.as_ref() != Some(proof))
            || latest.as_ref().is_none_or(|dispatch| dispatch.id != dispatch_id
                || dispatch.state != cas_types::VerificationDispatchState::Resolved)
        {
            return Ok(held("saved close intent no longer matches the current assignment and exact verdict"));
        }
        if intent.no_code_proof.is_some() {
            let agents = self.open_agent_store()?;
            let lease = agents.get_lease(task_id)
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
            if lease.is_some_and(|lease| latest.as_ref().is_some_and(|dispatch| !claim_in_close_lineage(
                agents.as_ref(), &lease.agent_id, &dispatch.requester_agent_id, intent.assignee.as_deref(),
            ))) {
                return Ok(held("the saved close no longer owns the task claim"));
            }
        }
        if task.status == TaskStatus::Blocked
            && !super::super::block_hold::blocked_only_by_verification_wait(&self.cas_root, task_id, dispatch_id)
        {
            return Ok(held("an independent blocker remains"));
        }
        if !matches!(task.status, TaskStatus::Blocked | TaskStatus::InProgress | TaskStatus::Open) {
            return Ok(held("task left its no-delivery close cycle"));
        }
        let hold = super::super::block_hold::read(store.as_ref(), task_id)
            .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error))?;
        if task.status != TaskStatus::Blocked && hold.is_some() {
            return Ok(held("an independent hold remains"));
        }
        let release = VerdictRelease {
            note: format!("[{}] Cassy close authority: saved close intent + verdict dispatch {dispatch_id}.", chrono::Utc::now().format("%Y-%m-%d %H:%M")),
            foreign_hold: None,
            was_blocked: task.status == TaskStatus::Blocked,
            resumed_status: TaskStatus::InProgress,
            hold: hold.as_ref().and_then(|hold| serde_json::to_value(hold).ok()),
        };
        if release.was_blocked {
            // Reuse the existing restoration path for a failed verdict close.
            let mut released = task.clone();
            released.status = release.resumed_status;
            store.update_if_current(&released, &task)
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
        }
        if release.hold.is_some() {
            if let Err(error) = store.patch_execution_state(task_id, &serde_json::json!({"blocked_hold": null})) {
                return Ok(Some(self.held_after_verdict(store.as_ref(), task_id, Some(release), error.to_string()).receipt(task_id)));
            }
        }
        let request = TaskCloseRequest {
            id: task_id.to_string(), reason: Some(intent.reason.clone()),
            no_delivery: intent.no_code_proof.is_none().then_some(true),
            stranded_branch_override: None, supervisor_override: None, search_manifest: None, commit_receipt: None,
        };
        let close = crate::async_runtime::heap_future(|| self.cas_task_close(Parameters(request)));
        // GH #2383: the verifier recorded the verdict; Cassy closes for the
        // dispatch owner, which is the train owner a train delivery requires.
        let owner = latest.as_ref().map(|dispatch| dispatch.owner_agent_id.clone()).unwrap_or_default();
        let result = super::close_ops::as_verdict_owner_close(owner, close).await;
        let text = match result {
            Ok(result) => result.content.iter().filter_map(|content| match content {
                rmcp::model::ContentBlock::Text(text) => Some(text.text.as_str()), _ => None,
            }).collect::<Vec<_>>().join("\n"),
            Err(error) => error.message.to_string(),
        };
        let current = store.get(task_id).map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
        if current.status != TaskStatus::Closed {
            let held = match self.held_after_verdict(store.as_ref(), task_id, Some(release), text) {
                CassyMergeClose::Held(text) => text,
                other => other.receipt(task_id),
            };
            return Ok(Some(self.hold_no_delivery_close(store.as_ref(), task_id, dispatch_id, &held)));
        }
        let unrecorded = self.record_verdict_release(store.as_ref(), &current, &release);
        let notice = super::supervisor_push::queue_no_delivery_close_notice(&self.cas_root, &current, dispatch_id)
            .map(|id| id.map(|id| format!("worker notified (prompt {id})")).unwrap_or_else(|| "no live assigned worker to notify".into()))
            .unwrap_or_else(|error| format!("worker notice failed: {error}"));
        Ok(Some(format!("\nCassy closed task {task_id} on its approved close intent; {notice}.{}",
            if unrecorded.is_empty() { String::new() } else { format!(" NOT RECORDED: {}", unrecorded.join("; ")) })))
    }

    /// GH #2383: a held automatic close names its real gate on the task, where
    /// the supervisor's deadline alert reads it, because a daemon-recorded
    /// verdict has no caller to return it to.
    fn hold_no_delivery_close(
        &self, store: &dyn cas_store::TaskStore, task_id: &str, dispatch_id: &str, reason: &str,
    ) -> String {
        let reason: String = reason.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(800).collect();
        let note = format!("[{}] {NO_DELIVERY_CLOSE_HELD} {dispatch_id}: {reason}", chrono::Utc::now().format("%Y-%m-%d %H:%M"));
        if let Err(error) = store.append_note(task_id, &note) {
            tracing::warn!(%task_id, %error, "held no-delivery close reason not recorded");
        }
        let wake = match (store.get(task_id), cas_store::get_verification_dispatch(&self.cas_root, dispatch_id)) {
            (Ok(task), Ok(dispatch)) => match super::supervisor_push::queue_approved_verification_close_recovery(&self.cas_root, &task, &dispatch) {
                Ok(super::supervisor_push::ApprovedCloseRecovery::Queued) => " Supervisor woken: approved, close stranded.".to_string(),
                Ok(super::supervisor_push::ApprovedCloseRecovery::NotQueued(why)) => format!(" No supervisor wake queued: {why}."),
                Err(error) => format!(" Supervisor wake failed: {error}."),
            },
            _ => String::new(),
        };
        format!("\nCassy no-delivery close of {task_id} is held: {reason}. No worker close retry was queued.{wake}")
    }

    /// Close a delivery that carries a recorded green merge, with the parked
    /// close reason and the task's own delivered commit as receipt.
    pub async fn close_green_merged_delivery(&self, task_id: &str) -> CassyMergeClose {
        self.close_green_merged_delivery_after_verdict(task_id, None).await
    }

    /// cas-46ea: as above, after `verification_id` approved the merged
    /// delivery. A worker hold no longer stops the close: a hold set while
    /// the verification ran was waiting on this verdict; any other hold is
    /// recorded on the task and reported to the supervisor once.
    pub(crate) async fn close_green_merged_delivery_after_verdict(
        &self,
        task_id: &str,
        verification_id: Option<&str>,
    ) -> CassyMergeClose {
        let Ok(store) = self.open_task_store() else {
            return CassyMergeClose::NotEligible;
        };
        let Ok(task) = store.get(task_id) else {
            return CassyMergeClose::NotEligible;
        };
        if task.status == TaskStatus::Closed {
            return CassyMergeClose::AlreadyClosed;
        }
        let Some(merge_commit) = task.deliverables.green_merge_commit.clone() else {
            return CassyMergeClose::NotEligible;
        };
        if task.deliverables.effective_merge_ci_admission() == cas_types::MergeCiAdmission::Override {
            return CassyMergeClose::NotEligible;
        }
        self.close_merged_delivery(store.as_ref(), task, &merge_commit, verification_id, None).await
    }

    /// The ordinary close of a merged delivery, with `merge_commit` as its
    /// merge evidence and `verification_id` as the verdict that authorizes it.
    async fn close_merged_delivery(
        &self,
        store: &dyn cas_store::TaskStore,
        mut task: Task,
        merge_commit: &str,
        verification_id: Option<&str>,
        release_receipt: Option<&cas_store::QaBatchReceipt>,
    ) -> CassyMergeClose {
        let task_id = task.id.clone();
        let task_id = task_id.as_str();
        let release = match verification_id {
            Some(verification_id) => {
                match self.release_hold_for_verdict(store, &task, merge_commit, verification_id) {
                    Ok((released, release)) => {
                        task = released;
                        Some(release)
                    }
                    Err(error) => return CassyMergeClose::Held(error),
                }
            }
            None => None,
        };
        let reason = task.deliverables.parked_close_reason.clone().unwrap_or_else(|| {
            format!("Merged at {merge_commit}; closed by Cassy after the merge.")
        });
        let request = TaskCloseRequest {
            no_delivery: None,
            stranded_branch_override: None,
            id: task_id.to_string(),
            reason: Some(reason),
            supervisor_override: None,
            search_manifest: None,
            commit_receipt: task.deliverables.factory_branch_anchor.clone().or_else(|| {
                // GH #1641: a PR merge recorded no anchor; close on the resolved delivery.
                let (repo, target) = crate::qa_batch::task_context(&self.cas_root, &task).ok()?;
                crate::qa_batch::resolved_delivery_anchor(&repo, &task, &target)
            }),
        };
        let fixed_release = if crate::qa_batch::release_close::target(&self.cas_root, task_id).is_none() {
            release_receipt.and_then(|receipt| {
                let (repo, _) = crate::qa_batch::task_context(&self.cas_root, &task).ok()?;
                Some(crate::qa_batch::release_close::ReleaseClose::for_receipt(&self.cas_root, &repo, &task, receipt))
            })
        } else { None };
        let close = crate::async_runtime::heap_future(|| self.cas_task_close(Parameters(request)));
        let close = async {
            match fixed_release {
                Some(context) => context.scope(close).await,
                None => close.await,
            }
        };
        let result = match as_cassy_merge_close(close).await {
            Ok(result) => result,
            Err(error) => {
                let text = error.message.to_string();
                return self.held_after_verdict(store, task_id, release, text);
            }
        };
        let text = result
            .content
            .iter()
            .filter_map(|content| match content {
                rmcp::model::ContentBlock::Text(text) => Some(text.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        if text.starts_with(ALREADY_CLOSED_PREFIX) {
            return CassyMergeClose::AlreadyClosed;
        }
        let Ok(closed) = store.get(task_id) else {
            return self.held_after_verdict(store, task_id, release, text);
        };
        if closed.status != TaskStatus::Closed {
            return self.held_after_verdict(store, task_id, release, text);
        }
        let unrecorded = release.as_ref()
            .map(|release| self.record_verdict_release(store, &closed, release))
            .unwrap_or_default();
        let mut notice = if crate::release_reconcile::active() {
            "completion included in release receipt".to_string()
        } else { match super::supervisor_push::queue_cassy_merge_close_notice(
            &self.cas_root,
            &closed,
            merge_commit,
        ) {
            Ok(Some(prompt_id)) => format!("worker notified (prompt {prompt_id})"),
            Ok(None) => "no live assigned worker to notify".to_string(),
            Err(error) => format!("worker notice failed: {error}"),
        } };
        // cas-43d2: the supervisor reads this receipt; a record that failed
        // after the close committed belongs in it, not only in a warn log.
        for failure in unrecorded {
            notice.push_str(&format!("; NOT RECORDED: {failure}"));
        }
        CassyMergeClose::Closed { notice }
    }

    /// Close one receipt-covered delivery, retaining optional review authority.
    /// The receipt binds its anchor to staging on the target, which is the merge
    /// evidence for a delivery merged outside `worktree_merge`. An override merge
    /// stays a manual close, and work that has left its park is not closed.
    async fn close_after_batch_receipt(&self, task_id: &str, receipt: &cas_store::QaBatchReceipt, verification_id: Option<&str>) -> CassyMergeClose {
        let Ok(store) = self.open_task_store() else {
            return CassyMergeClose::NotEligible;
        };
        let Ok(task) = store.get(task_id) else {
            return CassyMergeClose::NotEligible;
        };
        let outcome = if task.deliverables.effective_merge_ci_admission() == cas_types::MergeCiAdmission::Override {
            CassyMergeClose::NotEligible
        } else if task.status == TaskStatus::AwaitingMerge || task.deliverables.green_merge_commit.is_some() {
            let merged = task.deliverables.green_merge_commit.clone().unwrap_or_else(|| receipt.staging_sha.clone());
            self.close_merged_delivery(store.as_ref(), task, &merged, verification_id, Some(receipt)).await
        } else {
            CassyMergeClose::NotEligible
        };
        let CassyMergeClose::Closed { mut notice } = outcome else {
            return outcome;
        };
        // A transactional delivery held at CloseReady completes with this close,
        // as `worktree_merge` completes it when its own close passes.
        if let Ok(Some((_, transaction))) = cas_store::get_latest_worker_delivery(&self.cas_root, task_id)
            && transaction.state == cas_types::WorkerDeliveryState::CloseReady
        {
            let actor = self.get_agent_id().unwrap_or_else(|_| "cassy".into());
            if let Err(error) = cas_store::transition_worker_delivery(
                &self.cas_root,
                &transaction.id,
                &[cas_types::WorkerDeliveryState::CloseReady],
                cas_types::WorkerDeliveryState::Delivered,
                &actor,
                Some(&actor),
                None,
                Some(&receipt.staging_sha),
                None,
            ) {
                notice.push_str(&format!("; NOT RECORDED: delivery completion ({error})"));
            }
        }
        CassyMergeClose::Closed { notice }
    }

    /// Trusted publish/promotion adapters pass the shared immutable inventory.
    /// Each approval-bound member is finalized with one guarded write; a stale
    /// member is held while independent members continue.
    pub(crate) async fn close_release_inventory_outcomes(
        &self, inventory: &crate::qa_batch::ReleaseInventory,
    ) -> std::collections::BTreeMap<String, CassyMergeClose> {
        self.close_release_inventory_with_checkpoint(inventory, &mut |_, _| Ok(())).await
            .unwrap_or_else(|error| inventory.deliveries.iter().map(|d|
                (d.task_id.clone(), CassyMergeClose::Held(error.clone()))).collect())
    }

    /// The durable release controller commits each result before this loop
    /// proceeds. A failed checkpoint stops effects; the guarded close remains
    /// replayable if it committed just before the process died.
    pub(crate) async fn close_release_inventory_with_checkpoint(
        &self,
        inventory: &crate::qa_batch::ReleaseInventory,
        checkpoint: &mut impl FnMut(&str, CassyMergeClose) -> Result<(), String>,
    ) -> Result<std::collections::BTreeMap<String, CassyMergeClose>, String> {
        let repo = self.cas_root.parent().unwrap_or(&self.cas_root);
        crate::qa_batch::release_close::reconcile_members(&self.cas_root, repo, inventory, true, checkpoint)
    }

    /// cas-f497: a recorded release verdict closes the deliveries it owns. A QA
    /// receipt retries ordinary close too: its existing review gates either
    /// finish the delivery or name the remaining verdict. QA never replaces
    /// release review or a dedicated task review. Returns the report for the receipt's response.
    // gate[G-90 close-after-merge integrity]: Release-covered close re-runs ordinary gates (Held / TASK_STORE_UNREADABLE)
    pub(crate) async fn close_release_covered_delivery_outcomes(
        &self, receipt: &cas_store::QaBatchReceipt,
    ) -> std::collections::BTreeMap<String, CassyMergeClose> {
        let recording_verdict = matches!(
            receipt.schema_version,
            cas_store::RELEASE_VERDICT_SCHEMA | cas_store::RELEASE_TAG_VERDICT_SCHEMA
        );
        let mut outcomes = std::collections::BTreeMap::new();
        let Ok(store) = self.open_task_store() else {
            return receipt.task_heads.keys().map(|id| (id.clone(), CassyMergeClose::Held(
                crate::gates::tag("G-90", "TASK_STORE_UNREADABLE: the task store is unreadable; retry task close."),
            ))).collect();
        };
        for task_id in receipt.task_heads.keys() {
            // A close can outlive the batch response's post-commit grace.
            // Persist each result as it happens, including a selector refusal.
            let record = |outcome: &str| {
                if let Err(error) = record_batch_close_outcome(&self.cas_root, store.as_ref(), task_id, &receipt.id, &receipt.recorded_at, outcome) {
                    tracing::warn!(%task_id, %error, "batch close outcome not recorded");
                }
            };
            let mut hold = |reason: &str| {
                let detail = format!(
                    "Receipt {} covers {task_id} at {}. Ordinary finalization is held:\n{reason}\n\n\
                     Supervisor action: resolve the gate above, then retry ordinary close with \
                     task action=close id={task_id} commit_receipt={} reason=\"<gate proof>\". \
                     No worker re-close is required.",
                    receipt.id, receipt.staging_sha, receipt.task_heads[task_id],
                );
                record(&detail);
                outcomes.insert(task_id.clone(), CassyMergeClose::Held(crate::gates::tag("G-90", reason)));
            };
            let task = match store.get(task_id) {
                Ok(task) => task,
                Err(error) => {
                    hold(&error.to_string());
                    continue;
                }
            };
            if task.status == TaskStatus::Closed {
                outcomes.insert(task_id.clone(), CassyMergeClose::AlreadyClosed);
                continue;
            }
            let (repo, _) = match crate::qa_batch::task_context(&self.cas_root, &task) {
                Ok(context) => context,
                Err(error) => {
                    hold(&error);
                    continue;
                }
            };
            let target = crate::qa_batch::release_close::target(&self.cas_root, &task.id)
                .unwrap_or_else(|| receipt.staging_sha.clone());
            if task.status == TaskStatus::Blocked
            {
                hold("RELEASE_MEMBER_HELD: independent task hold remains active");
                continue;
            }
            if receipt.schema_version == cas_store::RELEASE_TAG_VERDICT_SCHEMA {
                let Some(anchor) = receipt.task_heads.get(task_id) else {
                    hold("the release verdict has no delivery anchor for this task");
                    continue;
                };
                if !crate::qa_batch::release_tag_ships_delivery(&self.cas_root, &repo, &task, anchor, &receipt.staging_sha) {
                    hold("the release tag no longer contains this delivery");
                    continue;
                }
            }
            match super::super::block_hold::read(store.as_ref(), &task.id) {
                Ok(Some(_)) => { hold("RELEASE_MEMBER_HELD: independent task hold remains active"); continue; }
                Err(error) => { hold(&format!("RELEASE_HOLD_UNREADABLE: {error}")); continue; }
                Ok(None) => {}
            }
            let own_review = match release_receipt_close_admission(&self.cas_root, &task, &repo) {
                Ok(own_review) => own_review,
                Err(reason) => {
                    hold(&reason);
                    continue;
                }
            };
            // cas-bc15: after request_changes the retired anchor is the delivery.
            let anchor = crate::qa_batch::resolved_delivery_anchor(&repo, &task, &target).unwrap_or_default();
            let verdict = match crate::qa_batch::satisfying_release_verdict(&self.cas_root, &task, &repo, &target, &anchor) {
                Ok(Some(verdict)) => Some(verdict),
                Ok(None) if recording_verdict => {
                    hold("this verdict does not cover the delivery's current anchor; review it again");
                    continue;
                }
                Ok(None) => None,
                Err(error) => {
                    hold(&error);
                    continue;
                }
            };
            let outcome = if let Some(verdict) = verdict.as_ref().filter(|_| own_review.is_none()) {
                self.close_after_batch_receipt(task_id, verdict, Some(&verdict.id)).await
            } else if task.status == TaskStatus::AwaitingMerge
                && task.deliverables.effective_merge_ci_admission() != cas_types::MergeCiAdmission::Override
            {
                // QA attests the walk, never the review. Ordinary close may
                // finish a dedicated review or report the missing release verdict.
                match crate::qa_batch::satisfying_receipt(&self.cas_root, &task, &repo, &target, &anchor)
                    .map(|qa| qa.or(verdict)) {
                    Ok(Some(qa)) => self.close_after_batch_receipt(task_id, &qa, None).await,
                    Ok(None) => CassyMergeClose::Held("Batch QA receipt no longer covers the current delivery anchor; record current QA evidence before close.".into()),
                    Err(error) => CassyMergeClose::Held(error),
                }
            } else {
                CassyMergeClose::NotEligible
            };
            match outcome {
                CassyMergeClose::Closed { notice } => {
                    record(&format!("closed; {notice}"));
                    outcomes.insert(task_id.clone(), CassyMergeClose::Closed { notice });
                }
                CassyMergeClose::AlreadyClosed => {
                    outcomes.insert(task_id.clone(), CassyMergeClose::AlreadyClosed);
                }
                CassyMergeClose::Held(text) => hold(&text),
                CassyMergeClose::NotEligible if task.deliverables.factory_branch_anchor.is_none() => hold(&crate::gates::tag("G-89", format!(
                    "this receipt covers its merged delivery, but request_changes moved the task out of its park; close it with task close commit_receipt={}",
                    receipt.staging_sha
                ))),
                CassyMergeClose::NotEligible => {
                    hold(&crate::gates::tag("G-89", "not parked, or merged under a CI override; it needs its own close"))
                }
            }
        }
        if let Err(error) = queue_batch_close_holds(&self.cas_root, receipt, &outcomes) {
            for outcome in outcomes.values_mut() {
                if let CassyMergeClose::Held(reason) = outcome {
                    reason.push_str(&format!("; supervisor notice not queued: {error}"));
                }
            }
        }
        outcomes
    }

    pub(crate) async fn close_release_covered_deliveries(&self, receipt: &cas_store::QaBatchReceipt) -> String {
        let outcomes = self.close_release_covered_delivery_outcomes(receipt).await;
        let (mut closed, mut already, mut held) = (Vec::new(), Vec::new(), Vec::new());
        for (id, outcome) in &outcomes {
            match outcome {
                CassyMergeClose::Closed { .. } => closed.push(id.as_str()),
                CassyMergeClose::AlreadyClosed => already.push(id.as_str()),
                CassyMergeClose::Held(reason) => {
                    let summary = if let Some((gate, warning)) = reason.rsplit_once("; supervisor notice not queued:") {
                        format!("{}; supervisor notice not queued:{warning}", summarize_gate(gate))
                    } else { summarize_gate(reason) };
                    held.push(format!("- {id}: {summary}"));
                },
                CassyMergeClose::NotEligible => {},
            }
        }
        let mut report = String::new();
        if !closed.is_empty() {
            report.push_str(&format!("\nClosed {}: {}.", closed.len(), closed.join(", ")));
        }
        if !already.is_empty() {
            report.push_str(&format!("\nAlready closed: {}.", already.join(", ")));
        }
        if !held.is_empty() {
            report.push_str(&format!("\nStill held ({}):\n{}", held.len(), held.join("\n")));
        }
        report
    }

    /// Return a Blocked merged delivery to AwaitingMerge for its verdict
    /// close. Nothing is recorded yet: the caller writes the authority note
    /// after the close commits, or restores the hold when the close is held.
    fn release_hold_for_verdict(
        &self,
        store: &dyn cas_store::TaskStore,
        task: &Task,
        merge_commit: &str,
        verification_id: &str,
    ) -> Result<(Task, VerdictRelease), String> {
        let hold = super::super::block_hold::read(store, &task.id).unwrap_or(None);
        let dispatch_requested = cas_store::get_latest_verification_dispatch(&self.cas_root, &task.id)
            .ok()
            .flatten()
            .map(|dispatch| dispatch.requested_at);
        let foreign_hold = hold.as_ref().filter(|hold| {
            dispatch_requested.is_none_or(|requested| hold.when < requested)
        });
        let stamp = chrono::Utc::now().format("%Y-%m-%d %H:%M");
        let mut note = format!(
            "[{stamp}] Cassy close authority: merge {merge_commit} + verdict {verification_id}."
        );
        if let Some(hold) = foreign_hold {
            note.push_str(&format!(
                " Closed over a worker hold set by {} at {}: {}",
                hold.who,
                hold.when.format("%Y-%m-%d %H:%M"),
                hold.reason
            ));
        }
        let release = VerdictRelease {
            note,
            foreign_hold: foreign_hold.map(|hold| hold.reason.clone()),
            was_blocked: task.status == TaskStatus::Blocked,
            resumed_status: TaskStatus::AwaitingMerge,
            hold: hold
                .as_ref()
                .and_then(|hold| serde_json::to_value(hold).ok()),
        };
        if release.was_blocked {
            let mut parked = task.clone();
            parked.status = TaskStatus::AwaitingMerge;
            parked.updated_at = chrono::Utc::now();
            store
                .update_if_current(&parked, task)
                .map_err(|error| format!("the blocked delivery could not be released for close ({error}); retry task close."))?;
        }
        if release.hold.is_some() {
            store
                .patch_execution_state(&task.id, &serde_json::json!({"blocked_hold": null}))
                .map_err(|error| format!("the worker hold could not be cleared ({error}); retry task close."))?;
        }
        let released = store.get(&task.id).map_err(|error| error.to_string())?;
        Ok((released, release))
    }

    /// cas-e9d6: the authority note is written only once the close has
    /// committed, and a foreign hold is reported only then. Returns what
    /// could not be recorded, for the supervisor-visible receipt.
    fn record_verdict_release(
        &self,
        store: &dyn cas_store::TaskStore,
        closed: &Task,
        release: &VerdictRelease,
    ) -> Vec<String> {
        let task_id = closed.id.as_str();
        let mut unrecorded = Vec::new();
        if let Err(error) = store.append_trusted_note(task_id, &release.note) {
            tracing::warn!(%task_id, %error, "close authority note not recorded");
            unrecorded.push(format!("the close-authority note ({error})"));
        }
        if let Some(reason) = release.foreign_hold.as_deref()
            && let Err(error) = super::supervisor_push::queue_cassy_close_over_hold_receipt(
                &self.cas_root,
                closed,
                reason,
            )
        {
            tracing::warn!(%task_id, %error, "close-over-hold receipt not queued");
            unrecorded.push(format!("the close-over-hold receipt ({error})"));
        }
        unrecorded
    }

    /// cas-e9d6: a held verdict close puts back the worker hold it lifted.
    /// cas-43d2: what it could not put back is part of the held result.
    fn held_after_verdict(
        &self,
        store: &dyn cas_store::TaskStore,
        task_id: &str,
        release: Option<VerdictRelease>,
        text: String,
    ) -> CassyMergeClose {
        let Some(release) = release else {
            return CassyMergeClose::Held(text);
        };
        let mut unrestored = Vec::new();
        // A source gate may already have returned this delivery to the
        // worker. Never restore the old verdict hold over that fresh cycle.
        let current = match store.get(task_id) {
            Ok(current) if current.status != release.resumed_status => {
                return CassyMergeClose::Held(text);
            }
            Ok(current) => Some(current),
            Err(error) => {
                tracing::warn!(%task_id, %error, "held verdict close could not read the task to restore it");
                if release.was_blocked {
                    unrestored.push(format!("Blocked status ({error})"));
                }
                if release.hold.is_some() {
                    unrestored.push(format!("the worker hold ({error})"));
                }
                None
            }
        };
        if let Some(current) = current {
            if release.was_blocked {
                let mut blocked = current.clone();
                blocked.status = TaskStatus::Blocked;
                blocked.updated_at = chrono::Utc::now();
                if let Err(error) = store.update_if_current(&blocked, &current) {
                    tracing::warn!(%task_id, %error, "held verdict close could not restore Blocked");
                    unrestored.push(format!("Blocked status ({error})"));
                }
            }
            if let Some(hold) = release.hold
                && let Err(error) = store.patch_execution_state(task_id, &serde_json::json!({"blocked_hold": hold}))
            {
                tracing::warn!(%task_id, %error, "held verdict close could not restore the worker hold");
                unrestored.push(format!("the worker hold ({error})"));
            }
        }
        if unrestored.is_empty() {
            return CassyMergeClose::Held(text);
        }
        CassyMergeClose::Held(format!(
            "{text}\n\nCassy lifted these for the verdict close and could not put them back: {}. Restore them before the worker resumes.",
            unrestored.join("; ")
        ))
    }

    /// cas-46ea: a rejected verdict on a merged delivery returns the task to
    /// its worker with the findings, exactly as `request_changes` would.
    pub(crate) fn return_rejected_merged_delivery(
        &self,
        task_id: &str,
        verification: &Verification,
    ) -> String {
        let mut findings = verification.summary.trim().to_string();
        for issue in verification.issues.iter().filter(|issue| issue.is_blocking()) {
            findings.push_str(&format!("; {}: {}", issue.location(), issue.problem.trim()));
        }
        let findings: String = findings.chars().take(900).collect();
        let reason = format!(
            "Verifier rejected the merged delivery ({}): {findings}",
            verification.id
        );
        let actor = self.get_agent_id().unwrap_or_else(|_| "cassy".to_string());
        let (_, brief) = match super::super::repeat_review::repair_parked(&self.cas_root, task_id, &actor, &reason) {
            Ok(returned) => returned,
            Err(error) => return format!("\nCassy could not return task {task_id} to its worker: {error}"),
        };
        let _ = crate::store::publish_direct_task_write(&self.cas_root, task_id);
        let notice = self
            .open_task_store()
            .ok()
            .and_then(|store| store.get(task_id).ok())
            .map(|task| {
                super::supervisor_push::queue_rejected_merge_reopen_notice(
                    &self.cas_root,
                    &task,
                    &verification.id,
                    &brief,
                )
            });
        let notice = match notice {
            Some(Ok(Some(prompt_id))) => format!("worker notified (prompt {prompt_id})"),
            Some(Ok(None)) => "no live assigned worker to notify".to_string(),
            Some(Err(error)) => format!("worker notice failed: {error}"),
            None => "worker notice skipped: task unreadable".to_string(),
        };
        format!("\nCassy returned task {task_id} to its worker with the findings; {notice}.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(repo: &std::path::Path, args: &[&str]) -> String {
        let output = crate::bounded_process::Command::new("git")
            .args(args)
            .current_dir(repo)
            .env("GIT_AUTHOR_NAME", "CAS Test")
            .env("GIT_AUTHOR_EMAIL", "cas@example.test")
            .env("GIT_COMMITTER_NAME", "CAS Test")
            .env("GIT_COMMITTER_EMAIL", "cas@example.test")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    #[test]
    fn batch_hold_note_is_bounded_and_not_a_bundle_citation_cas_dd05() {
        // Condensed cas-6faf refusal and command hint with a fixture artifact root.
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let store = crate::store::open_task_store(&root).unwrap();
        store.add(&Task::new("cas-note".into(), "outcome note".into())).unwrap();
        let hold = "PARK REFUSED: more than one close gate failed.\n\nTASK CLOSE REJECTED: cas-6faf is user-facing and its QA evidence bundle is not cited. Next: produce the bundle, then `task action=notes id=cas-6faf notes=\"qa-bundle: /proof/cas-6faf/qa/bundle.json\"`.";
        for outcome in [hold.to_string(), "Unreadable qa-bundle: /suggested/bundle.json".into(), format!("{hold}{}", " long detail".repeat(100))] {
            let note = record_batch_close_outcome(&root, store.as_ref(), "cas-note", "qab-fixture", "2026-11-09T03:00:00Z", &outcome).unwrap();
            assert_eq!(crate::qa_evidence::cited_bundle_path(&note), None, "{note}");
            assert_eq!(note.lines().count(), 1);
            assert!(note.chars().count() <= 800, "outcome note is too long");
        }
    }

    #[test]
    fn batch_outcome_keeps_a_complete_remedy_pointer_cas_d4310() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let store = crate::store::open_task_store(&root).unwrap();
        store.add(&Task::new("cas-dd05".into(), "scoped proof hold".into())).unwrap();
        let command = "SCOPED_PROOF_BASE=eee347de689bf0b842a14b8146d42118e1d455fd scripts/run-scoped-tests.sh --proof";
        let outcome = format!("scoped proof receipt has base None; must be proven against SCOPED_PROOF_BASE=eee347de689bf0b842a14b8146d42118e1d455fd. Re-run the delivered tip in a detached supervisor checkout with: {command}");
        record_batch_close_outcome(&root, store.as_ref(), "cas-dd05", "qab-remedy", "2026-11-09T03:00:00Z", &outcome).unwrap();
        let note = store.get("cas-dd05").unwrap().notes;
        let path = note.split_once("Details: ").expect("the bounded note must point to its complete remedy")
            .1.split_once(" (SHA-256 ").unwrap().0;
        let detail = std::fs::read_to_string(path).unwrap();
        assert_eq!(detail, outcome);
        assert!(detail.contains(command));
        assert_eq!(note.lines().count(), 1);
        assert!(note.chars().count() <= 800, "{note}");
    }

    #[test]
    fn automatic_post_merge_recovery_keeps_delivery_and_notifies_supervisor_once_cas_5bbe() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        env.set("CAS_FACTORY_SESSION", "recovery-session");
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), &["init", "-q", "-b", "main"]);
        git(repo.path(), &["commit", "-q", "--allow-empty", "-m", "delivery"]);
        let head = git(repo.path(), &["rev-parse", "HEAD"]);
        let root = crate::store::init_cas_dir(repo.path()).unwrap();
        let agents = crate::store::open_agent_store(&root).unwrap();
        for (id, name, role) in [("sup-id", "supervisor", cas_types::AgentRole::Supervisor),
            ("worker-id", "worker", cas_types::AgentRole::Worker)] {
            let mut agent = cas_types::Agent::new_with_role(id.into(), name.into(), role);
            agent.factory_session = Some("recovery-session".into());
            agents.register(&agent).unwrap();
        }
        let mut task = Task::new("cas-recovery".into(), "parked delivery".into());
        task.status = TaskStatus::AwaitingMerge;
        task.assignee = Some("worker".into());
        task.deliverables.factory_branch_anchor = Some(head.clone());
        task.deliverables.green_merge_commit = Some(head);
        task.deliverables.parked_branch = Some("factory/worker".into());
        let tasks = crate::store::open_task_store(&root).unwrap();
        tasks.add(&task).unwrap();
        let core = CasCore::with_daemon(root.clone(), None, None);
        core.set_agent_id_for_testing("sup-id".into());
        for _ in 0..2 {
            core.return_merged_delivery_for_source_fix(&task, repo.path(), "main", "upkeep refusal");
        }
        let after = tasks.get(&task.id).unwrap();
        assert_eq!(after.status, TaskStatus::AwaitingMerge);
        assert_eq!(serde_json::to_value(&after.deliverables).unwrap(), serde_json::to_value(&task.deliverables).unwrap());
        let rows = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(50).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].target, "supervisor");
        assert_eq!(rows[0].factory_session.as_deref(), Some("recovery-session"));
    }

    /// cas-e9d6: agents share one Git identity, so a tip someone else pushed
    /// to the worker's origin branch is told apart by the worker's own local
    /// branch, which never received it.
    #[test]
    fn a_tip_pushed_by_someone_else_is_not_the_workers_delivery_cas_e9d6() {
        let origin = tempfile::tempdir().unwrap();
        git(origin.path(), &["init", "-q", "--bare"]);
        let repo = tempfile::tempdir().unwrap();
        let repo = repo.path();
        git(repo, &["init", "-q", "-b", "main"]);
        git(repo, &["commit", "-q", "--allow-empty", "-m", "seed"]);
        git(repo, &["remote", "add", "origin", origin.path().to_str().unwrap()]);
        git(repo, &["checkout", "-q", "-b", "factory/w"]);
        git(repo, &["commit", "-q", "--allow-empty", "-m", "worker delivery"]);
        git(repo, &["push", "-q", "origin", "factory/w"]);
        let mut task = Task::new("cas-e9d6".into(), "lane".into());
        task.assignee = Some("w".into());
        let worker_tip = git(repo, &["rev-parse", "HEAD"]);
        assert_eq!(pushed_delivery_tip(repo, &task, "factory/w", &worker_tip), Ok(()));

        let other = tempfile::tempdir().unwrap();
        git(other.path(), &["clone", "-q", "-b", "factory/w", origin.path().to_str().unwrap(), "."]);
        git(other.path(), &["commit", "-q", "--allow-empty", "-m", "supervisor fixup"]);
        git(other.path(), &["push", "-q", "origin", "factory/w"]);
        let foreign_tip = git(other.path(), &["rev-parse", "HEAD"]);
        git(repo, &["fetch", "-q", "origin"]);
        let refused = pushed_delivery_tip(repo, &task, "factory/w", &foreign_tip).unwrap_err();
        assert!(refused.contains("not on w's local factory/w"), "{refused}");
    }

    /// cas-43d2: what the one-hop verdict close could not restore or record
    /// reaches the supervisor-visible result, not only a warn log.
    #[test]
    fn unrestored_and_unrecorded_close_state_reaches_the_result_cas_43d2() {
        let cas = tempfile::tempdir().unwrap();
        let core = CasCore::with_daemon(cas.path().join(".cas"), None, None);
        let mut task = Task::new("cas-43d2".into(), "held verdict close".into());
        task.status = TaskStatus::AwaitingMerge;
        let store = crate::store::mock::MockTaskStore::with_tasks(vec![task.clone()]);
        let release = || VerdictRelease {
            note: "Cassy close authority".into(), foreign_hold: None, was_blocked: true,
            resumed_status: TaskStatus::AwaitingMerge, hold: None,
        };
        store.inject_error(cas_store::StoreError::Other("disk full".into()));
        let held = core.held_after_verdict(&store, &task.id, Some(release()), "gate text".into());
        let CassyMergeClose::Held(text) = held else { panic!("a held close stays held") };
        assert!(text.contains("could not put them back: Blocked status") && text.contains("disk full"), "{text}");
        // The mock store, like a failing one, cannot append a trusted note.
        let unrecorded = core.record_verdict_release(&store, &task, &release());
        assert!(unrecorded.iter().any(|failure| failure.contains("close-authority note")), "{unrecorded:?}");
    }
}

/// The delivery wake's reconciler: the factory supervisor's own `CasCore`.
impl crate::factory_delivery_wake::DeliveryReconciler for crate::CasCore {
    fn park_observed_delivery(
        &self,
        writer: &dyn cas_store::TaskStore,
        task: &cas_types::Task,
        landed: &str,
        branch: &str,
        tip: &str,
    ) -> Result<(), String> {
        crate::CasCore::park_observed_delivery(self, writer, task, landed, branch, tip)
    }

    fn close_contained(
        &self,
        task_id: &str,
        landed: &str,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = crate::factory_delivery_wake::CloseObservation> + Send + '_>,
    > {
        let (task_id, landed) = (task_id.to_owned(), landed.to_owned());
        Box::pin(async move {
            let outcome = super::close_ops::as_contained_reconcile_close(self.close_after_published_merge(
                &task_id,
                &landed,
                cas_types::MergeCiAdmission::Advisory,
                None,
            ))
            .await;
            crate::factory_delivery_wake::CloseObservation {
                followup: outcome.followup(&task_id),
                held_gate: match outcome {
                    CassyMergeClose::Held(gate) => Some(gate),
                    _ => None,
                },
            }
        })
    }

    fn follow_parked_push(
        &self,
        supervisor: &dyn crate::factory_delivery_wake::DeliveryReconciler,
        writer: &dyn cas_store::TaskStore,
        task: &cas_types::Task,
        project: &std::path::Path,
        target: &str,
        branch: &str,
        tip: &str,
    ) -> bool {
        // The application's `DeliveryWakeHooks::reconciler` builds every reconciler as a `CasCore`.
        let Some(supervisor) = supervisor.as_any().downcast_ref::<crate::CasCore>() else {
            return false;
        };
        crate::CasCore::follow_parked_push(self, supervisor, writer, task, project, target, branch, tip)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
