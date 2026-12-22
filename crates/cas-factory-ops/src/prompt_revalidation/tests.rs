use super::*;
/// cas-f02b (GH #101): a parked task keeps accruing writes while it waits
/// (a close retry setting `merge_conflicted`, a note, a dependency edit).
/// Occurrence equality would call the park's own notification stale and
/// drop it before transport — silently reproducing the stall the
/// notification exists to prevent.
#[test]
fn awaiting_merge_notice_survives_writes_while_the_task_stays_parked() {
    let occurrence = Utc.with_ymd_and_hms(2026, 8, 6, 2, 10, 0).unwrap();
    let prompt = format!(
        "<task-lifecycle transition=\"task_awaiting_merge\" task_id=\"cas-f02b\" \
         old=\"in_progress\" new=\"awaiting_merge\" actor=\"swift-fox\" \
         notification_id=\"41\" occurrence=\"{}\">\nparked\n</task-lifecycle>",
        occurrence.to_rfc3339()
    );

    // Same occurrence: delivered, as before.
    assert!(matches!(
        revalidate_lifecycle_prompt(&prompt, TaskStatus::AwaitingMerge, occurrence),
        LifecyclePromptDecision::Deliver
    ));

    // Later write while STILL parked: still true, still delivered.
    let later = occurrence + chrono::Duration::seconds(90);
    assert!(
        matches!(
            revalidate_lifecycle_prompt(&prompt, TaskStatus::AwaitingMerge, later),
            LifecyclePromptDecision::Deliver
        ),
        "a write while the task stays parked must not silence the merge signal"
    );

    // Left the state: genuinely stale, suppressed.
    assert!(matches!(
        revalidate_lifecycle_prompt(&prompt, TaskStatus::Closed, later),
        LifecyclePromptDecision::SuppressStale { .. }
    ));
}

fn started_prompt(task_id: &str, occurrence: DateTime<Utc>) -> String {
    format!(
        "<task-lifecycle transition=\"task_started\" task_id=\"{task_id}\" old=\"open\" \
         new=\"in_progress\" actor=\"w\" notification_id=\"1\" occurrence=\"{}\">\n\
         </task-lifecycle>",
        occurrence.to_rfc3339()
    )
}

/// cas-0147 (GH #167) — THE REGRESSION GUARD, replayed from the live row.
///
/// This test used to assert the opposite (`transient_transitions_still_
/// require_matching_occurrence`). That assertion encoded the defect: it
/// was written believing a `task_started` row could ever be revalidated
/// with `updated_at == occurrence`, and it never can, because the
/// occurrence is formatted from the caller's `task.updated_at` while
/// `TaskStore::update` re-stamps the column from a second `Utc::now()`.
///
/// The numbers below are cas-0147's own `task_started` row, copied from
/// the live queue: 21.9 microseconds of drift between the notification and
/// the task it describes. Under the old test's rule that row — and 353 of
/// its 361 siblings across four days — was destroyed before transport.
#[test]
fn a_microsecond_of_clock_drift_no_longer_destroys_the_notification() {
    let occurrence = Utc
        .with_ymd_and_hms(2026, 8, 8, 0, 25, 48)
        .unwrap()
        .checked_add_signed(chrono::Duration::nanoseconds(953_756_486))
        .expect("occurrence");
    let persisted = Utc
        .with_ymd_and_hms(2026, 8, 8, 0, 25, 48)
        .unwrap()
        .checked_add_signed(chrono::Duration::nanoseconds(953_778_358))
        .expect("persisted updated_at");
    assert_ne!(
        occurrence, persisted,
        "the two clock reads are the whole defect — if they ever compare \
         equal this test has stopped reproducing it"
    );

    assert_eq!(
        revalidate_lifecycle_prompt(
            &started_prompt("cas-0147", occurrence),
            TaskStatus::InProgress,
            persisted,
        ),
        LifecyclePromptDecision::Deliver,
        "a notification revalidated 22 microseconds after the write it \
         describes is not stale"
    );
}

/// AC1 in its corrected form: the reason a row died was never that the
/// recipient was idle, it was that every later write to the task disowned
/// the notification. A row must stay deliverable across an idle stretch —
/// re-offered on each poll — for as long as the task is still in the state
/// it announces, so that it lands whenever the recipient next takes a turn.
#[test]
fn a_row_stays_deliverable_while_the_recipient_is_idle_and_the_task_accrues_writes() {
    let occurrence = Utc.with_ymd_and_hms(2026, 8, 6, 2, 10, 0).unwrap();
    let prompt = started_prompt("cas-x", occurrence);

    // Every poll of a 15-minute idle stretch, with the task picking up
    // unrelated writes (progress notes, lease renewals, dependency edits)
    // the whole time. Not one of them may retire the row.
    for minutes in [0, 1, 5, 15, 60] {
        assert_eq!(
            revalidate_lifecycle_prompt(
                &prompt,
                TaskStatus::InProgress,
                occurrence + chrono::Duration::minutes(minutes),
            ),
            LifecyclePromptDecision::Deliver,
            "poll at +{minutes}m retired a notification whose premise still holds"
        );
    }
}

/// The relaxation is not unconditional. `current_updated_at` still decides
/// one case soundly: a task whose persisted state PREDATES the occurrence
/// cannot have produced it, so that row describes a write which is not in
/// this task's history.
#[test]
fn an_occurrence_from_the_future_of_the_task_is_still_stale() {
    let occurrence = Utc.with_ymd_and_hms(2026, 8, 6, 2, 10, 0).unwrap();
    assert!(matches!(
        revalidate_lifecycle_prompt(
            &started_prompt("cas-x", occurrence),
            TaskStatus::InProgress,
            occurrence - chrono::Duration::seconds(1),
        ),
        LifecyclePromptDecision::SuppressStale { .. }
    ));
}

/// The status gate is what carries staleness now, so it must still bite.
#[test]
fn leaving_the_announced_status_is_still_stale() {
    let occurrence = Utc.with_ymd_and_hms(2026, 8, 6, 2, 10, 0).unwrap();
    assert!(matches!(
        revalidate_lifecycle_prompt(
            &started_prompt("cas-x", occurrence),
            TaskStatus::Closed,
            occurrence + chrono::Duration::seconds(5),
        ),
        LifecyclePromptDecision::SuppressStale { .. }
    ));
}

use chrono::{TimeZone, Utc};
use crate::bounded_process::Command;

fn git(repo: &std::path::Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .expect("git command");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// cas-afa9 fixture (the cas-3508 shape): the previous cycle's branch
/// `factory/old-cas-t` landed on main; the task was reopened and
/// reassigned, and its current delivery `factory/new-cas-t` is unmerged.
/// The task still records the stale `parked_branch`. Returns the repo,
/// the task as stored then, and the worker's merge-request envelope.
fn reassigned_delivery_fixture() -> (tempfile::TempDir, cas_types::Task, MergeRequestEnvelope) {
    let repo = tempfile::tempdir().expect("temp repo");
    let p = repo.path();
    git(p, &["init", "-b", "main"]);
    git(p, &["config", "user.email", "cas-test@example.invalid"]);
    git(p, &["config", "user.name", "Cassy Test"]);
    std::fs::write(p.join("base"), "base\n").expect("base file");
    git(p, &["add", "base"]);
    git(p, &["commit", "-m", "base"]);
    git(p, &["checkout", "-b", "factory/old-cas-t"]);
    std::fs::write(p.join("draft"), "first cycle\n").expect("draft file");
    git(p, &["add", "draft"]);
    git(p, &["commit", "-m", "first cycle (cas-t)"]);
    let old_tip = git(p, &["rev-parse", "HEAD"]);
    git(p, &["checkout", "main"]);
    git(p, &["merge", "--no-ff", "factory/old-cas-t", "-m", "merge first cycle"]);
    let target_tip = git(p, &["rev-parse", "main"]);
    git(p, &["checkout", "-b", "factory/new-cas-t"]);
    std::fs::write(p.join("draft"), "second cycle\n").expect("draft file");
    git(p, &["add", "draft"]);
    git(p, &["commit", "-m", "second cycle (cas-t)"]);
    let new_tip = git(p, &["rev-parse", "HEAD"]);
    git(p, &["checkout", "main"]);

    let mut task = cas_types::Task::new("cas-t".to_string(), "reopened delivery".to_string());
    task.status = TaskStatus::AwaitingMerge;
    task.assignee = Some("new".to_string());
    task.deliverables.parked_branch = Some("factory/old-cas-t".to_string());
    task.deliverables.factory_branch_anchor = Some(new_tip.clone());
    task.deliverables.historical_factory_branch_anchors = vec![old_tip];
    let envelope = MergeRequestEnvelope {
        task_id: "cas-t".to_string(),
        branch_tip: new_tip,
        target_branch: "main".to_string(),
        target_branch_tip: target_tip,
        anchor_tip: None,
        commits_not_on_target_base: 1,
        pr_number: None,
        source_freshness_unavailable: None,
    };
    (repo, task, envelope)
}

/// cas-afa9: a merge request whose requested delivery is not on the target
/// is delivered, never answered "merge already landed", even when the
/// task's recorded branch is an older cycle's that did land.
#[test]
fn an_unmerged_delivery_is_never_suppressed_as_landed_cas_afa9() {
    let (repo, task, envelope) = reassigned_delivery_fixture();
    let git_decision = queued_merge_request_decision(repo.path(), Some(&task), &envelope);
    assert!(
        matches!(git_decision, MergeRequestDecision::Pending { ref target_tip } if *target_tip == envelope.target_branch_tip),
        "the requested tip is not on main, which is unchanged: {git_decision:?}"
    );
    assert_eq!(
        merge_request_delivery_decision(Some(&task), &envelope, &git_decision),
        MergeRequestDelivery::Deliver,
        "an unchanged target keeps the merge request live"
    );
}

/// An anchor with no resolvable branch ref must never be treated as the
/// live tip: suppressing on it is how an unmerged fix gets told it landed.
#[test]
fn an_unresolvable_branch_ref_yields_no_live_tip_rather_than_the_anchor() {
    let repo = tempfile::tempdir().expect("temp repo");
    git(repo.path(), &["init", "-b", "main"]);
    git(
        repo.path(),
        &["config", "user.email", "cas-test@example.invalid"],
    );
    git(repo.path(), &["config", "user.name", "Cassy Test"]);
    std::fs::write(repo.path().join("base"), "base\n").expect("base file");
    git(repo.path(), &["add", "base"]);
    git(repo.path(), &["commit", "-m", "base"]);
    let anchor = git(repo.path(), &["rev-parse", "main"]);

    assert_eq!(
        resolve_live_branch_tip(repo.path(), "factory/never-existed", Some(anchor.as_str())),
        None,
        "an absent branch must not fall back to the recorded anchor"
    );
    // With no live tip there is nothing to suppress on. The exact
    // non-suppressing verdict does not matter — being told "already
    // landed" for an unmerged fix is the one outcome this must never
    // produce, so that is what the test pins.
    assert!(
        !matches!(
            revalidate_merge_request(repo.path(), "factory/never-existed", "main"),
            MergeRequestDecision::AlreadyIntegrated { .. }
        ),
        "an unresolvable branch must never be reported as integrated"
    );
}

#[test]
fn genuinely_unmerged_request_remains_pending() {
    let repo = tempfile::tempdir().expect("temp repo");
    git(repo.path(), &["init", "-b", "main"]);
    git(
        repo.path(),
        &["config", "user.email", "cas-test@example.invalid"],
    );
    git(repo.path(), &["config", "user.name", "Cassy Test"]);
    std::fs::write(repo.path().join("base"), "base\n").expect("base file");
    git(repo.path(), &["add", "base"]);
    git(repo.path(), &["commit", "-m", "base"]);
    let target_tip = git(repo.path(), &["rev-parse", "main"]);
    git(repo.path(), &["checkout", "-b", "factory/test-worker"]);
    std::fs::write(repo.path().join("work"), "work\n").expect("work file");
    git(repo.path(), &["add", "work"]);
    git(repo.path(), &["commit", "-m", "work"]);
    let worker_tip = git(repo.path(), &["rev-parse", "factory/test-worker"]);

    assert_eq!(
        revalidate_merge_request(repo.path(), &worker_tip, "main"),
        MergeRequestDecision::Pending { target_tip }
    );
}

/// cas-e3be (GH #260): a merge request can wait in the queue while the
/// target branch advances. The body sent at pop time must retain the
/// worker's request but name the tip resolved then, rather than the
/// enqueue-time snapshot.
#[test]
fn queued_merge_request_refreshes_target_tip_at_delivery() {
    let repo = tempfile::tempdir().expect("temp repo");
    git(repo.path(), &["init", "-b", "main"]);
    git(
        repo.path(),
        &["config", "user.email", "cas-test@example.invalid"],
    );
    git(repo.path(), &["config", "user.name", "Cassy Test"]);
    std::fs::write(repo.path().join("base"), "base\n").expect("base file");
    git(repo.path(), &["add", "base"]);
    git(repo.path(), &["commit", "-m", "base"]);
    let enqueue_target_tip = git(repo.path(), &["rev-parse", "main"]);

    git(repo.path(), &["checkout", "-b", "factory/test-worker"]);
    std::fs::write(repo.path().join("work"), "work\n").expect("work file");
    git(repo.path(), &["add", "work"]);
    git(repo.path(), &["commit", "-m", "work"]);
    let worker_tip = git(repo.path(), &["rev-parse", "factory/test-worker"]);
    let queued = attach_merge_request_envelope(
        "Please merge my conflict fix.",
        &MergeRequestEnvelope {
            task_id: "cas-e3be".to_string(),
            branch_tip: worker_tip.clone(),
            target_branch: "main".to_string(),
            target_branch_tip: enqueue_target_tip.clone(),
            anchor_tip: None,
            commits_not_on_target_base: 0,
            pr_number: None,
            source_freshness_unavailable: None,
        },
    );

    // The task is still awaiting merge, but unrelated work landed before
    // this queue row reaches the supervisor.
    git(repo.path(), &["checkout", "main"]);
    std::fs::write(repo.path().join("later"), "later\n").expect("later file");
    git(repo.path(), &["add", "later"]);
    git(repo.path(), &["commit", "-m", "advance target"]);
    let delivery_target_tip = git(repo.path(), &["rev-parse", "main"]);
    assert_ne!(enqueue_target_tip, delivery_target_tip);

    assert_eq!(
        revalidate_merge_request(repo.path(), &worker_tip, "main"),
        MergeRequestDecision::Pending {
            target_tip: delivery_target_tip.clone(),
        }
    );
    let injected = refresh_merge_request_target_tip(&queued, &delivery_target_tip)
        .expect("structured queued merge request refreshes at pop");
    assert!(injected.starts_with("Please merge my conflict fix."));
    assert_eq!(
        parse_merge_request_envelope(&injected),
        Some(MergeRequestEnvelope {
            task_id: "cas-e3be".to_string(),
            branch_tip: worker_tip,
            target_branch: "main".to_string(),
            target_branch_tip: delivery_target_tip,
            anchor_tip: None,
            commits_not_on_target_base: 0,
            pr_number: None,
            source_freshness_unavailable: None,
        })
    );
}

#[test]
fn stale_blocked_occurrence_is_suppressed_after_task_resumes() {
    let occurrence = Utc
        .with_ymd_and_hms(2026, 8, 3, 12, 0, 0)
        .single()
        .expect("timestamp");
    let prompt = format!(
        "<task-lifecycle transition=\"task_blocked\" task_id=\"cas-test\" old=\"in_progress\" new=\"blocked\" actor=\"worker\" notification_id=\"1\" occurrence=\"{}\">\nTask blocked\n</task-lifecycle>",
        occurrence.to_rfc3339()
    );
    let current_updated_at = occurrence + chrono::Duration::seconds(1);

    assert_eq!(
        revalidate_lifecycle_prompt(&prompt, TaskStatus::InProgress, current_updated_at),
        LifecyclePromptDecision::SuppressStale {
            task_id: "cas-test".to_string(),
        }
    );
}

#[test]
fn current_blocked_occurrence_is_delivered() {
    let occurrence = Utc
        .with_ymd_and_hms(2026, 8, 3, 12, 0, 0)
        .single()
        .expect("timestamp");
    let prompt = format!(
        "<task-lifecycle transition=\"task_blocked\" task_id=\"cas-test\" old=\"in_progress\" new=\"blocked\" actor=\"worker\" notification_id=\"1\" occurrence=\"{}\">\nTask blocked\n</task-lifecycle>",
        occurrence.to_rfc3339()
    );
    assert_eq!(
        revalidate_lifecycle_prompt(&prompt, TaskStatus::Blocked, occurrence),
        LifecyclePromptDecision::Deliver
    );
}

#[test]
fn unstructured_messages_are_not_revalidated() {
    assert_eq!(
        parse_merge_request_envelope("ordinary free-form message"),
        None
    );
    assert_eq!(parse_lifecycle_envelope("ordinary free-form message"), None);
}

fn merge_envelope() -> MergeRequestEnvelope {
    MergeRequestEnvelope {
        task_id: "cas-test".to_string(),
        branch_tip: "worker-tip".to_string(),
        target_branch: "main".to_string(),
        target_branch_tip: "base-tip".to_string(),
        anchor_tip: None,
        commits_not_on_target_base: 0,
        pr_number: None,
        source_freshness_unavailable: None,
    }
}

#[test]
fn merge_envelope_round_trips_commits_not_on_target_base() {
    let mut envelope = merge_envelope();
    envelope.commits_not_on_target_base = 3;
    let encoded = attach_merge_request_envelope("please merge", &envelope);

    assert_eq!(
        parse_merge_request_envelope(&encoded)
            .expect("structured merge request envelope")
            .commits_not_on_target_base,
        3
    );
}

fn merge_task(status: TaskStatus, anchor: Option<&str>) -> Task {
    let mut task = Task::new("cas-test".to_string(), "merge test".to_string());
    task.status = status;
    task.deliverables.factory_branch_anchor = anchor.map(str::to_string);
    task
}

/// cas-6eab / GH #61: the reported sequence — supervisor merges and
/// replies, THEN the worker's already-composed request reaches transport.
/// It must be suppressed rather than delivered as an actionable ask.
#[test]
fn merge_request_delivered_after_the_merge_is_suppressed() {
    let task = merge_task(TaskStatus::AwaitingMerge, Some("worker-tip"));
    assert_eq!(
        merge_request_delivery_decision(
            Some(&task),
            &merge_envelope(),
            &MergeRequestDecision::AlreadyIntegrated {
                target_tip: "abc123".to_string(),
            },
        ),
        MergeRequestDelivery::SuppressLanded {
            target_tip: "abc123".to_string(),
        }
    );
}

/// The same class one step further along: the merge landed AND the task
/// was already re-closed. Status alone settles it without trusting git.
#[test]
fn merge_request_for_a_task_that_left_awaiting_merge_is_moot() {
    for status in [
        TaskStatus::Closed,
        TaskStatus::InProgress,
        TaskStatus::Open,
    ] {
        let task = merge_task(status, Some("worker-tip"));
        assert_eq!(
            merge_request_delivery_decision(
                Some(&task),
                &merge_envelope(),
                &MergeRequestDecision::Pending {
                    target_tip: "abc123".to_string(),
                },
            ),
            MergeRequestDelivery::SuppressResolved { status },
            "a task at {status} has nothing queued for the supervisor"
        );
    }
    let guidance = merge_request_moot_guidance("cas-test", TaskStatus::Closed);
    assert!(guidance.contains("cas-test"));
}

/// GH #887: request_changes reopens the task and moves its reviewed tip
/// into historical identity. A merge request for that same tip must not
/// be emitted again as a fresh supervisor action.
#[test]
fn request_changes_reviewed_tip_is_suppressed_after_reopen_gh_887() {
    let mut task = merge_task(TaskStatus::Open, None);
    task.deliverables
        .historical_factory_branch_anchors
        .push("worker-tip".to_string());
    assert_eq!(
        merge_request_delivery_decision(
            Some(&task),
            &merge_envelope(),
            &MergeRequestDecision::Pending {
                target_tip: "abc123".to_string(),
            },
        ),
        MergeRequestDelivery::SuppressRequestChanges { status: TaskStatus::Open },
        "request_changes must suppress the reviewed tip after reopening the task"
    );
}

/// A genuinely outstanding merge must still reach the supervisor — and so
/// must anything Cassy cannot verify. Suppression requires positive evidence.
#[test]
fn outstanding_and_unverifiable_merge_requests_are_delivered() {
    let task = merge_task(TaskStatus::AwaitingMerge, Some("worker-tip"));
    assert_eq!(
        merge_request_delivery_decision(
            Some(&task),
            &merge_envelope(),
            &MergeRequestDecision::Pending {
                target_tip: "abc123".to_string(),
            },
        ),
        MergeRequestDelivery::Deliver
    );
    assert_eq!(
        merge_request_delivery_decision(
            Some(&task),
            &merge_envelope(),
            &MergeRequestDecision::Unverifiable,
        ),
        MergeRequestDelivery::Deliver,
        "unverifiable git state must never suppress a merge request"
    );
    assert_eq!(
        merge_request_delivery_decision(
            None,
            &merge_envelope(),
            &MergeRequestDecision::Unverifiable,
        ),
        MergeRequestDelivery::Deliver,
        "an unreadable task is uncertainty, not evidence of staleness"
    );
    assert_eq!(
        merge_request_delivery_decision(
            None,
            &merge_envelope(),
            &MergeRequestDecision::AlreadyIntegrated {
                target_tip: "abc123".to_string(),
            },
        ),
        MergeRequestDelivery::SuppressLanded {
            target_tip: "abc123".to_string(),
        },
        "git reachability is positive evidence even when the task is unreadable"
    );
}

/// GH #744 / #743: a worker can push a new tip after the first
/// AwaitingMerge park and before the retry re-anchors the task. The
/// request explicitly reports the old anchor as its base, so suppressing
/// it as an invalidated cycle would strand the new tip.
#[test]
fn live_tip_advance_from_current_anchor_remains_deliverable() {
    let task = merge_task(TaskStatus::AwaitingMerge, Some("anchor-tip"));
    let envelope = MergeRequestEnvelope {
        task_id: "cas-test".to_string(),
        branch_tip: "new-tip".to_string(),
        target_branch: "main".to_string(),
        target_branch_tip: "base-tip".to_string(),
        anchor_tip: Some("anchor-tip".to_string()),
        commits_not_on_target_base: 0,
        pr_number: None,
        source_freshness_unavailable: None,
    };

    assert_eq!(
        merge_request_delivery_decision(
            Some(&task),
            &envelope,
            &MergeRequestDecision::Pending {
                target_tip: "base-tip".to_string(),
            },
        ),
        MergeRequestDelivery::Deliver,
        "a request composed for the current anchor's live successor is actionable"
    );
}

/// GH #340: request_changes clears the anchor before a queued worker
/// message reaches the supervisor. Even if the task later returns to
/// AwaitingMerge, the old request must never regain authority.
#[test]
fn invalidated_delivery_anchor_suppresses_a_queued_merge_request() {
    let task = merge_task(TaskStatus::AwaitingMerge, None);
    assert_eq!(
        merge_request_delivery_decision(
            Some(&task),
            &merge_envelope(),
            &MergeRequestDecision::Pending {
                target_tip: "base-tip".to_string(),
            },
        ),
        MergeRequestDelivery::SuppressInvalidatedAnchor {
            current_anchor: None,
        }
    );
    let guidance = merge_request_anchor_invalidated_guidance("cas-test", "worker-tip", None);
    assert!(guidance.contains("worker-tip"));
}

#[test]
fn prior_cycle_request_stays_suppressed_after_a_new_anchor_is_parked() {
    let task = merge_task(TaskStatus::AwaitingMerge, Some("replacement-tip"));
    assert_eq!(
        merge_request_delivery_decision(
            Some(&task),
            &merge_envelope(),
            &MergeRequestDecision::Pending {
                target_tip: "base-tip".to_string(),
            },
        ),
        MergeRequestDelivery::SuppressInvalidatedAnchor {
            current_anchor: Some("replacement-tip".to_string()),
        },
        "a later AwaitingMerge cycle must not revive the declined request"
    );
}

#[test]
fn exactly_one_parked_task_is_inferred_but_ambiguity_is_left_unstructured() {
    let mut first = cas_types::Task::new("cas-one".to_string(), "one".to_string());
    first.status = TaskStatus::AwaitingMerge;
    first.assignee = Some("worker-a".to_string());
    let mut second = cas_types::Task::new("cas-two".to_string(), "two".to_string());
    second.status = TaskStatus::AwaitingMerge;
    second.assignee = Some("worker-a".to_string());

    assert_eq!(
        select_unambiguous_merge_task(&[first.clone()], "", "worker-a", None)
            .map(|task| task.id.as_str()),
        Some("cas-one")
    );
    assert!(
        select_unambiguous_merge_task(&[first.clone(), second], "", "worker-a", None).is_none(),
        "ambiguous implicit merge context must preserve free-form delivery"
    );
    assert_eq!(
        select_unambiguous_merge_task(&[first], "", "worker-a", Some("cas-one"))
            .map(|task| task.id.as_str()),
        Some("cas-one")
    );
}

/// GH #986: after task A closes, a merge request for the worker's next
/// task B must never be stamped with A's id. A closed (or cancelled) task
/// keeps its historical anchors as audit identity, not as ownership.
#[test]
fn a_closed_task_with_historical_anchors_never_owns_a_later_merge_request() {
    let mut closed_a = cas_types::Task::new("cas-aaaa".to_string(), "A".to_string());
    closed_a.status = TaskStatus::Closed;
    closed_a.assignee = Some("worker-a".to_string());
    closed_a.deliverables.historical_factory_branch_anchors = vec!["a".repeat(40)];
    let mut cancelled = closed_a.clone();
    cancelled.id = "cas-cccc".to_string();
    cancelled.status = TaskStatus::Cancelled;
    let mut next_b = cas_types::Task::new("cas-bbbb".to_string(), "B".to_string());
    next_b.status = TaskStatus::Open;
    next_b.assignee = Some("worker-a".to_string());

    let tasks = [closed_a.clone(), cancelled.clone(), next_b.clone()];
    assert!(
        select_merge_request_task(&tasks, "", "worker-a", None).is_none(),
        "an implicit request must not fall back to a finished task"
    );
    assert!(select_merge_request_task(&tasks, "", "worker-a", Some("cas-aaaa")).is_none());
    assert!(select_merge_request_task(&tasks, "", "worker-a", Some("cas-cccc")).is_none());

    // B parks: the request is B's, whatever A left behind.
    next_b.status = TaskStatus::AwaitingMerge;
    let tasks = [closed_a.clone(), cancelled.clone(), next_b.clone()];
    assert_eq!(
        select_merge_request_task(&tasks, "", "worker-a", None).map(|task| task.id.as_str()),
        Some("cas-bbbb")
    );

    // A genuinely reopened (live) cycle still owns its request.
    let mut reopened = closed_a;
    reopened.status = TaskStatus::Open;
    assert_eq!(
        select_merge_request_task(&[reopened, cancelled], "", "worker-a", None)
            .map(|task| task.id.as_str()),
        Some("cas-aaaa")
    );
}
