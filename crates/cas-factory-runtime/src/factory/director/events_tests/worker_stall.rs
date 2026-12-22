use super::*;

// ---------------------------------------------------------------------------
// cas-9829: activity-based WorkerStalled detection
// ---------------------------------------------------------------------------

/// Build an agent with an in-progress task, a configurable heartbeat age,
/// and an optional `latest_activity` age (`None` = no activity ever
/// recorded).
fn make_agent_working_stalled(
    id: &str,
    name: &str,
    task_id: &str,
    heartbeat_ago_secs: i64,
    activity_ago_secs: Option<i64>,
    base_utc: chrono::DateTime<chrono::Utc>,
) -> AgentSummary {
    use chrono::Duration as CDuration;
    AgentSummary {
        id: id.to_string(),
        name: name.to_string(),
        status: AgentStatus::Active,
        registered_at: base_utc,
        current_task: Some(task_id.to_string()),
        latest_activity: activity_ago_secs
            .map(|secs| ("tool_call".to_string(), base_utc - CDuration::seconds(secs))),
        last_heartbeat: Some(base_utc - CDuration::seconds(heartbeat_ago_secs)),
        pending_messages: 0,
        pending_supervisor_messages: 0,
        latest_supervisor_message_at: None,
        active_lease: None,
        effort: None,
        qa_reviewer_between_rounds: false,
    }
}

/// Set `effort` on an already-built agent summary (cas-09d0). Kept as a
/// small wrapper rather than adding a parameter to `make_agent_working_stalled`
/// so the 9 existing call sites of that helper don't need touching.
fn with_effort(mut agent: AgentSummary, effort: cas_mux::Effort) -> AgentSummary {
    agent.effort = Some(effort);
    agent
}

fn stalled_data_for(agent: AgentSummary) -> DirectorData {
    let id = agent.id.clone();
    let name = agent.name.clone();
    let task_id = agent.current_task.clone();
    let in_progress_tasks = match &task_id {
        Some(tid) => vec![make_task(
            tid,
            "Stalled task",
            TaskStatus::InProgress,
            Some(&id),
        )],
        None => vec![],
    };
    DirectorData {
        ready_tasks: vec![],
        in_progress_tasks,
        epic_tasks: vec![],
        agents: vec![agent],
        activity: vec![],
        agent_id_to_name: [(id, name)].into_iter().collect(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    }
}

fn assigned_unstarted_data(
    base_utc: chrono::DateTime<chrono::Utc>,
    assigned_ago_secs: i64,
) -> DirectorData {
    let mut agent =
        make_agent_working_stalled("agent-1", "lively-crow", "cas-unstarted", 5, None, base_utc);
    agent.current_task = None;
    let mut task = make_task(
        "cas-unstarted",
        "Assigned but unstarted",
        TaskStatus::Open,
        Some("lively-crow"),
    );
    task.updated_at = Some(base_utc - chrono::Duration::seconds(assigned_ago_secs));
    DirectorData {
        ready_tasks: vec![task],
        in_progress_tasks: vec![],
        epic_tasks: vec![],
        agents: vec![agent],
        activity: vec![],
        agent_id_to_name: [("agent-1".to_string(), "lively-crow".to_string())]
            .into_iter()
            .collect(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    }
}

// app-test #[test]
pub fn test_78bf_assigned_open_past_threshold_escalates_to_supervisor() {
    let base_utc = chrono::Utc::now();
    let t0 = std::time::Instant::now();
    let data = assigned_unstarted_data(base_utc, 310);
    let mut detector =
        DirectorEventDetector::new(vec!["lively-crow".to_string()], "supervisor".to_string());
    detector.set_stall_threshold_secs(300);
    detector.initialize(&data);

    let events = detector.detect_changes_at(&data, None, t0, base_utc);

    assert!(
        events.iter().any(|event| matches!(
            event,
            DirectorEvent::WorkerStalled {
                worker,
                task_id,
                elapsed_secs: 310,
                escalate: true,
            } if worker == "lively-crow" && task_id == "cas-unstarted"
        )),
        "a live worker holding assigned Open work past the threshold must escalate: {events:?}"
    );
}

// app-test #[test]
pub fn test_78bf_assigned_open_within_threshold_keeps_dbbb_grace_window() {
    let base_utc = chrono::Utc::now();
    let t0 = std::time::Instant::now();
    let data = assigned_unstarted_data(base_utc, 299);
    let mut detector =
        DirectorEventDetector::new(vec!["lively-crow".to_string()], "supervisor".to_string());
    detector.set_stall_threshold_secs(300);
    detector.initialize(&data);

    let events = detector.detect_changes_at(&data, None, t0, base_utc);

    assert!(
        !events
            .iter()
            .any(|event| matches!(event, DirectorEvent::WorkerStalled { .. })),
        "the normal just-assigned window must remain suppressed by cas-dbbb: {events:?}"
    );
}

// app-test #[test]
pub fn test_c14e4_stalled_in_progress_wins_over_assigned_open_escalation() {
    let base_utc = chrono::Utc::now();
    let t0 = std::time::Instant::now();
    let mut data = stalled_data_for(make_agent_working_stalled(
        "agent-1",
        "lively-crow",
        "cas-active",
        5,
        Some(310),
        base_utc,
    ));
    let mut assigned_open = make_task(
        "cas-unstarted",
        "Second assigned task",
        TaskStatus::Open,
        Some("lively-crow"),
    );
    assigned_open.updated_at = Some(base_utc - chrono::Duration::seconds(310));
    data.ready_tasks.push(assigned_open);

    let mut detector =
        DirectorEventDetector::new(vec!["lively-crow".to_string()], "supervisor".to_string());
    detector.set_stall_threshold_secs(300);
    detector.initialize(&data);

    let events = detector.detect_changes_at(&data, None, t0, base_utc);

    assert!(
        events.iter().any(|event| matches!(
            event,
            DirectorEvent::WorkerStalled {
                task_id,
                escalate: false,
                ..
            } if task_id == "cas-active"
        )),
        "the genuine InProgress stall must retain its first-stage nudge: {events:?}"
    );
    assert!(
        !events.iter().any(|event| matches!(
            event,
            DirectorEvent::WorkerStalled { task_id, .. } if task_id == "cas-unstarted"
        )),
        "the lower-priority assigned-Open signal must not shadow the active-task stall: {events:?}"
    );
}

/// A worker with a fresh heartbeat, an in-progress task, and activity older
/// than the stall threshold must fire a non-escalating `WorkerStalled`
/// (auto-nudge) on first detection, per the cas-9829 bug report: heartbeat
/// alone said "healthy" while the worker had produced nothing for 10+
/// minutes.
// app-test #[test]
pub fn test_9829_worker_stalled_fires_auto_nudge_on_first_detection() {
    let base_utc = chrono::Utc::now();
    let t0 = std::time::Instant::now();

    let mut detector =
        DirectorEventDetector::new(vec!["lively-crow".to_string()], "supervisor".to_string());
    detector.set_stall_threshold_secs(300);

    let data = stalled_data_for(make_agent_working_stalled(
        "agent-1",
        "lively-crow",
        "cas-0b7d",
        5,         // fresh heartbeat
        Some(310), // activity 310s ago, past the 300s threshold
        base_utc,
    ));
    detector.initialize(&data);

    let events = detector.detect_changes_at(&data, None, t0, base_utc);

    let nudge = events.iter().find(|e| {
        matches!(
            e,
            DirectorEvent::WorkerStalled { worker, task_id, escalate: false, .. }
                if worker == "lively-crow" && task_id == "cas-0b7d"
        )
    });
    assert!(
        nudge.is_some(),
        "expected a non-escalating WorkerStalled auto-nudge on first stall detection: {events:?}"
    );
}

/// A worker still stalled after the auto-nudge must escalate to the
/// supervisor on the next detection — the nudge fires once, not forever.
// app-test #[test]
pub fn test_9829_worker_stalled_escalates_after_nudge() {
    let base_utc = chrono::Utc::now();
    let t0 = std::time::Instant::now();

    let mut detector =
        DirectorEventDetector::new(vec!["lively-crow".to_string()], "supervisor".to_string());
    detector.set_stall_threshold_secs(300);

    let data = stalled_data_for(make_agent_working_stalled(
        "agent-1",
        "lively-crow",
        "cas-0b7d",
        5,
        Some(310),
        base_utc,
    ));
    detector.initialize(&data);

    let ev1 = detector.detect_changes_at(&data, None, t0, base_utc);
    assert!(
        ev1.iter().any(|e| matches!(
            e,
            DirectorEvent::WorkerStalled {
                escalate: false,
                ..
            }
        )),
        "first tick must be the non-escalating nudge: {ev1:?}"
    );

    // Still stalled on the next tick (nothing changed) — must escalate, and
    // must NOT re-emit the nudge.
    let ev2 = detector.detect_changes_at(&data, None, t0, base_utc);
    assert!(
        ev2.iter().any(|e| matches!(
            e,
            DirectorEvent::WorkerStalled { worker, escalate: true, .. } if worker == "lively-crow"
        )),
        "second tick while still stalled must escalate to the supervisor: {ev2:?}"
    );
    assert!(
        !ev2.iter().any(|e| matches!(
            e,
            DirectorEvent::WorkerStalled {
                escalate: false,
                ..
            }
        )),
        "the nudge must not re-fire once already sent: {ev2:?}"
    );
}

/// Once activity resumes (elapsed drops back under the threshold), the
/// stall streak must clear so a future stall re-nudges from scratch instead
/// of staying silently suppressed forever.
// app-test #[test]
pub fn test_9829_worker_stalled_streak_resets_when_activity_resumes() {
    let base_utc = chrono::Utc::now();
    let t0 = std::time::Instant::now();

    let mut detector =
        DirectorEventDetector::new(vec!["lively-crow".to_string()], "supervisor".to_string());
    detector.set_stall_threshold_secs(300);

    let stalled = stalled_data_for(make_agent_working_stalled(
        "agent-1",
        "lively-crow",
        "cas-0b7d",
        5,
        Some(310),
        base_utc,
    ));
    detector.initialize(&stalled);
    let ev1 = detector.detect_changes_at(&stalled, None, t0, base_utc);
    assert!(
        ev1.iter().any(|e| matches!(
            e,
            DirectorEvent::WorkerStalled {
                escalate: false,
                ..
            }
        )),
        "expected the initial nudge: {ev1:?}"
    );

    // Worker resumes activity (e.g. responded to the nudge).
    let active = stalled_data_for(make_agent_working_stalled(
        "agent-1",
        "lively-crow",
        "cas-0b7d",
        5,
        Some(10),
        base_utc,
    ));
    let ev2 = detector.detect_changes_at(&active, None, t0, base_utc);
    assert!(
        !ev2.iter()
            .any(|e| matches!(e, DirectorEvent::WorkerStalled { .. })),
        "resumed activity must suppress WorkerStalled: {ev2:?}"
    );

    // Goes stale again — must nudge again (streak was cleared), not jump
    // straight to escalate. Advance `Instant` past the task threshold (300s)
    // so the generic per-key debounce in `debounce_events` isn't the thing
    // suppressing re-emission — this test is isolating the streak-reset
    // logic specifically, not the debounce window.
    let t1 = t0 + std::time::Duration::from_secs(301);
    let now = base_utc + chrono::Duration::seconds(301);
    let mut stalled = stalled;
    stalled.agents[0].last_heartbeat = Some(now);
    let ev3 = detector.detect_changes_at(&stalled, None, t1, now);
    assert!(
        ev3.iter().any(|e| matches!(
            e,
            DirectorEvent::WorkerStalled {
                escalate: false,
                ..
            }
        )),
        "a fresh stall after activity resumed must re-nudge, not escalate: {ev3:?}"
    );
}

/// cas-728b: reproduces the exact 2026-07-07 false-positive class — two
/// workers flagged stalled ~5m after a task started while still in a
/// read-only investigation turn (zero checkpoint-class events by design).
/// A genuine Open→InProgress transition must grant a grace period keyed to
/// task-start, and that grace period must naturally elapse once the task
/// has truly run past the threshold with zero activity since start.
// app-test #[test]
pub fn test_728b_worker_stalled_suppressed_within_grace_window_then_fires_once_elapsed() {
    let t0 = std::time::Instant::now();
    let base_utc = chrono::Utc::now();

    let mut detector =
        DirectorEventDetector::new(vec!["lively-crow".to_string()], "supervisor".to_string());
    detector.set_stall_threshold_secs(300);

    // Tick 1: task is still Open — nobody has started it yet. Establishes
    // `last_state` so the next tick's Open→InProgress edge is detectable.
    let open_data = DirectorData {
        ready_tasks: vec![make_task(
            "cas-6945",
            "Dense investigation task",
            TaskStatus::Open,
            None,
        )],
        in_progress_tasks: vec![],
        epic_tasks: vec![],
        agents: vec![],
        activity: vec![],
        agent_id_to_name: [("agent-1".to_string(), "lively-crow".to_string())]
            .into_iter()
            .collect(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };
    detector.initialize(&open_data);

    // Tick 2 (at base_utc): task just transitioned to InProgress. Worker is
    // in its first read/plan turn — fresh heartbeat, but zero
    // checkpoint-class activity ever recorded (`latest_activity: None`),
    // exactly the repro's "explicitly instructed evidence-first, so zero
    // file/git activity is the CORRECT behavior" shape.
    let just_started = stalled_data_for(make_agent_working_stalled(
        "agent-1",
        "lively-crow",
        "cas-6945",
        5,    // fresh heartbeat
        None, // no checkpoint activity ever recorded
        base_utc,
    ));
    let ev_at_start = detector.detect_changes_at(&just_started, None, t0, base_utc);
    assert!(
        !ev_at_start
            .iter()
            .any(|e| matches!(e, DirectorEvent::WorkerStalled { .. })),
        "must not fire immediately at task-start with zero checkpoint activity: {ev_at_start:?}"
    );

    // Tick 3: same task, still InProgress (no further status transition —
    // just_transitioned_to_in_progress is now false), 310s later, STILL
    // zero checkpoint activity. The grace period from tick 2 has now
    // genuinely elapsed past the 300s threshold — must fire.
    let later_utc = base_utc + chrono::Duration::seconds(310);
    let still_quiet = stalled_data_for(make_agent_working_stalled(
        "agent-1",
        "lively-crow",
        "cas-6945",
        5,
        None,
        later_utc,
    ));
    let ev_later = detector.detect_changes_at(&still_quiet, None, t0, later_utc);
    assert!(
        ev_later.iter().any(|e| matches!(
            e,
            DirectorEvent::WorkerStalled {
                escalate: false,
                ..
            }
        )),
        "grace period must naturally elapse once genuinely past the threshold: {ev_later:?}"
    );
}

/// cas-728b / cas-de95: `transcript_confirms_stall_for_path` — the pure
/// decision behind the transcript-mtime confirmation gate. Missing telemetry
/// must **not** confirm a stall (false auto-nudge root cause).
// app-test #[test]
pub fn test_728b_transcript_confirms_stall_for_path_freshness_decision() {
    use cas_mux::SupervisorCli;
    let tmp = tempfile::tempdir().unwrap();

    // cas-de95: unresolved path is missing evidence — do not confirm stall.
    assert!(
        !transcript_confirms_stall_for_path(None, SupervisorCli::Claude),
        "missing transcript path must NOT confirm stall (telemetry absence ≠ starvation)"
    );

    // Path claimed but file missing → mtime unreadable → same: no confirm.
    let missing = tmp.path().join("does-not-exist.jsonl");
    assert!(
        !transcript_confirms_stall_for_path(Some(&missing), SupervisorCli::Claude),
        "unreadable transcript mtime must NOT confirm stall"
    );

    // Just-written file: fresh mtime — suppress stall.
    let fresh = tmp.path().join("fresh.jsonl");
    std::fs::write(&fresh, b"{}").unwrap();
    assert!(
        !transcript_confirms_stall_for_path(Some(&fresh), SupervisorCli::Claude),
        "a transcript written moments ago must suppress the stall verdict"
    );

    // Resolved cold transcript — positive evidence of inactivity; confirm.
    // cas-7e85: TRANSCRIPT_FRESH_WINDOW widened 60s -> 3min, so 200s (past
    // the widened window, still within Codex's 5m — covered by the cas-ab80
    // harness-window tests below) replaces the old 120s fixture.
    let stale = tmp.path().join("stale.jsonl");
    std::fs::write(&stale, b"{}").unwrap();
    let old_mtime = filetime::FileTime::from_system_time(
        std::time::SystemTime::now() - std::time::Duration::from_secs(200),
    );
    filetime::set_file_mtime(&stale, old_mtime).unwrap();
    assert!(
        transcript_confirms_stall_for_path(Some(&stale), SupervisorCli::Claude),
        "a transcript stale past Claude TRANSCRIPT_FRESH_WINDOW must confirm the stall verdict"
    );
}

/// A worker with a stale heartbeat (not just stale activity) is not "alive"
/// by the fresh-heartbeat gate — that's the existing `[stale]`/`[DEAD]`
/// liveness signal's territory, not a stall. WorkerStalled must not fire.
// app-test #[test]
pub fn test_9829_worker_stalled_requires_fresh_heartbeat() {
    let base_utc = chrono::Utc::now();
    let t0 = std::time::Instant::now();

    let mut detector =
        DirectorEventDetector::new(vec!["lively-crow".to_string()], "supervisor".to_string());
    detector.set_stall_threshold_secs(300);

    let data = stalled_data_for(make_agent_working_stalled(
        "agent-1",
        "lively-crow",
        "cas-0b7d",
        200, // heartbeat stale (> FRESH_HEARTBEAT_SECS = 60)
        Some(400),
        base_utc,
    ));
    detector.initialize(&data);

    let events = detector.detect_changes_at(&data, None, t0, base_utc);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, DirectorEvent::WorkerStalled { .. })),
        "a stale heartbeat must not produce WorkerStalled — that's the dead/stale liveness \
         signal's job: {events:?}"
    );
}

/// The stall threshold is configurable — a worker stalled past a
/// tightened threshold fires even though it's well under the 300s default.
// app-test #[test]
pub fn test_9829_worker_stalled_threshold_is_configurable() {
    let base_utc = chrono::Utc::now();
    let t0 = std::time::Instant::now();

    let mut detector =
        DirectorEventDetector::new(vec!["lively-crow".to_string()], "supervisor".to_string());
    detector.set_stall_threshold_secs(60);

    let data = stalled_data_for(make_agent_working_stalled(
        "agent-1",
        "lively-crow",
        "cas-0b7d",
        5,
        Some(65), // past the tightened 60s threshold, well under the 300s default
        base_utc,
    ));
    detector.initialize(&data);

    let events = detector.detect_changes_at(&data, None, t0, base_utc);
    assert!(
        events.iter().any(|e| matches!(
            e,
            DirectorEvent::WorkerStalled {
                escalate: false,
                ..
            }
        )),
        "a lowered stall_threshold_secs must be honored: {events:?}"
    );
}

// ---------------------------------------------------------------------------
// cas-09d0: transcript-mtime activity, effort-aware thresholds, holds
// ---------------------------------------------------------------------------

/// AC (a): a fresh transcript (< TRANSCRIPT_FRESH_WINDOW) must suppress the
/// stall alert even though the checkpoint-class `latest_activity` signal is
/// long past the threshold — this is the exact false-positive class from the
/// live repro (worker actively producing tokens, zero file-edit/commit/
/// subagent events). Uses `set_transcript_age_override` so the suppression
/// path is exercised end-to-end through `detect_changes_at` without a real
/// SqliteAgentStore + filesystem round-trip.
// app-test #[test]
pub fn test_09d0_fresh_transcript_suppresses_stall_alert() {
    let base_utc = chrono::Utc::now();
    let t0 = std::time::Instant::now();

    let mut detector =
        DirectorEventDetector::new(vec!["lively-crow".to_string()], "supervisor".to_string());
    detector.set_stall_threshold_secs(300);
    detector.set_transcript_age_override(HashMap::from([(
        "lively-crow".to_string(),
        Some(std::time::Duration::from_secs(3)), // transcript written 3s ago
    )]));

    let data = stalled_data_for(make_agent_working_stalled(
        "agent-1",
        "lively-crow",
        "cas-0b7d",
        5,         // fresh heartbeat
        Some(310), // checkpoint-class activity 310s ago — past the threshold
        base_utc,
    ));
    detector.initialize(&data);

    let events = detector.detect_changes_at(&data, None, t0, base_utc);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, DirectorEvent::WorkerStalled { .. })),
        "a transcript written 3s ago must suppress the stall alert regardless \
         of stale checkpoint-class activity: {events:?}"
    );
}

/// Inverse of the above: a stale transcript (>= TRANSCRIPT_FRESH_WINDOW) does
/// NOT suppress — the checkpoint-age verdict stands.
// app-test #[test]
pub fn test_09d0_stale_transcript_does_not_suppress_stall_alert() {
    let base_utc = chrono::Utc::now();
    let t0 = std::time::Instant::now();

    let mut detector =
        DirectorEventDetector::new(vec!["lively-crow".to_string()], "supervisor".to_string());
    detector.set_stall_threshold_secs(300);
    detector.set_transcript_age_override(HashMap::from([(
        "lively-crow".to_string(),
        Some(std::time::Duration::from_secs(600)), // transcript stale too
    )]));

    let data = stalled_data_for(make_agent_working_stalled(
        "agent-1",
        "lively-crow",
        "cas-0b7d",
        5,
        Some(310),
        base_utc,
    ));
    detector.initialize(&data);

    let events = detector.detect_changes_at(&data, None, t0, base_utc);
    assert!(
        events.iter().any(|e| matches!(
            e,
            DirectorEvent::WorkerStalled {
                escalate: false,
                ..
            }
        )),
        "a stale transcript must NOT suppress a genuine stall: {events:?}"
    );
}

/// cas-7e85 AC1 end-to-end: an in-flight tool call suppresses the
/// WorkerStalled alert even when BOTH the checkpoint-class activity AND the
/// (overridden) transcript age are long past every threshold — this is the
/// exact shape of all four reported false positives (a worker sleeping on a
/// backgrounded `cargo test --no-fail-fast` gate, transcript cold for
/// minutes because there is nothing to write while the shell blocks on
/// `sleep`).
// app-test #[test]
pub fn test_7e85_in_flight_tool_call_suppresses_stall_alert() {
    let base_utc = chrono::Utc::now();
    let t0 = std::time::Instant::now();

    let mut detector =
        DirectorEventDetector::new(vec!["lively-crow".to_string()], "supervisor".to_string());
    detector.set_stall_threshold_secs(300);
    detector.set_transcript_age_override(HashMap::from([(
        "lively-crow".to_string(),
        Some(std::time::Duration::from_secs(280)), // cold the whole `sleep 280` duration
    )]));
    detector.set_transcript_in_flight_override(HashMap::from([("lively-crow".to_string(), true)]));

    let data = stalled_data_for(make_agent_working_stalled(
        "agent-1",
        "lively-crow",
        "cas-0b7d",
        5,         // fresh heartbeat
        Some(400), // checkpoint-class activity long past the threshold too
        base_utc,
    ));
    detector.initialize(&data);

    let events = detector.detect_changes_at(&data, None, t0, base_utc);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, DirectorEvent::WorkerStalled { .. })),
        "an in-flight tool call must suppress the stall alert regardless of \
         cold transcript AND stale checkpoint activity: {events:?}"
    );
}

/// cas-9bf6: a worker whose transcript is cold but whom `worker_status`
/// reports `executing` (turn evidence, or a CPU-busy harness building) is
/// not stalled — the director's quiet notice fired all night for exactly
/// these workers. Neither is a worker whose clone just took a commit (a
/// Codex worker records no commit checkpoint).
// app-test #[test]
pub fn test_9bf6_worker_status_evidence_suppresses_false_stall() {
    for (evidence, why) in [
        ((true, None), "worker_status reports executing"),
        ((false, Some(std::time::Duration::from_secs(60))), "a commit landed a minute ago"),
    ] {
        let base_utc = chrono::Utc::now();
        let t0 = std::time::Instant::now();
        let mut detector =
            DirectorEventDetector::new(vec!["busy-codex".to_string()], "supervisor".to_string());
        detector.set_stall_threshold_secs(300);
        detector.set_transcript_age_override(HashMap::from([(
            "busy-codex".to_string(),
            Some(std::time::Duration::from_secs(600)),
        )]));
        detector.set_transcript_in_flight_override(HashMap::from([("busy-codex".to_string(), false)]));
        detector.set_worker_evidence_override(HashMap::from([("busy-codex".to_string(), evidence)]));
        let data = stalled_data_for(make_agent_working_stalled(
            "agent-1",
            "busy-codex",
            "cas-9bf6",
            5,
            Some(610),
            base_utc,
        ));
        detector.initialize(&data);
        let events = detector.detect_changes_at(&data, None, t0, base_utc);
        assert!(
            !events.iter().any(|e| matches!(e, DirectorEvent::WorkerStalled { .. })),
            "{why}: no quiet notice expected, got {events:?}"
        );
    }
}

/// cas-9bf6 safety property: a worker with a cold transcript, no in-flight
/// call, an idle harness (worker_status not `executing`) and only an old
/// commit is genuinely wedged and is still flagged.
// app-test #[test]
pub fn test_9bf6_genuinely_wedged_worker_still_flagged() {
    let base_utc = chrono::Utc::now();
    let t0 = std::time::Instant::now();
    let mut detector =
        DirectorEventDetector::new(vec!["wedged-codex".to_string()], "supervisor".to_string());
    detector.set_stall_threshold_secs(300);
    detector.set_transcript_age_override(HashMap::from([(
        "wedged-codex".to_string(),
        Some(std::time::Duration::from_secs(600)),
    )]));
    detector.set_transcript_in_flight_override(HashMap::from([("wedged-codex".to_string(), false)]));
    detector.set_worker_evidence_override(HashMap::from([(
        "wedged-codex".to_string(),
        (false, Some(std::time::Duration::from_secs(3_600))),
    )]));
    let data = stalled_data_for(make_agent_working_stalled(
        "agent-1",
        "wedged-codex",
        "cas-9bf6",
        5,
        Some(610),
        base_utc,
    ));
    detector.initialize(&data);
    let events = detector.detect_changes_at(&data, None, t0, base_utc);
    assert!(
        events.iter().any(|e| matches!(e, DirectorEvent::WorkerStalled { escalate: false, .. })),
        "a genuinely wedged worker must still get its quiet notice: {events:?}"
    );
}

/// cas-7e85 AC2 (safety property): the in-flight-tool-call check is an
/// ADDITIONAL suppression path, not a replacement for the existing one — a
/// worker with NO in-flight call and a genuinely cold transcript must still
/// be flagged stalled. Same shape as
/// `test_09d0_stale_transcript_does_not_suppress_stall_alert` but explicit
/// about the in-flight override being `false`, so this test fails loudly if
/// a future change makes "no override present" accidentally default to
/// "suppress".
// app-test #[test]
pub fn test_7e85_no_in_flight_call_does_not_suppress_genuine_stall() {
    let base_utc = chrono::Utc::now();
    let t0 = std::time::Instant::now();

    let mut detector =
        DirectorEventDetector::new(vec!["lively-crow".to_string()], "supervisor".to_string());
    detector.set_stall_threshold_secs(300);
    detector.set_transcript_age_override(HashMap::from([(
        "lively-crow".to_string(),
        Some(std::time::Duration::from_secs(600)), // cold, no outstanding call
    )]));
    detector.set_transcript_in_flight_override(HashMap::from([("lively-crow".to_string(), false)]));

    let data = stalled_data_for(make_agent_working_stalled(
        "agent-1",
        "lively-crow",
        "cas-0b7d",
        5,
        Some(610),
        base_utc,
    ));
    detector.initialize(&data);

    let events = detector.detect_changes_at(&data, None, t0, base_utc);
    assert!(
        events.iter().any(|e| matches!(
            e,
            DirectorEvent::WorkerStalled {
                escalate: false,
                ..
            }
        )),
        "a genuinely wedged worker (no in-flight call, cold transcript) must \
         still be flagged — the safety property must survive cas-7e85: {events:?}"
    );
}

/// Pure-function coverage for the transcript age → confirm decision,
/// independent of the DirectorEventDetector plumbing above.
// app-test #[test]
pub fn test_09d0_transcript_confirms_stall_for_age_pure_cases() {
    let transcript_fresh_window = cas_observe::transcript_evidence::TRANSCRIPT_FRESH_WINDOW;
    assert!(
        !transcript_confirms_stall_for_age(
            Some(std::time::Duration::from_secs(5)),
            transcript_fresh_window,
            false,
        ),
        "fresh age must NOT confirm the stall (i.e. suppress it)"
    );
    // cas-7e85: TRANSCRIPT_FRESH_WINDOW widened 60s -> 3min, so the "stale"
    // fixture moved from 120s to 200s to stay past the window.
    assert!(
        transcript_confirms_stall_for_age(
            Some(std::time::Duration::from_secs(200)),
            transcript_fresh_window,
            false,
        ),
        "stale age must confirm (proceed with) the stall verdict"
    );
    // cas-de95: unknown age is missing evidence, not a stall confirmation.
    assert!(
        !transcript_confirms_stall_for_age(None, transcript_fresh_window, false),
        "unknown age (no telemetry) must NOT confirm stall — absence ≠ starvation"
    );
    // cas-7e85 AC1: an in-flight tool call suppresses unconditionally, even
    // with an age that would otherwise confirm the stall.
    assert!(
        !transcript_confirms_stall_for_age(
            Some(std::time::Duration::from_secs(10 * 60)),
            transcript_fresh_window,
            true,
        ),
        "an in-flight tool call must suppress the stall verdict regardless of age"
    );
}

/// cas-058e: a live descendant is the same positive-work signal even when
/// transcript parsing has already recorded `in-flight tool call: false`.
// app-test #[test]
pub fn test_058e_background_process_suppresses_director_stall_alarm() {
    let transcript_fresh_window = cas_observe::transcript_evidence::TRANSCRIPT_FRESH_WINDOW;
    assert!(
        !transcript_confirms_stall_for_age_with_background(
            Some(std::time::Duration::from_secs(10 * 60)),
            transcript_fresh_window,
            false,
            true,
        ),
        "a live background process must suppress the director stall alarm"
    );
}

/// cas-ab80: director must use the same harness-specific fresh window as
/// `is-wedged` (`activity_fresh_window`). A Codex transcript at 120s is still
/// "fresh" under the 5m Codex window and must not confirm stall; under the
/// Claude 60s window the same age confirms.
// app-test #[test]
pub fn test_ab80_harness_specific_transcript_window_matches_is_wedged() {
    use cas_mux::SupervisorCli;
    let host = integration::host();

    // Pin the shared helper the production path uses.
    assert_eq!(
        host.activity_fresh_window(SupervisorCli::Codex),
        host.codex_transcript_fresh_window()
    );
    assert_eq!(
        host.activity_fresh_window(SupervisorCli::Claude),
        cas_observe::transcript_evidence::TRANSCRIPT_FRESH_WINDOW
    );
    // cas-7e85: Grok kept at its own (unwidened) constant — deliberately NOT
    // the same value as Claude's TRANSCRIPT_FRESH_WINDOW anymore.
    assert_eq!(
        host.activity_fresh_window(SupervisorCli::Grok),
        host.grok_transcript_fresh_window()
    );

    let mid_codex_window = std::time::Duration::from_secs(120); // past 60s, under 5m
    assert!(
        !transcript_confirms_stall_for_age(
            Some(mid_codex_window),
            host.activity_fresh_window(SupervisorCli::Codex),
            false,
        ),
        "Codex transcript active within 5m window must NOT confirm stall"
    );
    // cas-7e85: TRANSCRIPT_FRESH_WINDOW widened 60s -> 3min, so this
    // sub-case needs an age past 3min (not 120s) to still confirm for Claude.
    let past_claude_window = std::time::Duration::from_secs(200);
    assert!(
        transcript_confirms_stall_for_age(
            Some(past_claude_window),
            host.activity_fresh_window(SupervisorCli::Claude),
            false,
        ),
        "Claude transcript at 200s (past the widened 3min window) must confirm stall"
    );
    assert!(
        transcript_confirms_stall_for_age(
            Some(std::time::Duration::from_secs(6 * 60)),
            host.activity_fresh_window(SupervisorCli::Codex),
            false,
        ),
        "Codex transcript past 5m window must confirm stall"
    );
}

/// cas-ab80 end-to-end: a Codex-window transcript age of 120s suppresses the
/// director stall nudge even when checkpoint activity is long past threshold.
// app-test #[test]
pub fn test_ab80_codex_mid_window_transcript_suppresses_stall_alert() {
    let codex_transcript_fresh_window = integration::host().codex_transcript_fresh_window();

    let base_utc = chrono::Utc::now();
    let t0 = std::time::Instant::now();

    let mut detector =
        DirectorEventDetector::new(vec!["lively-crow".to_string()], "supervisor".to_string());
    detector.set_stall_threshold_secs(300);
    detector.set_transcript_age_override(HashMap::from([(
        "lively-crow".to_string(),
        Some(std::time::Duration::from_secs(120)), // past Claude 60s, under Codex 5m
    )]));
    detector.set_transcript_window_override(HashMap::from([(
        "lively-crow".to_string(),
        codex_transcript_fresh_window,
    )]));

    let data = stalled_data_for(make_agent_working_stalled(
        "agent-1",
        "lively-crow",
        "cas-0b7d",
        5,
        Some(310),
        base_utc,
    ));
    detector.initialize(&data);

    let events = detector.detect_changes_at(&data, None, t0, base_utc);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, DirectorEvent::WorkerStalled { .. })),
        "Codex-window transcript at 120s must suppress stall nudge (director/is-wedged agreement): {events:?}"
    );
}

/// cas-de95: unresolved transcript must not auto-nudge a worker that only
/// looks stalled on checkpoint-age (live Codex/Claude false-positive class).
// app-test #[test]
pub fn test_de95_missing_transcript_does_not_auto_nudge() {
    let base_utc = chrono::Utc::now();
    let t0 = std::time::Instant::now();

    let mut detector =
        DirectorEventDetector::new(vec!["codex-worker".to_string()], "supervisor".to_string());
    detector.set_stall_threshold_secs(300);
    // Explicit None age = unresolved telemetry (same as no path).
    detector.set_transcript_age_override(HashMap::from([("codex-worker".to_string(), None)]));

    let data = stalled_data_for(make_agent_working_stalled(
        "agent-1",
        "codex-worker",
        "cas-de95",
        5,
        Some(310),
        base_utc,
    ));
    detector.initialize(&data);

    let events = detector.detect_changes_at(&data, None, t0, base_utc);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, DirectorEvent::WorkerStalled { .. })),
        "missing transcript must not fire WorkerStalled auto-nudge: {events:?}"
    );

    // Unchanged evidence on the next tick must still not nudge (dedup/suppression).
    let events2 = detector.detect_changes_at(
        &data,
        None,
        t0 + std::time::Duration::from_secs(30),
        base_utc,
    );
    assert!(
        !events2
            .iter()
            .any(|e| matches!(e, DirectorEvent::WorkerStalled { .. })),
        "repeat tick with same missing-transcript evidence must not nudge: {events2:?}"
    );
}

/// AC (b): effort scales the stall threshold. A base threshold of 300s with
/// an XHigh-effort worker (3x) must NOT fire at 310s elapsed — that's well
/// under the effective 900s threshold — while the same elapsed time on a
/// worker with no configured effort (1x, the pre-cas-09d0 default) DOES fire.
// app-test #[test]
pub fn test_09d0_xhigh_effort_worker_gets_longer_grace_before_stalling() {
    let base_utc = chrono::Utc::now();
    let t0 = std::time::Instant::now();

    let mut detector =
        DirectorEventDetector::new(vec!["lively-crow".to_string()], "supervisor".to_string());
    detector.set_stall_threshold_secs(300);

    let agent = with_effort(
        make_agent_working_stalled("agent-1", "lively-crow", "cas-0b7d", 5, Some(310), base_utc),
        cas_mux::Effort::XHigh,
    );
    let data = stalled_data_for(agent);
    detector.initialize(&data);

    let events = detector.detect_changes_at(&data, None, t0, base_utc);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, DirectorEvent::WorkerStalled { .. })),
        "an XHigh-effort worker at 310s elapsed (under the scaled 900s \
         threshold) must not be flagged stalled: {events:?}"
    );
}

/// Same elapsed time (310s) with no configured effort must still fire at the
/// unscaled base threshold — proves the scaling is additive, not a blanket
/// suppression, and that `None` effort preserves pre-cas-09d0 behavior.
// app-test #[test]
pub fn test_09d0_no_effort_worker_uses_unscaled_threshold() {
    let base_utc = chrono::Utc::now();
    let t0 = std::time::Instant::now();

    let mut detector =
        DirectorEventDetector::new(vec!["lively-crow".to_string()], "supervisor".to_string());
    detector.set_stall_threshold_secs(300);

    let data = stalled_data_for(make_agent_working_stalled(
        "agent-1",
        "lively-crow",
        "cas-0b7d",
        5,
        Some(310),
        base_utc,
    ));
    detector.initialize(&data);

    let events = detector.detect_changes_at(&data, None, t0, base_utc);
    assert!(
        events.iter().any(|e| matches!(
            e,
            DirectorEvent::WorkerStalled {
                escalate: false,
                ..
            }
        )),
        "no configured effort must use the unscaled base threshold: {events:?}"
    );
}

/// Pure-function coverage for the effort → multiplier table.
// app-test #[test]
pub fn test_09d0_effective_stall_threshold_secs_scaling_table() {
    assert_eq!(effective_stall_threshold_secs(300, None), 300);
    assert_eq!(
        effective_stall_threshold_secs(300, Some(cas_mux::Effort::Minimal)),
        300
    );
    assert_eq!(
        effective_stall_threshold_secs(300, Some(cas_mux::Effort::Low)),
        300
    );
    assert_eq!(
        effective_stall_threshold_secs(300, Some(cas_mux::Effort::Medium)),
        450
    );
    assert_eq!(
        effective_stall_threshold_secs(300, Some(cas_mux::Effort::High)),
        600
    );
    assert_eq!(
        effective_stall_threshold_secs(300, Some(cas_mux::Effort::XHigh)),
        900
    );
    // cas-556a: max has no token ceiling, so it earns the widest window.
    assert_eq!(
        effective_stall_threshold_secs(300, Some(cas_mux::Effort::Max)),
        1200
    );
}

/// The same production read gate also suppresses stall auto-nudges. A hold is
/// a deliberate supervisor pause, so neither idle nor stale-activity signals
/// should contact the worker until release.
// app-test #[test]
pub fn cas_6de2e_own_task_bound_reminder_is_a_declared_wait_not_a_stall() {
    // GH #1728: an in-progress worker set a 60-minute remind bound to its task
    // and ended its turn; worker_stalled still fired at 10 minutes.
    let base_utc = chrono::Utc::now();
    let mut detector =
        DirectorEventDetector::new(vec!["lively-crow".to_string()], "supervisor".to_string());
    detector.set_stall_threshold_secs(300);
    let mut data = stalled_data_for(make_agent_working_stalled(
        "agent-1", "lively-crow", "cas-1728", 5, Some(600), base_utc,
    ));
    data.reminders = vec![serde_json::from_value(serde_json::json!({
        "id": 1, "owner_id": "agent-1", "target_id": "agent-1", "message": "check the external event",
        "trigger_type": "time", "trigger_at": base_utc + chrono::Duration::minutes(50),
        "trigger_event": null, "trigger_filter": null, "status": "pending", "ttl_secs": 0,
        "created_at": base_utc - chrono::Duration::minutes(10), "fired_at": null, "cancelled_at": null,
        "fired_event": null, "task_id": "cas-1728",
    })).expect("reminder")];
    detector.initialize(&data);
    let stalls = |events: Vec<DirectorEvent>| events.into_iter()
        .filter(|event| matches!(event, DirectorEvent::WorkerStalled { .. })).count();
    for _ in 0..2 {
        assert_eq!(stalls(detector.detect_changes_at(&data, None, std::time::Instant::now(), base_utc)), 0);
    }
    // Once the reminder has fired and the worker is still quiet, the stall
    // ladder starts again.
    data.reminders[0].status = cas_store::ReminderStatus::Fired;
    assert_eq!(stalls(detector.detect_changes_at(&data, None, std::time::Instant::now(), base_utc)), 1);
}

// app-test #[test]
pub fn test_60dd_held_worker_never_flags_stalled() {
    let base_utc = chrono::Utc::now();
    let mut detector =
        DirectorEventDetector::new(vec!["lively-crow".to_string()], "supervisor".to_string());
    detector.set_stall_threshold_secs(300);
    detector.mark_worker_hold("lively-crow");
    let data = stalled_data_for(make_agent_working_stalled(
        "agent-1",
        "lively-crow",
        "cas-held",
        5,
        Some(900),
        base_utc,
    ));
    detector.initialize(&data);

    let events = detector.detect_changes_at(&data, None, std::time::Instant::now(), base_utc);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, DirectorEvent::WorkerStalled { .. })),
        "a held worker must not receive stall nudges: {events:?}"
    );
}

/// cas-73b89: a released worker with an in-progress task that does nothing
/// after release and has no pending reminder or message pages the
/// supervisor once. A pending reminder is a wake, so it raises nothing.
// app-test #[test]
pub fn released_worker_with_no_pending_wake_raises_supervisor_attention() {
    let base_utc = chrono::Utc::now();
    let mut detector =
        DirectorEventDetector::new(vec!["kind-hound".to_string()], "supervisor".to_string());
    detector.set_stall_threshold_secs(300);
    detector.mark_worker_hold("kind-hound");
    let mut data = stalled_data_for(make_agent_working_stalled(
        "agent-1", "kind-hound", "cas-927a", 5, None, base_utc,
    ));
    detector.initialize(&data);
    detector.clear_worker_hold("kind-hound");
    let mut stalls_at = |data: &DirectorData, secs: i64| -> Vec<DirectorEvent> {
        let at = base_utc + chrono::Duration::seconds(secs);
        detector
            .detect_changes_at(data, None, std::time::Instant::now(), at)
            .into_iter()
            .filter(|event| matches!(event, DirectorEvent::WorkerStalled { .. }))
            .collect()
    };

    assert!(stalls_at(&data, 0).is_empty(), "just released");
    data.reminders.push(
        serde_json::from_value(serde_json::json!({
            "id": 1, "owner_id": "agent-1", "target_id": "agent-1", "message": "red run done",
            "trigger_type": "event", "trigger_event": "task_completed", "status": "pending",
            "ttl_secs": 3600, "created_at": base_utc,
        }))
        .unwrap(),
    );
    assert!(stalls_at(&data, 301).is_empty(), "a pending reminder will wake it");
    data.reminders.clear();
    let events = stalls_at(&data, 302);
    assert!(
        matches!(
            events.as_slice(),
            [DirectorEvent::WorkerStalled { worker, task_id, escalate: true, .. }]
                if worker == "kind-hound" && task_id == "cas-927a"
        ),
        "{events:?}"
    );
    assert!(stalls_at(&data, 900).is_empty(), "once per release");
}

// app-test #[test]
pub fn ct2_p2_stall_episode_baseline_tracks_activity() {
    let now = chrono::Utc::now();
    let tick = std::time::Instant::now();
    for assigned_open in [false, true] {
        let mut data = if assigned_open {
            assigned_unstarted_data(now, 600)
        } else {
            stalled_data_for(make_agent_working_stalled("agent-1", "lively-crow", "cas-same", 0, Some(600), now))
        };
        let baseline = now - chrono::Duration::seconds(400);
        data.agents[0].latest_activity = Some(("tool_call".into(), baseline));
        let mut detector = DirectorEventDetector::new(vec!["lively-crow".into()], "supervisor".into());
        detector.set_stall_threshold_secs(300);
        detector.initialize(&data);
        let events = detector.detect_changes_at(&data, None, tick, now);
        let event = events.iter().find(|event| matches!(event, DirectorEvent::WorkerStalled { .. })).unwrap();
        assert_eq!(detector.worker_attention_episode_start(event), Some(baseline));
        let resumed = now + chrono::Duration::seconds(60);
        data.agents[0].latest_activity = Some(("tool_call".into(), resumed));
        data.agents[0].last_heartbeat = Some(resumed);
        detector.detect_changes_at(&data, None, tick + Duration::from_secs(60), resumed);
        let later = now + chrono::Duration::seconds(660);
        data.agents[0].last_heartbeat = Some(later);
        let events = detector.detect_changes_at(&data, None, tick + Duration::from_secs(660), later);
        let event = events.iter().find(|event| matches!(event, DirectorEvent::WorkerStalled { .. })).unwrap();
        assert_eq!(detector.worker_attention_episode_start(event), Some(resumed));
    }
}

// app-test #[test]
pub fn ct2_p2_sleep_poll_one_nudge_per_window() {
    let base = chrono::Utc::now();
    let tick = std::time::Instant::now();
    let mut detector = DirectorEventDetector::new(vec!["poller".into()], "supervisor".into());
    detector.set_stall_threshold_secs(300);
    let mut data = stalled_data_for(make_agent_working_stalled(
        "a",
        "poller",
        "cas-poll",
        0,
        Some(1800),
        base,
    ));
    detector.initialize(&data);
    let mut nudges = 0;
    let mut last_nudge = None;
    for seconds in (0..900).step_by(31) {
        let now = base + chrono::Duration::seconds(seconds);
        data.agents[0].last_heartbeat = Some(now);
        detector.set_transcript_age_override(HashMap::from([(
            "poller".into(),
            Some(Duration::from_secs(1800)),
        )]));
        detector.set_transcript_in_flight_override(HashMap::from([("poller".into(), false)]));
        let count = detector
            .detect_changes_at(&data, None, tick + Duration::from_secs(seconds as u64), now)
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    DirectorEvent::WorkerStalled {
                        escalate: false,
                        ..
                    }
                )
            })
            .count();
        if count > 0 {
            assert_eq!(count, 1);
            assert!(last_nudge.is_none_or(|last| seconds - last >= 300), "rolling threshold windows must never overlap");
            last_nudge = Some(seconds);
        }
        nudges += count;
        assert!(nudges <= 1 + seconds as usize / 300,
            "at most one nudge per threshold window at {seconds}s");
        detector.set_transcript_in_flight_override(HashMap::from([("poller".into(), true)]));
        assert!(
            !detector
                .detect_changes_at(&data, None, tick + Duration::from_secs(seconds as u64), now)
                .iter()
                .any(|e| matches!(e, DirectorEvent::WorkerStalled { .. }))
        );
    }
    // Once the loop ends, a genuinely silent worker can nudge again.
    let now = base + chrono::Duration::seconds(1500);
    data.agents[0].last_heartbeat = Some(now);
    detector.set_transcript_in_flight_override(HashMap::from([("poller".into(), false)]));
    assert!(
        detector
            .detect_changes_at(&data, None, tick + Duration::from_secs(1500), now)
            .iter()
            .any(|e| matches!(
                e,
                DirectorEvent::WorkerStalled {
                    escalate: false,
                    ..
                }
            ))
    );
}

// app-test #[test]
pub fn stall_cooldown_survives_checkpoint_streak_resets() {
    let base = chrono::Utc::now();
    let tick = std::time::Instant::now();
    let mut detector = DirectorEventDetector::new(vec!["poller".into()], "supervisor".into());
    detector.set_stall_threshold_secs(300);
    let mut data = stalled_data_for(make_agent_working_stalled(
        "a",
        "poller",
        "cas-poll",
        0,
        Some(1800),
        base,
    ));
    detector.initialize(&data);
    assert!(
        detector
            .detect_changes_at(&data, None, tick, base)
            .iter()
            .any(|e| matches!(
                e,
                DirectorEvent::WorkerStalled {
                    escalate: false,
                    ..
                }
            ))
    );
    let stale = data.agents[0].latest_activity.clone();
    data.agents[0].latest_activity = Some(("progress".into(), base));
    detector.detect_changes_at(&data, None, tick, base);
    // Even if a later snapshot loses that evidence, the cooldown survives.
    data.agents[0].latest_activity = stale;
    let now = base + chrono::Duration::seconds(31);
    data.agents[0].last_heartbeat = Some(now);
    assert!(
        !detector
            .detect_changes_at(&data, None, tick + Duration::from_secs(31), now)
            .iter()
            .any(|e| matches!(e, DirectorEvent::WorkerStalled { .. }))
    );
}

// app-test #[test]
pub fn ct2_p2_no_stall_while_tool_open() {
    test_7e85_in_flight_tool_call_suppresses_stall_alert();
}

// app-test #[test]
pub fn ct2_p2_transcript_activity_within_threshold() {
    let base = chrono::Utc::now();
    let mut detector = DirectorEventDetector::new(vec!["poller".into()], "supervisor".into());
    detector.set_stall_threshold_secs(600);
    detector.set_transcript_age_override(HashMap::from([("poller".into(), Some(Duration::from_secs(400)))]));
    let data = stalled_data_for(make_agent_working_stalled("a", "poller", "cas-poll", 0, Some(900), base));
    detector.initialize(&data);
    assert!(!detector.detect_changes_at(&data, None, std::time::Instant::now(), base).iter().any(|e| matches!(e, DirectorEvent::WorkerStalled { .. })));
}

// app-test #[test]
pub fn stall_confirmation_does_not_open_stores_below_threshold() {
    let root = tempfile::tempdir().unwrap();
    let now = chrono::Utc::now();
    for assigned_open in [false, true] {
        let data = if assigned_open { assigned_unstarted_data(now, 10) }
            else { stalled_data_for(make_agent_working_stalled("a", "lively-crow", "cas-probe", 0, Some(10), now)) };
        let mut detector = DirectorEventDetector::new(vec!["lively-crow".into()], "supervisor".into());
        detector.set_stall_threshold_secs(300);
        detector.set_cas_root(root.path().into());
        detector.initialize(&data);
        assert!(!detector.detect_changes_at(&data, None, std::time::Instant::now(), now).iter().any(|e| matches!(e, DirectorEvent::WorkerStalled { .. })));
        assert!(!root.path().join("cas.db").exists(), "a below-threshold tick must not resolve/open the agent store");
    }
}

// app-test #[test]
pub fn stall_confirmation_real_resolution_failure_keeps_checkpoint_fallback() {
    let root = tempfile::tempdir().unwrap();
    let now = chrono::Utc::now();
    let data = stalled_data_for(make_agent_working_stalled("a", "unknown-worker", "cas-probe", 0, Some(900), now));
    let mut detector = DirectorEventDetector::new(vec!["unknown-worker".into()], "supervisor".into());
    detector.set_stall_threshold_secs(300);
    detector.set_cas_root(root.path().into());
    detector.initialize(&data);
    assert!(detector.detect_changes_at(&data, None, std::time::Instant::now(), now).iter().any(|e| matches!(e, DirectorEvent::WorkerStalled { escalate: false, .. })));
}

// app-test #[test]
pub fn stall_confirmation_real_codex_open_call_suppresses_then_cold_closed_call_recovers() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let root = tempfile::tempdir().unwrap();
    let account = tempfile::tempdir().unwrap();
    let rollout = account.path().join("sessions/2026/10/15/rollout-stall-real.jsonl");
    std::fs::create_dir_all(rollout.parent().unwrap()).unwrap();
    let now = chrono::Utc::now();
    let mut worker = Agent::new_with_role("real-codex-session".into(), "real-stall-poller".into(), AgentRole::Worker);
    worker.machine_id = Some(Agent::get_or_generate_machine_id());
    worker.factory_session = Some("registered-stall-run".into());
    worker.metadata.insert("worker_cli".into(), "codex".into());
    worker.metadata.insert("worker_account_dir".into(), account.path().to_str().unwrap().into());
    worker.metadata.insert("clone_path".into(), root.path().to_str().unwrap().into());
    let store = cas_store::SqliteAgentStore::open(root.path()).unwrap();
    store.init().unwrap();
    store.register(&worker).unwrap();
    let meta = serde_json::json!({"type":"session_meta","payload":{"session_id":worker.id,"cwd":root.path(),"originator":"codex_cli_rs","source":"cli"}});
    let call = serde_json::json!({"type":"response_item","payload":{"type":"function_call","call_id":"open","name":"shell","arguments":"{}"}});
    let cold = std::time::SystemTime::now() - Duration::from_secs(1800);
    std::fs::write(&rollout, format!("{meta}\n{call}\n")).unwrap();
    std::fs::File::open(&rollout).unwrap().set_modified(cold).unwrap();
    integration::host().assert_codex_rollout(&root, &worker, &rollout);
    let mut data = stalled_data_for(make_agent_working_stalled(&worker.id, &worker.name, "cas-real", 0, Some(1800), now));
    let mut detector = DirectorEventDetector::new(vec![worker.name.clone()], "supervisor".into());
    detector.set_cas_root(root.path().into());
    detector.set_stall_threshold_secs(300);
    detector.initialize(&data);
    let tick = std::time::Instant::now();
    assert!(!detector.detect_changes_at(&data, None, tick, now).iter().any(|e| matches!(e, DirectorEvent::WorkerStalled { .. })));
    let result = serde_json::json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"open","output":"done"}});
    std::fs::write(&rollout, format!("{meta}\n{call}\n{result}\n")).unwrap();
    std::fs::File::open(&rollout).unwrap().set_modified(cold).unwrap();
    // cas-54f2: reproduce a detached capped producer that outlives the
    // five-minute stall window after its launch tool call has returned.
    let tasks = crate::store::open_task_store_local(root.path()).unwrap();
    let mut task = Task::new("cas-real".into(), "Registered test build".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some(worker.id.clone());
    tasks.add(&task).unwrap();
    let log = root.path().join("capped-run.log");
    std::fs::write(&log, "").unwrap();
    let run = crate::factory_worker_runs::register(root.path(), root.path(), &log, now).unwrap().unwrap();
    crate::factory_worker_runs::bind(root.path(), &run, std::process::id()).unwrap();
    let later = now + chrono::Duration::seconds(301);
    data.agents[0].last_heartbeat = Some(later);
    assert!(!detector.detect_changes_at(&data, None, tick + Duration::from_secs(301), later).iter().any(|e| matches!(e, DirectorEvent::WorkerStalled { .. })),
        "a registered capped run is still working after the five-minute window");
    crate::factory_worker_runs::finish(root.path(), &run, 1, later).unwrap();
    crate::factory_worker_runs::finish(root.path(), &run, 1, later).unwrap();
    let queue = crate::store::open_prompt_queue_store(root.path()).unwrap();
    let notices = queue.peek_all(10).unwrap();
    assert_eq!(notices.len(), 1, "the completed run reaches its worker exactly once");
    assert_eq!(notices[0].target, worker.name);
    assert_eq!(crate::factory_worker_runs::snapshot(root.path(), &worker.name, Some(&task.id), later).unwrap().completion.unwrap().exit_code, Some(1));
    let finished = now + chrono::Duration::seconds(601);
    data.agents[0].last_heartbeat = Some(finished);
    assert!(detector.detect_changes_at(&data, None, tick + Duration::from_secs(601), finished).iter().any(|e| matches!(e, DirectorEvent::WorkerStalled { escalate: false, .. })),
        "a finished registered run cannot mask a quiet worker indefinitely");
    let reopened = serde_json::json!({"type":"response_item","payload":{"type":"function_call","call_id":"reopened","name":"shell","arguments":"{}"}});
    std::fs::write(&rollout, format!("{meta}\n{call}\n{result}\n{reopened}\n")).unwrap();
    std::fs::File::open(&rollout).unwrap().set_modified(cold).unwrap();
    let at = finished + chrono::Duration::seconds(1);
    data.agents[0].last_heartbeat = Some(at);
    assert!(!detector.detect_changes_at(&data, None, tick + Duration::from_secs(602), at).iter().any(|e| matches!(e, DirectorEvent::WorkerStalled { .. })));
    assert_eq!(detector.stall_probe_count, 4, "a transcript write invalidates the cached cold verdict immediately");
}

// app-test #[test]
pub fn cold_stall_confirmation_backs_off_real_probes_between_ticks() {
    let root = tempfile::tempdir().unwrap();
    let now = chrono::Utc::now();
    let mut data = stalled_data_for(make_agent_working_stalled("a", "cold-worker", "cas-cold", 0, Some(900), now));
    let mut detector = DirectorEventDetector::new(vec!["cold-worker".into()], "supervisor".into());
    detector.set_cas_root(root.path().into());
    detector.set_stall_threshold_secs(300);
    detector.initialize(&data);
    let tick = std::time::Instant::now();
    for seconds in 0..5 {
        let at = now + chrono::Duration::seconds(seconds);
        data.agents[0].last_heartbeat = Some(at);
        detector.detect_changes_at(&data, None, tick + Duration::from_secs(seconds as u64), at);
    }
    assert_eq!(detector.stall_probe_count, 1, "cold workers must not scan /proc and reopen stores on every pass");
}

/// spec-4c5b §7 gate test (C2, cas-223f): with health probes deferred to the
/// jobs runtime, N detector passes over a stuck worker ask for one
/// `WorkerHealthProbe` per cas-7156 backoff step (5, 10, 20, 40, 60 s), never
/// a second one while the first is still running, and the stall fires from
/// the probe's verdict once it lands. Fake clock: one pass per second, each
/// probe takes two passes.
// app-test #[test]
pub fn flv2_worker_health_probe_single_flight() {
    let root = tempfile::tempdir().unwrap();
    let now = chrono::Utc::now();
    let mut data = stalled_data_for(make_agent_working_stalled(
        "a",
        "stuck-worker",
        "cas-stuck",
        0,
        Some(900),
        now,
    ));
    let mut detector = DirectorEventDetector::new(vec!["stuck-worker".into()], "supervisor".into());
    detector.set_cas_root(root.path().into());
    detector.set_stall_threshold_secs(300);
    detector.set_deferred_health_probes(true);
    detector.initialize(&data);
    let tick = std::time::Instant::now();

    let mut probed_at = Vec::new();
    let mut running: Option<(i64, WorkerHealthRequest)> = None;
    let mut stalled_at = None;
    for second in 0..=100i64 {
        if let Some((asked, request)) = running.take() {
            if second >= asked + 2 {
                detector.apply_worker_health_report(WorkerHealthReport::verdict(&request, true));
            } else {
                running = Some((asked, request));
            }
        }
        let at = now + chrono::Duration::seconds(second);
        data.agents[0].last_heartbeat = Some(at);
        let events =
            detector.detect_changes_at(&data, None, tick + Duration::from_secs(second as u64), at);
        if stalled_at.is_none()
            && events
                .iter()
                .any(|e| matches!(e, DirectorEvent::WorkerStalled { escalate: false, .. }))
        {
            stalled_at = Some(second);
        }
        let mut requests = detector.take_worker_health_requests();
        assert!(requests.len() <= 1, "one probe per worker and task at {second}s: {requests:?}");
        if let Some(request) = requests.pop() {
            assert!(
                running.is_none(),
                "a second probe was asked for at {second}s while one was still running"
            );
            assert_eq!((request.worker.as_str(), request.task.as_str()), ("stuck-worker", "cas-stuck"));
            probed_at.push(second);
            running = Some((second, request));
        }
    }
    assert_eq!(probed_at, vec![0, 5, 15, 35, 75], "one probe per backoff step");
    assert_eq!(
        stalled_at,
        Some(2),
        "undecided while the first probe runs; the stall fires when its verdict lands"
    );
    assert_eq!(detector.stall_probe_count, 0, "no probe ran on the detector's thread");
}

/// cas-3b16 (C2 review round 2, L1): with deferred probes, stall confirmation
/// never stats a transcript on the loop. A cached verdict is invalidated by a
/// write the snapshot job saw (its fingerprints), and a snapshot read older
/// than the probe is not mistaken for a write.
// app-test #[test]
pub fn c3b16_deferred_stall_check_reads_no_transcript_on_the_loop() {
    let dir = tempfile::tempdir().unwrap();
    let transcript = dir.path().join("transcript.jsonl");
    std::fs::write(&transcript, "{\"type\":\"assistant\"}\n").unwrap();
    let probed_at = std::time::SystemTime::now() - Duration::from_secs(60);
    std::fs::File::options()
        .write(true)
        .open(&transcript)
        .unwrap()
        .set_modified(probed_at)
        .unwrap();
    let probed = transcript_fingerprint(&transcript);
    assert!(probed.is_some());

    let now = chrono::Utc::now();
    let mut detector = DirectorEventDetector::new(vec!["w".into()], "supervisor".into());
    detector.set_deferred_health_probes(true);
    detector.apply_worker_health_report(WorkerHealthReport {
        worker: "w".into(),
        task: "cas-t".into(),
        confirmed: true,
        transcript_path: Some(transcript.clone()),
        fingerprint: probed,
        activity: None,
        delay_secs: 60,
        requested_at: now,
    });
    assert_eq!(detector.stall_transcript_paths(), vec![transcript.clone()]);

    // The worker writes. Nothing on the loop looks at the file, so the
    // cached verdict holds until a snapshot job reads the new fingerprint.
    std::fs::write(&transcript, "{\"type\":\"assistant\"}\n{\"type\":\"user\"}\n").unwrap();
    let later = now + chrono::Duration::seconds(1);
    assert_eq!(detector.transcript_confirms_stall("w", "cas-t", later, 300), Some(true));
    assert!(detector.take_worker_health_requests().is_empty());

    // A snapshot read from before the probe is not a write.
    let older = Some((probed_at - Duration::from_secs(30), 1));
    detector.observe_transcript_fingerprints([(transcript.clone(), older)].into_iter().collect());
    assert_eq!(detector.transcript_confirms_stall("w", "cas-t", later, 300), Some(true));
    assert!(detector.take_worker_health_requests().is_empty());

    // The snapshot job saw the write: the verdict is invalidated and probed
    // again from scratch.
    detector.observe_transcript_fingerprints(
        [(transcript.clone(), transcript_fingerprint(&transcript))].into_iter().collect(),
    );
    assert_eq!(detector.transcript_confirms_stall("w", "cas-t", later, 300), None);
    let requests = detector.take_worker_health_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].delay_secs, 5, "a write restarts the backoff");
    assert_eq!(detector.stall_probe_count, 0, "no probe ran on the detector's thread");
}
