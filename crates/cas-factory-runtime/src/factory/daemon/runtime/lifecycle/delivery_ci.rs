use crate::factory::daemon::mcp_hooks::mcp;
use crate::factory_ci_retry::{FailureRelay, failure_relay};
use super::super::{ci_watch, delivery};
use super::{
    WorkerAttentionRelayOutcome, delivery_relay_factory_session,
    enqueue_worker_attention_relay_detail_with_key, record_operator_page,
};

/// A parked delivery whose PR was ejected must wake the supervisor *and* put
/// a durable instruction in the delivering worker's inbox. The occurrence is
/// a failed merge-group run ID when available, so a requeue naturally arms a
/// new episode while repeated polls/restarts stay idempotent.
///
/// cas-e369: an empty `worker` is a supervisor-owned epic PR, which has no
/// worker inbox row. cas-fd0a: `failing_job` names the failed job and step;
/// nothing is re-enqueued automatically. cas-25ce: `exit` decides whether
/// this failed run may spend the task's one repair cycle.
#[allow(clippy::too_many_arguments)]
pub(in super::super) fn enqueue_merge_queue_ejection_relay(
    cas_dir: &std::path::Path,
    task_id: &str,
    worker: &str,
    pr_number: u64,
    failed_run_id: Option<u64>,
    occurrence: &str,
    failing_job: Option<&str>,
    exit: MergeQueueExit<'_>,
) -> WorkerAttentionRelayOutcome {
    use cas_store::{NotificationPriority, NotifyIdempotentResult};

    let Ok(agent_store) = crate::store::open_agent_store(cas_dir) else {
        return WorkerAttentionRelayOutcome::Pending;
    };
    let factory_session = match delivery_relay_factory_session(agent_store.as_ref(), worker) {
        Ok(session) => session,
        Err(outcome) => return outcome,
    };
    crate::quality_ledger::queue_ejected(cas_dir, &crate::quality_ledger::QueueEjection {
        task_id: task_id.into(), pr_number, failed_run_id,
        occurrence: occurrence.into(), failing_job: failing_job.map(str::to_string),
    }, chrono::Utc::now());

    let supervisor = cas_notices::supervisors::resolve_notice_recipient(agent_store.as_ref(), factory_session.as_deref());
    let kind = if worker.is_empty() {
        "Epic PR"
    } else {
        "Delivery PR"
    };
    let mut detail = match failed_run_id {
        Some(run_id) => format!(
            "{kind} #{pr_number} for {task_id} left the merge queue after failed merge_group run {run_id}."
        ),
        None => format!(
            "{kind} #{pr_number} for {task_id} left the merge queue without merging (dequeued or auto-merge disarmed)."
        ),
    };
    if let Some(job) = failing_job {
        detail.push_str(&format!("\nFailing job: {job}."));
    }
    let Ok(task_store) = crate::store::open_task_store_cached(cas_dir) else {
        return WorkerAttentionRelayOutcome::Pending;
    };
    let repair = MergeQueueRepair::decide(
        task_store.get(task_id).ok().as_ref(),
        worker,
        failed_run_id,
        occurrence,
        exit,
    );
    let mut key = format!(
        "merge-queue-ejection:{}:{task_id}:{pr_number}:{occurrence}",
        factory_session.as_deref().unwrap_or("")
    );
    let Ok(supervisor_queue) = crate::store::open_supervisor_queue_store(cas_dir) else {
        return WorkerAttentionRelayOutcome::Pending;
    };
    let mut notice_occurrence = occurrence.to_owned();
    if let Some(run_id) = failed_run_id {
        match supervisor_queue.get_by_transition_key(&key) {
            Ok(Some(previous)) => {
                let Ok(payload) = serde_json::from_str::<serde_json::Value>(&previous.payload) else {
                    return WorkerAttentionRelayOutcome::Pending;
                };
                if payload["failed_run_id"].is_null() {
                    let suffix = format!(":run:{run_id}");
                    notice_occurrence.push_str(&suffix);
                    key.push_str(&suffix);
                }
            }
            Ok(None) => {}
            Err(_) => return WorkerAttentionRelayOutcome::Pending,
        }
    }
    let payload = serde_json::json!({
        "kind": "merge_queue_ejected",
        "worker": worker,
        "task_id": task_id,
        "pr_number": pr_number,
        "failed_run_id": failed_run_id,
        "detail": detail,
        "occurrence": notice_occurrence,
        "supervisor_owned": worker.is_empty(),
        "failing_job": failing_job,
    })
    .to_string();
    let notification_id = match supervisor_queue.notify_idempotent(
        &supervisor.id,
        "merge_queue_ejected",
        &payload,
        NotificationPriority::High,
        &key,
    ) {
        Ok(NotifyIdempotentResult::Created(id)) => id,
        Ok(NotifyIdempotentResult::AlreadyExists {
            id,
            prompt_delivered: true,
        }) if supervisor.id != "operator" => return WorkerAttentionRelayOutcome::Persisted {
            notification_id: id,
        },
        Ok(NotifyIdempotentResult::AlreadyExists {
            id,
            ..
        }) => id,
        Err(error) => {
            tracing::error!(task_id, pr_number, %error, "merge-queue ejection durable enqueue failed");
            return WorkerAttentionRelayOutcome::Pending;
        }
    };
    let Ok(prompt_queue) = crate::store::open_prompt_queue_store(cas_dir) else {
        return WorkerAttentionRelayOutcome::Pending;
    };
    let Ok(mut task) = task_store.get(task_id) else {
        return WorkerAttentionRelayOutcome::Pending;
    };
    let marker = format!("merge-queue-ejection occurrence={occurrence}");
    if !task.notes.contains(&marker) {
        let timestamp = chrono::Utc::now().format("%Y-%m-%d %H:%M");
        let note = format!("[{timestamp}] 🚫 BLOCKER {detail} ({marker}).");
        task.notes = if task.notes.is_empty() {
            note
        } else {
            format!("{}\n\n{note}", task.notes)
        };
        task.updated_at = chrono::Utc::now();
        if let Err(error) = task_store.update(&task) {
            tracing::warn!(task_id, pr_number, %error, "merge-queue ejection task note write failed");
            return WorkerAttentionRelayOutcome::Pending;
        }
    }
    let Some(repair_outcome) = repair.apply(cas_dir, &task, &supervisor.id, &detail) else {
        return WorkerAttentionRelayOutcome::Pending;
    };
    let repair_outcome = match repair_outcome {
        MergeQueueRepairOutcome::Unchanged => MergeQueueRepair::recorded_outcome(&task, worker, failed_run_id, exit.head_sha),
        outcome => outcome,
    };
    let next_step = match &repair_outcome {
        MergeQueueRepairOutcome::Returned(_) => "\nCassy returned the task Open to its worker for its one repair cycle (rule-176(5)); no request_changes is needed.",
        MergeQueueRepairOutcome::Held(reason) => reason,
        MergeQueueRepairOutcome::OperatorPaged => "\nThis is the task's second failed ejection; rule-176(5) allows one repair cycle, so the task stays parked and the operator was paged (P0). Decide the next step with the operator.",
        MergeQueueRepairOutcome::Unchanged => "\nInspect the failed run and requeue or request changes.",
    };
    let supervisor_body = format!(
        "<worker-attention kind=\"merge_queue_ejected\" worker=\"{worker}\" task_id=\"{task_id}\" notification_id=\"{notification_id}\">\n{detail}{next_step}\n</worker-attention>"
    );
    if supervisor.id == "operator" {
        // A departed factory's direct prompt cannot reach a Commander on
        // another daemon. Reuse the project operator outbox and its existing
        // adoption tick, including when a prior live-owner relay was stamped.
        if let Err(error) = crate::supervisor_notices::enqueue(
            cas_dir,
            &supervisor,
            "merge_queue_ejected",
            &format!("{detail}\nNo live supervisor is available.{next_step}"),
            &format!("{task_id}:{pr_number}:{notice_occurrence}"),
        ) {
            tracing::warn!(task_id, pr_number, %error, "merge-queue operator escalation remains pending");
            return WorkerAttentionRelayOutcome::Pending;
        }
    } else {
        let source = format!("{}worker-attention:{notification_id}", cas_observe::orphan_recovery::LIFECYCLE_WAKE_SOURCE_PREFIX);
        if prompt_queue.enqueue_idempotent(
            &source,
            &supervisor.name,
            &supervisor_body,
            supervisor.session.as_deref(),
            Some(&format!("merge queue ejected: {task_id} PR #{pr_number}")),
            Some(NotificationPriority::High),
            &format!("merge-queue-ejection-outbox:{notification_id}"),
            Some(&cas_store::QueueOrigin::Daemon),
        ).is_err() {
            return WorkerAttentionRelayOutcome::Pending;
        }
    }
    // cas-d511: a worker that can only wait for the supervisor gets its copy
    // on the next turn. cas-25ce: a returned task is the worker's to start.
    let worker_body = match repair_outcome {
        MergeQueueRepairOutcome::Returned(brief) => {
            relaunch_returned_task_owner(cas_dir, &task);
            Some(format!("{brief}\nCassy returned {task_id} to you. Start it now."))
        }
        MergeQueueRepairOutcome::Held(_) => None,
        _ => Some(format!("{}\n{detail}\nWait for the supervisor's merge recovery instructions before starting other work.",
            cas_store::QUIET_MESSAGE_MARKER)),
    };
    if !worker.is_empty() && let Some(worker_body) = worker_body && prompt_queue.enqueue_idempotent(
        "merge-queue-ejection",
        worker,
        &worker_body,
        factory_session.as_deref(),
        Some(&format!("merge queue ejected: {task_id}")),
        Some(NotificationPriority::High),
        &format!("merge-queue-ejection-worker:{key}"),
        Some(&cas_store::QueueOrigin::Daemon),
    ).is_err() {
        return WorkerAttentionRelayOutcome::Pending;
    }
    if supervisor_queue
        .mark_prompt_delivered(notification_id)
        .is_err()
    {
        return WorkerAttentionRelayOutcome::Pending;
    }
    delivery::wake_daemon_after_enqueue(cas_dir);
    WorkerAttentionRelayOutcome::Persisted { notification_id }
}

/// cas-1909: a returned task's prompt reaches only a live owner. A dead or
/// retired one is relaunched under its own name, so the finding starts work
/// without the supervisor.
fn relaunch_returned_task_owner(cas_dir: &std::path::Path, task: &cas_types::Task) {
    match mcp().relaunch_dead_task_owner(cas_dir, task) {
        Ok(true) => tracing::warn!(task_id = %task.id, "queued relaunch of the dead owner of a returned task"),
        Ok(false) => {}
        Err(error) => tracing::warn!(task_id = %task.id, %error, "owner relaunch for a returned task failed"),
    }
}

/// cas-25ce: what the CI watcher knows about one queue exit beyond the run.
#[derive(Debug, Clone, Copy, Default)]
pub(in super::super) struct MergeQueueExit<'a> {
    /// The PR head at the exit.
    pub head_sha: &'a str,
    /// The group entry this run was built on failed the same job.
    pub group_mate_failed: bool,
}

/// cas-25ce: rule-176(5) gives a queue-ejected delivery one repair cycle.
/// A cycle is one failed merge_group run of the task's current delivery tip,
/// recorded on the task as `merge-queue-repair run=<id> head=<sha>`. The first
/// returns the parked task Open to its own worker through request_changes,
/// with the failing job and tests as the change request; a second pages the
/// operator and leaves the task parked. A run already recorded or older than
/// the last recorded one, a run of an older head, a failure a group-mate
/// ahead also had, a dequeue without a failed run and a task no longer parked
/// with this worker change nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
enum MergeQueueRepair {
    None,
    Return { run: u64, head: String },
    PageOperator { run: u64, head: String },
}

enum MergeQueueRepairOutcome {
    Unchanged,
    Returned(String),
    Held(String),
    OperatorPaged,
}

impl MergeQueueRepair {
    const MARKER: &'static str = "merge-queue-repair run=";

    fn marker(run: u64, head: &str) -> String {
        format!("({}{run} head={head})", Self::MARKER)
    }

    fn recorded_outcome(task: &cas_types::Task, worker: &str, run: Option<u64>, head: &str) -> MergeQueueRepairOutcome {
        use cas_types::TaskStatus;
        let Some(run) = run else { return MergeQueueRepairOutcome::Unchanged };
        let marker = Self::marker(run, head);
        for note in task.notes.rsplit("\n\n").filter(|note| note.contains(&marker)) {
            if task.status == TaskStatus::Open && cas_types::task_assignee_matches(task.assignee.as_deref(), "", worker)
                && let Some((_, brief)) = note.split_once(cas_store::REQUEST_CHANGES_AUDIT_PREFIX)
                && brief.starts_with("merge_queue_ejected: ")
            {
                return MergeQueueRepairOutcome::Returned(brief.to_string());
            }
            if task.status == TaskStatus::AwaitingMerge && note.contains("Merge-queue repair cycle 2: operator paged") {
                return MergeQueueRepairOutcome::OperatorPaged;
            }
        }
        MergeQueueRepairOutcome::Unchanged
    }

    /// Recorded repair-cycle runs, from this task's notes.
    fn recorded_runs(notes: &str) -> Vec<u64> {
        notes
            .split(Self::MARKER)
            .skip(1)
            .filter_map(|rest| rest.split(' ').next()?.parse().ok())
            .collect()
    }

    /// cas-f2ea: runs named by earlier ejection notes (another occurrence),
    /// including ones repaired by hand before any repair marker existed.
    fn noted_runs(notes: &str, occurrence: &str) -> Vec<u64> {
        const RUN: &str = "after failed merge_group run ";
        let this = format!("(merge-queue-ejection occurrence={occurrence})");
        notes
            .split("\n\n")
            .filter(|note| note.contains("(merge-queue-ejection occurrence=") && !note.contains(&this))
            .filter_map(|note| note.split(RUN).nth(1)?.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok())
            .collect()
    }

    fn decide(
        task: Option<&cas_types::Task>,
        worker: &str,
        failed_run_id: Option<u64>,
        occurrence: &str,
        exit: MergeQueueExit<'_>,
    ) -> Self {
        let (Some(task), Some(run)) = (task, failed_run_id) else {
            return Self::None;
        };
        let parked = !worker.is_empty()
            && task.status == cas_types::TaskStatus::AwaitingMerge
            && cas_types::task_assignee_matches(task.assignee.as_deref(), "", worker);
        let current_tip = !exit.head_sha.is_empty()
            && task.deliverables.factory_branch_anchor.as_deref().is_none_or(|anchor| {
                anchor.starts_with(exit.head_sha) || exit.head_sha.starts_with(anchor)
            });
        let recorded = Self::recorded_runs(&task.notes);
        if !parked
            || !current_tip
            || exit.group_mate_failed
            || recorded.iter().chain(&Self::noted_runs(&task.notes, occurrence)).any(|seen| *seen >= run)
        {
            return Self::None;
        }
        let head = exit.head_sha.to_string();
        if recorded.is_empty() {
            Self::Return { run, head }
        } else {
            Self::PageOperator { run, head }
        }
    }

    fn apply(
        &self,
        cas_dir: &std::path::Path,
        task: &cas_types::Task,
        actor: &str,
        detail: &str,
    ) -> Option<MergeQueueRepairOutcome> {
        match self {
            Self::None => Some(MergeQueueRepairOutcome::Unchanged),
            Self::Return { run, head } => {
                let reason = format!(
                    "merge_queue_ejected: {detail}\nMerge-queue repair cycle 1 of 1 (rule-176(5)) {}: run every remaining queue check locally in the runner's environment and in parallel, fix all failures in one batch, then re-deliver. A second ejection pages the operator.",
                    Self::marker(*run, head),
                );
                match mcp().repair_parked_delivery(cas_dir, &task.id, actor, &reason) {
                    Ok((_, brief)) => {
                        let _ = crate::store::publish_direct_task_write(cas_dir, &task.id);
                        Some(MergeQueueRepairOutcome::Returned(brief))
                    }
                    Err(error) if cas_landing::repair_hold::is_repair_hold(&error) => Some(MergeQueueRepairOutcome::Held(format!("\n{}", error.message))),
                    Err(error) => {
                        tracing::warn!(task_id = %task.id, %error, "cas-25ce: ejected delivery not returned");
                        None
                    }
                }
            }
            // gate[N-28 notice]: Second merge-queue ejection operator page
            Self::PageOperator { run, head } => {
                let paged = record_operator_page(
                    cas_dir,
                    "merge-queue-ejection",
                    &format!("P0: {} ejected twice from the merge queue", task.id),
                    format!("{detail}\nThis is the second failed merge-queue ejection for {} at head {head}. Rule-176(5) allows one repair cycle; the task stays parked until you decide the next step.", task.id),
                    &format!("merge-queue-second-ejection:{}:{run}", task.id),
                );
                (paged && Self::record(cas_dir, &task.id, &format!(
                    "Merge-queue repair cycle 2: operator paged (P0) {}.", Self::marker(*run, head)
                ))).then_some(MergeQueueRepairOutcome::OperatorPaged)
            }
        }
    }

    fn record(cas_dir: &std::path::Path, task_id: &str, note: &str) -> bool {
        let Ok(store) = crate::store::open_task_store_cached(cas_dir) else {
            return false;
        };
        let Ok(mut task) = store.get(task_id) else {
            return false;
        };
        if task.notes.contains(note) {
            return true;
        }
        let timestamp = chrono::Utc::now().format("%Y-%m-%d %H:%M");
        task.notes = format!("{}\n\n[{timestamp}] 🚫 BLOCKER {note}", task.notes);
        task.updated_at = chrono::Utc::now();
        store.update(&task).is_ok()
    }
}

enum PrLaneReturn {
    /// Not Cassy's to return: the supervisor decides.
    Left,
    Returned,
    /// A store write failed; the next poll repeats the whole relay.
    Pending,
}

/// cas-1909: a red required lane on a parked delivery returns the task Open to
/// its own worker, which is woken with the failing run (a dead owner is
/// relaunched first). Once per failed head, so a corrected delivery that goes
/// red returns again; a repeat of a returned head, a repeat-review hold or a
/// stale head stays with the supervisor. A replay after the return only
/// repeats the idempotent worker wake.
fn return_pr_lane_failure_to_worker(
    cas_dir: &std::path::Path,
    failure: &ci_watch::PrLaneFailure,
) -> PrLaneReturn {
    use cas_types::TaskStatus;
    const MARKER: &str = "pr-lane-repair head=";
    if failure.worker.is_empty() {
        return PrLaneReturn::Left;
    }
    let (Ok(agents), Ok(tasks)) = (crate::store::open_agent_store(cas_dir), crate::store::open_task_store_cached(cas_dir)) else {
        return PrLaneReturn::Left;
    };
    let (Ok(Some(session)), Ok(task)) = (
        delivery_relay_factory_session(agents.as_ref(), &failure.worker),
        tasks.get(&failure.task_id),
    ) else {
        return PrLaneReturn::Left;
    };
    if !cas_types::task_assignee_matches(task.assignee.as_deref(), "", &failure.worker) {
        return PrLaneReturn::Left;
    }
    let head = &failure.head_sha;
    let reason = format!(
        "pr_lane_failed: Delivery PR #{} for {} failed required check {} in run {} at {} ({MARKER}{head}). Reproduce it locally in the runner's environment, fix every failure in one batch, then re-deliver. Cassy returns each failed head once; after that the supervisor decides.",
        failure.pr_number, failure.task_id, failure.check_name, failure.run_id, failure.run_url,
    );
    let head_returned = task.notes.contains(&format!("{MARKER}{head}"));
    let brief = if task.status == TaskStatus::Open && head_returned {
        reason
    } else {
        let current_tip = task.deliverables.factory_branch_anchor.as_deref()
            .is_none_or(|anchor| anchor.starts_with(head.as_str()) || head.starts_with(anchor));
        if task.status != TaskStatus::AwaitingMerge || !current_tip || head_returned {
            return PrLaneReturn::Left;
        }
        let actor = cas_notices::supervisors::resolve_notice_recipient(agents.as_ref(), Some(&session)).id;
        match mcp().repair_parked_delivery(cas_dir, &task.id, &actor, &reason) {
            Ok((_, brief)) => {
                let _ = crate::store::publish_direct_task_write(cas_dir, &task.id);
                brief
            }
            Err(error) if cas_landing::repair_hold::is_repair_hold(&error) => return PrLaneReturn::Left,
            Err(error) => {
                tracing::warn!(task_id = %task.id, %error, "cas-1909: PR-lane failure did not return the delivery");
                return PrLaneReturn::Left;
            }
        }
    };
    relaunch_returned_task_owner(cas_dir, &task);
    let queued = crate::store::open_prompt_queue_store(cas_dir).is_ok_and(|queue| queue.enqueue_idempotent(
        "pr-lane-failed",
        &failure.worker,
        &format!("{brief}\nCassy returned {} to you. Start it now.", task.id),
        Some(&session),
        Some(&format!("PR lane failed: {}", task.id)),
        Some(cas_store::NotificationPriority::High),
        &format!("pr-lane-failed-worker:{}", failure.dedupe_key()),
        Some(&cas_store::QueueOrigin::Daemon),
    ).is_ok());
    if !queued {
        return PrLaneReturn::Pending;
    }
    delivery::wake_daemon_after_enqueue(cas_dir);
    PrLaneReturn::Returned
}

/// Surface a failed required PR-lane check through the same durable
/// supervisor-facing worker-attention channel as merge-queue ejections.
/// `PrLaneFailure::dedupe_key` binds retries to the PR head, so a plain CI
/// rerun stays quiet while a corrective push starts a new episode.
pub(in super::super) fn enqueue_pr_lane_failure_relay(
    cas_dir: &std::path::Path,
    failure: &ci_watch::PrLaneFailure,
) -> WorkerAttentionRelayOutcome {
    match failure_relay(
        cas_dir, Some(&failure.task_id), failure.delivery.as_ref(), &failure.head_sha, &failure.branch,
    ) {
        FailureRelay::Defer => return WorkerAttentionRelayOutcome::Pending,
        FailureRelay::Infrastructure => return WorkerAttentionRelayOutcome::NotApplicable,
        FailureRelay::Report => {}
    }
    let mut detail = format!(
        "Delivery PR #{} for {} failed required check {} in run {} at {} (head {}).",
        failure.pr_number,
        failure.task_id,
        failure.check_name,
        failure.run_id,
        failure.run_url,
        failure.head_sha,
    );
    match return_pr_lane_failure_to_worker(cas_dir, failure) {
        PrLaneReturn::Left => {}
        PrLaneReturn::Returned => detail.push_str("\nCassy returned the task Open to its worker; no request_changes is needed."),
        PrLaneReturn::Pending => return WorkerAttentionRelayOutcome::Pending,
    }
    let key = failure.dedupe_key();
    enqueue_worker_attention_relay_detail_with_key(
        cas_dir,
        "pr_lane_failed",
        &failure.worker,
        Some(&failure.task_id),
        None,
        |_| detail.clone(),
        &key,
        Some(&key),
    )
}

/// Wake the delivering worker after GitHub confirms that its main-targeted PR
/// merged. The source and dedupe key contain the immutable PR/merge receipt so
/// repeated polls and daemon restarts cannot duplicate the lifecycle wake.
pub(super) fn enqueue_delivery_pr_merged_wake(
    cas_dir: &std::path::Path,
    task_id: &str,
    worker: &str,
    pr_number: u64,
    merge_commit: &str,
    release_wait: bool,
) -> Result<(), String> {
    use cas_store::NotificationPriority;

    let agents = crate::store::open_agent_store(cas_dir)
        .map_err(|error| format!("could not open agent store: {error}"))?;
    let factory_session = delivery_relay_factory_session(agents.as_ref(), worker)
        .map_err(|_| format!("could not resolve a local delivery owner for worker {worker}"))?;
    crate::quality_ledger::check_run(cas_dir, crate::quality_ledger::Check {
        natural_key: format!("merge_queue|{task_id}|{pr_number}|{merge_commit}"),
        check_id: crate::quality_ledger::MERGE_QUEUE_CHECK,
        stage: cas_store::CheckStage::Queue,
        outcome: cas_store::CheckOutcome::Pass,
        task_id: Some(task_id),
        sha: Some(merge_commit),
        minutes: None,
        link: None,
        actor: None,
    });

    // cas-ffd5: a merged receipt is not a reusable pre-merge approval. Use
    // close's exact-cycle selection before issuing its merged receipt.
    if !release_wait {
        let task = crate::store::open_task_store_cached(cas_dir)
            .map_err(|error| format!("could not open merged task store: {error}"))?
            .get(task_id)
            .map_err(|error| format!("could not read merged task: {error}"))?;
        let dispatch = cas_store::get_latest_verification_dispatch(cas_dir, task_id)
            .map_err(|error| format!("could not read merged delivery proof cycle: {error}"))?;
        let verifications = crate::store::open_verification_store(cas_dir)
            .map_err(|error| format!("could not open verification store: {error}"))?;
        let legacy = if task.task_type == cas_types::TaskType::Epic {
            verifications.get_latest_for_task_by_type(task_id, cas_types::VerificationType::Epic)
        } else {
            verifications.get_latest_for_task(task_id)
        }.map_err(|error| format!("could not read merged delivery verdict: {error}"))?;
        let verdict = cas_landing::verification_cycle::close_cycle_verdict(cas_dir, dispatch.as_ref(), legacy.as_ref())
            .map_err(|error| format!("could not resolve merged delivery verdict: {error}"))?;
        let approved = verdict.is_some_and(|verdict| {
            verdict.verification_type == cas_review_facts::verdict::required_verification_type(task.task_type)
                && matches!(verdict.status,
                    cas_types::VerificationStatus::Approved | cas_types::VerificationStatus::Skipped)
        });
        if !approved {
            let branch = task.deliverables.parked_branch.as_deref()
                .or_else(|| task.deliverables.factory_branch_start.as_ref().map(|start| start.branch.as_str()))
                .unwrap_or(worker);
            let prefix = cas_factory_ops::tool_prefix::supervisor_prefix();
            let detail = format!(
                "PR #{pr_number} for {task_id} merged at {merge_commit}, but no reusable pre-merge verdict is recorded. Supervisor recovery: {prefix}factory action=worktree_merge id={branch} task_id={task_id} to reconcile its existing candidate and promotion. If no pre-merge dispatch exists, use {prefix}task action=request_changes id={task_id} reason=\"Prepare a reviewable correction before publication\" and review that fresh delivery before merging it. Do not ask the worker to repeat close; close cannot create approval."
            );
            let key = format!("delivery-pr-merged:{task_id}:{pr_number}:{merge_commit}");
            // Use the existing typed delivery-stall lane: an unknown kind
            // would persist an inbox row without authorizing a supervisor wake.
            return match enqueue_worker_attention_relay_detail_with_key(
                cas_dir, "worker_delivery_stalled", worker, Some(task_id), None,
                |_| detail.clone(), &key, Some(&key),
            ) {
                WorkerAttentionRelayOutcome::Persisted { .. } => Ok(()),
                _ => Err("could not persist merged delivery approval recovery".into()),
            };
        }
    }
    let queue = crate::store::open_prompt_queue_store(cas_dir)
        .map_err(|error| format!("could not open prompt queue: {error}"))?;
    let key = format!("delivery-pr-merged:{task_id}:{pr_number}:{merge_commit}");
    let source = format!("{}{key}", cas_observe::orphan_recovery::LIFECYCLE_WAKE_SOURCE_PREFIX);
    let prompt = crate::prompt_revalidation::delivery_pr_merged_envelope(
        task_id,
        worker,
        pr_number,
        merge_commit,
        release_wait,
    );
    queue
        .enqueue_idempotent(
            &source,
            worker,
            &prompt,
            factory_session.as_deref(),
            Some(&format!("PR #{pr_number} merged: receipt for {task_id}")),
            Some(NotificationPriority::High),
            &key,
            Some(&cas_store::QueueOrigin::Daemon),
        )
        .map_err(|error| format!("could not enqueue delivery merge wake: {error}"))?;
    delivery::wake_daemon_after_enqueue(cas_dir);
    Ok(())
}

/// Persist one completed CI-watch poll: PR observations, merge timeouts,
/// merge-queue ejections, PR-lane failures and red-run wakes. Runs on the
/// daemon's store worker, never on the UI loop (GH #1165).
pub(in super::super) fn persist_ci_watch_results(
    cas_dir: &std::path::Path,
    session_name: &str,
    delivery_pr_observations: Vec<ci_watch::DeliveryPrObservation>,
    ejections: Vec<(
        ci_watch::MergeQueueEjection,
        Option<String>,
        bool,
    )>,
    pr_lane_failures: Vec<ci_watch::PrLaneFailure>,
    failures: Vec<ci_watch::CiFailure>,
) {
    for observation in delivery_pr_observations {
        match super::apply_delivery_pr_observation(cas_dir, &observation) {
            Ok(()) => tracing::info!(
                task_id = %observation.task_id,
                pr_number = observation.pr_number,
                merge_commit = ?observation.merge_commit,
                "recorded delivery PR observation"
            ),
            Err(error) => tracing::warn!(
                task_id = %observation.task_id,
                pr_number = observation.pr_number,
                %error,
                "could not persist delivery PR observation"
            ),
        }
    }
    relay_delivery_pr_merge_timeouts(cas_dir);
    for (ejection, failing_job, group_mate_failed) in ejections {
        match super::enqueue_merge_queue_ejection_relay(
            cas_dir,
            &ejection.task_id,
            &ejection.worker,
            ejection.pr_number,
            ejection.failed_run_id,
            &ejection.occurrence,
            failing_job.as_deref(),
            super::MergeQueueExit { head_sha: &ejection.head_sha, group_mate_failed },
        ) {
            WorkerAttentionRelayOutcome::Persisted { notification_id } => {
                tracing::warn!(
                    task_id = %ejection.task_id,
                    pr_number = ejection.pr_number,
                    failed_run_id = ?ejection.failed_run_id,
                    notification_id,
                    "queued durable merge-queue ejection relay for supervisor and worker"
                )
            }
            WorkerAttentionRelayOutcome::Pending => tracing::warn!(
                task_id = %ejection.task_id,
                pr_number = ejection.pr_number,
                "merge-queue ejection relay remains pending"
            ),
            WorkerAttentionRelayOutcome::NotApplicable => {}
        }
    }
    for failure in pr_lane_failures {
        match super::enqueue_pr_lane_failure_relay(cas_dir, &failure) {
            WorkerAttentionRelayOutcome::Persisted { notification_id } => {
                tracing::warn!(
                    task_id = %failure.task_id,
                    worker = %failure.worker,
                    pr_number = failure.pr_number,
                    head_sha = %failure.head_sha,
                    run_id = failure.run_id,
                    notification_id,
                    "queued durable PR-lane failure relay for supervisor"
                )
            }
            WorkerAttentionRelayOutcome::Pending => tracing::warn!(
                task_id = %failure.task_id,
                pr_number = failure.pr_number,
                head_sha = %failure.head_sha,
                "PR-lane failure relay remains pending"
            ),
            WorkerAttentionRelayOutcome::NotApplicable => {}
        }
    }
    if failures.is_empty() {
        return;
    }
    let queue = match crate::store::open_prompt_queue_store(cas_dir) {
        Ok(queue) => queue,
        Err(error) => {
            tracing::warn!(%error, "could not open prompt queue for CI red-run relays");
            return;
        }
    };
    for failure in failures {
        if failure.failing_test.is_none() && failure.merged_into.is_none()
            && failure_relay(
                cas_dir, None, failure.delivery.as_ref(), &failure.head_sha, &failure.branch,
            ) != FailureRelay::Report
        {
            continue;
        }
        match ci_watch::emit_failure(queue.as_ref(), session_name, &failure) {
            Ok(true) => {
                delivery::wake_daemon_after_enqueue(cas_dir);
                tracing::warn!(
                    branch = %failure.branch,
                    head_sha = %failure.head_sha,
                    run_url = %failure.run_url,
                    failing_job = %failure.failing_job,
                    "queued CI red-run lifecycle wake for supervisor"
                )
            }
            Ok(false) => tracing::debug!(
                branch = %failure.branch,
                head_sha = %failure.head_sha,
                "suppressed duplicate CI red-run relay"
            ),
            Err(error) => {
                tracing::warn!(%error, "failed to queue CI red-run relay")
            }
        }
    }
}

/// Persist the PR identity as soon as it is discovered, then persist the merge
/// receipt only after the worker wake is durable. A failed prompt write leaves
/// the merge unrecorded so the next GitHub poll retries the complete handoff.
// gate[W-45 watchdog]: Delivery PR merged observation and wake
pub fn apply_delivery_pr_observation(
    cas_dir: &std::path::Path,
    observation: &ci_watch::DeliveryPrObservation,
) -> Result<(), String> {
    let store = crate::store::open_task_store_cached(cas_dir)
        .map_err(|error| format!("could not open task store: {error}"))?;
    let mut task = store
        .get(&observation.task_id)
        .map_err(|error| format!("could not read task: {error}"))?;
    let mut changed = false;
    if task.deliverables.delivery_pr_number != Some(observation.pr_number) {
        task.deliverables.delivery_pr_number = Some(observation.pr_number);
        changed = true;
    }
    let Some(merge_commit) = observation.merge_commit.as_deref() else {
        if changed {
            store
                .update(&task)
                .map_err(|error| format!("could not record delivery PR: {error}"))?;
        }
        return Ok(());
    };
    let already_recorded = task.deliverables.delivery_pr_merge_commit.as_deref()
        == Some(merge_commit)
        && task.deliverables.delivery_pr_merged_at.is_some();
    if !already_recorded {
        crate::deterministic_red::release_fix(cas_dir, &observation.head_sha);
        if !task.is_terminal() {
            enqueue_delivery_pr_merged_wake(
                cas_dir,
                &observation.task_id,
                &observation.worker,
                observation.pr_number,
                merge_commit,
                false,
            )?;
        }
        task.deliverables.delivery_pr_merge_commit = Some(merge_commit.to_string());
        task.deliverables.delivery_pr_merged_at = Some(chrono::Utc::now());
        changed = true;
    }
    if changed {
        store
            .update(&task)
            .map_err(|error| format!("could not record delivery PR merge: {error}"))?;
    }
    Ok(())
}

/// Every status for which `Task::is_terminal` is false.
const LIVE_TASK_STATUSES: [cas_types::TaskStatus; 4] = [
    cas_types::TaskStatus::Open,
    cas_types::TaskStatus::InProgress,
    cas_types::TaskStatus::Blocked,
    cas_types::TaskStatus::AwaitingMerge,
];

/// Give the merge/verdict path a bounded chance to finalize the delivery. If it
/// remains open, the existing durable supervisor attention lane tells the
/// supervisor exactly which PR/receipt needs recovery. Its stable key makes
/// this a single escalation for the merge episode.
// gate[W-46 watchdog]: Delivery PR merge timeout (delivery_pr_merge_timeout)
pub(super) fn relay_delivery_pr_merge_timeouts(cas_dir: &std::path::Path) {
    let Ok(store) = crate::store::open_task_store_cached(cas_dir) else {
        return;
    };
    // cas-1d2a: a terminal task never needs this relay (skipped below), yet
    // `list(None)` decoded all of them on the store writer at every CI poll:
    // 6,986 rows and 108 MB on gabber, held up to 5.9 s. The status index
    // reaches only the live rows (271 rows, 5 MB).
    let mut tasks = Vec::new();
    for status in LIVE_TASK_STATUSES {
        let Ok(rows) = store.list(Some(status)) else {
            return;
        };
        tasks.extend(rows);
    }
    let now = chrono::Utc::now();
    for task in tasks {
        let (Some(pr_number), Some(merge_commit), Some(merged_at), Some(worker)) = (
            task.deliverables.delivery_pr_number,
            task.deliverables.delivery_pr_merge_commit.as_deref(),
            task.deliverables.delivery_pr_merged_at,
            task.assignee.as_deref(),
        ) else {
            continue;
        };
        let Ok(age) = (now - merged_at).to_std() else {
            continue;
        };
        if task.is_terminal() || age < ci_watch::DELIVERY_MERGE_CLOSE_GRACE
        {
            continue;
        }
        let detail = format!(
            "Delivery PR #{pr_number} for {} merged at {merge_commit}, but task remains {} after {}m. Inspect its pre-merge approval and reconcile the existing candidate and promotion before requesting another close.",
            task.id,
            task.status,
            age.as_secs() / 60,
        );
        let occurrence = format!("delivery-pr-merged:{}:{pr_number}:{merge_commit}", task.id);
        match enqueue_worker_attention_relay_detail_with_key(
            cas_dir,
            "delivery_pr_merge_timeout",
            worker,
            Some(&task.id),
            Some(age.as_secs()),
            |_| detail.clone(),
            &occurrence,
            Some(&occurrence),
        ) {
            WorkerAttentionRelayOutcome::Persisted { notification_id } => tracing::warn!(
                task_id = %task.id,
                pr_number,
                merge_commit,
                notification_id,
                "delivery PR remained open after merge wake grace"
            ),
            WorkerAttentionRelayOutcome::Pending => tracing::warn!(
                task_id = %task.id,
                pr_number,
                "delivery PR merge timeout relay remains pending"
            ),
            WorkerAttentionRelayOutcome::NotApplicable => {}
        }
    }
}
