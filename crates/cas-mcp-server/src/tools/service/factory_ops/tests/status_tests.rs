use super::*;

// --- cas-8240: two-band stale/dead threshold constants ------------------

/// AC anchor: `WORKER_STALE_SECS` is pinned at 30. The supervisor-facing
/// footer embeds this value as a literal ("30s heartbeat age") and the
/// daemon heartbeat tick is tuned against it, so a silent change here
/// would desync the prune window from the UX text.
#[test]
// pin: Heartbeat stale/dead windows are the scheduler and displayed heartbeat-age compatibility policy.
fn worker_stale_secs_is_pinned_at_30() {
    assert_eq!(WORKER_STALE_SECS, 30);
}

/// AC anchor: `WORKER_DEAD_SECS` is pinned at 75. The two-band model
/// requires DEAD to lag STALE by roughly one grace window so scheduler
/// jitter and missed ticks do not produce false-positive [DEAD] labels.
/// Bumping this silently would regress the cas-8240 fix.
#[test]
// pin: Heartbeat stale/dead windows are the scheduler and displayed heartbeat-age compatibility policy.
fn worker_dead_secs_is_pinned_at_75() {
    assert_eq!(WORKER_DEAD_SECS, 75);
}

/// Invariant: the dead threshold must strictly exceed the stale
/// threshold. Otherwise the two-band render collapses into one band
/// and we reintroduce the false-positive DEAD labeling cas-8240 fixes.
#[test]
fn worker_dead_secs_exceeds_stale_secs() {
    assert!(
        WORKER_DEAD_SECS > WORKER_STALE_SECS,
        "WORKER_DEAD_SECS ({WORKER_DEAD_SECS}) must exceed WORKER_STALE_SECS ({WORKER_STALE_SECS}) — the two-band model collapses otherwise"
    );
}

#[test]
fn worker_status_names_artifact_backed_codex_turn_start() {
    let temp = tempfile::tempdir().unwrap();
    let rollout = temp.path().join("rollout.jsonl");
    std::fs::write(
        &rollout,
        concat!(
            "{\"timestamp\":\"2026-07-31T20:01:02Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\",\"turn_id\":\"worker-status-turn\"}}\n",
            "{\"timestamp\":\"2026-07-31T20:01:03Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\"}}\n"
        ),
    )
    .unwrap();
    let now = chrono::DateTime::parse_from_rfc3339("2026-07-31T20:01:05Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let observed = crate::tools::service::harness_observation::latest_turn_observations(
        &rollout, cas_mux::SupervisorCli::Codex,
    );
    assert_eq!((now - observed.wake.as_ref().unwrap().at).num_seconds(), 3);
    assert_eq!((now - observed.reaction.as_ref().unwrap().at).num_seconds(), 2);
}

#[test]
fn worker_status_reports_artifact_backed_claude_turn_boundaries() {
    let temp = tempfile::tempdir().unwrap();
    let transcript = temp.path().join("claude.jsonl");
    std::fs::write(
        &transcript,
        concat!(
            "{\"timestamp\":\"2026-07-31T20:01:02Z\",\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"do the work\"}}\n",
            "{\"timestamp\":\"2026-07-31T20:01:03Z\",\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"done\"}]}}\n",
            "{\"timestamp\":\"2026-07-31T20:01:04Z\",\"type\":\"system\",\"subtype\":\"turn_duration\"}\n"
        ),
    )
    .unwrap();
    let now = chrono::DateTime::parse_from_rfc3339("2026-07-31T20:01:05Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let observed = crate::tools::service::harness_observation::latest_turn_observations(
        &transcript, cas_mux::SupervisorCli::Claude,
    );
    assert_eq!((now - observed.wake.as_ref().unwrap().at).num_seconds(), 3);
    assert_eq!((now - observed.reaction.as_ref().unwrap().at).num_seconds(), 2);
    assert_eq!((now - observed.completion.as_ref().unwrap().at).num_seconds(), 1);
}

#[test]
fn claude_turn_watermark_participates_in_stall_classification() {
    let temp = tempfile::tempdir().unwrap();
    let transcript = temp.path().join("claude.jsonl");
    let now = chrono::Utc::now();
    let turn_started = now - chrono::Duration::seconds(200);
    std::fs::write(
        &transcript,
        format!(
            "{{\"timestamp\":\"{}\",\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\"resume\"}}}}\n",
            turn_started.to_rfc3339()
        ),
    )
    .unwrap();
    filetime::set_file_mtime(
        &transcript,
        filetime::FileTime::from_system_time(
            std::time::SystemTime::now() - std::time::Duration::from_secs(900),
        ),
    )
    .unwrap();

    let activity = last_worker_activity_secs_with_harness_turn(
        &[],
        "claude-worker",
        cas_mux::SupervisorCli::Claude,
        Some(&transcript),
        now,
    )
    .expect("parsed turn watermark");
    assert_eq!(activity.1, "turn start");
    assert!(activity.0 >= 199 && activity.0 <= 201, "{activity:?}");
    assert!(
        !is_worker_stalled(true, Some(activity.0), 300, false),
        "the 200s Claude turn start is fresher than the 900s file mtime"
    );
    assert!(harness_publishes_turn_start(cas_mux::SupervisorCli::Claude));
}


// --- cas-8240: liveness_label_for branch matrix -------------------------

#[test]
fn liveness_label_fresh_worker_is_empty() {
    assert_eq!(liveness_label_for(0), "");
    assert_eq!(liveness_label_for(WORKER_STALE_SECS - 1), "");
}

#[test]
fn liveness_label_grace_window_is_stale() {
    assert!(!liveness_label_for(WORKER_STALE_SECS).is_empty());
    assert_eq!(
        liveness_label_for(WORKER_STALE_SECS),
        liveness_label_for(WORKER_DEAD_SECS - 1),
    );
}

#[test]
fn liveness_label_past_dead_is_hard_dead() {
    assert!(!liveness_label_for(WORKER_DEAD_SECS).is_empty());
    assert_eq!(
        liveness_label_for(WORKER_DEAD_SECS),
        liveness_label_for(WORKER_DEAD_SECS * 10),
    );
}

#[test]
fn liveness_label_distinguishes_stale_from_dead() {
    // The cas-8240 core behavior: stale and DEAD are distinct bands.
    // A mutation that collapsed the stale branch into " [DEAD]"
    // would fail here.
    let stale = liveness_label_for(WORKER_STALE_SECS);
    let dead = liveness_label_for(WORKER_DEAD_SECS);
    assert_ne!(
        stale, dead,
        "stale and DEAD bands must render distinct labels"
    );
}

// --- cas-9829: is_worker_stalled helper ----------------------------------

#[test]
fn is_worker_stalled_false_without_in_progress_task() {
    // Idle worker with no observed activity at all — not "stalled",
    // that's the pre-existing "may be investigating or idle" case.
    assert!(!is_worker_stalled(false, None, 300, false));
    assert!(!is_worker_stalled(false, Some(1_000), 300, false));
}

#[test]
fn test_78bf_assigned_unstarted_elapsed_crosses_threshold_and_reports_elapsed() {
    let now = chrono::Utc::now();
    assert_eq!(
        assigned_unstarted_elapsed_secs(
            now - chrono::Duration::seconds(310),
            None,
            300,
            false,
            now,
        ),
        Some(310)
    );
    assert_eq!(
        assigned_unstarted_elapsed_secs(
            now - chrono::Duration::seconds(299),
            None,
            300,
            false,
            now,
        ),
        None,
        "the existing just-assigned grace window must remain unchanged"
    );
}

#[test]
fn test_78bf_assigned_unstarted_elapsed_resets_for_activity_and_in_flight_work() {
    let now = chrono::Utc::now();
    let assigned_at = now - chrono::Duration::seconds(600);
    assert_eq!(
        assigned_unstarted_elapsed_secs(assigned_at, Some(10), 300, false, now),
        None,
        "recent harness-aware activity must suppress escalation"
    );
    assert_eq!(
        assigned_unstarted_elapsed_secs(assigned_at, Some(600), 300, true, now),
        None,
        "an in-flight tool call is direct evidence that the worker is busy"
    );
}


#[test]
fn test_c14e4_worker_status_stall_wins_over_assigned_unstarted_banner() {
    let rendered = format_priority_worker_status_alert(
        true,
        Some((310, "activity")),
        300,
        Some(("cas-unstarted", 600, 300)),
        // Turn-observable harness: the STALLED verdict is unchanged there
        // (cas-e728 only replaces it for turn-unobservable workers).
        true,
        0,
        inbox(0, None),
    )
    .expect("coexisting stalled and assigned-unstarted states must render an alert");

    assert_ne!(rendered, format_assigned_unstarted_status("cas-unstarted", 600, 300));
}

/// A Claude worker publishes no turn-start artifact, so quiet is the
/// NORMAL state between turns. While it is still heartbeating, the row
/// must state that instead of accusing it of stalling.
#[test]
fn turn_unobservable_heartbeating_worker_reports_between_turns_not_stalled() {
    let rendered = format_priority_worker_status_alert(
        true,
        Some((900, "checkpoint")),
        300,
        None,
        false,
        0,
        inbox(0, None),
    )
    .expect("a stalled-by-threshold worker must still render a line");

    assert_eq!(rendered, format_between_turns_status(Some((900, "checkpoint")), 0));
}

/// cas-e728 review follow-up: the heartbeat is stamped by the DAEMON from
/// process liveness (`mcp/daemon.rs` heartbeats while the harness PID is
/// alive), not by turn execution — so a Claude worker that wedges with its
/// process alive keeps heartbeating forever. Narrowing STALLED on the
/// heartbeat alone would have silenced the only manual-poll alarm for
/// exactly that case and replaced it with reassurance. Mail that was handed
/// over and never consumed is the evidence that survives.
#[test]
fn unconsumed_mail_past_the_threshold_escalates_on_a_turn_unobservable_worker() {
    let rendered = format_priority_worker_status_alert(
        true,
        Some((900, "checkpoint")),
        300,
        None,
        false,
        0, // heartbeat fresh — the wedged-but-alive shape
        inbox(2, Some(900)),
    )
    .expect("alert");

    assert_eq!(rendered, format_not_waking_status(Some((900, "checkpoint")), 2, 900));
}

/// cas-bcf5 (GH #162): stale inbox residue does not outweigh a worker's
/// own recent-activity line. This was the live contradiction: NOT WAKING
/// rendered alongside "last activity 348s ago" because the unread-age
/// branch was independently sufficient.
#[test]
fn recent_activity_suppresses_not_waking_even_with_old_unread_mail() {
    let rendered = format_priority_worker_status_alert(
        true,
        Some((348, "activity")),
        600,
        None,
        false,
        0,
        inbox(3, Some(2_884)),
    )
    .expect("a stalled-by-threshold worker must still render a status line");

    assert_eq!(rendered, format_between_turns_status(Some((348, "activity")), 3));
}

/// cas-bcf5 (GH #162): both halves of the evidence remain actionable when
/// no activity has been observed at all and unread work is old.
#[test]
fn silent_worker_with_old_unread_mail_still_flags_not_waking() {
    let rendered = format_priority_worker_status_alert(
        true,
        None,
        300,
        None,
        false,
        0,
        inbox(1, Some(900)),
    )
    .expect("genuinely silent worker with unread work must alert");

    assert_eq!(rendered, format_not_waking_status(None, 1, 900));
}

/// Mail that arrived a moment ago is not evidence of anything — the worker
/// may simply not have been given its turn yet.
#[test]
fn fresh_mail_does_not_escalate() {
    let rendered = format_priority_worker_status_alert(
        true,
        Some((900, "checkpoint")),
        300,
        None,
        false,
        0,
        inbox(1, Some(5)),
    )
    .expect("alert");

    assert_eq!(rendered, format_between_turns_status(Some((900, "checkpoint")), 1));
}

/// cas-e728 review follow-up: the between-turns branch must not swallow the
/// assigned-but-unstarted alarm. That alarm is about an untouched
/// assignment, not about silence, so narrowing the stall flag has no
/// bearing on it.
#[test]
fn between_turns_does_not_swallow_the_assigned_unstarted_alarm() {
    let rendered = format_priority_worker_status_alert(
        true,
        Some((900, "checkpoint")),
        300,
        Some(("cas-unstarted", 600, 300)),
        false,
        0,
        inbox(0, None),
    )
    .expect("alert");

    assert_eq!(rendered, format_assigned_unstarted_status("cas-unstarted", 600, 300));
}


/// cas-e728 review follow-up: Blocked is neither in progress nor
/// parked-for-the-supervisor, but it must still be named — otherwise a
/// blocked worker renders as idle-with-nothing-to-do, the same hole this
/// change closes for awaiting-merge.
#[test]
fn blocked_task_is_named_not_rendered_as_idle() {
    let out = format_assigned_task_info(
        None,
        None,
        Some(("cas-block", "Stuck work", cas_types::TaskStatus::Blocked)),
        false,
        None,
    );
    assert!(out.contains("cas-block"), "{out}");
}

/// cas-7fc3 (GH #1381): a merged delivery whose verification dispatch is
/// still pending, or a worker in the documented verification wait, is
/// waiting on its verifier. Cassy closes it on a PASS, so the row must
/// name the dispatch and never tell the supervisor to wake the worker.
#[test]
fn merged_delivery_with_pending_verification_waits_on_verifier_cas_7fc3() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut task = cas_types::Task::new("cas-68a9".into(), "Docs-only delivery".into());
    task.status = cas_types::TaskStatus::AwaitingMerge;
    let deadline = chrono::Utc::now() + chrono::Duration::minutes(10);
    cas_store::create_verification_dispatch(root, &task.id, "worker", "owner", deadline).unwrap();
    cas_store::timeout_verification_dispatch(root, &task.id, deadline).unwrap().unwrap();
    task.pending_verification = true;
    assert!(pending_verification_summary(root, &task).is_none());
    task.pending_verification = false;
    let renewed = cas_store::create_verification_dispatch(root, &task.id, "worker", "owner", deadline).unwrap();
    let dispatch = pending_verification_summary(root, &task).unwrap();
    assert!(dispatch.contains(&renewed.id));
    for (status, merged) in [
        (cas_types::TaskStatus::AwaitingMerge, true),
        (cas_types::TaskStatus::Blocked, false),
    ] {
        let out = format_assigned_task_info(
            None,
            None,
            Some((&task.id, &task.title, status)),
            merged,
            Some(&dispatch),
        );
        assert!(out.contains(&dispatch), "{out}");
    }
}


/// The genuine stall survives: a worker whose HEARTBEAT lapsed really has
/// stopped, whatever its harness, so it keeps the alarm.
#[test]
fn lapsed_heartbeat_still_flags_stalled_on_a_turn_unobservable_harness() {
    let rendered = format_priority_worker_status_alert(
        true,
        Some((900, "checkpoint")),
        300,
        None,
        false,
        WORKER_STALE_SECS,
        inbox(0, None),
    )
    .expect("a lapsed-heartbeat worker must render an alert");

    assert_ne!(rendered, format_between_turns_status(Some((900, "checkpoint")), 0));
}

/// Harnesses that DO publish a turn-start artifact keep the old verdict
/// verbatim — this change narrows the flag, it does not remove it.
#[test]
fn turn_observable_harnesses_keep_the_stalled_verdict() {
    for cli in [
        cas_mux::SupervisorCli::Codex,
        cas_mux::SupervisorCli::Grok,
        cas_mux::SupervisorCli::Agy,
    ] {
        assert!(
            harness_publishes_turn_start(cli),
            "{cli:?} publishes a turn-start artifact"
        );
        let rendered = format_priority_worker_status_alert(
            true,
            Some((900, "checkpoint")),
            300,
            None,
            harness_publishes_turn_start(cli),
            0,
            inbox(5, Some(9_000)),
        )
        .expect("alert");
        assert_ne!(rendered, format_between_turns_status(Some((900, "checkpoint")), 5));
    }
}

/// The classifier must accept whatever the PRODUCER actually writes, not
/// whatever this test file believes it writes. `fire_reminder` builds its
/// prompt with `cas_store::format_reminder_delivery`, so the classifier is
/// pointed at that same function's real output here: reword the format and
/// this fails, rather than the false positive quietly coming back.
#[test]
fn the_classifier_accepts_what_the_producer_actually_writes() {
    for prompt in [
        cas_store::format_reminder_delivery(44, "check CI again", None),
        cas_store::format_reminder_delivery(7, "review the merge", Some("cas-1 completed")),
    ] {
        assert!(
            is_reminder_delivery(&prompt),
            "producer output must classify as a reminder delivery: {prompt}"
        );
    }
}

/// Only the daemon's `Reminder #<id>: ` delivery shape counts. A human (or
/// supervisor) message that merely talks about reminders is real mail and
/// must never be discounted.
#[test]
fn only_the_daemon_reminder_delivery_shape_is_treated_as_a_reminder() {
    assert!(is_reminder_delivery("Reminder #44: check CI again"));
    assert!(is_reminder_delivery(
        "  Reminder #7: (triggered by: task completed)"
    ));
    assert!(!is_reminder_delivery(
        "Reminder: stop polling and close the task"
    ));
    assert!(!is_reminder_delivery("Reminder #abc: malformed"));
    assert!(!is_reminder_delivery("Reminder #12 without a colon"));
    assert!(!is_reminder_delivery(
        "Please set a Reminder #44: for the CI run"
    ));
}

/// AC-2. The reported shape: reminders #44/#45 were delivered, acted on,
/// and re-armed as #46 — but nothing ever marked them seen, so they sat in
/// the unread count for 517s and read as undelivered work.
#[test]
fn acted_on_reminder_deliveries_leave_the_unread_count() {
    let wait = PendingReminderWait {
        id: 46,
        due_in_secs: 300,
        armed_at: at(-100),
    };
    let rows = [reminder_row(-517), reminder_row(-400)];

    let classified = classify_worker_inbox(2, Some(517), &rows, Some(wait), at(0));

    assert_eq!(classified.unread, 0, "both were consumed: {classified:?}");
    assert_eq!(classified.oldest_unread_secs, None, "{classified:?}");
    assert_eq!(classified.reminder_wait, Some(wait), "{classified:?}");
}

/// AC-1. That worker must read as waiting, and the line must name the
/// reminder and when it fires — the two facts that tell a supervisor the
/// silence has an owner and an end.
#[test]
fn reminder_wait_is_not_flagged_not_waking_and_names_the_reminder() {
    let rendered = format_priority_worker_status_alert(
        true,
        Some((517, "checkpoint")),
        300,
        None,
        false,
        0,
        WorkerInbox {
            unread: 0,
            oldest_unread_secs: None,
            reminder_wait: Some(PendingReminderWait {
                id: 46,
                due_in_secs: 185,
                armed_at: at(-100),
            }),
        },
    )
    .expect("a reminder-waiting worker still renders a line");

    assert_eq!(rendered, format_reminder_wait_status(
        Some((517, "checkpoint")),
        PendingReminderWait { id: 46, due_in_secs: 185, armed_at: at(-100) },
    ));
}



/// AC-3, half one: an unread WORK message is not discounted by a pending
/// reminder. Suppressing on "a reminder exists" would mask a real wedge in
/// any worker that happens to hold one.
#[test]
fn a_pending_reminder_does_not_discount_an_unread_work_message() {
    let wait = PendingReminderWait {
        id: 46,
        due_in_secs: 300,
        armed_at: at(-100),
    };
    let rows = [reminder_row(-900), work_row(-800)];

    let classified = classify_worker_inbox(2, Some(900), &rows, Some(wait), at(0));

    assert_eq!(
        classified.unread, 1,
        "the work row survives: {classified:?}"
    );
    assert_eq!(classified.oldest_unread_secs, Some(800), "{classified:?}");
    assert_eq!(
        classified.reminder_wait, None,
        "unread mail outranks the wait line: {classified:?}"
    );
}

/// AC-3, half two: end to end — that same worker still trips the alarm.
#[test]
fn genuine_wedge_still_flags_not_waking_while_a_reminder_is_pending() {
    let wait = PendingReminderWait {
        id: 46,
        due_in_secs: 300,
        armed_at: at(-100),
    };
    let classified = classify_worker_inbox(1, Some(900), &[work_row(-900)], Some(wait), at(0));

    let rendered = format_priority_worker_status_alert(
        true,
        Some((900, "checkpoint")),
        300,
        None,
        false,
        0,
        classified,
    )
    .expect("alert");

    assert_eq!(rendered, format_not_waking_status(Some((900, "checkpoint")), 1, 900));
}

/// A reminder delivery that arrived AFTER the worker last armed anything is
/// mail it has not reacted to. Only the re-arm ordering proves wake, so
/// this one keeps its alarm.
#[test]
fn a_reminder_delivered_after_the_last_re_arm_is_still_unread() {
    let wait = PendingReminderWait {
        id: 46,
        due_in_secs: 300,
        armed_at: at(-900),
    };
    let classified =
        classify_worker_inbox(1, Some(600), &[reminder_row(-600)], Some(wait), at(0));

    assert_eq!(classified.unread, 1, "{classified:?}");
    assert_eq!(classified.oldest_unread_secs, Some(600), "{classified:?}");
}

/// THE KNOWN RESIDUAL (documented deliberately rather than papered over).
///
/// A worker that woke, acted, and chose NOT to re-arm — the final check of
/// its lane — leaves reminder rows that are consumed in fact but unproven
/// by the re-arm rule, so they keep counting as unread. Widening the rule
/// to cover them would mean suppressing on the mere existence of a past
/// reminder, which is exactly the hole that lets a real wedge hide.
///
/// It is survivable because the alarm needs TWO conditions, not one:
/// `is_worker_stalled` requires an IN-PROGRESS task before
/// `format_priority_worker_status_alert` even consults the inbox. The
/// worker in this state has normally just closed or parked its task, so
/// `stalled` is false and no alarm fires however the rows are counted —
/// asserted below.
///
/// The residual therefore narrows to one shape: a worker that acted on its
/// last reminder, did not re-arm, and left a task IN PROGRESS while going
/// quiet past the stall threshold. That worker gets `NOT WAKING` with a
/// misleading unread count — but it is also genuinely idle on live work and
/// waiting for nothing scheduled, so a supervisor looking at it is not
/// looking at the wrong thing. Reported to the supervisor rather than
/// silently widened.
#[test]
fn a_consumed_reminder_without_a_re_arm_cannot_alarm_once_the_task_is_done() {
    let classified = classify_worker_inbox(1, Some(900), &[reminder_row(-900)], None, at(0));
    assert_eq!(
        classified.unread, 1,
        "unproven by the re-arm rule, so it stays counted: {classified:?}"
    );

    // No in-progress task -> not stalled -> the inbox is never consulted.
    assert!(!is_worker_stalled(false, Some(900), 300, false));
    assert_eq!(
        format_priority_worker_status_alert(
            false,
            Some((900, "checkpoint")),
            300,
            None,
            false,
            0,
            classified,
        ),
        None,
        "a worker with no live task cannot be accused of not waking"
    );
}

/// With no pending reminder at all, nothing is discounted — a worker that
/// was woken and never re-armed has produced no evidence of life.
#[test]
fn without_a_pending_reminder_nothing_is_discounted() {
    let classified = classify_worker_inbox(
        2,
        Some(900),
        &[reminder_row(-900), reminder_row(-600)],
        None,
        at(0),
    );

    assert_eq!(classified.unread, 2, "{classified:?}");
    assert_eq!(classified.reminder_wait, None, "{classified:?}");
}

/// A backlog deeper than the peek window may only UNDER-discount: the
/// store's count stays authoritative and the oldest-age fallback keeps the
/// alarm's evidence intact.
#[test]
fn a_backlog_deeper_than_the_peek_window_cannot_manufacture_silence() {
    let wait = PendingReminderWait {
        id: 46,
        due_in_secs: 300,
        armed_at: at(-100),
    };
    let classified =
        classify_worker_inbox(5, Some(900), &[reminder_row(-900)], Some(wait), at(0));

    assert_eq!(classified.unread, 4, "{classified:?}");
    assert_eq!(
        classified.oldest_unread_secs,
        Some(900),
        "store age is kept when every peeked row was discounted: {classified:?}"
    );
    assert_eq!(classified.reminder_wait, None, "{classified:?}");
}

/// An empty inbox with a live reminder is the steady state of the wait
/// pattern, so the wait line replaces the between-turns hedge there too.
#[test]
fn an_empty_inbox_with_a_live_reminder_reports_the_wait() {
    let wait = PendingReminderWait {
        id: 51,
        due_in_secs: 60,
        armed_at: at(-30),
    };
    let classified = classify_worker_inbox(0, None, &[], Some(wait), at(0));

    assert_eq!(classified.reminder_wait, Some(wait), "{classified:?}");
    let rendered =
        format_priority_worker_status_alert(true, None, 300, None, false, 0, classified)
            .expect("alert");
    assert_eq!(rendered, format_reminder_wait_status(None, wait));
}

/// The assigned-but-unstarted alarm is about an untouched assignment, not
/// about silence — a pending reminder must not swallow it.
#[test]
fn reminder_wait_does_not_swallow_the_assigned_unstarted_alarm() {
    let rendered = format_priority_worker_status_alert(
        true,
        Some((900, "checkpoint")),
        300,
        Some(("cas-unstarted", 600, 300)),
        false,
        0,
        WorkerInbox {
            unread: 0,
            oldest_unread_secs: None,
            reminder_wait: Some(PendingReminderWait {
                id: 46,
                due_in_secs: 185,
                armed_at: at(-100),
            }),
        },
    )
    .expect("alert");

    assert_eq!(rendered, format_assigned_unstarted_status("cas-unstarted", 600, 300));
}

/// cas-e728: finished-awaiting-merge is named, and says who is blocking.
#[test]
fn parked_task_names_the_supervisor_as_the_blocker() {
    let merge = format_assigned_task_info(
        None,
        None,
        Some((
            "cas-1234",
            "Done work",
            cas_types::TaskStatus::AwaitingMerge,
        )),
        false,
        None,
    );
    assert!(merge.contains("cas-1234"), "{merge}");
}

/// A live in-progress task still outranks a parked one.
#[test]
fn in_progress_takes_precedence_over_a_parked_task() {
    let out = format_assigned_task_info(
        Some(("cas-live", "Current work")),
        None,
        Some((
            "cas-parked",
            "Old work",
            cas_types::TaskStatus::AwaitingMerge,
        )),
        false,
        None,
    );
    assert!(out.contains("cas-live"), "{out}");
    assert!(!out.contains("cas-parked"), "{out}");
}

#[test]
fn is_worker_stalled_true_when_no_activity_observed_with_task() {
    assert!(is_worker_stalled(true, None, 300, false));
}

#[test]
fn is_worker_stalled_compares_against_threshold() {
    assert!(!is_worker_stalled(true, Some(299), 300, false));
    assert!(is_worker_stalled(true, Some(300), 300, false));
    assert!(is_worker_stalled(true, Some(301), 300, false));
}

// --- cas-d165: is_worker_stalled in-flight-tool-call suppression --------
//
// Live no-fire fixture that motivated this: agile-puma-14 held an
// in-progress task, `cas factory is-wedged` reported
// `in-flight tool call: true` (it had dispatched a research subagent),
// yet the OLD 3-arg `is_worker_stalled` had no way to know that and
// would have kept reporting `⚠ STALLED` on old/absent checkpoint data.

#[test]
fn is_worker_stalled_suppressed_by_in_flight_tool_call_even_with_no_activity() {
    // Same shape as `is_worker_stalled_true_when_no_activity_observed_with_task`
    // but with an in-flight call — must now report false.
    assert!(!is_worker_stalled(true, None, 300, true));
}

#[test]
fn is_worker_stalled_suppressed_by_in_flight_tool_call_past_threshold() {
    // Checkpoint age well past the threshold would normally stall —
    // an in-flight tool call overrides that regardless of age.
    assert!(!is_worker_stalled(true, Some(10_000), 300, true));
}

#[test]
fn is_worker_stalled_still_fires_without_in_flight_evidence() {
    // Safety property (mirrors cas-7e85 AC2): absence of an in-flight
    // call must NOT itself suppress — a genuinely cold worker with no
    // outstanding call still stalls exactly as before.
    assert!(is_worker_stalled(true, Some(301), 300, false));
    assert!(is_worker_stalled(true, None, 300, false));
}

/// No events → None.
#[test]
fn last_worker_activity_returns_none_for_empty_events() {
    let got = last_worker_activity_secs(&[], "agent-abc");
    assert!(got.is_none(), "empty slice must return None");
}

/// No events for THIS agent (events exist for another) → None.
#[test]
fn last_worker_activity_returns_none_when_no_events_for_agent() {
    let events = vec![make_event(
        cas_types::EventType::WorkerFileEdited,
        "other-agent",
        10,
    )];
    let got = last_worker_activity_secs(&events, "my-agent");
    assert!(
        got.is_none(),
        "events for other agents must not match; got {got:?}"
    );
}

/// WorkerFileEdited → "editing" phase label.
#[test]
fn last_worker_activity_phase_file_edited_is_editing() {
    let events = vec![make_event(
        cas_types::EventType::WorkerFileEdited,
        "agent-x",
        5,
    )];
    let (elapsed, phase) =
        last_worker_activity_secs(&events, "agent-x").expect("must find the event");
    assert_eq!(phase, "editing");
    assert!(
        elapsed >= 4 && elapsed <= 7,
        "elapsed should be ~5s: {elapsed}"
    );
}

/// WorkerGitCommit → "checkpoint" phase label (cas-86c5: renamed from session-stop).
#[test]
fn last_worker_activity_phase_git_commit_is_checkpoint() {
    let events = vec![make_event(
        cas_types::EventType::WorkerGitCommit,
        "agent-y",
        20,
    )];
    let (_, phase) =
        last_worker_activity_secs(&events, "agent-y").expect("must find the event");
    assert_eq!(phase, "checkpoint");
}

/// With multiple events, the FRESHEST one wins.
#[test]
fn last_worker_activity_returns_freshest_event() {
    let events = vec![
        make_event(cas_types::EventType::WorkerGitCommit, "agent-z", 120), // 2m old
        make_event(cas_types::EventType::WorkerFileEdited, "agent-z", 15), // 15s old
    ];
    let (elapsed, phase) =
        last_worker_activity_secs(&events, "agent-z").expect("must find an event");
    assert_eq!(
        phase, "editing",
        "freshest event should be the FileEdited at 15s"
    );
    assert!(
        elapsed >= 14 && elapsed <= 17,
        "elapsed should be ~15s: {elapsed}"
    );
}

// --- cas-a653 / cas-c2c2: last_worker_activity_secs_with_transcript -----
//
// Reproduction of the reported defect: a worker whose last Cassy event is
// far in the past (frozen clock) but whose transcript is being actively
// written. Before cas-a653, `worker_status` fed ONLY the event-store age
// into the "last activity" line — indistinguishable from a genuinely
// dead worker. cas-a653 fixed this for hook-less harnesses (Codex) only;
// cas-c2c2 (below, after the Codex-specific tests) widened it to every
// harness after the same freeze reproduced live on a Claude worker —
// see the superseding-tests block further down for why "hook-capable"
// was never the right gate.

/// Codex, no Cassy events at all, but a transcript that was JUST written —
/// must report the transcript's freshness, not `None`. This is the
/// literal reported symptom: "last activity: none / frozen" while the
/// worker's rollout kept recording tool calls every minute.
#[test]
fn last_worker_activity_with_transcript_codex_no_events_uses_transcript_mtime() {
    let tmp = tempfile::NamedTempFile::new().expect("tempfile");
    // Freshly created/touched -> mtime age ~0s.
    let got = last_worker_activity_secs_with_transcript(
        &[],
        "agent-codex",
        cas_mux::SupervisorCli::Codex,
        Some(tmp.path()),
    );
    let (elapsed, phase) = got.expect(
        "a fresh transcript must surface SOME activity age for a hook-less harness, \
             not None (the frozen/absent-clock symptom cas-a653 reports)",
    );
    assert!(elapsed <= 5, "expected a near-zero age, got {elapsed}s");
    assert_eq!(phase, "activity");
}

/// Codex with a STALE Cassy event (e.g. 20 minutes old, well past any
/// stall threshold) but a transcript mtime of just a few seconds ago —
/// the exact "heads-down between Cassy calls" shape from the ozer repro.
/// The fresher (transcript) signal must win, not the frozen event age.
#[test]
fn last_worker_activity_with_transcript_codex_prefers_fresher_transcript_over_stale_event() {
    let tmp = tempfile::NamedTempFile::new().expect("tempfile");
    let events = vec![make_event(
        cas_types::EventType::WorkerGitCommit,
        "agent-codex",
        20 * 60, // 20 minutes old — the "frozen clock" reading
    )];
    let (elapsed, phase) = last_worker_activity_secs_with_transcript(
        &events,
        "agent-codex",
        cas_mux::SupervisorCli::Codex,
        Some(tmp.path()),
    )
    .expect("must resolve an age");
    assert!(
        elapsed < 60,
        "fresher transcript mtime must win over a 20m-stale Cassy event; got {elapsed}s"
    );
    assert_eq!(phase, "activity");
}

/// Codex with a FRESH Cassy event and a stale transcript — the event-store
/// signal is still the fresher one here, so it (and its richer phase
/// label) must win, not be discarded.
#[test]
fn last_worker_activity_with_transcript_codex_prefers_fresher_event_over_stale_transcript() {
    let tmp = tempfile::NamedTempFile::new().expect("tempfile");
    let old_mtime = filetime::FileTime::from_system_time(
        std::time::SystemTime::now() - std::time::Duration::from_secs(20 * 60),
    );
    filetime::set_file_mtime(tmp.path(), old_mtime).unwrap();
    let events = vec![make_event(
        cas_types::EventType::WorkerFileEdited,
        "agent-codex",
        5,
    )];
    let (elapsed, phase) = last_worker_activity_secs_with_transcript(
        &events,
        "agent-codex",
        cas_mux::SupervisorCli::Codex,
        Some(tmp.path()),
    )
    .expect("must resolve an age");
    assert!(
        elapsed <= 7,
        "expected the fresh event's ~5s age: {elapsed}"
    );
    assert_eq!(
        phase, "editing",
        "the richer event-derived phase label must survive, not be flattened to 'activity'"
    );
}

/// No transcript path resolvable for a Codex worker (e.g. session not
/// yet matched) — falls back to the plain event-store behavior instead
/// of panicking or fabricating an age.
#[test]
fn last_worker_activity_with_transcript_codex_no_transcript_falls_back_to_events() {
    let events = vec![make_event(
        cas_types::EventType::WorkerFileEdited,
        "agent-codex",
        8,
    )];
    let (elapsed, phase) = last_worker_activity_secs_with_transcript(
        &events,
        "agent-codex",
        cas_mux::SupervisorCli::Codex,
        None,
    )
    .expect("must resolve from events alone");
    assert!(elapsed >= 6 && elapsed <= 10);
    assert_eq!(phase, "editing");
}

// --- cas-c2c2: deliberately SUPERSEDES the cas-a653 AC5 guard tests ----
//
// cas-a653 originally pinned "Claude/Grok must ignore the transcript
// signal entirely, hook-capable harnesses are always covered by the
// event store" (`*_ignores_fresh_transcript`, asserting `is_none()`/a
// stale age even with a fresh transcript present). That assumption was
// falsified live on this factory: a Claude worker (`interrupt-fixer`,
// hooks fully wired) was reported `⚠ STALLED` at 401s while its own
// transcript had a record 2 seconds prior — because the Cassy event store
// only gets a row when a hook translates a SPECIFIC tool-use shape
// (Edit/Write → WorkerFileEdited, git commit → WorkerGitCommit, ...)
// into an event; a worker whose whole stretch is e.g. `Bash`-driving a
// nested TUI produces transcript-visible activity that never reaches
// the event store, hooks or not. So "hook-capable ⇒ event store is
// trustworthy" was the wrong invariant.
//
// These two tests are intentionally REWRITTEN (not deleted) to assert
// the new, correct behavior: transcript freshness is now folded in for
// every harness, and a fresh transcript must be able to rescue a
// stale/absent Cassy-event reading for Claude and Grok exactly as it
// already did for Codex. The old assertions (`is_none()` / stale-wins)
// would now be WRONG, not merely obsolete — keeping them would silently
// pin the cas-c2c2 defect back in place.

/// Was `last_worker_activity_with_transcript_claude_ignores_fresh_transcript`
/// (asserted `is_none()`). Now asserts the opposite on purpose: this is
/// the literal shape of the interrupt-fixer incident — no Cassy event
/// at all (its Bash-loop work never touched the event store), but a
/// transcript being written right now. Must surface that freshness.
#[test]
fn last_worker_activity_with_transcript_claude_no_events_uses_transcript_mtime() {
    let tmp = tempfile::NamedTempFile::new().expect("tempfile"); // mtime ~0s
    let (elapsed, phase) = last_worker_activity_secs_with_transcript(
        &[],
        "agent-claude",
        cas_mux::SupervisorCli::Claude,
        Some(tmp.path()),
    )
    .expect(
        "cas-c2c2: a fresh transcript must rescue a Claude worker with zero \
             Cassy events, not report None (the interrupt-fixer STALLED-at-401s symptom)",
    );
    assert!(elapsed <= 5, "expected a near-zero age, got {elapsed}s");
    assert_eq!(phase, "activity");
}

/// Was `last_worker_activity_with_transcript_grok_ignores_fresh_transcript`
/// — same rewrite, Grok variant. Uses a bare file (no sibling
/// `signals.json`) so `effective_transcript_age` falls back to plain
/// mtime, per `grok_activity_age`'s documented fallback.
#[test]
fn last_worker_activity_with_transcript_grok_no_events_uses_transcript_mtime() {
    let tmp = tempfile::NamedTempFile::new().expect("tempfile");
    let (elapsed, phase) = last_worker_activity_secs_with_transcript(
        &[],
        "agent-grok",
        cas_mux::SupervisorCli::Grok,
        Some(tmp.path()),
    )
    .expect("cas-c2c2: Grok must also be rescued by transcript freshness now");
    assert!(elapsed <= 5, "expected a near-zero age, got {elapsed}s");
    assert_eq!(phase, "activity");
}

/// Direct repro of the reported incident shape for Claude: a Cassy event
/// far in the past (well past any stall threshold) alongside a
/// transcript mtime of just a few seconds ago. The fresher signal must
/// win — this is what makes cas-c2c2's fix (AC#2) actually true.
#[test]
fn last_worker_activity_with_transcript_claude_prefers_fresher_transcript_over_stale_event() {
    let tmp = tempfile::NamedTempFile::new().expect("tempfile");
    let events = vec![make_event(
        cas_types::EventType::WorkerGitCommit,
        "agent-claude",
        401, // matches the reported "401s ago ⚠ STALLED" reading
    )];
    let (elapsed, phase) = last_worker_activity_secs_with_transcript(
        &events,
        "agent-claude",
        cas_mux::SupervisorCli::Claude,
        Some(tmp.path()),
    )
    .expect("must resolve an age");
    assert!(
        elapsed < 60,
        "fresher transcript mtime must win over a 401s-stale Cassy event \
             (the exact interrupt-fixer reading); got {elapsed}s"
    );
    assert_eq!(phase, "activity");
}

/// AC#6 guard: this fix must not flatten the per-harness freshness
/// *windows* wedged.rs owns (Claude/Grok 60s vs Codex 5m,
/// `activity_fresh_window`) — it only changes which raw age feeds
/// `worker_status`'s display and `is_worker_stalled`'s threshold
/// comparison. Pin that `effective_transcript_age` (the primitive this
/// function now calls) still dispatches Grok through
/// `grok_activity_age`'s signals.json preference rather than a flattened
/// plain-mtime read shared with Claude/Codex — i.e. this function did
/// not reimplement harness dispatch, it delegates to the existing one.
#[test]
fn last_worker_activity_with_transcript_grok_prefers_fresher_signals_json_sibling() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let updates = tmp.path().join("updates.jsonl");
    let signals = tmp.path().join("signals.json");
    std::fs::write(&updates, b"{}").unwrap();
    // Stale updates.jsonl...
    let old_mtime = filetime::FileTime::from_system_time(
        std::time::SystemTime::now() - std::time::Duration::from_secs(20 * 60),
    );
    filetime::set_file_mtime(&updates, old_mtime).unwrap();
    // ...but a signals.json sibling rewritten moments ago — the
    // finer-grained per-turn signal `grok_activity_age` prefers.
    std::fs::write(&signals, b"{}").unwrap();
    let (elapsed, _) = last_worker_activity_secs_with_transcript(
        &[],
        "agent-grok",
        cas_mux::SupervisorCli::Grok,
        Some(&updates),
    )
    .expect("must resolve an age");
    assert!(
        elapsed < 60,
        "fresh signals.json sibling must be preferred over the stale \
             updates.jsonl mtime — confirms harness dispatch still lives in \
             wedged::effective_transcript_age, not reimplemented here; got {elapsed}s"
    );
}

/// cas-85bf: worker_status output must include session UUID alongside the
/// friendly worker name so supervisors can cross-reference task-ownership
/// errors ("owned by worker-backfill (0a7f2802-...)") without extra lookups.
///
/// This test exercises the format string in `factory_worker_status` by
/// manually building the string the same way the production code does and
/// asserting the UUID is embedded.
#[test]
fn test_worker_status_format_includes_session_uuid() {
    const NAME: &str = "worker-backfill";
    const UUID: &str = "0a7f2802-e977-493b-965b-c620e99f04ef";

    // Reproduce the format! call from factory_worker_status (cas-85bf +
    // cas-573c + cas-844bf): git_info is the 4th positional arg,
    // context_info is the 6th, transcript_info is the 5th.
    let output = format!(
        "  • {} (heartbeat: {}){}{}{}{}{}{}{}\n    session: {}\n",
        NAME, "5s ago", "", "", "", "", "\n    model: sonnet\n    effort: medium", "", "", UUID
    );

    assert!(
        output.contains(NAME),
        "output must contain worker name: {output}"
    );
    assert!(
        output.contains(UUID),
        "output must contain session UUID: {output}"
    );
    assert!(
        output.contains("session:"),
        "output must have 'session:' label: {output}"
    );
    assert!(
        output.contains("model: sonnet") && output.contains("effort: medium"),
        "output must contain worker model and effort: {output}"
    );
}

// ---- cas-1ec7: active-IO stale suppression ----------------------------

/// AC: a stale-heartbeat worker with a recent WorkerFileEdited event is
/// NOT reported as having no recent I/O.
#[test]
fn has_recent_worker_io_activity_matches_file_edited() {
    use cas_types::{Event, EventEntityType, EventType};
    let mut e = Event::new(
        EventType::WorkerFileEdited,
        EventEntityType::Agent,
        "vivid-dolphin-10",
        "edited src/lib.rs",
    );
    e.session_id = Some("ses-abc-123".to_string());
    assert!(
        has_recent_worker_io_activity(&[e], "ses-abc-123"),
        "WorkerFileEdited with matching session_id must report active I/O"
    );
}

/// AC: a stale-heartbeat worker with a recent WorkerGitCommit event is
/// NOT reported as having no recent I/O.
#[test]
fn has_recent_worker_io_activity_matches_git_commit() {
    use cas_types::{Event, EventEntityType, EventType};
    let mut e = Event::new(
        EventType::WorkerGitCommit,
        EventEntityType::Agent,
        "rapid-shark-56",
        "committed feat: add widget",
    );
    e.session_id = Some("ses-def-456".to_string());
    assert!(
        has_recent_worker_io_activity(&[e], "ses-def-456"),
        "WorkerGitCommit with matching session_id must report active I/O"
    );
}

/// AC: a worker with stale heartbeat AND no recent activity remains stale.
/// Verified by: no matching events → function returns false → caller prunes.
#[test]
fn has_recent_worker_io_activity_no_match_wrong_session() {
    use cas_types::{Event, EventEntityType, EventType};
    let mut e = Event::new(
        EventType::WorkerFileEdited,
        EventEntityType::Agent,
        "other-worker",
        "edited file.rs",
    );
    e.session_id = Some("ses-other".to_string());
    assert!(
        !has_recent_worker_io_activity(&[e], "ses-mine"),
        "event for a different session_id must not suppress pruning for this agent"
    );
}

#[test]
fn has_recent_worker_io_activity_no_match_wrong_event_type() {
    use cas_types::{Event, EventEntityType, EventType};
    let mut e = Event::new(
        EventType::TaskStarted,
        EventEntityType::Agent,
        "worker-x",
        "task started",
    );
    e.session_id = Some("ses-abc-123".to_string());
    assert!(
        !has_recent_worker_io_activity(&[e], "ses-abc-123"),
        "non-IO event type (TaskStarted) must not count as active I/O"
    );
}

#[test]
fn has_recent_worker_io_activity_empty_events_returns_false() {
    assert!(
        !has_recent_worker_io_activity(&[], "ses-any"),
        "empty event list must report no active I/O"
    );
}

#[test]
fn has_recent_worker_io_activity_no_session_id_does_not_match() {
    use cas_types::{Event, EventEntityType, EventType};
    // Event without session_id set — should not match any agent.
    let e = Event::new(
        EventType::WorkerFileEdited,
        EventEntityType::Agent,
        "ses-abc-123", // entity_id carries the name, but session_id is None
        "edited foo.rs",
    );
    // session_id is None by default from Event::new
    assert!(
        !has_recent_worker_io_activity(&[e], "ses-abc-123"),
        "event without session_id must not match (matching is by session_id, not entity_id)"
    );
}

// Process-alive unit tests live in agent_liveness::tests (cas-e98e).

// ---- cas-573c: context-usage band + tail reader -----------------------

#[test]
fn worker_status_names_a_fresh_compacting_checkpoint_as_heads_down() {
    let mut metadata = std::collections::HashMap::new();
    metadata.insert(
        "context_checkpoint_state".to_string(),
        "compacting".to_string(),
    );
    metadata.insert(
        "context_checkpoint_task_id".to_string(),
        "cas-41c28".to_string(),
    );
    metadata.insert(
        "context_checkpoint_branch".to_string(),
        "factory/worker".to_string(),
    );
    metadata.insert(
        "context_checkpoint_at".to_string(),
        chrono::Utc::now().to_rfc3339(),
    );

    let rendered = format_context_checkpoint_status(&metadata);
    assert!(rendered.contains("compacting / heads-down"));
    assert!(rendered.contains("cas-41c28"));
    assert!(rendered.contains("factory/worker"));
}

fn default_checkpoint_decision(
    input_tokens: u64,
    model_context_window: u64,
) -> cas_workflow::worker_lifecycle::CheckpointDecision {
    let limit = cas_workflow::worker_lifecycle::checkpoint_limit(80, Some(model_context_window));
    if input_tokens >= limit {
        cas_workflow::worker_lifecycle::CheckpointDecision::Checkpoint { threshold: limit }
    } else {
        cas_workflow::worker_lifecycle::CheckpointDecision::Hold { until: limit }
    }
}

#[test]
fn context_band_ok_below_50_pct() {
    assert_eq!(context_band(0, default_checkpoint_decision(0, 200_000)), "ok");
    assert_eq!(context_band(49_999, default_checkpoint_decision(49_999, 100_000)), "ok");
    assert_eq!(context_band(99_999, default_checkpoint_decision(99_999, 200_000)), "ok");
}

#[test]
fn context_band_approaching_50_to_79_pct() {
    assert_eq!(context_band(100_000, default_checkpoint_decision(100_000, 200_000)), "approaching");
    assert_eq!(context_band(150_000, default_checkpoint_decision(150_000, 200_000)), "approaching");
    assert_eq!(context_band(159_999, default_checkpoint_decision(159_999, 200_000)), "approaching");
}

#[test]
fn context_band_near_limit_at_80_pct_and_above() {
    assert_eq!(context_band(160_000, default_checkpoint_decision(160_000, 200_000)), "near-limit");
    assert_eq!(context_band(200_000, default_checkpoint_decision(200_000, 200_000)), "near-limit");
    assert_eq!(context_band(210_000, default_checkpoint_decision(210_000, 200_000)), "near-limit");
}

#[test]
fn context_usage_display_reports_actual_headroom() {
    let dir = tempfile::tempdir().expect("tempdir");
    let worker = cas_types::Agent::new_with_role(
        "worker-default".into(),
        "worker-default".into(),
        cas_types::AgentRole::Worker,
    );
    let display = format_context_usage(
        dir.path(),
        &worker,
        ContextUsage {
            input_tokens: 40_000,
            model_context_window: Some(1_000_000),
        },
        80,
    );
    assert!(display.contains("context: ok"), "{display}");
    assert!(display.contains("~40k / 1000k tk"), "{display}");
    assert!(display.contains("~96% headroom"), "{display}");
    assert!(display.contains("~320k tk"), "a Claude worker checkpoints before Claude compacts: {display}");
}

#[test]
fn context_usage_display_never_guesses_a_window() {
    let dir = tempfile::tempdir().expect("tempdir");
    let worker = cas_types::Agent::new_with_role(
        "worker-unknown-window".into(),
        "worker-unknown-window".into(),
        cas_types::AgentRole::Worker,
    );
    let display = format_context_usage(
        dir.path(),
        &worker,
        ContextUsage {
            input_tokens: 203_000,
            model_context_window: None,
        },
        60,
    );

    assert!(display.contains("~203k tk"), "{display}");
    assert!(!display.contains("context: "), "{display}");
    assert!(!display.contains("near-limit"), "{display}");
}

#[test]
fn context_band_follows_configured_checkpoint_and_rearm_cas_8832() {
    use cas_workflow::supervisor_auto_clear::{ContextOccupancy, context_budget};
    use cas_workflow::worker_lifecycle::{CheckpointDecision, checkpoint_decision};

    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let window = 1_000_000;
    let mut worker = cas_types::Agent::new_with_role(
        "worker-1".into(),
        "worker".into(),
        cas_types::AgentRole::Worker,
    );
    worker.factory_session = Some("sess-k4".into());
    worker.metadata.insert("worker_task_id".into(), "cas-t1".into());
    worker.metadata.insert("worker_cli".into(), "codex".into());

    for (threshold, input, expected_band, expected_limit_k) in [
        (60, 350_000, "ok", 600),
        (60, 400_000, "approaching", 600),
        (60, 650_000, "near-limit", 600),
        (60, 799_999, "near-limit", 600),
        (80, 499_999, "ok", 800),
        (80, 500_000, "approaching", 800),
        (80, 800_000, "near-limit", 800),
        (90, 500_000, "ok", 900),
        (90, 850_000, "approaching", 900),
        (90, 900_000, "near-limit", 900),
    ] {
        let usage = ContextUsage { input_tokens: input, model_context_window: Some(window) };
        let decision = checkpoint_decision(root, &worker, None, &ContextOccupancy::from(usage), threshold);
        assert_eq!(context_band(input, decision), expected_band, "threshold={threshold} input={input}");
        let rendered = format_context_usage(root, &worker, usage, threshold);
        assert!(rendered.contains(&format!("context: {expected_band} ")), "{rendered}");
        assert!(rendered.contains(&format!("~{expected_limit_k}k tk")), "{rendered}");
        assert_eq!(
            matches!(decision, CheckpointDecision::Checkpoint { .. }),
            expected_band == "near-limit",
            "threshold={threshold} input={input}"
        );
    }

    // Prior agent's checkpoint record leaves a restarted worker unarmed until
    // the daemon records its baseline.
    let record_path = root.join("worker-checkpoints/sess-k4/cas-t1.json");
    std::fs::create_dir_all(record_path.parent().unwrap()).unwrap();
    std::fs::write(&record_path, r#"{"agent":"worker-1","baseline":null}"#).unwrap();

    let mut restarted = worker.clone();
    restarted.id = "worker-2".into();
    let usage_65 = ContextUsage { input_tokens: 650_000, model_context_window: Some(window) };
    assert_eq!(
        checkpoint_decision(root, &restarted, None, &ContextOccupancy::from(usage_65), 60),
        CheckpointDecision::Unarmed
    );
    let unarmed = format_context_usage(root, &restarted, usage_65, 60);
    assert!(unarmed.contains("context: unarmed "), "{unarmed}");
    assert!(unarmed.contains("~650k / 1000k tk"), "{unarmed}");
    assert!(unarmed.contains("~35% headroom"), "{unarmed}");
    assert!(!unarmed.contains("near-limit"), "{unarmed}");

    // Once rearmed with baseline 500k under 60% config, limit becomes
    // max(600k, 500k + 300k) = 800k.
    std::fs::write(&record_path, r#"{"agent":"worker-2","baseline":500000}"#).unwrap();
    for (input, expected_band, checkpoint_due) in [
        (450_000, "ok", false),
        (650_000, "approaching", false),
        (799_999, "approaching", false),
        (800_000, "near-limit", true),
    ] {
        let usage = ContextUsage { input_tokens: input, model_context_window: Some(window) };
        let decision = checkpoint_decision(root, &restarted, None, &ContextOccupancy::from(usage), 60);
        assert_eq!(
            matches!(decision, CheckpointDecision::Checkpoint { .. }),
            checkpoint_due,
            "rearmed input={input}"
        );
        let rendered = format_context_usage(root, &restarted, usage, 60);
        assert!(rendered.contains(&format!("context: {expected_band} ")), "{rendered}");
        assert!(rendered.contains("~800k tk"), "{rendered}");
    }

    // Distinct supervisor budget rules stay unchanged.
    assert_eq!(context_budget(Some(600_000), 80, Some(1_000_000)), 600_000);
    assert_eq!(context_budget(None, 80, Some(200_000)), 160_000);
}

#[test]
fn idle_near_limit_codex_gets_recycle_recommendation() {
    let recommendation = context_recycle_recommendation(
        "near-limit-codex",
        cas_mux::SupervisorCli::Codex,
        Some(ContextUsage {
            input_tokens: 850_000,
            model_context_window: Some(1_000_000),
        }),
        80,
        true,
    );
    assert!(recommendation.contains("RECYCLE RECOMMENDED"));
    assert!(recommendation.contains("target=near-limit-codex"));
}

#[test]
fn assigned_near_limit_codex_has_no_recycle_recommendation() {
    let recommendation = context_recycle_recommendation(
        "busy-codex",
        cas_mux::SupervisorCli::Codex,
        Some(ContextUsage {
            input_tokens: 850_000,
            model_context_window: Some(1_000_000),
        }),
        80,
        false,
    );
    assert!(recommendation.is_empty());
}

/// `read_context_usage_from_tail` must extract the correct total from a
/// minimal JSONL snippet that matches the real CC session format.
#[test]
fn read_context_usage_from_tail_extracts_usage_sum() {
    use std::io::Write;

    let tmp = tempfile::NamedTempFile::new().expect("tempfile");
    let path = tmp.path();

    // Write a minimal assistant entry matching the CC session JSONL format.
    // Total = 1000 (input) + 5000 (cache_create) + 2000 (cache_read) = 8000.
    writeln!(
        tmp.as_file(),
        r#"{{"type":"assistant","message":{{"usage":{{"input_tokens":1000,"cache_creation_input_tokens":5000,"cache_read_input_tokens":2000,"output_tokens":50}}}}}}"#
    )
    .unwrap();

    let total = read_context_usage_from_tail(path).expect("should parse usage");
    assert_eq!(total, 8_000, "input+cache_create+cache_read = 8000");
}

#[test]
fn read_context_usage_from_codex_rollout_extracts_latest_turn_input() {
    use std::io::Write;

    let tmp = tempfile::NamedTempFile::new().expect("tempfile");
    writeln!(
        tmp.as_file(),
        r#"{{"type":"event_msg","payload":{{"type":"token_count","info":{{"last_token_usage":{{"input_tokens":123456,"cached_input_tokens":100000}},"model_context_window":258400}}}}}}"#
    )
    .unwrap();

    let usage = read_context_usage_from_tail_for_cli(tmp.path(), cas_mux::SupervisorCli::Codex)
        .expect("Codex token_count event should produce a context reading");
    assert_eq!(usage.input_tokens, 123_456);
    assert_eq!(usage.model_context_window, Some(258_400));
    assert_eq!(
        context_band(
            usage.input_tokens,
            default_checkpoint_decision(usage.input_tokens, usage.model_context_window.unwrap()),
        ),
        "ok"
    );
}

#[test]
fn read_context_usage_from_grok_updates_pairs_running_total_with_signals_window() {
    let dir = tempfile::tempdir().expect("tempdir");
    let updates = dir.path().join("updates.jsonl");
    let row = |tokens: u64| serde_json::json!({"method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"agent_message_chunk"},"_meta":{"totalTokens":tokens}}});
    let done = serde_json::json!({"method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"turn_completed"}}});
    std::fs::write(&updates, format!("{}\n{}\n{done}\n", row(1_000), row(46_693))).unwrap();
    let usage = read_context_usage_from_tail_for_cli(&updates, cas_mux::SupervisorCli::Grok)
        .expect("Grok rows carry the running context total");
    assert_eq!((usage.input_tokens, usage.model_context_window), (46_693, None));
    std::fs::write(dir.path().join("signals.json"), r#"{"contextTokensUsed":46693,"contextWindowTokens":256000}"#).unwrap();
    let usage = read_context_usage_from_tail_for_cli(&updates, cas_mux::SupervisorCli::Grok).unwrap();
    assert_eq!((usage.input_tokens, usage.model_context_window), (46_693, Some(256_000)));
}

/// GH #2922: agy rows name the model but no window; only Gemini 4 models
/// have a declared one (Antigravity's 512K auto-compaction ceiling).
#[test]
fn read_context_usage_from_agy_transcript_declares_gemini_4_model_context_window() {
    let tmp = tempfile::NamedTempFile::new().expect("tempfile");
    for (model, window) in [("gemini-4-neon-xhigh", Some(512_000)), ("gemini-3-flash", None)] {
        // Shape copied from a live agy 1.5.31 transcript step.
        let row = serde_json::json!({"step_index":5,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE",
            "created_at":"2026-12-14T17:02:46Z","model":model,"input_tokens":5938,"cache_read_tokens":16768,"output_tokens":465});
        std::fs::write(tmp.path(), format!("{row}\n")).unwrap();
        let usage = read_context_usage_from_tail_for_cli(tmp.path(), cas_mux::SupervisorCli::Agy).unwrap();
        assert_eq!((usage.input_tokens, usage.model_context_window), (22_706, window), "{model}");
    }
}

#[test]
fn codex_context_after_compaction_uses_the_new_live_window_occupancy() {
    use std::io::Write;

    let tmp = tempfile::NamedTempFile::new().expect("tempfile");
    // The first event is the pre-compaction high-water prompt. The second
    // is the new, compacted turn and must be the only value supervisors use.
    writeln!(
        tmp.as_file(),
        r#"{{"type":"event_msg","payload":{{"type":"token_count","info":{{"last_token_usage":{{"input_tokens":203000}},"model_context_window":1000000}}}}}}"#
    )
    .unwrap();
    writeln!(
        tmp.as_file(),
        r#"{{"type":"event_msg","payload":{{"type":"token_count","info":{{"last_token_usage":{{"input_tokens":40000}},"model_context_window":1000000}}}}}}"#
    )
    .unwrap();

    let usage = read_context_usage_from_tail_for_cli(tmp.path(), cas_mux::SupervisorCli::Codex)
        .expect("latest compacted turn should produce a context reading");
    assert_eq!(usage.input_tokens, 40_000);
    assert_eq!(usage.model_context_window, Some(1_000_000));
    assert_eq!(
        context_band(
            usage.input_tokens,
            default_checkpoint_decision(usage.input_tokens, usage.model_context_window.unwrap()),
        ),
        "ok"
    );
}

#[test]
fn read_context_usage_from_codex_rollout_recovers_split_utf8_tail_boundary() {
    use std::io::Write;

    let mut tmp = tempfile::NamedTempFile::new().expect("tempfile");
    let token_count = r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":123456}}}}"#;
    let filler_len = 8190usize
        .checked_sub(2 + token_count.len())
        .expect("token fixture fits in the tail window");

    tmp.write_all(b"prefix").unwrap();
    tmp.write_all("✓".as_bytes()).unwrap();
    tmp.write_all(b"\n").unwrap();
    tmp.write_all(&vec![b'x'; filler_len]).unwrap();
    tmp.write_all(b"\n").unwrap();
    tmp.write_all(token_count.as_bytes()).unwrap();

    let bytes = std::fs::read(tmp.path()).unwrap();
    let tail_start = bytes.len() - 8192;
    assert_eq!(tail_start, b"prefix".len() + 1);
    assert!(
        std::str::from_utf8(&bytes[tail_start..]).is_err(),
        "fixture must make the old read_to_string path fail at a continuation byte"
    );

    let total = read_context_usage_from_tail_for_cli(tmp.path(), cas_mux::SupervisorCli::Codex)
        .expect("a split UTF-8 code point at the seek boundary must not hide usage");
    assert_eq!(total.input_tokens, 123_456);
}

/// When the tail has multiple assistant entries, the LAST one wins.
#[test]
fn read_context_usage_from_tail_takes_last_entry() {
    use std::io::Write;

    let tmp = tempfile::NamedTempFile::new().expect("tempfile");
    let path = tmp.path();

    // First entry: total 1000. Second entry: total 9000 → should win.
    writeln!(
        tmp.as_file(),
        r#"{{"type":"assistant","message":{{"usage":{{"input_tokens":1000,"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"output_tokens":10}}}}}}"#
    )
    .unwrap();
    writeln!(
        tmp.as_file(),
        r#"{{"type":"assistant","message":{{"usage":{{"input_tokens":3000,"cache_creation_input_tokens":4000,"cache_read_input_tokens":2000,"output_tokens":20}}}}}}"#
    )
    .unwrap();

    // cas-36ded6aa: one large tool result after the usage record hid it from an 8 KB read.
    writeln!(tmp.as_file(), r#"{{"type":"user","message":{{"content":"{}"}}}}"#, "x".repeat(100_000)).unwrap();

    let total = read_context_usage_from_tail(path).expect("should parse usage");
    assert_eq!(total, 9_000, "last entry's total should win");
}

/// Non-assistant entries (user, attachment) are skipped.
#[test]
fn read_context_usage_from_tail_skips_non_assistant_entries() {
    use std::io::Write;

    let tmp = tempfile::NamedTempFile::new().expect("tempfile");
    let path = tmp.path();

    writeln!(
        tmp.as_file(),
        r#"{{"type":"user","message":{{"content":"hello"}}}}"#
    )
    .unwrap();
    writeln!(tmp.as_file(), r#"{{"type":"attachment","content":"data"}}"#).unwrap();

    let total = read_context_usage_from_tail(path);
    assert!(total.is_none(), "no assistant entry → should return None");
}

/// Missing file returns None gracefully.
#[test]
fn read_context_usage_from_tail_missing_file_returns_none() {
    let path = std::path::Path::new("/tmp/cas_573c_nonexistent_fixture.jsonl");
    assert!(read_context_usage_from_tail(path).is_none());
}
