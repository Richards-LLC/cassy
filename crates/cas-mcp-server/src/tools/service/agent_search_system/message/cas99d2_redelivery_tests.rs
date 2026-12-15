use super::{
    INBOX_REDELIVERY_MARKER, INBOX_REPLAY_AFTER_SECS, InboxRedelivery, inbox_redelivery_decision,
    inbox_row_is_stale_replay,
};
use crate::prompt_revalidation::assignment_solicited_task_id;

/// The literal text of notification 7112 (supervisor hand-written dispatch).
#[test]
fn the_real_7112_assignment_names_its_solicited_task() {
    let prompt = "You are assigned task cas-7587 (P2 bug, epic cas-b0c7). Run \
                      `mcp__cas__task action=show id=cas-7587` then \
                      `mcp__cas__task action=start id=cas-7587`.\n\nScope: GH #122 …";
    assert_eq!(
        assignment_solicited_task_id(prompt).as_deref(),
        Some("cas-7587")
    );
}

/// The director's generated assignment prompt shape.
#[test]
fn the_generated_assignment_prompt_names_its_solicited_task() {
    let prompt = "You have been assigned a new task:\n\
                      Task ID: cas-99d2\n\
                      Title: Message confirmation truth\n\n\
                      Start working: mcp__cas__task action=start id=cas-99d2";
    assert_eq!(
        assignment_solicited_task_id(prompt).as_deref(),
        Some("cas-99d2")
    );
}

/// A message that merely mentions a task id is not an assignment. Treating
/// it as one would let unrelated task progress silence real instructions.
#[test]
fn non_assignment_messages_solicit_nothing() {
    for prompt in [
        "factory/fierce-crow-25 is merged into the epic branch. Re-run close for cas-bcfb.",
        "status on cas-7587? your last note was 20 minutes ago",
        "Reviewed the diff for cas-7587 myself — nice work.",
        "stand down and shut down cleanly",
    ] {
        assert_eq!(
            assignment_solicited_task_id(prompt),
            None,
            "must not be read as an assignment: {prompt}"
        );
    }
}

/// An assignment phrase with no task-shaped id yields nothing rather than
/// a bogus id that would be looked up and (not) found.
#[test]
fn an_assignment_without_a_task_id_solicits_nothing() {
    assert_eq!(
        assignment_solicited_task_id("You have been assigned a new task, details to follow"),
        None
    );
}

#[test]
fn redelivery_decision_covers_the_three_cases() {
    assert_eq!(
        inbox_redelivery_decision(false, false),
        InboxRedelivery::FirstDelivery
    );
    assert_eq!(
        inbox_redelivery_decision(true, false),
        InboxRedelivery::MarkRedelivery,
        "a repeat with no consumption evidence is still delivered, but marked"
    );
    assert_eq!(
        inbox_redelivery_decision(true, true),
        InboxRedelivery::WithholdConsumed,
        "GH #127: delivered once AND the solicited action happened"
    );
    assert_eq!(
        inbox_redelivery_decision(false, true),
        InboxRedelivery::FirstDelivery,
        "a row never handed to a transport must be delivered even if the task \
             happens to have moved — the recipient has provably not seen this text"
    );
}

#[test]
fn a_delivery_older_than_the_replay_window_is_listed_not_replayed_cas_098d() {
    let now = chrono::Utc::now();
    let long_ago = Some(now - chrono::Duration::minutes(40));
    assert!(
        !inbox_row_is_stale_replay(None, true, now),
        "never delivered is new mail"
    );
    assert!(
        !inbox_row_is_stale_replay(Some(now - chrono::Duration::seconds(4)), true, now),
        "the delivery a wake just named is handed over in full"
    );
    assert!(
        !inbox_row_is_stale_replay(
            Some(now - chrono::Duration::seconds(INBOX_REPLAY_AFTER_SECS)),
            true,
            now
        ),
        "the window's edge still counts as recent"
    );
    assert!(inbox_row_is_stale_replay(long_ago, true, now));
    assert!(
        !inbox_row_is_stale_replay(long_ago, false, now),
        "an old delivery the recipient never demonstrably had may be a dropped one (GH #155): replay it"
    );
}

/// The marker must match the token the daemon's teams-inbox writer already
/// recognises as an intentional redelivery, so the two channels agree.
#[test]
// pin: The inbox producer and teams redelivery consumer exchange this exact wire token.
fn the_marker_matches_the_teams_inbox_redelivery_token() {
    assert_eq!(INBOX_REDELIVERY_MARKER, "[redelivery]");
}
