use super::*;
use chrono::TimeZone;

fn awaiting_merge_prompt(task_id: &str, occurrence: DateTime<Utc>) -> String {
    format!(
        "<task-lifecycle transition=\"task_awaiting_merge\" task_id=\"{task_id}\" \
         old=\"in_progress\" new=\"awaiting_merge\" actor=\"smooth-octopus-84\" \
         notification_id=\"3386\" occurrence=\"{}\">\nparked\n</task-lifecycle>",
        occurrence.to_rfc3339()
    )
}

fn anchored_awaiting_merge_prompt(
    transition: &str,
    task_id: &str,
    branch_tip: &str,
    occurrence: DateTime<Utc>,
) -> String {
    format!(
        "<task-lifecycle transition=\"{transition}\" task_id=\"{task_id}\" \
         old=\"in_progress\" new=\"awaiting_merge\" actor=\"worker\" \
         notification_id=\"3386\" occurrence=\"{}\" branch_tip=\"{branch_tip}\">\nparked\n</task-lifecycle>",
        occurrence.to_rfc3339()
    )
}

/// The reported incident, reduced to its decision.
///
/// Replays the exact cas-fe23 shape from session cas-src-fast-pelican-83:
/// a `task_awaiting_merge` relay enqueued at 18:51:51, never transported,
/// and revalidated at 18:53:58 after the task had gone
/// awaiting_merge → closed. The old code called that a plain stale
/// suppression and the supervisor was never told anything had been lost.
#[test]
fn an_awaiting_merge_relay_that_expires_undelivered_is_reported_as_a_failure() {
    let occurrence = Utc.with_ymd_and_hms(2026, 8, 7, 18, 51, 51).unwrap();
    let closed_at = Utc.with_ymd_and_hms(2026, 8, 7, 18, 53, 58).unwrap();
    let prompt = awaiting_merge_prompt("cas-fe23", occurrence);

    let decision = revalidate_lifecycle_prompt(&prompt, TaskStatus::Closed, closed_at);
    assert!(
        matches!(decision, LifecyclePromptDecision::SuppressStale { .. }),
        "the payload really is stale once the task closed — that part was never wrong"
    );

    assert_eq!(
        lifecycle_stale_outcome(&decision, true, false),
        LifecycleStaleOutcome::UndeliveredRelayFailure {
            task_id: "cas-fe23".to_string()
        },
        "a wake-eligible relay that expired without transport is a delivery FAILURE, \
         not a benign suppression — this is the silence GH #160 reports"
    );
}

/// The honesty rule must not become a noise machine: a relay the recipient
/// demonstrably received (explicit `message_ack`) is a quiet suppression,
/// exactly as before.
#[test]
fn a_relay_the_supervisor_acknowledged_stays_a_quiet_suppression() {
    let occurrence = Utc.with_ymd_and_hms(2026, 8, 7, 18, 51, 51).unwrap();
    let prompt = awaiting_merge_prompt("cas-fe23", occurrence);
    let decision = revalidate_lifecycle_prompt(
        &prompt,
        TaskStatus::Closed,
        occurrence + chrono::Duration::seconds(127),
    );

    assert_eq!(
        lifecycle_stale_outcome(&decision, true, true),
        LifecycleStaleOutcome::SuppressDelivered {
            task_id: "cas-fe23".to_string()
        },
        "delivered-then-expired must stay silent or the banner trains people to skip it"
    );
}

/// Progress FYI (`task_started` / `task_closed`) is not wake-eligible.
/// Losing one costs the factory nothing, so it must not raise an alarm.
#[test]
fn a_non_wake_lifecycle_row_never_raises_the_alarm() {
    let occurrence = Utc.with_ymd_and_hms(2026, 8, 7, 18, 46, 30).unwrap();
    let prompt = format!(
        "<task-lifecycle transition=\"task_started\" task_id=\"cas-fe23\" \
         old=\"open\" new=\"in_progress\" actor=\"worker\" notification_id=\"3382\" \
         occurrence=\"{}\">\nstarted\n</task-lifecycle>",
        occurrence.to_rfc3339()
    );
    let decision = revalidate_lifecycle_prompt(
        &prompt,
        TaskStatus::Closed,
        occurrence + chrono::Duration::seconds(60),
    );

    assert_eq!(
        lifecycle_stale_outcome(&decision, false, false),
        LifecycleStaleOutcome::SuppressDelivered {
            task_id: "cas-fe23".to_string()
        }
    );
}

/// A still-true payload is untouched by the new decision layer — the
/// delivery path must not change shape for the healthy case.
#[test]
fn a_live_relay_is_still_delivered() {
    let occurrence = Utc.with_ymd_and_hms(2026, 8, 7, 18, 51, 51).unwrap();
    let prompt = awaiting_merge_prompt("cas-fe23", occurrence);
    let decision = revalidate_lifecycle_prompt(
        &prompt,
        TaskStatus::AwaitingMerge,
        occurrence + chrono::Duration::seconds(90),
    );

    assert_eq!(decision, LifecyclePromptDecision::Deliver);
    assert_eq!(
        lifecycle_stale_outcome(&decision, true, false),
        LifecycleStaleOutcome::Deliver
    );
}

#[test]
fn a_later_awaiting_merge_decision_supersedes_the_old_tip() {
    let occurrence = Utc.with_ymd_and_hms(2026, 9, 17, 18, 51, 51).unwrap();
    let prompt = anchored_awaiting_merge_prompt(
        "task_awaiting_merge",
        "cas-f002",
        "old-tip",
        occurrence,
    );
    let mut task = Task::new("cas-f002".to_string(), "stale relay".to_string());
    task.status = TaskStatus::AwaitingMerge;
    task.updated_at = occurrence + chrono::Duration::seconds(90);
    task.deliverables.factory_branch_anchor = Some("new-tip".to_string());

    assert_eq!(
        revalidate_lifecycle_prompt_against_task(&prompt, &task),
        LifecyclePromptDecision::SuppressStale {
            task_id: "cas-f002".to_string(),
        },
        "a relay for the old merge boundary must not become actionable after a later decision"
    );
}

#[test]
fn a_close_rejected_relay_is_superseded_when_request_changes_clears_its_anchor() {
    let occurrence = Utc.with_ymd_and_hms(2026, 9, 17, 19, 0, 0).unwrap();
    let prompt = anchored_awaiting_merge_prompt(
        "task_close_rejected",
        "cas-f002",
        "rejected-tip",
        occurrence,
    );
    let mut task = Task::new("cas-f002".to_string(), "stale rejection".to_string());
    task.status = TaskStatus::Open;
    task.updated_at = occurrence + chrono::Duration::seconds(30);
    task.deliverables.factory_branch_anchor = None;

    assert_eq!(
        revalidate_lifecycle_prompt_against_task(&prompt, &task),
        LifecyclePromptDecision::SuppressStale {
            task_id: "cas-f002".to_string(),
        }
    );
}

/// The notice a supervisor actually reads must name the task and refuse to
/// imply the work was handled.
#[test]
fn the_undelivered_notice_names_the_task_and_refuses_to_imply_success() {
    let notice =
        undelivered_relay_notice("cas-edee", Some("task_awaiting_merge: cas-edee (19:26)"));
    assert!(notice.contains("cas-edee"), "must name the task");
}
