use super::{
    PaneWakeState, SILENCE_FOR_ACTIVE_RECIPIENT_WAKE, ToolCallEvidence, WakeOutcome,
    WakeSender, WorkerWaitState,
};
use crate::factory::daemon::FactoryDaemon;
use crate::factory::director::{AgentSummary, DirectorData};
use cas_types::{AgentRole, AgentStatus};
use std::collections::HashMap;
use std::time::Duration;

const SUPERVISOR: &str = "bright-merlin-99";
const WORKER: &str = "gentle-otter-12";

fn registered(role: AgentRole, name: &str) -> WakeSender {
    WakeSender::Registered {
        role,
        name: name.to_string(),
    }
}

/// A parked worker's pane: its harness repaints (a status line, a
/// spinner), so it has been silent for well under a second.
fn repainting_pane(tool_call: ToolCallEvidence) -> PaneWakeState {
    PaneWakeState {
        composer_dirty: false,
        ready_for_injection: true,
        silent_for: Some(Duration::from_millis(300)),
        tool_call,
    }
}

const WAITING: WorkerWaitState = WorkerWaitState {
    harness_waiting_for_input: true,
    task_blocked: false,
};
const BLOCKED: WorkerWaitState = WorkerWaitState {
    harness_waiting_for_input: false,
    task_blocked: true,
};
const RUNNING: WorkerWaitState = WorkerWaitState {
    harness_waiting_for_input: false,
    task_blocked: false,
};

/// The worker holds its (blocked) task, and the registry calls it active
/// from a fresh heartbeat and recent activity: the field shape.
fn data() -> DirectorData {
    let now = chrono::Utc::now();
    let agent = |name: &str, task: Option<&str>| AgentSummary {
        id: format!("id-{name}"),
        name: name.to_string(),
        status: AgentStatus::Active,
        registered_at: now,
        current_task: task.map(str::to_string),
        latest_activity: Some(("checkpoint".to_string(), now)),
        last_heartbeat: Some(now),
        pending_messages: 0,
        pending_supervisor_messages: 0,
        latest_supervisor_message_at: None,
        active_lease: None,
        effort: None,
        qa_reviewer_between_rounds: false,
    };
    DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![],
        epic_tasks: vec![],
        agents: vec![
            agent(SUPERVISOR, Some("cas-epic")),
            agent(WORKER, Some("cas-f056")),
        ],
        activity: vec![],
        agent_id_to_name: HashMap::new(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    }
}

fn ordinary_policy(sender: &WakeSender, pane: PaneWakeState) -> super::WakeDecision {
    FactoryDaemon::delivery_wake_decision(
        &data(),
        WORKER,
        SUPERVISOR,
        sender,
        "supervisor",
        "Decision: take option B and re-park.",
        pane,
        chrono::Utc::now(),
    )
}

// app-test #[test]
pub fn same_session_supervisor_decision_wakes_a_parked_worker_promptly() {
    let supervisor = registered(AgentRole::Supervisor, SUPERVISOR);
    for tool_call in [ToolCallEvidence::Idle, ToolCallEvidence::Unknown] {
        let pane = repainting_pane(tool_call);
        // The regression: the ordinary policy declines this exact row.
        let before = ordinary_policy(&supervisor, pane);
        assert!(!before.allowed, "{tool_call:?}: {}", before.reason);
        assert_eq!(before.kind, WakeOutcome::DeclinedByPolicy);

        let decision = FactoryDaemon::supervisor_decision_wake(
            WORKER,
            SUPERVISOR,
            &supervisor,
            WAITING,
            pane,
        )
        .expect("a waiting worker is in the supervisor-decision class");
        assert!(decision.allowed, "{tool_call:?}: {}", decision.reason);
        assert_eq!(decision.kind, WakeOutcome::Allowed);
    }

    // A blocked task is durable too; it only needs the short settle.
    let settled = PaneWakeState {
        silent_for: Some(Duration::from_secs(3)),
        ..repainting_pane(ToolCallEvidence::Unknown)
    };
    assert!(
        FactoryDaemon::supervisor_decision_wake(
            WORKER,
            SUPERVISOR,
            &supervisor,
            BLOCKED,
            settled
        )
        .unwrap()
        .allowed
    );
    assert!(settled.silent_for < Some(SILENCE_FOR_ACTIVE_RECIPIENT_WAKE));
    assert!(!ordinary_policy(&supervisor, settled).allowed);
}

// app-test #[test]
pub fn hard_vetoes_still_hold_for_a_supervisor_decision() {
    let supervisor = registered(AgentRole::Supervisor, SUPERVISOR);
    let in_flight = repainting_pane(ToolCallEvidence::InFlight);
    let draft = PaneWakeState {
        composer_dirty: true,
        ..repainting_pane(ToolCallEvidence::Idle)
    };
    let not_ready = PaneWakeState {
        ready_for_injection: false,
        ..repainting_pane(ToolCallEvidence::Idle)
    };
    for pane in [in_flight, draft, not_ready] {
        let decision = FactoryDaemon::supervisor_decision_wake(
            WORKER,
            SUPERVISOR,
            &supervisor,
            WAITING,
            pane,
        )
        .unwrap();
        assert!(!decision.allowed, "{pane:?}");
    }
    // A blocked task that is still repainting waits for the short settle.
    let unsettled = FactoryDaemon::supervisor_decision_wake(
        WORKER,
        SUPERVISOR,
        &supervisor,
        BLOCKED,
        repainting_pane(ToolCallEvidence::Unknown),
    )
    .unwrap();
    assert!(!unsettled.allowed, "{}", unsettled.reason);
}

// app-test #[test]
pub fn ordinary_message_to_a_running_worker_keeps_the_normal_policy() {
    let supervisor = registered(AgentRole::Supervisor, SUPERVISOR);
    let pane = repainting_pane(ToolCallEvidence::Idle);
    assert_eq!(
        FactoryDaemon::supervisor_decision_wake(WORKER, SUPERVISOR, &supervisor, RUNNING, pane),
        None,
        "a worker mid-turn is not in the class"
    );
    assert!(!ordinary_policy(&supervisor, pane).allowed);
    // The supervisor pane is never this class's target.
    assert_eq!(
        FactoryDaemon::supervisor_decision_wake(
            SUPERVISOR,
            SUPERVISOR,
            &supervisor,
            WAITING,
            pane
        ),
        None
    );
}

// app-test #[test]
pub fn forged_or_foreign_session_senders_cannot_use_the_supervisor_decision_wake() {
    let pane = repainting_pane(ToolCallEvidence::Idle);
    for sender in [
        WakeSender::Unstamped,
        WakeSender::Unattributed,
        WakeSender::Unresolvable,
        WakeSender::Daemon,
        // A worker naming itself after the supervisor is still a worker.
        registered(AgentRole::Worker, SUPERVISOR),
        // A supervisor of another factory session sharing the store.
        registered(AgentRole::Supervisor, "other-session-supervisor"),
    ] {
        for wait in [WAITING, BLOCKED] {
            assert_eq!(
                FactoryDaemon::supervisor_decision_wake(
                    WORKER, SUPERVISOR, &sender, wait, pane
                ),
                None,
                "{sender:?} must not use the supervisor-decision wake"
            );
        }
        assert!(
            !ordinary_policy(&sender, pane).allowed,
            "{sender:?} falls back to the ordinary policy, which declines"
        );
    }
}

/// cas-901f: a reminder the daemon fired for a worker reaches it once its
/// turn has ended, though its harness keeps repainting the pane.
// app-test #[test]
pub fn cas_901f_fired_self_reminder_wakes_a_worker_whose_turn_has_ended() {
    let pane = repainting_pane(ToolCallEvidence::Idle);
    assert!(!ordinary_policy(&WakeSender::Daemon, pane).allowed, "the live decline");
    let decision = FactoryDaemon::self_reminder_wake(WORKER, SUPERVISOR, WAITING, pane)
        .expect("a worker waiting for input is in the class");
    assert!(decision.allowed, "{}", decision.reason);
    // A worker mid-turn, the supervisor pane and a pending tool call keep
    // their existing protection.
    assert_eq!(FactoryDaemon::self_reminder_wake(WORKER, SUPERVISOR, RUNNING, pane), None);
    assert_eq!(FactoryDaemon::self_reminder_wake(SUPERVISOR, SUPERVISOR, WAITING, pane), None);
    let in_flight = repainting_pane(ToolCallEvidence::InFlight);
    assert!(!FactoryDaemon::self_reminder_wake(WORKER, SUPERVISOR, WAITING, in_flight).unwrap().allowed);
}

/// cas-cd3f: the startup brief a `cas claude` launch queues wakes the new
/// supervisor, whose harness has not taken a turn, a fresh heartbeat and
/// a repainting pane notwithstanding. Drives the real enqueue.
// app-test #[test]
pub fn cas_cd3f_startup_brief_wakes_a_freshly_launched_supervisor() {
    use crate::store::detect::open_prompt_queue_store;
    let tmp = tempfile::tempdir().unwrap();
    crate::factory::queue_supervisor_intro_prompt(
        tmp.path(), SUPERVISOR, cas_mux::SupervisorCli::Claude, &[], None, None,
    );
    let queue = open_prompt_queue_store(tmp.path()).unwrap();
    let row = queue.peek_for_targets(&[SUPERVISOR], None, 10).unwrap().remove(0);
    let sender = FactoryDaemon::wake_sender_from_origin(row.origin.as_ref(), None);
    let decide = |pane| {
        FactoryDaemon::supervisor_wake_decision(
            &data(), SUPERVISOR, SUPERVISOR, &sender, &row.source, &row.prompt, pane,
            chrono::Utc::now(),
        )
    };
    let fresh = repainting_pane(ToolCallEvidence::Unknown);
    let decision = decide(fresh);
    assert!(decision.allowed, "{}", decision.reason);
    // An operator draft, a pane not yet ready and a tool call in flight
    // still hold it.
    assert!(!decide(PaneWakeState { composer_dirty: true, ..fresh }).allowed);
    assert!(!decide(PaneWakeState { ready_for_injection: false, ..fresh }).allowed);
    assert!(!decide(repainting_pane(ToolCallEvidence::InFlight)).allowed);
}
