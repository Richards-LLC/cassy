use super::data::{AgentSummary, DirectorData, TaskSummary};
use super::events::{
    SUPERVISOR_IDLE_OPERATOR_PAGE_SECS, DeliveryHold, MergedCloseBlockedTask, SupervisorActionableState, SupervisorStallDetector, SupervisorStallTracker,
    beside_crown, blocker_note_after_park, hold_decision_after_park, supervisor_actionable_state,
    supervisor_actionable_state_with_classifiers,
    supervisor_actionable_state_with_merge_classifier, task_delivery_ref,
};
use cas_types::{AgentStatus, Priority, TaskStatus, TaskType};
use chrono::{Duration, TimeZone, Utc};
use std::collections::{HashMap, HashSet};

fn task(
    id: &str,
    status: TaskStatus,
    assignee: Option<&str>,
    epic: Option<&str>,
) -> TaskSummary {
    TaskSummary {
        id: id.into(),
        title: format!("title {id}"),
        status,
        priority: Priority::HIGH,
        assignee: assignee.map(str::to_string),
        task_type: TaskType::Task,
        epic: epic.map(str::to_string),
        branch: None,
        updated_at: None,
        epic_verification_owner: None,
    }
}

/// The legacy `factory/<worker>` delivery with a `<branch>-tip` commit.
fn worker_branch_tip(_: &TaskSummary, worker: &str) -> (String, Option<String>) {
    let branch = format!("factory/{worker}");
    let tip = format!("{branch}-tip");
    (branch, Some(tip))
}

fn epic(id: &str) -> TaskSummary {
    TaskSummary {
        id: id.into(),
        title: format!("epic {id}"),
        status: TaskStatus::InProgress,
        priority: Priority::HIGH,
        assignee: None,
        task_type: TaskType::Epic,
        epic: None,
        branch: Some(format!("epic/{id}")),
        updated_at: None,
        epic_verification_owner: None,
    }
}

fn worker(name: &str, registered_at: chrono::DateTime<Utc>) -> AgentSummary {
    AgentSummary {
        id: format!("id-{name}"),
        name: name.into(),
        status: AgentStatus::Active,
        registered_at,
        current_task: None,
        latest_activity: None,
        last_heartbeat: Some(registered_at),
        pending_messages: 0,
        pending_supervisor_messages: 0,
        latest_supervisor_message_at: None,
        active_lease: None,
        effort: None,
        qa_reviewer_between_rounds: false,
    }
}

fn data() -> DirectorData {
    DirectorData {
        ready_tasks: Vec::new(),
        in_progress_tasks: Vec::new(),
        epic_tasks: vec![epic("cas-epic")],
        agents: Vec::new(),
        activity: Vec::new(),
        agent_id_to_name: HashMap::new(),
        changes: Vec::new(),
        git_loaded: false,
        reminders: Vec::new(),
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    }
}

// app-test #[test]
pub fn awaiting_merge_names_task_branch_and_live_tip() {
    let mut snapshot = data();
    snapshot.in_progress_tasks.push(task(
        "cas-merge",
        TaskStatus::AwaitingMerge,
        Some("gold-fox"),
        Some("cas-epic"),
    ));

    let state = supervisor_actionable_state(
        &snapshot,
        Some("cas-epic"),
        "supervisor",
        &HashSet::new(),
        |branch| (branch == "factory/gold-fox").then(|| "abc123".to_string()),
    );

    assert_eq!(
        state,
        Some(SupervisorActionableState::MergeBranches {
            branches: vec![(
                "cas-merge".into(),
                "factory/gold-fox".into(),
                "abc123".into(),
            )],
        })
    );
}

// app-test #[test]
pub fn merged_delivery_is_classified_as_close_blocked_with_rejection_and_reclose() {
    let mut snapshot = data();
    snapshot.in_progress_tasks.push(task(
        "cas-merged",
        TaskStatus::AwaitingMerge,
        Some("gold-fox"),
        Some("cas-epic"),
    ));

    let state = supervisor_actionable_state_with_merge_classifier(
        &snapshot,
        Some("cas-epic"),
        "supervisor",
        &HashSet::new(),
        |branch| (branch == "factory/gold-fox").then(|| "factory-tip".to_string()),
        |task, factory_branch, target_branch, factory_tip| {
            assert_eq!(task.id, "cas-merged");
            assert_eq!(factory_branch, "factory/gold-fox");
            assert_eq!(target_branch, "epic/cas-epic");
            assert_eq!(factory_tip, Some("factory-tip"));
            Some(MergedCloseBlockedTask {
                task_id: task.id.clone(),
                factory_branch: factory_branch.to_string(),
                anchor: "anchor-sha".to_string(),
                target_branch: target_branch.to_string(),
                target_tip: "target-tip".to_string(),
                close_rejection: "ZERO-COMMIT after merged delivery".to_string(),
            })
        },
    );

    let Some(SupervisorActionableState::MergeCloseBlocked { tasks }) = state else {
        panic!("merged delivery must be classified separately: {state:?}");
    };
    assert_eq!(tasks.len(), 1);
    let rendered = SupervisorActionableState::MergeCloseBlocked { tasks }.next_step_text();

    assert!(rendered.contains("ZERO-COMMIT after merged delivery"));
    assert!(rendered.contains("task action=close id=cas-merged"));
    assert!(
        !rendered.contains("mcp__"),
        "event facts cannot assume a recipient harness"
    );
}

/// cas-7456 (GH #1302 D): two supervisors left their idle page unanswered for
/// 11–12 h overnight. From two hours of silence with work waiting, every
/// wake asks to page the operator for that silence episode. cas-b080: the
/// tracker keeps asking, so a page whose event was dropped before delivery
/// is asked again on the next wake; the durable operator turn is deduped on
/// the episode. Fresh supervisor activity names a new episode.
// app-test #[test]
pub fn an_unanswered_idle_page_keeps_asking_for_the_operator_until_delivered_gh1302() {
    let start = Utc.with_ymd_and_hms(2026, 10, 20, 1, 5, 0).unwrap();
    let actionable = Some(SupervisorActionableState::AssembleGatePipeline {
        epic_id: "cas-epic".into(),
    });
    let mut tracker = SupervisorStallTracker::default();
    let pages = |tracker: &mut SupervisorStallTracker, last_call: i64, minutes: std::ops::RangeInclusive<i64>| {
        minutes
            .step_by(5)
            .filter_map(|minute| {
                tracker
                    .observe(
                        actionable.clone(),
                        Some(start + Duration::minutes(last_call)),
                        false,
                        start + Duration::minutes(minute),
                        600,
                    )
                    .operator_page_episode
                    .map(|episode| (minute, episode))
            })
            .collect::<Vec<_>>()
    };
    // Every wake from two hours of silence asks, naming the same episode;
    // the durable operator turn dedupes on it.
    let first = pages(&mut tracker, 0, 10..=160);
    assert_eq!(first.first().map(|(minute, _)| *minute), Some(120), "{first:?}");
    assert!(first.iter().all(|(_, episode)| *episode == start), "{first:?}");
    let second = pages(&mut tracker, 400, 410..=540);
    assert_eq!(second.first().map(|(minute, _)| *minute), Some(520), "{second:?}");
    assert!(
        second.iter().all(|(_, episode)| *episode == start + Duration::minutes(400)),
        "a new silence is a new episode: {second:?}"
    );
}

// app-test #[test]
pub fn all_terminal_children_choose_assembly_exit_step() {
    let mut snapshot = data();
    snapshot.epic_closed_counts.insert("cas-epic".into(), 3);

    assert_eq!(
        supervisor_actionable_state(
            &snapshot,
            Some("cas-epic"),
            "supervisor",
            &HashSet::new(),
            |_| None,
        ),
        Some(SupervisorActionableState::AssembleGatePipeline {
            epic_id: "cas-epic".into(),
        })
    );
}

// app-test #[test]
pub fn stall_gate_suppresses_recent_supervisor_action_and_covering_reminder() {
    let now = Utc.with_ymd_and_hms(2026, 9, 5, 12, 0, 0).unwrap();
    let actionable = SupervisorActionableState::AssembleGatePipeline {
        epic_id: "cas-epic".into(),
    };
    let mut tracker = SupervisorStallTracker::default();

    assert!(
        tracker
            .observe(
                Some(actionable.clone()),
                Some(now - Duration::seconds(599)),
                false,
                now,
                600,
            )
            .wake
            .is_none()
    );
    assert!(
        tracker
            .observe(
                Some(actionable),
                Some(now - Duration::seconds(600)),
                true,
                now,
                600,
            )
            .wake
            .is_none()
    );
}

// app-test #[test]
pub fn stall_gate_fires_once_per_ten_minutes_and_accumulates_actionable_idle_time() {
    let start = Utc.with_ymd_and_hms(2026, 9, 5, 12, 0, 0).unwrap();
    let actionable = SupervisorActionableState::AssembleGatePipeline {
        epic_id: "cas-epic".into(),
    };
    let mut tracker = SupervisorStallTracker::default();

    let first = tracker.observe(
        Some(actionable.clone()),
        Some(start - Duration::seconds(600)),
        false,
        start,
        600,
    );
    assert!(first.wake.is_none(), "zero actionable idle seconds must not wake: {first:?}");

    let early = tracker.observe(
        Some(actionable.clone()),
        Some(start - Duration::seconds(600)),
        false,
        start + Duration::seconds(599),
        600,
    );
    assert!(early.wake.is_none());
    assert_eq!(early.actionable_idle_secs, 599);

    let refire = tracker.observe(
        Some(actionable),
        Some(start - Duration::seconds(600)),
        false,
        start + Duration::seconds(600),
        600,
    );
    assert!(refire.wake.is_some());
    assert_eq!(refire.actionable_idle_secs, 600);

    let cleared = tracker.observe(
        None,
        Some(start - Duration::seconds(600)),
        false,
        start + Duration::seconds(720),
        600,
    );
    assert_eq!(cleared.actionable_idle_secs, 720);
    assert!(cleared.wake.is_none());
}

// app-test #[test]
pub fn supervisor_tool_activity_resets_actionable_idle_clock() {
    let start = Utc.with_ymd_and_hms(2026, 9, 5, 12, 0, 0).unwrap();
    let actionable = SupervisorActionableState::AssembleGatePipeline {
        epic_id: "cas-epic".into(),
    };
    let mut tracker = SupervisorStallTracker::default();
    assert!(tracker.observe(Some(actionable.clone()), Some(start - Duration::seconds(1200)), false, start - Duration::seconds(600), 600).wake.is_none());

    assert!(
        tracker
            .observe(
                Some(actionable.clone()),
                Some(start - Duration::seconds(1200)),
                false,
                start,
                600,
            )
            .wake
            .is_some()
    );

    // A later supervisor tool call is forward motion even when the same
    // actionable item remains in the snapshot. It must begin a fresh idle
    // span instead of carrying the completed span into the next nag.
    let after_activity = tracker.observe(
        Some(actionable.clone()),
        Some(start + Duration::seconds(1)),
        false,
        start + Duration::seconds(1),
        600,
    );
    assert_eq!(after_activity.actionable_idle_secs, 0);
    assert!(after_activity.wake.is_none());

    let after_silence = tracker.observe(
        Some(actionable.clone()),
        Some(start + Duration::seconds(1)),
        false,
        start + Duration::seconds(601),
        600,
    );
    assert!(after_silence.wake.is_some());
}

// app-test #[test]
pub fn merged_close_blocked_stall_wakes_for_changed_delivery_without_refiring_same_state() {
    let start = Utc.with_ymd_and_hms(2026, 9, 5, 12, 0, 0).unwrap();
    let merged = |anchor: &str| SupervisorActionableState::MergeCloseBlocked {
        tasks: vec![MergedCloseBlockedTask {
            task_id: "cas-merged".into(),
            factory_branch: "factory/gold-fox".into(),
            anchor: anchor.into(),
            target_branch: "epic/cas-epic".into(),
            target_tip: "target-tip".into(),
            close_rejection: "already merged".into(),
        }],
    };
    let mut tracker = SupervisorStallTracker::default();
    assert!(tracker.observe(Some(merged("target-a")), Some(start - Duration::seconds(1200)), false, start - Duration::seconds(600), 600).wake.is_none());

    assert!(
        tracker
            .observe(
                Some(merged("target-a")),
                Some(start - Duration::seconds(1200)),
                false,
                start,
                600,
            )
            .wake
            .is_some()
    );
    assert!(
        tracker
            .observe(
                Some(merged("target-a")),
                Some(start - Duration::seconds(1200)),
                false,
                start + Duration::seconds(600),
                600,
            )
            .wake
            .is_none()
    );
    assert!(
        tracker
            .observe(
                Some(merged("target-b")),
                Some(start - Duration::seconds(1200)),
                false,
                start + Duration::seconds(601),
                600,
            )
            .wake
            .is_some()
    );
}

/// GH #896 (cas-e4f8): a parked delivery the supervisor deliberately holds —
/// a held worker or a blocker note after the park — is not "merge now", so it
/// never produces a supervisor_stalled wake.
fn held_delivery_snapshot() -> DirectorData {
    let mut snapshot = data();
    snapshot.in_progress_tasks.push(task(
        "cas-held",
        TaskStatus::AwaitingMerge,
        Some("gold-fox"),
        Some("cas-epic"),
    ));
    snapshot
}

fn wake_for(state: Option<SupervisorActionableState>, now: chrono::DateTime<Utc>) -> bool {
    let mut tracker = SupervisorStallTracker::default();
    // Silent well past the threshold, twice ten minutes apart.
    let first = tracker.observe(state.clone(), Some(now - Duration::seconds(3600)), false, now, 600);
    let again = tracker.observe(
        state,
        Some(now - Duration::seconds(3600)),
        false,
        now + Duration::seconds(600),
        600,
    );
    first.wake.is_some() || again.wake.is_some()
}

// app-test #[test]
pub fn held_worker_delivery_produces_no_stall_wake_gh896() {
    let now = Utc.with_ymd_and_hms(2026, 9, 24, 20, 0, 0).unwrap();
    let snapshot = held_delivery_snapshot();
    let held = HashSet::from(["gold-fox".to_string()]);

    let state = supervisor_actionable_state(
        &snapshot,
        Some("cas-epic"),
        "supervisor",
        &held,
        |_| Some("tip".to_string()),
    );
    assert_eq!(state, None, "a held worker's delivery is not merge-now");
    assert!(!wake_for(state, now));

    // The same delivery without the hold is merge-now and does wake.
    let unheld = supervisor_actionable_state(
        &snapshot,
        Some("cas-epic"),
        "supervisor",
        &HashSet::new(),
        |_| Some("tip".to_string()),
    );
    assert!(matches!(unheld, Some(SupervisorActionableState::MergeBranches { .. })));
    assert!(wake_for(unheld, now));
}

// app-test #[test]
pub fn blocker_note_holds_a_delivery_but_not_its_siblings_gh896() {
    let now = Utc.with_ymd_and_hms(2026, 9, 24, 20, 0, 0).unwrap();
    let mut snapshot = held_delivery_snapshot();
    snapshot.in_progress_tasks.push(task(
        "cas-ready",
        TaskStatus::AwaitingMerge,
        Some("red-kite"),
        Some("cas-epic"),
    ));

    let state = supervisor_actionable_state_with_classifiers(
        &snapshot,
        Some("cas-epic"),
        "supervisor",
        &HashSet::new(),
        worker_branch_tip,
        |_, _, _, _| None,
        |task, worker| match (task.id.as_str(), worker) {
            ("cas-held", "gold-fox") => Some(DeliveryHold::BlockerNote),
            _ => None,
        },
    );
    assert_eq!(
        state,
        Some(SupervisorActionableState::MergeBranches {
            branches: vec![(
                "cas-ready".into(),
                "factory/red-kite".into(),
                "factory/red-kite-tip".into(),
            )],
        }),
        "only the unheld delivery is named"
    );

    // With every delivery held, nothing is merge-now and no wake fires.
    let all_held = supervisor_actionable_state_with_classifiers(
        &snapshot,
        Some("cas-epic"),
        "supervisor",
        &HashSet::new(),
        worker_branch_tip,
        |_, _, _, _| None,
        |_, _| Some(DeliveryHold::BlockerNote),
    );
    assert_eq!(all_held, None);
    assert!(!wake_for(all_held, now));
}

// app-test #[test]
pub fn held_delivery_is_not_reclassified_as_merged_close_blocked_gh896() {
    // The hold wins before the merged/close-blocked classifier runs, so a
    // held delivery cannot resurface as a close demand either.
    let snapshot = held_delivery_snapshot();
    let state = supervisor_actionable_state_with_classifiers(
        &snapshot,
        Some("cas-epic"),
        "supervisor",
        &HashSet::new(),
        |_, worker| (format!("factory/{worker}"), Some("tip".to_string())),
        |_, _, _, _| panic!("a held delivery must not be classified"),
        |_, _| Some(DeliveryHold::BlockerNote),
    );
    assert_eq!(state, None);
}

// app-test #[test]
pub fn blocker_note_counts_only_after_the_latest_park_gh896() {
    let park = "[2026-09-24 19:00] Close rejected: MERGE REQUIRED. Task parked as awaiting_merge; worker lease released until supervisor merge completes.";
    let blocker = "[2026-09-24 19:05] 🚫 BLOCKER waiting on the operator to pick the rollout window";
    let progress = "[2026-09-24 19:06] 📝 PROGRESS noted";
    assert!(!blocker_note_after_park(""));
    assert!(!blocker_note_after_park(park));
    assert!(blocker_note_after_park(&format!("{park}\n{blocker}")));
    assert!(blocker_note_after_park(&format!("{park}\n{blocker}\n{progress}")));
    // Re-parked after the blocker: the delivery came back for merge.
    assert!(!blocker_note_after_park(&format!("{park}\n{blocker}\n{park}")));
    // A blocker with no park line at all is the latest word on the task.
    assert!(blocker_note_after_park(blocker));
}

// app-test #[test]
pub fn legacy_merge_classifier_entry_point_still_names_unheld_deliveries() {
    let snapshot = held_delivery_snapshot();
    let state = supervisor_actionable_state_with_merge_classifier(
        &snapshot,
        Some("cas-epic"),
        "supervisor",
        &HashSet::new(),
        |_| Some("tip".to_string()),
        |_, _, _, _| None,
    );
    assert!(matches!(state, Some(SupervisorActionableState::MergeBranches { .. })));
}


/// cas-58d3: the notes cas-247a carried when the relay kept nagging. The
/// supervisor's decision after the park holds the merge until after the cut.
const CAS_247A_PARK: &str = "[2026-10-02 15:02] Close rejected: MERGE REQUIRED. Task parked as awaiting_merge; worker lease released until supervisor merge completes.";
const CAS_247A_HOLD: &str = "[2026-10-02 15:02] ✅ DECISION Supervisor decision 2026-10-02 at about 15:03Z: the merge of 942a65e1 is held until after the release cut. The delivery touches scripts/release-gate.sh.";

// app-test #[test]
pub fn supervisor_hold_decision_counts_only_after_the_latest_park_cas_58d3() {
    let progress = "[2026-10-02 15:01] 📝 PROGRESS PASS clean pushed, ready to park";
    let other_decision = "[2026-10-02 15:04] ✅ DECISION merge order: cas-a before cas-b";
    let lift = "[2026-10-02 19:00] ✅ DECISION hold lifted: the cut is published, merge now";
    let multi_line = "[2026-10-02 15:02] ✅ DECISION Supervisor decision:\nthe merge stays on hold until the cut.";

    assert!(!hold_decision_after_park(""));
    assert!(!hold_decision_after_park(&format!("{progress}\n{CAS_247A_PARK}")));
    assert!(hold_decision_after_park(&format!(
        "{progress}\n\n{CAS_247A_PARK}\n\n{CAS_247A_HOLD}"
    )));
    // A later unrelated decision does not lift the hold.
    assert!(hold_decision_after_park(&format!(
        "{CAS_247A_PARK}\n{CAS_247A_HOLD}\n{other_decision}"
    )));
    // A decision with no hold language is not a hold.
    assert!(!hold_decision_after_park(&format!("{CAS_247A_PARK}\n{other_decision}")));
    // An explicit lift clears it, and so does a re-park.
    assert!(!hold_decision_after_park(&format!("{CAS_247A_PARK}\n{CAS_247A_HOLD}\n{lift}")));
    assert!(!hold_decision_after_park(&format!(
        "{CAS_247A_PARK}\n{CAS_247A_HOLD}\n{CAS_247A_PARK}"
    )));
    // The hold wording may sit on a continuation line of the entry.
    assert!(hold_decision_after_park(&format!("{CAS_247A_PARK}\n{multi_line}")));
    // Hold wording in a progress note is not a supervisor decision.
    assert!(!hold_decision_after_park(&format!(
        "{CAS_247A_PARK}\n[2026-10-02 15:05] 📝 PROGRESS holding for review"
    )));
}

// app-test #[test]
pub fn supervisor_decision_hold_silences_merge_now_cas_58d3() {
    let now = Utc.with_ymd_and_hms(2026, 10, 2, 15, 50, 0).unwrap();
    let mut snapshot = held_delivery_snapshot();
    snapshot.in_progress_tasks.push(task(
        "cas-ready",
        TaskStatus::AwaitingMerge,
        Some("red-kite"),
        Some("cas-epic"),
    ));
    let notes: HashMap<&str, String> = HashMap::from([
        ("cas-held", format!("{CAS_247A_PARK}\n{CAS_247A_HOLD}")),
        ("cas-ready", CAS_247A_PARK.to_string()),
    ]);
    // The production classifier's decision branch, over the task notes.
    let classify = |task: &TaskSummary, _: &str| {
        notes
            .get(task.id.as_str())
            .filter(|notes| hold_decision_after_park(notes))
            .map(|_| DeliveryHold::SupervisorDecision)
    };
    let state = supervisor_actionable_state_with_classifiers(
        &snapshot,
        Some("cas-epic"),
        "supervisor",
        &HashSet::new(),
        worker_branch_tip,
        |_, _, _, _| None,
        classify,
    );
    assert_eq!(
        state,
        Some(SupervisorActionableState::MergeBranches {
            branches: vec![(
                "cas-ready".into(),
                "factory/red-kite".into(),
                "factory/red-kite-tip".into(),
            )],
        }),
        "the held delivery is left out; its sibling is still named"
    );

    snapshot.in_progress_tasks.retain(|task| task.id != "cas-ready");
    let all_held = supervisor_actionable_state_with_classifiers(
        &snapshot,
        Some("cas-epic"),
        "supervisor",
        &HashSet::new(),
        worker_branch_tip,
        |_, _, _, _| None,
        classify,
    );
    assert_eq!(all_held, None);
    assert!(!wake_for(all_held, now));
}

// app-test #[test]
pub fn merge_alert_names_the_per_task_branch_and_anchor_not_the_worker_base_cas_58d3() {
    // cas-247a parked on factory/loyal-owl-66-cas-247a @ 942a65e1 while
    // factory/loyal-owl-66 had moved on to cas-9069's commit 4a74016c.
    let tips: HashMap<&str, &str> = HashMap::from([
        ("factory/loyal-owl-66", "4a74016c"),
        ("factory/loyal-owl-66-cas-247a", "942a65e1"),
    ]);
    let resolve = |branch: &str| tips.get(branch).map(|tip| tip.to_string());
    let contains = |anchor: &str, tip: &str| anchor == tip;

    assert_eq!(
        task_delivery_ref("cas-247a", "loyal-owl-66", None, Some("942a65e1"), resolve, contains),
        ("factory/loyal-owl-66-cas-247a".into(), Some("942a65e1".into())),
    );
    // A stale recorded parked branch does not win over the branch that
    // actually contains the delivery anchor.
    assert_eq!(
        task_delivery_ref(
            "cas-247a",
            "loyal-owl-66",
            Some("factory/loyal-owl-66"),
            Some("942a65e1"),
            resolve,
            contains,
        ),
        ("factory/loyal-owl-66-cas-247a".into(), Some("942a65e1".into())),
    );
    // A recorded parked branch is used when there is no per-task branch.
    let parked_tips: HashMap<&str, &str> = HashMap::from([
        ("factory/loyal-owl-66", "4a74016c"),
        ("factory/handoff-branch", "942a65e1"),
    ]);
    assert_eq!(
        task_delivery_ref(
            "cas-247a",
            "loyal-owl-66",
            Some("factory/handoff-branch"),
            None,
            |branch: &str| parked_tips.get(branch).map(|tip| tip.to_string()),
            contains,
        ),
        ("factory/handoff-branch".into(), Some("942a65e1".into())),
    );
    // Without a per-task branch, record or anchor it is the worker branch.
    assert_eq!(
        task_delivery_ref("cas-9069", "loyal-owl-66", None, None, resolve, contains),
        ("factory/loyal-owl-66".into(), Some("4a74016c".into())),
    );
    // Nothing resolves: the worker branch is named with the anchor, if any.
    assert_eq!(
        task_delivery_ref("cas-x", "gone", None, Some("abc"), |_: &str| None, contains),
        ("factory/gone".into(), Some("abc".into())),
    );

    // End to end: the merge-now alert names the task's delivery, not the
    // worker's base branch.
    let mut snapshot = held_delivery_snapshot();
    snapshot.in_progress_tasks.clear();
    snapshot.in_progress_tasks.push(task(
        "cas-247a",
        TaskStatus::AwaitingMerge,
        Some("loyal-owl-66"),
        Some("cas-epic"),
    ));
    let state = supervisor_actionable_state_with_classifiers(
        &snapshot,
        Some("cas-epic"),
        "supervisor",
        &HashSet::new(),
        |task, worker| {
            task_delivery_ref(&task.id, worker, None, Some("942a65e1"), resolve, contains)
        },
        |_, _, _, _| None,
        |_, _| None,
    );
    assert_eq!(
        state,
        Some(SupervisorActionableState::MergeBranches {
            branches: vec![(
                "cas-247a".into(),
                "factory/loyal-owl-66-cas-247a".into(),
                "942a65e1".into(),
            )],
        }),
    );
}

/// cas-207e (after cas-6c13): a parked delivery whose lane CI is still running
/// is not a ready merge. Only green-CI deliveries are named, and pending ones
/// alone wake nobody.
// app-test #[test]
pub fn lane_ci_pending_delivery_is_not_a_ready_merge_cas_207e() {
    let now = Utc.with_ymd_and_hms(2026, 10, 15, 14, 52, 0).unwrap();
    let mut snapshot = held_delivery_snapshot();
    snapshot.in_progress_tasks.push(task(
        "cas-green",
        TaskStatus::AwaitingMerge,
        Some("red-kite"),
        Some("cas-epic"),
    ));
    let pending_ci = |task: &TaskSummary, _: &str| {
        (task.id == "cas-held").then_some(DeliveryHold::LaneCiPending)
    };
    let state = supervisor_actionable_state_with_classifiers(
        &snapshot,
        Some("cas-epic"),
        "supervisor",
        &HashSet::new(),
        worker_branch_tip,
        |_, _, _, _| None,
        pending_ci,
    );
    assert_eq!(
        state,
        Some(SupervisorActionableState::MergeBranches {
            branches: vec![(
                "cas-green".into(),
                "factory/red-kite".into(),
                "factory/red-kite-tip".into(),
            )],
        }),
        "only the green-CI delivery is a ready merge"
    );

    let only_pending = supervisor_actionable_state_with_classifiers(
        &held_delivery_snapshot(),
        Some("cas-epic"),
        "supervisor",
        &HashSet::new(),
        worker_branch_tip,
        |_, _, _, _| None,
        |_, _| Some(DeliveryHold::LaneCiPending),
    );
    assert_eq!(only_pending, None);
    assert!(!wake_for(only_pending, now), "pending CI alone is no nudge");
}

/// cas-03ff: a pending `ci_completed` or `branch_contained_in` reminder the
/// supervisor set for this delivery.
fn delivery_reminder(event: &str, filter: serde_json::Value) -> cas_store::Reminder {
    serde_json::from_value(serde_json::json!({
        "id": 1,
        "owner_id": "id-supervisor",
        "target_id": "id-supervisor",
        "message": "merge when CI is green",
        "trigger_type": "event",
        "trigger_at": null,
        "trigger_event": event,
        "trigger_filter": filter,
        "status": "pending",
        "ttl_secs": 0,
        "created_at": "2026-10-16T00:00:00Z",
        "fired_at": null,
        "cancelled_at": null,
        "fired_event": null,
        "cross_session": true,
    }))
    .expect("reminder")
}

/// cas-03ff: deliveries with full-SHA tips, as production resolves them.
fn sha_tip(task: &TaskSummary, worker: &str) -> (String, Option<String>) {
    let tip = if task.id == "cas-waiting" {
        "0b04a99e8b56f99da4c0d0dd954599a1f11568f4"
    } else {
        "a4ac1d3b22a1da2b169da4268afc56691d2fb7ae"
    };
    (format!("factory/{worker}"), Some(tip.to_string()))
}

/// cas-03ff AC3: while the supervisor has a pending `ci_completed` or
/// `branch_contained_in` reminder for a parked delivery, that delivery is
/// waiting, not stalled. A reminder for one delivery leaves a sibling's
/// merge alarm alone, and a reminder that names neither the tip nor the
/// branch holds nothing.
// app-test #[test]
pub fn pending_ci_or_merge_reminder_quiets_the_stall_for_its_delivery_cas_03ff() {
    let now = Utc.with_ymd_and_hms(2026, 10, 16, 0, 40, 0).unwrap();
    let mut snapshot = data();
    snapshot.agents.push(AgentSummary {
        id: "id-supervisor".into(),
        ..worker("supervisor", now)
    });
    snapshot.in_progress_tasks.push(task(
        "cas-waiting",
        TaskStatus::AwaitingMerge,
        Some("gold-fox"),
        Some("cas-epic"),
    ));
    let state = |snapshot: &DirectorData| {
        supervisor_actionable_state_with_classifiers(
            snapshot,
            Some("cas-epic"),
            "supervisor",
            &HashSet::new(),
            sha_tip,
            |_, _, _, _| None,
            |_, _| None,
        )
    };
    assert!(state(&snapshot).is_some(), "no reminder: the parked delivery is a ready merge");

    for reminder in [
        delivery_reminder(
            "ci_completed",
            serde_json::json!({"sha": "0b04a99e8b56f99da4c0d0dd954599a1f11568f4"}),
        ),
        delivery_reminder(
            "branch_contained_in",
            serde_json::json!({"commit": "0b04a99e8", "target_branch": "epic/cas-epic"}),
        ),
        delivery_reminder(
            "branch_contained_in",
            serde_json::json!({"branch": "origin/factory/gold-fox", "target": "epic/cas-epic"}),
        ),
    ] {
        let mut waiting = snapshot.clone();
        waiting.reminders.push(reminder.clone());
        let held = state(&waiting);
        assert_eq!(held, None, "{:?}", reminder.trigger_filter);
        assert!(!wake_for(held, now), "waiting on CI or a merge is not stalled");

        let mut sibling = waiting.clone();
        sibling.in_progress_tasks.push(task(
            "cas-ready",
            TaskStatus::AwaitingMerge,
            Some("red-kite"),
            Some("cas-epic"),
        ));
        assert_eq!(
            state(&sibling),
            Some(SupervisorActionableState::MergeBranches {
                branches: vec![(
                    "cas-ready".into(),
                    "factory/red-kite".into(),
                    "a4ac1d3b22a1da2b169da4268afc56691d2fb7ae".into(),
                )],
            }),
            "only the watched delivery is held"
        );
    }

    for (label, reminder) in [
        (
            "another commit",
            delivery_reminder(
                "ci_completed",
                serde_json::json!({"sha": "1111111111111111111111111111111111111111"}),
            ),
        ),
        (
            "not an external wait",
            delivery_reminder("task_completed", serde_json::json!({"task_id": "cas-waiting"})),
        ),
        ("fired", {
            let mut fired = delivery_reminder(
                "ci_completed",
                serde_json::json!({"sha": "0b04a99e8b56f99da4c0d0dd954599a1f11568f4"}),
            );
            fired.status = cas_store::ReminderStatus::Fired;
            fired
        }),
        ("someone else's", {
            let mut other = delivery_reminder(
                "ci_completed",
                serde_json::json!({"sha": "0b04a99e8b56f99da4c0d0dd954599a1f11568f4"}),
            );
            other.target_id = "id-red-kite".into();
            other
        }),
    ] {
        let mut unrelated = snapshot.clone();
        unrelated.reminders.push(reminder);
        assert!(state(&unrelated).is_some(), "{label} reminder holds nothing");
    }
}

/// cas-47d4: a supervisor sat silent for 11.5 hours with no workers and ready
/// work under two long reminders of its own, and nothing woke it.
// app-test #[test]
pub fn idle_factory_with_ready_work_wakes_on_the_stall_cadence_cas_47d4() {
    let now = Utc.with_ymd_and_hms(2026, 12, 4, 7, 0, 0).unwrap();
    let idle_state = |snapshot: &DirectorData, focus| {
        supervisor_actionable_state(snapshot, focus, "supervisor", &HashSet::new(), |_| None)
    };
    let mut snapshot = data();
    snapshot.agents.push(worker("supervisor", now));
    snapshot.ready_tasks.push(task("cas-ready", TaskStatus::Open, None, None));

    // Focused or not, the supervisor alone with ready work is the state.
    for focus in [None, Some("cas-epic")] {
        assert_eq!(
            idle_state(&snapshot, focus),
            Some(SupervisorActionableState::IdleFactoryReadyWork { tasks: vec!["cas-ready".into()], crown_holder: None })
        );
    }

    // A live worker, or nothing a worker could start, is not.
    let mut staffed = snapshot.clone();
    staffed.agents.push(worker("gold-fox", now));
    assert_eq!(idle_state(&staffed, None), None);
    let mut unstartable = data();
    let mut gate = task("cas-gate", TaskStatus::Open, None, None);
    gate.task_type = TaskType::Gate;
    unstartable.ready_tasks = vec![
        task("cas-taken", TaskStatus::Open, Some("gold-fox"), None),
        task("cas-gated", TaskStatus::Open, None, None),
        task("cas-waiting", TaskStatus::Blocked, None, None),
        gate,
    ];
    unstartable.start_gated_task_ids.insert("cas-gated".into());
    assert_eq!(idle_state(&unstartable, None), None);

    // cas-bff7: a supervisor reminder due within the interval quiets it, as
    // it quiets every other state.
    let idle = |tasks: &[&str]| SupervisorActionableState::IdleFactoryReadyWork {
        tasks: tasks.iter().map(|id| id.to_string()).collect(),
        crown_holder: None,
    };
    let mut covered = SupervisorStallTracker::default();
    for seconds in [0, 600, 1200] {
        let silent_since = Some(now - Duration::seconds(3600));
        let observed = covered.observe(Some(idle(&["cas-ready"])), silent_since, true, now + Duration::seconds(seconds), 600);
        assert!(observed.wake.is_none(), "a covering reminder at {seconds}s");
    }

    // cas-979c: it wakes once per set of waiting tasks, however long the
    // supervisor stays silent or acknowledges it, and again when the set
    // changes. Hours of silence still page the operator, once.
    let mut tracker = SupervisorStallTracker::default();
    let mut woke = |tasks: &[&str], last_call: i64, at: i64| {
        let last_call = Some(now + Duration::seconds(last_call));
        tracker.observe(Some(idle(tasks)), last_call, false, now + Duration::seconds(at), 600).wake.is_some()
    };
    assert_eq!([0, 600, 1200, 1800].map(|at| woke(&["cas-ready"], -3600, at)), [false, true, false, false]);
    assert_eq!([1900, 2500, 3100].map(|at| woke(&["cas-ready"], 1900, at)), [false; 3], "an acknowledgement");
    assert!(woke(&["cas-new", "cas-ready"], 1900, 3200), "a new ready task");
    assert!(!woke(&["cas-new", "cas-ready"], 1900, 3800));
    let page = 1900 + SUPERVISOR_IDLE_OPERATOR_PAGE_SECS;
    assert!(woke(&["cas-new", "cas-ready"], 1900, page), "the operator page");
    assert!(!woke(&["cas-new", "cas-ready"], 1900, page + 600));

    // cas-2f10: beside a crown holder the set shifts as the holder staffs it,
    // so the wake comes once per idle episode, not once per set.
    let crowned = |tasks: &[&str]| SupervisorActionableState::IdleFactoryReadyWork {
        tasks: tasks.iter().map(|id| id.to_string()).collect(),
        crown_holder: Some("kind-heron-37@soundwave".into()),
    };
    let mut peer = SupervisorStallTracker::default();
    let mut peer_woke = |state: Option<SupervisorActionableState>, at: i64| {
        let silent_since = Some(now - Duration::seconds(3600));
        peer.observe(state, silent_since, false, now + Duration::seconds(at), 600).wake.is_some()
    };
    assert!(!peer_woke(Some(crowned(&["cas-a"])), 0));
    assert!(peer_woke(Some(crowned(&["cas-a"])), 600));
    assert!(!peer_woke(Some(crowned(&["cas-b"])), 1200), "the holder staffed cas-a");
    assert!(!peer_woke(None, 1300), "this supervisor staffed a worker");
    assert!(peer_woke(Some(crowned(&["cas-b"])), 1800), "a new idle episode");

    // A wake dropped before delivery (a full machine, a held project) keeps no
    // key: the same set is retried one interval later, then dedupes once sent.
    let observe = |tracker: &mut SupervisorStallTracker, at: i64| {
        let silent_since = Some(now - Duration::seconds(3600));
        tracker.observe(Some(idle(&["cas-ready"])), silent_since, false, now + Duration::seconds(at), 600).wake.is_some()
    };
    let mut dropped = SupervisorStallTracker::default();
    assert!(!observe(&mut dropped, 0));
    assert!(observe(&mut dropped, 600));
    assert!(dropped.release_undelivered_idle_wake());
    assert!(!observe(&mut dropped, 700), "the retry waits one interval");
    assert!(observe(&mut dropped, 1200), "the dropped wake is retried");
    assert!(!observe(&mut dropped, 1800), "a delivered wake is not repeated");
}

/// cas-979c: pulse-card's supervisor was told it had stalled 18 times in three
/// hours while every ready task waited on the operator or a client. A task
/// waits when its notes hold a blocker or a hold decision nobody has lifted
/// (progress notes do not answer it), or its container is blocked or labelled
/// backlog. Never its title.
// app-test #[test]
pub fn ready_tasks_awaiting_a_decision_never_wake_an_idle_supervisor_cas_979c() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = tempfile::tempdir().unwrap();
    let cas = crate::store::init_cas_dir(project.path()).unwrap();
    let tasks = crate::store::open_task_store_cached(&cas).unwrap();
    let add = |id: &str, title: &str, notes: &str| {
        let mut task = cas_types::Task::new(id.into(), title.into());
        task.notes = notes.into();
        tasks.add(&task).unwrap();
    };
    let container = |id: &str, label: &str| {
        let mut epic = cas_types::Task::new(id.into(), format!("{label} lane"));
        epic.task_type = TaskType::Epic;
        epic.labels = vec![label.into()];
        tasks.add(&epic).unwrap();
    };
    let child_of = |child: &str, epic: &str| {
        let link = cas_types::Dependency::new(child.into(), epic.into(), cas_types::DependencyType::ParentChild);
        tasks.add_dependency(&link).unwrap();
    };
    add("cas-decided", "Sign the SOW", "[2026-12-09 15:27] ✅ DECISION Held until the client answers");
    add("cas-blocked", "Pick the vendor", "[2026-12-09 15:30] 🚫 BLOCKER Needs the operator's call");
    add(
        "cas-followed",
        "Chase the answer",
        "[2026-12-09 15:30] 🚫 BLOCKER Needs the operator's call\n[2026-12-09 16:00] 📝 PROGRESS Sent a follow-up; still waiting",
    );
    add("cas-parked", "Staff the lane", "");
    container("cas-backlog", "backlog");
    child_of("cas-parked", "cas-backlog");

    let state = || {
        let mut snapshot = DirectorData::load_fast(&cas).unwrap();
        crate::decision_wait::gate_awaiting_decision(&cas, &mut snapshot);
        supervisor_actionable_state(&snapshot, None, "supervisor", &HashSet::new(), |_| None)
    };
    assert_eq!(state(), None, "every ready task waits on a decision");

    // Plain work, even titled like a wait, wakes it. So does work whose
    // decision only ruled ("go") and work whose hold was lifted.
    add("cas-plain", "AWAITING BEN: confirm scope", "");
    add("cas-ruled", "Ship the fix", "[2026-12-09 15:30] ✅ DECISION Go with the narrow fix");
    add(
        "cas-lifted",
        "Resume the vendor work",
        "[2026-12-09 15:30] 🚫 BLOCKER Needs the client\n[2026-12-09 16:00] ✅ DECISION Hold lifted, the client answered",
    );
    assert_eq!(
        state(),
        Some(SupervisorActionableState::IdleFactoryReadyWork {
            tasks: vec!["cas-lifted".into(), "cas-plain".into(), "cas-ruled".into()],
            crown_holder: None,
        })
    );
}

/// cas-25ad: Dec 15-16 young-wolf-8 was told 18 times to merge deliveries
/// into main, 9 for cas-7a27, while golden-gopher-64@prowl held the crown,
/// and each merge was refused lead-only (G-177). Beside a live holder a trunk
/// merge is the holder's to make and is named as such, beside any merge that
/// is still this supervisor's. A holder that is not live loses the crown to
/// this supervisor's next tick (crown_tests), so none is named (no
/// `crown_peer`) and the merge stays here.
// app-test #[test]
pub fn trunk_merges_beside_a_crown_holder_name_the_holder_cas_25ad() {
    let mut snapshot = data();
    let mut trunk_bound = task("cas-7a27", TaskStatus::AwaitingMerge, Some("gold-fox"), Some("cas-epic"));
    trunk_bound.branch = Some("origin/main".into());
    snapshot.in_progress_tasks.push(trunk_bound);
    snapshot.in_progress_tasks.push(task("cas-lane", TaskStatus::AwaitingMerge, Some("blue-owl"), Some("cas-epic")));
    let state = |snapshot: &DirectorData| {
        supervisor_actionable_state(snapshot, Some("cas-epic"), "supervisor", &HashSet::new(), |_| Some("abc123".into()))
            .unwrap()
    };
    let row = |task: &str, worker: &str| (task.to_string(), format!("factory/{worker}"), "abc123".to_string());
    let holder = "golden-gopher-64@prowl";
    let crown_merges = HashMap::from([("cas-7a27".to_string(), "main".to_string())]);
    let crowned = |local| SupervisorActionableState::CrownMerges {
        holder: holder.into(),
        trunk: "main".into(),
        branches: vec![row("cas-7a27", "gold-fox")],
        local,
    };

    let mixed = beside_crown(state(&snapshot), holder, &crown_merges);
    let epic_merge = SupervisorActionableState::MergeBranches { branches: vec![row("cas-lane", "blue-owl")] };
    assert_eq!(mixed, crowned(Some(Box::new(epic_merge))), "the epic merge stays this supervisor's");
    let text = mixed.next_step_text();
    assert!(text.contains("merge the ready") && text.contains(&format!("{holder} holds the project crown")), "{text}");

    let merged = MergedCloseBlockedTask {
        task_id: "cas-merged".into(),
        factory_branch: "factory/teal-elk".into(),
        anchor: "anchor-sha".into(),
        target_branch: "cas-epic".into(),
        target_tip: "target-tip".into(),
        close_rejection: "ZERO-COMMIT after merged delivery".into(),
    };
    let queue = SupervisorActionableState::MergeQueue {
        branches: vec![row("cas-7a27", "gold-fox")],
        merged_close_blocked: vec![merged.clone()],
    };
    let queued = beside_crown(queue, holder, &crown_merges);
    let close_blocked = SupervisorActionableState::MergeCloseBlocked { tasks: vec![merged] };
    assert_eq!(queued, crowned(Some(Box::new(close_blocked.clone()))));
    assert_eq!(queued.merged_close_blocked_relay_key(), close_blocked.merged_close_blocked_relay_key());
    assert_eq!(queued.unmerged_merge_state(), Some(crowned(None)), "the merged-close relay keeps the notice");

    snapshot.in_progress_tasks.retain(|task| task.id == "cas-7a27");
    let only_trunk = beside_crown(state(&snapshot), holder, &crown_merges);
    assert_eq!(only_trunk, crowned(None));
    let text = only_trunk.next_step_text();
    assert!(text.contains(&format!("{holder} holds the project crown")) && !text.contains("merge the ready"), "{text}");
    assert_eq!(beside_crown(state(&snapshot), holder, &HashMap::new()), state(&snapshot), "no trunk-bound delivery");
}
