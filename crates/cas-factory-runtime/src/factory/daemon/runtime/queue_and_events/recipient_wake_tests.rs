use super::subdir_test_hooks::subdir_hooks;
use super::{
    PaneWakeState, SILENCE_FOR_ACTIVE_RECIPIENT_WAKE, SILENCE_FOR_IDLE_RECIPIENT_WAKE,
    SupervisorWakeClass, ToolCallEvidence, WakeOutcome, WakeSender, is_exact_agent_name_match,
};
use crate::factory::daemon::FactoryDaemon;
use crate::factory::director::{AgentSummary, DirectorData};
use cas_types::AgentStatus;
use std::collections::HashMap;

// cas-893c: idle-nudge eligibility (`FactoryDaemon::worker_looks_idle`).

pub fn agent_summary(
    name: &str,
    current_task: Option<&str>,
    last_heartbeat: Option<chrono::DateTime<chrono::Utc>>,
    latest_activity: Option<chrono::DateTime<chrono::Utc>>,
) -> AgentSummary {
    AgentSummary {
        id: format!("id-{name}"),
        name: name.to_string(),
        status: AgentStatus::Active,
        registered_at: chrono::Utc::now(),
        current_task: current_task.map(str::to_string),
        latest_activity: latest_activity.map(|ts| ("checkpoint".to_string(), ts)),
        last_heartbeat,
        pending_messages: 0,
        pending_supervisor_messages: 0,
        latest_supervisor_message_at: None,
        active_lease: None,
        effort: None,
        qa_reviewer_between_rounds: false,
    }
}

pub fn director_data_with(agents: Vec<AgentSummary>) -> DirectorData {
    DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![],
        epic_tasks: vec![],
        agents,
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

#[test]
pub fn worker_looks_idle_true_for_taskless_worker_with_no_signals() {
    let now = chrono::Utc::now();
    let data = director_data_with(vec![agent_summary("swift-fox", None, None, None)]);
    assert!(
        FactoryDaemon::worker_looks_idle(&data, "swift-fox", now),
        "no current task and no heartbeat/activity data at all must read as idle \
         (an absent signal is inactive, not treated as busy — mirrors the \
         director's WorkerIdle gate)"
    );
}

#[test]
pub fn worker_looks_idle_false_when_current_task_set() {
    let now = chrono::Utc::now();
    let data = director_data_with(vec![agent_summary(
        "swift-fox",
        Some("cas-1234"),
        None,
        None,
    )]);
    assert!(
        !FactoryDaemon::worker_looks_idle(&data, "swift-fox", now),
        "a worker holding a current task must never be nudged"
    );
}

#[test]
pub fn worker_looks_idle_false_when_heartbeat_and_activity_both_fresh() {
    let now = chrono::Utc::now();
    let data = director_data_with(vec![agent_summary(
        "swift-fox",
        None,
        Some(now - chrono::Duration::seconds(5)),
        Some(now - chrono::Duration::seconds(5)),
    )]);
    assert!(
        !FactoryDaemon::worker_looks_idle(&data, "swift-fox", now),
        "fresh heartbeat + fresh activity means between-turns, not idle — \
         nudging here would type into a pane that's still mid-work"
    );
}

#[test]
pub fn worker_looks_idle_true_when_heartbeat_or_activity_is_stale() {
    let now = chrono::Utc::now();
    // Heartbeat long past FRESH_HEARTBEAT_SECS (60s).
    let data = director_data_with(vec![agent_summary(
        "swift-fox",
        None,
        Some(now - chrono::Duration::seconds(300)),
        Some(now - chrono::Duration::seconds(5)),
    )]);
    assert!(
        FactoryDaemon::worker_looks_idle(&data, "swift-fox", now),
        "a stale heartbeat alone is enough to fail the fresh+recent AND gate, \
         so this must read as idle even with recent activity recorded"
    );
}

#[test]
pub fn worker_looks_idle_false_for_unknown_agent() {
    let now = chrono::Utc::now();
    let data = director_data_with(vec![]);
    assert!(
        !FactoryDaemon::worker_looks_idle(&data, "ghost-worker", now),
        "an agent absent from DirectorData (e.g. mid-spawn) must not be \
         guessed idle — fall back to the plain inbox write"
    );
}

#[test]
pub fn idle_nudge_excludes_supervisor_display_name_but_keeps_idle_worker() {
    let now = chrono::Utc::now();
    let data = director_data_with(vec![
        agent_summary("cosmic-bear-43", None, None, None),
        agent_summary("swift-fox", None, None, None),
    ]);

    assert!(
        !FactoryDaemon::target_looks_like_idle_worker(
            &data,
            "cosmic-bear-43",
            "cosmic-bear-43",
            now,
        ),
        "a supervisor addressed by display name must receive only the inbox write, never a \
         second PTY delivery"
    );
    assert!(
        FactoryDaemon::target_looks_like_idle_worker(&data, "swift-fox", "cosmic-bear-43", now,),
        "an idle worker target must remain eligible for the PTY nudge"
    );
}

/// A real lifecycle payload — the only thing the wake accepts as
/// corroboration that a `lifecycle-wake:` source is genuine.
pub fn awaiting_merge_payload(task_id: &str) -> String {
    format!(
        "<task-lifecycle transition=\"task_awaiting_merge\" task_id=\"{task_id}\" \
         old=\"in_progress\" new=\"awaiting_merge\" actor=\"swift-fox\" \
         notification_id=\"41\" occurrence=\"2026-08-06T02:10:00+00:00\">\n\
         Task {task_id} — MERGE REQUIRED\n\
         </task-lifecycle>"
    )
}


/// A pane that has been silent long enough to wake even a recipient the
/// registry calls active, with no outstanding tool call.
/// cas-15f2: two supervisors sharing a clone have no other channel to each
/// other. An inbox-only row is found by polling, which is how a release
/// gate went uncoordinated on 2026-09-04.
#[test]
pub fn a_peer_supervisors_message_wakes_the_supervisor_pane() {
    let now = chrono::Utc::now();
    let data = director_data_with(vec![agent_summary("cosmic-bear-43", None, None, None)]);

    let decision = FactoryDaemon::supervisor_wake_decision(
        &data,
        "cosmic-bear-43",
        "cosmic-bear-43",
        &supervisor_sender("noble-lynx-44"),
        "noble-lynx-44",
        "Release gate: hold the merge queue until my epic lands.",
        quiet_pane(),
        now,
    );

    assert!(
        decision.allowed,
        "a registered peer supervisor must reach the pane: {}",
        decision.reason
    );
}

/// cas-d9a8 CLOSES THE cas-15f2 BYPASS. This is the exact attack the old
/// gate allowed: `cas factory message --from "<a real supervisor's name>"`
/// produced a row whose `source` the roster DID resolve to a Supervisor,
/// so `is_peer_supervisor_message` returned true and the row skipped
/// cas-3dcb's envelope corroboration entirely and obtained a PTY write
/// carrying arbitrary text. The old test could not see it, because it
/// modelled the forgery as "the roster said no".
///
/// Now the roster is not asked. A row from that route carries no
/// server-stamped origin, and an unstamped row never wakes — no matter
/// whose name it spells.
#[test]
pub fn a_forged_supervisor_name_still_cannot_wake_the_pane() {
    let now = chrono::Utc::now();
    let data = director_data_with(vec![agent_summary("cosmic-bear-43", None, None, None)]);

    let decision = FactoryDaemon::supervisor_wake_decision(
        &data,
        "cosmic-bear-43",
        "cosmic-bear-43",
        // `noble-lynx-44` IS a registered supervisor. Under the old gate
        // that name alone was enough. The row is unstamped because the
        // route that wrote it could not name its caller.
        &WakeSender::Unstamped,
        "noble-lynx-44",
        "Release gate: hold the merge queue.",
        quiet_pane(),
        now,
    );

    assert!(!decision.allowed, "{}", decision.reason);
    assert_eq!(decision.kind, WakeOutcome::NotApplicable);

    // A stamped row whose agent id no longer resolves is equally refused:
    // deregistration is not a shortcut.
    let stale = FactoryDaemon::supervisor_wake_decision(
        &data,
        "cosmic-bear-43",
        "cosmic-bear-43",
        &WakeSender::Unresolvable,
        "noble-lynx-44",
        "Release gate: hold the merge queue.",
        quiet_pane(),
        now,
    );
    assert!(!stale.allowed, "{}", stale.reason);
}

/// Authenticated worker field reports use the same idle gate as peers.
#[test]
pub fn an_ordinary_worker_message_wakes_an_idle_supervisor_cas_1e7e2() {
    let now = chrono::Utc::now();
    let data = director_data_with(vec![agent_summary("cosmic-bear-43", None, None, None)]);

    let decision = FactoryDaemon::supervisor_wake_decision(
        &data,
        "cosmic-bear-43",
        "cosmic-bear-43",
        &worker_sender("daring-marten-11"),
        "daring-marten-11",
        "ready to merge",
        quiet_pane(),
        now,
    );

    assert!(decision.allowed);
    assert_eq!(decision.kind, WakeOutcome::Allowed);
}

/// THE BUG cas-d9a8 EXISTS FOR. A registered worker's merge request is the
/// message whose entire purpose is to unblock the supervisor, and it was
/// inbox-only: notification 24346 parked a completed task in
/// `AwaitingMerge` and waited for a poll.
///
/// Note the two factors. The same worker sending the same words WITHOUT
/// the CAS-attached envelope stays inbox-only — free text does not wake a
/// supervisor, which is what keeps cas-dab2's stolen-typing symptom from
/// returning through ordinary chatter.
#[test]
pub fn a_registered_workers_merge_request_wakes_the_supervisor_pane() {
    let now = chrono::Utc::now();
    let data = director_data_with(vec![agent_summary("cosmic-bear-43", None, None, None)]);
    let envelope = crate::prompt_revalidation::MergeRequestEnvelope {
        task_id: "cas-d9a8".to_string(),
        branch_tip: "a".repeat(40),
        target_branch: "epic/cas-55aa".to_string(),
        target_branch_tip: "b".repeat(40),
        anchor_tip: None,
        commits_not_on_target_base: 0,
        pr_number: None,
        source_freshness_unavailable: None,
    };
    let body = crate::prompt_revalidation::attach_merge_request_envelope(
        "MERGE REQUIRED for cas-d9a8",
        &envelope,
    );

    let decision = FactoryDaemon::supervisor_wake_decision(
        &data,
        "cosmic-bear-43",
        "cosmic-bear-43",
        &worker_sender("swift-fox"),
        "swift-fox",
        &body,
        quiet_pane(),
        now,
    );
    assert!(
        decision.allowed,
        "a worker's merge request must reach the pane without a poll: {}",
        decision.reason
    );

    // Ordinary authenticated text now qualifies too, without a typed merge class.
    let free_text = FactoryDaemon::supervisor_wake_decision(
        &data,
        "cosmic-bear-43",
        "cosmic-bear-43",
        &worker_sender("swift-fox"),
        "swift-fox",
        "MERGE REQUIRED for cas-d9a8",
        quiet_pane(),
        now,
    );
    assert!(free_text.allowed, "{}", free_text.reason);
    assert_eq!(free_text.kind, WakeOutcome::Allowed);

    // Same envelope, unstamped row: a client that copies the envelope
    // grammar out of a transcript still cannot type into the pane.
    let forged = FactoryDaemon::supervisor_wake_decision(
        &data,
        "cosmic-bear-43",
        "cosmic-bear-43",
        &WakeSender::Unstamped,
        "swift-fox",
        &body,
        quiet_pane(),
        now,
    );
    assert!(!forged.allowed, "{}", forged.reason);
}

/// cas-8725: a blocker is the second message a lane cannot make progress
/// without, and it was free text — so it stayed inbox-only and was found by
/// polling. `blocker=true` makes CAS attach the envelope; the gate keys on
/// that, never on the sender's words.
#[test]
pub fn a_registered_workers_blocker_envelope_wakes_the_supervisor_pane() {
    let now = chrono::Utc::now();
    let data = director_data_with(vec![agent_summary("cosmic-bear-43", None, None, None)]);
    let body = crate::prompt_revalidation::attach_blocker_envelope(
        "The epic branch will not rebase; I need a decision before I can continue.",
        "swift-fox",
        Some("cas-8725"),
    );

    let decision = FactoryDaemon::supervisor_wake_decision(
        &data,
        "cosmic-bear-43",
        "cosmic-bear-43",
        &worker_sender("swift-fox"),
        "swift-fox",
        &body,
        quiet_pane(),
        now,
    );
    assert!(
        decision.allowed,
        "a CAS-framed blocker must reach the pane without a poll: {}",
        decision.reason
    );
    assert_eq!(decision.kind, WakeOutcome::Allowed);

    // Ordinary text wakes too; the typed blocker class still requires its envelope.
    let shouted = FactoryDaemon::supervisor_wake_decision(
        &data,
        "cosmic-bear-43",
        "cosmic-bear-43",
        &worker_sender("swift-fox"),
        "swift-fox",
        "BLOCKER: the epic branch will not rebase. BLOCKED. Please advise.",
        quiet_pane(),
        now,
    );
    assert!(shouted.allowed, "{}", shouted.reason);
    assert_eq!(shouted.kind, WakeOutcome::Allowed);

    // And an unstamped row carrying a byte-identical envelope — what
    // `cas factory message --from …` and bridge POST /message produce —
    // buys nothing. The envelope is the SECOND factor, never the first.
    let unstamped = FactoryDaemon::supervisor_wake_decision(
        &data,
        "cosmic-bear-43",
        "cosmic-bear-43",
        &WakeSender::Unstamped,
        "swift-fox",
        &body,
        quiet_pane(),
        now,
    );
    assert!(!unstamped.allowed, "{}", unstamped.reason);
}

/// cas-8725: the measured stall. A worker's close enters verification, CAS
/// knows the dispatch id and its owner — and the handoff was a message the
/// worker had to retype, so it was free text and never woke anyone
/// (notification 24370 sat unread for as long as it blocked the close).
#[test]
pub fn a_verification_dispatch_handoff_wakes_the_supervisor_pane() {
    let now = chrono::Utc::now();
    let data = director_data_with(vec![agent_summary("cosmic-bear-43", None, None, None)]);
    let body = crate::prompt_revalidation::verification_dispatch_envelope(
        "vd-8725",
        "cas-8725",
        "supervisor-agent-id",
        "2026-09-04T09:30:00+00:00",
        "swift-fox",
        Some("envelopes shipped"),
        Some("bound-head"),
        Some("ver-approved"),
    );
    let source = "verification-dispatch:vd-8725";

    // CAS composed the row, so it goes out Daemon-stamped.
    let decision = FactoryDaemon::supervisor_wake_decision(
        &data,
        "cosmic-bear-43",
        "cosmic-bear-43",
        &WakeSender::Daemon,
        source,
        &body,
        quiet_pane(),
        now,
    );
    assert!(
        decision.allowed,
        "the dispatch handoff must reach the pane that owns the verdict: {}",
        decision.reason
    );

    // The same row is a wake signal from the worker's own registered
    // origin too, so a handoff written inside the worker's MCP session is
    // not silently demoted to inbox-only.
    let from_worker = FactoryDaemon::supervisor_wake_decision(
        &data,
        "cosmic-bear-43",
        "cosmic-bear-43",
        &worker_sender("swift-fox"),
        source,
        &body,
        quiet_pane(),
        now,
    );
    assert!(from_worker.allowed, "{}", from_worker.reason);

    // Unstamped: refused, envelope and source notwithstanding.
    let unstamped = FactoryDaemon::supervisor_wake_decision(
        &data,
        "cosmic-bear-43",
        "cosmic-bear-43",
        &WakeSender::Unstamped,
        source,
        &body,
        quiet_pane(),
        now,
    );
    assert!(!unstamped.allowed, "{}", unstamped.reason);

    // Ordinary authenticated text wakes too, without borrowing a dispatch class.
    let retyped = FactoryDaemon::supervisor_wake_decision(
        &data,
        "cosmic-bear-43",
        "cosmic-bear-43",
        &worker_sender("swift-fox"),
        "swift-fox",
        "Task cas-8725 is parked on verification dispatch vd-8725. Please record the verdict.",
        quiet_pane(),
        now,
    );
    assert!(retyped.allowed, "{}", retyped.reason);
    assert_eq!(retyped.kind, WakeOutcome::Allowed);
}

/// A Daemon-stamped row that is neither a lifecycle wake nor one of the
/// cas-8725 envelopes stays inbox-only: widening the Daemon branch must not
/// have turned "CAS wrote it" into a blanket wake permit.
#[test]
pub fn a_daemon_row_without_a_known_envelope_still_does_not_wake() {
    let now = chrono::Utc::now();
    let data = director_data_with(vec![agent_summary("cosmic-bear-43", None, None, None)]);

    let decision = FactoryDaemon::supervisor_wake_decision(
        &data,
        "cosmic-bear-43",
        "cosmic-bear-43",
        &WakeSender::Daemon,
        "verification-dispatch:vd-8725",
        "Task cas-8725 needs verification.",
        quiet_pane(),
        now,
    );
    assert!(!decision.allowed, "{}", decision.reason);
    assert_eq!(decision.kind, WakeOutcome::NotApplicable);
}

#[test]
pub fn typed_worker_status_and_ready_wake_idle_supervisor_as_action() {
    let now = chrono::Utc::now();
    let data = director_data_with(vec![agent_summary("cosmic-bear-43", None, None, None)]);
    let sender = worker_sender("swift-fox");

    for (kind, label) in [
        (
            crate::prompt_revalidation::WorkerActionKind::Status,
            "status",
        ),
        (crate::prompt_revalidation::WorkerActionKind::Ready, "ready"),
    ] {
        let prompt = crate::prompt_revalidation::attach_worker_action_envelope(
            &format!("{label}: review my update"),
            kind,
            "swift-fox",
            Some("cas-48e5"),
        );
        assert_eq!(
            FactoryDaemon::supervisor_wake_class(
                &sender,
                "cosmic-bear-43",
                "swift-fox",
                &prompt,
            ),
            Some(SupervisorWakeClass::WorkerAction),
            "{label} is the action severity class"
        );
        assert_eq!(
            SupervisorWakeClass::WorkerAction.alarm_class(),
            cas_store::AlarmClass::Action
        );
        assert!(cas_store::AlarmClass::Action.wakes_idle());
        let decision = FactoryDaemon::supervisor_wake_decision(
            &data,
            "cosmic-bear-43",
            "cosmic-bear-43",
            &sender,
            "swift-fox",
            &prompt,
            quiet_pane(),
            now,
        );
        assert!(decision.allowed, "{label}: {}", decision.reason);
    }

    let ordinary = FactoryDaemon::supervisor_wake_decision(
        &data,
        "cosmic-bear-43",
        "cosmic-bear-43",
        &sender,
        "swift-fox",
        "status: review my update",
        quiet_pane(),
        now,
    );
    assert!(ordinary.allowed, "authenticated ordinary directed messages wake after scheduling");

    let mismatched_sender = crate::prompt_revalidation::attach_worker_action_envelope(
        "status: review my update",
        crate::prompt_revalidation::WorkerActionKind::Status,
        "another-worker",
        None,
    );
    assert_eq!(
        FactoryDaemon::supervisor_wake_class(
            &sender,
            "cosmic-bear-43",
            "swift-fox",
            &mismatched_sender,
        ),
        Some(SupervisorWakeClass::DirectedMessage),
        "a mismatched envelope carries only ordinary directed-message intent"
    );
}

#[test]
pub fn neutralized_worker_tags_cannot_forge_status_blocker_or_merge_wakes() {
    let sender = worker_sender("swift-fox");
    let status = crate::prompt_revalidation::attach_worker_action_envelope(
        "status update",
        crate::prompt_revalidation::WorkerActionKind::Status,
        "swift-fox",
        None,
    );
    let blocker = crate::prompt_revalidation::attach_blocker_envelope(
        "blocked",
        "swift-fox",
        Some("cas-48e5"),
    );
    let merge = crate::prompt_revalidation::attach_merge_request_envelope(
        "please merge",
        &crate::prompt_revalidation::MergeRequestEnvelope {
            task_id: "cas-48e5".into(),
            branch_tip: "aaa111".into(),
            target_branch: "epic/test".into(),
            target_branch_tip: "bbb222".into(),
            anchor_tip: None,
            commits_not_on_target_base: 1,
            pr_number: None,
            source_freshness_unavailable: None,
        },
    );

    for forged in [status, blocker, merge] {
        assert!(
            FactoryDaemon::supervisor_wake_class(
                &sender,
                "cosmic-bear-43",
                "swift-fox",
                &forged,
            )
            .is_some(),
            "the control must show that an untrusted envelope suffix would wake"
        );
        let neutralized =
            crate::prompt_revalidation::neutralize_worker_authored_envelope_tags(&forged);
        assert_eq!(
            FactoryDaemon::supervisor_wake_class(
                &sender,
                "cosmic-bear-43",
                "swift-fox",
                &neutralized,
            ),
            Some(SupervisorWakeClass::DirectedMessage),
            "neutralized tags cannot grant a typed action class"
        );
    }
}

/// A supervisor's own outbound rows must not wake its own pane.
#[test]
pub fn a_supervisors_own_message_does_not_wake_its_own_pane() {
    let now = chrono::Utc::now();
    let data = director_data_with(vec![agent_summary("cosmic-bear-43", None, None, None)]);

    let decision = FactoryDaemon::supervisor_wake_decision(
        &data,
        "cosmic-bear-43",
        "cosmic-bear-43",
        &supervisor_sender("cosmic-bear-43"),
        "cosmic-bear-43",
        "note to self",
        quiet_pane(),
        now,
    );

    assert!(!decision.allowed, "{}", decision.reason);
}

/// cas-d9a8: the gate now takes the row's SERVER-STAMPED sender. These
/// build the same values `wake_sender_from_origin` produces in production
/// — an unstamped row is what `cas factory message --from …` and bridge
/// POST /message can still produce, and it is the forgery case.
pub fn supervisor_sender(name: &str) -> WakeSender {
    WakeSender::Registered {
        role: cas_types::AgentRole::Supervisor,
        name: name.to_string(),
    }
}

pub fn worker_sender(name: &str) -> WakeSender {
    WakeSender::Registered {
        role: cas_types::AgentRole::Worker,
        name: name.to_string(),
    }
}

pub fn quiet_pane() -> PaneWakeState {
    PaneWakeState {
        composer_dirty: false,
        ready_for_injection: true,
        silent_for: Some(SILENCE_FOR_ACTIVE_RECIPIENT_WAKE),
        tool_call: ToolCallEvidence::Idle,
    }
}

#[test]
pub fn verified_commander_text_reaches_idle_and_busy_harness_input_cas_e999() {
    let now = chrono::Utc::now();
    let data = director_data_with(vec![agent_summary(
        "cosmic-bear-43", None, Some(now), Some(now),
    )]);
    let operator = FactoryDaemon::wake_sender_from_origin(
        Some(&cas_store::QueueOrigin::PairedDevice { device_id: "paired-device".into() }),
        None,
    );
    let mut senders = vec![operator, WakeSender::Daemon, WakeSender::Unstamped,
        WakeSender::Unattributed, WakeSender::Unresolvable];
    for role in [cas_types::AgentRole::Standard, cas_types::AgentRole::Director,
        cas_types::AgentRole::Supervisor, cas_types::AgentRole::Worker]
    {
        senders.push(WakeSender::Registered { role, name: "another-agent".into() });
    }
    let busy = PaneWakeState {
        silent_for: Some(std::time::Duration::ZERO),
        tool_call: ToolCallEvidence::InFlight,
        ..quiet_pane()
    };
    for sender in senders {
        for pane in [quiet_pane(), busy] {
            let decision = FactoryDaemon::supervisor_wake_decision(
                &data, "cosmic-bear-43", "cosmic-bear-43", &sender,
                "operator", "Please check the build.", pane, now,
            );
            assert_eq!(decision.allowed, sender == WakeSender::Operator,
                "{sender:?}, {pane:?}: {}", decision.reason);
        }
    }
}

/// cas-1125: a stale supervisor leaves the director snapshot, so it has no
/// heartbeat to call live. Fired reminders #42 and #43 sat undelivered behind
/// "supervisor heartbeat and activity both look live", the opposite of its
/// state. The row is now held under a reason that names the missing registry
/// row. It is not woken on a transcript that merely shows no call in flight:
/// an unopenable transcript and a turn between calls read the same way, and
/// the nudge could answer a pending approval.
#[test]
pub fn a_supervisor_with_no_registry_row_is_never_reported_live_cas_1125() {
    let now = chrono::Utc::now();
    let reminder = (WakeSender::Daemon, "Reminder #43: check CI 38834844173");
    let directed = (worker_sender("swift-fox"), "ready to merge");
    let decide = |data: &DirectorData, (sender, prompt): &(WakeSender, &str), pane| {
        FactoryDaemon::supervisor_wake_decision(
            data,
            "cosmic-bear-43",
            "cosmic-bear-43",
            sender,
            "swift-fox",
            prompt,
            pane,
            now,
        )
    };

    // Positive control: a listed supervisor with a fresh heartbeat and recent
    // activity is the one case the live-supervisor reason describes.
    let fresh = Some(now - chrono::Duration::seconds(5));
    let busy = director_data_with(vec![agent_summary("cosmic-bear-43", None, fresh, fresh)]);
    let held = decide(&busy, &directed, quiet_pane());
    assert_eq!(held.kind, WakeOutcome::DeclinedByPolicy);

    let unlisted = director_data_with(vec![agent_summary("swift-fox", None, fresh, fresh)]);
    for row in [&reminder, &directed] {
        for tool_call in [ToolCallEvidence::Idle, ToolCallEvidence::Unknown] {
            let pane = PaneWakeState {
                tool_call,
                ..quiet_pane()
            };
            let unlisted_held = decide(&unlisted, row, pane);
            assert_eq!(unlisted_held.kind, WakeOutcome::DeclinedByPolicy, "{row:?} {tool_call:?}");
            assert_ne!(unlisted_held.reason, held.reason, "{row:?} {tool_call:?}");
        }
    }
}

/// cas-f02b: worker delivery is untouched by the supervisor wake seam.
#[test]
pub fn worker_nudge_behavior_is_unchanged_by_the_supervisor_wake() {
    let now = chrono::Utc::now();
    let data = director_data_with(vec![
        agent_summary("cosmic-bear-43", None, None, None),
        agent_summary("swift-fox", None, None, None),
    ]);
    assert!(
        FactoryDaemon::delivery_should_nudge_pane(
            &data,
            "swift-fox",
            "cosmic-bear-43",
            &WakeSender::Daemon,
            "supervisor",
            "here is your next task",
            quiet_pane(),
            now,
        ),
        "an idle worker target must still be nudged (cas-893c)"
    );
}

/// cas-45c4 (GH #102), the reproduced failure — stated as the DB actually
/// shows it, not as the issue guessed.
///
/// prompt_queue row 6744 was transport-delivered 4ms after enqueue and sat
/// in the recipient's inbox with no wake. The recipient held no in-progress
/// task (its own had been parked `awaiting_merge` ~3 minutes earlier) and
/// was doing nothing. What vetoed the nudge was `agent_signals_look_quiet`:
/// an AUTOMATED `worker_git_commit` checkpoint 112s before delivery still
/// counted as "recent activity" (window 120s), and `last_heartbeat` is
/// stamped by the daemon from process liveness. Two signals that track
/// neither turns nor work agreed the worker was busy.
#[test]
pub fn a_worker_the_registry_wrongly_calls_busy_is_still_reachable() {
    let now = chrono::Utc::now();
    let data = director_data_with(vec![
        agent_summary("cosmic-bear-43", None, None, None),
        // Fresh heartbeat AND recent activity — a daemon-stamped heartbeat
        // plus an automated checkpoint commit reproduce this exactly. By
        // the registry's reckoning this worker is maximally "busy".
        agent_summary("jolly-wolf-30", None, Some(now), Some(now)),
    ]);

    assert!(
        !FactoryDaemon::worker_looks_idle(&data, "jolly-wolf-30", now),
        "precondition: the registry calls this worker busy on signals that track \
         neither turns nor work — which is why no nudge was ever attempted"
    );
    assert!(
        FactoryDaemon::delivery_should_nudge_pane(
            &data,
            "jolly-wolf-30",
            "cosmic-bear-43",
            &WakeSender::Daemon,
            "supervisor",
            "context for your next step",
            quiet_pane(),
            now,
        ),
        "a worker parked at its prompt must get the turn, whatever the registry thinks"
    );
}

/// cas-45c4: every veto on the new path is load-bearing and independent.
/// The tool-call check is the most important of them: a worker blocked on
/// an approval dialog is silent indefinitely and would otherwise look
/// maximally wakeable, and the injected payload ends in a submit CR that
/// would answer whatever the dialog has highlighted.
#[test]
pub fn a_worker_mid_turn_or_awaiting_approval_is_never_typed_into() {
    let now = chrono::Utc::now();
    let data = director_data_with(vec![
        agent_summary("cosmic-bear-43", None, None, None),
        agent_summary("jolly-wolf-30", Some("cas-a85e"), Some(now), Some(now)),
    ]);

    for (state, why) in [
        (
            PaneWakeState {
                silent_for: Some(std::time::Duration::from_secs(1)),
                ..quiet_pane()
            },
            "output a second ago means the worker is mid-turn",
        ),
        (
            PaneWakeState {
                composer_dirty: true,
                ..quiet_pane()
            },
            "an unsubmitted draft must never be typed over",
        ),
        (
            PaneWakeState {
                ready_for_injection: false,
                ..quiet_pane()
            },
            "a pane still flushing startup output would swallow the message",
        ),
        (
            PaneWakeState {
                tool_call: ToolCallEvidence::InFlight,
                ..quiet_pane()
            },
            "an outstanding tool call means mid-turn or awaiting approval — the \
             submit CR could answer a dialog",
        ),
        (
            PaneWakeState {
                silent_for: None,
                ..quiet_pane()
            },
            "no baseline yet is not evidence of silence",
        ),
    ] {
        assert!(
            !FactoryDaemon::delivery_should_nudge_pane(
                &data,
                "jolly-wolf-30",
                "cosmic-bear-43",
                &WakeSender::Daemon,
                "supervisor",
                "context for your next step",
                state,
                now,
            ),
            "{why}"
        );
    }
}

// ------------------------------------------------------------------
// cas-9e81 (GH #177): unreadable transcript evidence must not be a
// permanent veto.
//
// Live specimens: 34 of 35 post-restart rows recorded
// `nudge_not_attempted` / "idle gate declined the wake for this pass"
// across five different recipients, and the one wake that fired was a
// hand-sent urgent interrupt (which bypasses this gate entirely). The
// cause was not any pane signal: `resolve_worker` resolved
// `transcript_path = None` for every pane on this host, and the daemon
// folded "no transcript" into "tool call in flight".
// ------------------------------------------------------------------

/// The fresh-boot-worker shape: spawned with a pre-assigned task, three
/// messages waiting, no turn ever surfaced. Its transcript is unreadable
/// (written under another `CLAUDE_CONFIG_DIR`, or not yet flushed), so the
/// evidence is `Unknown` — which must DEMOTE it to the conservative
/// silence bar, not veto it forever.
#[test]
pub fn a_recipient_with_unreadable_transcript_evidence_is_still_woken_when_parked() {
    let now = chrono::Utc::now();
    let data = director_data_with(vec![
        agent_summary("cosmic-bear-43", None, None, None),
        agent_summary("warm-stork-30", None, None, None),
    ]);
    let unknown_evidence = PaneWakeState {
        tool_call: ToolCallEvidence::Unknown,
        ..quiet_pane()
    };

    let decision = FactoryDaemon::delivery_wake_decision(
        &data,
        "warm-stork-30",
        "cosmic-bear-43",
        &WakeSender::Daemon,
        "supervisor",
        "Start cas-aecf",
        unknown_evidence,
        now,
    );
    assert!(
        decision.allowed,
        "a recipient parked at its prompt must be woken even when its transcript cannot \
         be read — otherwise every pane on a non-default CLAUDE_CONFIG_DIR is deaf to \
         everything except an urgent interrupt (got: {})",
        decision.reason
    );

    // Same shape, but the pane has only just settled: unknown evidence is
    // held to the 45s bar, not the 2s idle-path bar.
    let just_settled = PaneWakeState {
        silent_for: Some(SILENCE_FOR_IDLE_RECIPIENT_WAKE),
        ..unknown_evidence
    };
    let decision = FactoryDaemon::delivery_wake_decision(
        &data,
        "warm-stork-30",
        "cosmic-bear-43",
        &WakeSender::Daemon,
        "supervisor",
        "Start cas-aecf",
        just_settled,
        now,
    );
    assert!(
        !decision.allowed,
        "unknown evidence must still clear the conservative silence bar"
    );
}

/// AC4: the gate's original purpose survives. Every signal that means
/// "this recipient is genuinely busy" still vetoes — including a
/// transcript that positively shows an outstanding tool call, which is
/// the approval-dialog case cas-45c4 added the check for.
#[test]
pub fn busy_recipient_protection_survives_the_tri_state_change() {
    let now = chrono::Utc::now();
    let data = director_data_with(vec![
        agent_summary("cosmic-bear-43", None, None, None),
        agent_summary("warm-stork-30", None, None, None),
    ]);

    for (state, why) in [
        (
            PaneWakeState {
                tool_call: ToolCallEvidence::InFlight,
                ..quiet_pane()
            },
            "an OBSERVED in-flight tool call still vetoes — the submit CR could answer \
             an approval dialog",
        ),
        (
            PaneWakeState {
                tool_call: ToolCallEvidence::Unknown,
                silent_for: Some(std::time::Duration::from_secs(1)),
                ..quiet_pane()
            },
            "unknown evidence plus a pane that just emitted output is mid-turn",
        ),
        (
            PaneWakeState {
                tool_call: ToolCallEvidence::Unknown,
                silent_for: None,
                ..quiet_pane()
            },
            "no silence baseline is not evidence of being parked",
        ),
        (
            PaneWakeState {
                tool_call: ToolCallEvidence::Unknown,
                composer_dirty: true,
                ..quiet_pane()
            },
            "an operator's unsubmitted draft must never be typed over",
        ),
        (
            PaneWakeState {
                tool_call: ToolCallEvidence::Unknown,
                ready_for_injection: false,
                ..quiet_pane()
            },
            "a pane still flushing startup output would swallow the message",
        ),
    ] {
        let decision = FactoryDaemon::delivery_wake_decision(
            &data,
            "warm-stork-30",
            "cosmic-bear-43",
            &WakeSender::Daemon,
            "supervisor",
            "context for your next step",
            state,
            now,
        );
        assert!(!decision.allowed, "{why}");
        assert!(
            !decision.reason.is_empty(),
            "every decline must carry a reason ({why})"
        );
    }
}

/// cas-9e81: the reason is the deliverable. Every decline records which
/// signal decided, so a fleet-wide veto can never again look identical to
/// ordinary busy-recipient protection in `message_status`.
#[test]
pub fn each_veto_reports_a_distinct_reason() {
    let now = chrono::Utc::now();
    let data = director_data_with(vec![
        agent_summary("cosmic-bear-43", None, None, None),
        agent_summary("warm-stork-30", None, None, None),
    ]);
    let reasons: Vec<&str> = [
        PaneWakeState {
            composer_dirty: true,
            ..quiet_pane()
        },
        PaneWakeState {
            ready_for_injection: false,
            ..quiet_pane()
        },
        PaneWakeState {
            tool_call: ToolCallEvidence::InFlight,
            ..quiet_pane()
        },
        PaneWakeState {
            silent_for: Some(std::time::Duration::from_secs(1)),
            ..quiet_pane()
        },
    ]
    .into_iter()
    .map(|state| {
        FactoryDaemon::delivery_wake_decision(
            &data,
            "warm-stork-30",
            "cosmic-bear-43",
            &WakeSender::Daemon,
            "supervisor",
            "hello",
            state,
            now,
        )
        .reason
    })
    .collect();

    let unique: std::collections::HashSet<&&str> = reasons.iter().collect();
    assert_eq!(
        unique.len(),
        reasons.len(),
        "four different vetoes must not report the same string: {reasons:?}"
    );
}

/// cas-45c4: an agent Cassy has no registry row for (mid-spawn) is not a wake
/// candidate — absence of a row is not evidence the pane is parked.
#[test]
pub fn an_unknown_agent_is_not_woken_on_pane_evidence_alone() {
    let now = chrono::Utc::now();
    let data = director_data_with(vec![agent_summary("cosmic-bear-43", None, None, None)]);
    assert!(!FactoryDaemon::delivery_should_nudge_pane(
        &data,
        "not-registered-yet",
        "cosmic-bear-43",
        &WakeSender::Daemon,
        "supervisor",
        "hello",
        quiet_pane(),
        now,
    ));
}

/// cas-45c4: the taskless path keeps its original, lower bar (cas-893c) —
/// one quiet tick — so existing idle-worker delivery is not slowed down.
#[test]
pub fn the_taskless_worker_path_keeps_its_original_bar() {
    let now = chrono::Utc::now();
    let data = director_data_with(vec![
        agent_summary("cosmic-bear-43", None, None, None),
        agent_summary("swift-fox", None, None, None),
    ]);
    assert!(FactoryDaemon::delivery_should_nudge_pane(
        &data,
        "swift-fox",
        "cosmic-bear-43",
        &WakeSender::Daemon,
        "supervisor",
        "your next task",
        PaneWakeState {
            silent_for: Some(SILENCE_FOR_IDLE_RECIPIENT_WAKE),
            ..quiet_pane()
        },
        now,
    ));
    // ...but an outstanding tool call vetoes even the registry-idle path:
    // a worker blocked on an approval dialog is silent too, and the submit
    // CR would answer it (cas-45c4 tightening of cas-893c).
    assert!(!FactoryDaemon::delivery_should_nudge_pane(
        &data,
        "swift-fox",
        "cosmic-bear-43",
        &WakeSender::Daemon,
        "supervisor",
        "your next task",
        PaneWakeState {
            tool_call: ToolCallEvidence::InFlight,
            ..quiet_pane()
        },
        now,
    ));
}

#[test]
pub fn test_agent_match_is_exact_not_substring() {
    let worker_10 = AgentSummary {
        id: "agent-10".to_string(),
        name: "worker-10".to_string(),
        status: AgentStatus::Active,
        registered_at: chrono::Utc::now(),
        current_task: None,
        latest_activity: None,
        last_heartbeat: None,
        pending_messages: 0,
        pending_supervisor_messages: 0,
        latest_supervisor_message_at: None,
        active_lease: None,
        effort: None,
        qa_reviewer_between_rounds: false,
    };

    assert!(
        !is_exact_agent_name_match(&worker_10, "worker-1"),
        "worker-1 must not match worker-10"
    );
    assert!(is_exact_agent_name_match(&worker_10, "worker-10"));
}
