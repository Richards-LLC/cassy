use std::collections::HashMap;

use cas_types::{AgentStatus, Priority, TaskType};

use super::super::data::{ActiveLeaseSummary, AgentSummary};
use super::merge_alerts::merge_required_idle_prompt_text;
use super::*;
use crate::config::AutoPromptConfig;

pub mod delivery;
pub mod epic_completion;
pub mod rendering;

/// Repo root for prompts that carry no `retract_task` tag: the merge
/// re-check is never reached, so no real checkout is needed. Merge-alert
/// cases use a genuine git fixture (see `merge_alert_freshness_tests`).
fn no_repo() -> &'static Path {
    Path::new("/nonexistent/cas-6eab")
}

pub(super) fn make_data(ready_count: usize) -> DirectorData {
    let ready_tasks: Vec<TaskSummary> = (0..ready_count)
        .map(|i| TaskSummary {
            id: format!("task-{i}"),
            title: format!("Ready Task {i}"),
            status: TaskStatus::Open,
            priority: Priority::MEDIUM,
            assignee: None,
            task_type: TaskType::Task,
            epic: None,
            branch: None,
            updated_at: None,
            epic_verification_owner: None,
        })
        .collect();

    DirectorData {
        ready_tasks,
        in_progress_tasks: vec![],
        epic_tasks: vec![],
        agents: vec![AgentSummary {
            id: "sess-id-abc123".to_string(),
            name: "swift-fox".to_string(),
            status: AgentStatus::Active,
            registered_at: chrono::Utc::now(),
            current_task: None,
            latest_activity: None,
            last_heartbeat: Some(chrono::Utc::now()),
            pending_messages: 0,
            pending_supervisor_messages: 0,
            latest_supervisor_message_at: None,
            active_lease: None,
            effort: None,
            qa_reviewer_between_rounds: false,
        }],
        activity: vec![],
        agent_id_to_name: [("sess-id-abc123".to_string(), "swift-fox".to_string())]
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

fn open_task(id: &str, assignee: Option<&str>) -> TaskSummary {
    TaskSummary {
        id: id.to_string(),
        title: format!("Task {id}"),
        status: TaskStatus::Open,
        priority: Priority::MEDIUM,
        assignee: assignee.map(str::to_string),
        task_type: TaskType::Task,
        epic: None,
        branch: None,
        updated_at: None,
        epic_verification_owner: None,
    }
}

fn blocked_task(id: &str, assignee: Option<&str>) -> TaskSummary {
    TaskSummary {
        status: TaskStatus::Blocked,
        epic_verification_owner: None,
        ..open_task(id, assignee)
    }
}

fn task_with_status(id: &str, assignee: Option<&str>, status: TaskStatus) -> TaskSummary {
    TaskSummary {
        status,
        ..open_task(id, assignee)
    }
}

pub(super) fn default_config() -> AutoPromptConfig {
    AutoPromptConfig::default()
}

fn codex() -> SupervisorCli {
    SupervisorCli::Codex
}

fn claude() -> SupervisorCli {
    SupervisorCli::Claude
}

/// cas-6db4: a delivery whose declared target is protected main gets the
/// pull-request + merge-queue path, never "merge and push main locally".
/// An epic target keeps the local merge steps.
// app-test #[test]
pub fn merge_required_for_protected_main_names_the_pr_path_cas_6db4() {
    assert!(target_is_protected_default("origin/main"));
    assert!(target_is_protected_default("master"));
    assert!(!target_is_protected_default("staging"));
    assert!(!target_is_protected_default("epic/main-cleanup-cas-1"));
}

/// cas-03ff: the MERGE REQUIRED nudge names the task's resolved merge
/// target (the epic branch when the lane is bundled there) and never
/// subordinates operator chat, in either variant.
// app-test #[test]
pub fn merge_required_nudge_names_the_resolved_target_without_a_chat_rule() {
    let task = ActiveLeaseSummary {
        task_id: "cas-8d38".to_string(),
        task_title: "Bundled lane".to_string(),
        task_status: TaskStatus::AwaitingMerge,
        close_rejected_reason: Some("MERGE REQUIRED".to_string()),
    };
    let summary = |branch: &str| TaskSummary {
        id: "cas-8d38".to_string(),
        title: "Bundled lane".to_string(),
        status: TaskStatus::AwaitingMerge,
        priority: Priority::MEDIUM,
        assignee: Some("wise-badger-5".to_string()),
        task_type: TaskType::Task,
        epic: Some("cas-78de".to_string()),
        branch: Some(branch.to_string()),
        updated_at: None,
        epic_verification_owner: None,
    };
    let mut data = make_data(0);
    for target in ["epic/burn-down-v43-cas-3-58", "main"] {
        data.in_progress_tasks = vec![summary(target)];
        let text =
            merge_required_idle_prompt_text("wise-badger-5", &task, &data, "", None);
        assert!(text.contains(target), "{text}");
    }
}

/// cas-c145: AwaitingMerge idle must be an actionable merge-queue event
/// (task + factory branch + epic target + next action), not a vague
/// "resolve the rejection" hint. Push-based — no polling loop wording.
// app-test #[test]
pub fn test_c145_awaiting_merge_idle_is_actionable_merge_queue_prompt() {
    let worker = "recipe{a,b}!e";
    let epic_branch = "epic/general-dosha-recipes-dual-mode-generation-standal-cas-4c77";
    let event = DirectorEvent::WorkerIdle {
        worker: worker.to_string(),
        active_task: Some(ActiveLeaseSummary {
            task_id: "cas-8eff".to_string(),
            task_title: "Backend recipes API".to_string(),
            task_status: TaskStatus::AwaitingMerge,
            close_rejected_reason: Some("MERGE REQUIRED".to_string()),
        }),
    };
    let mut data = make_data(0);
    // make_data seeds a single agent named swift-fox; re-point it so the
    // live-worker session-id guard accepts recipe{a,b}!e.
    data.agents[0].name = worker.to_string();
    data.agent_id_to_name
        .insert("sess-id-abc123".to_string(), worker.to_string());
    data.in_progress_tasks = vec![TaskSummary {
        id: "cas-8eff".to_string(),
        title: "Backend recipes API".to_string(),
        status: TaskStatus::AwaitingMerge,
        priority: Priority::MEDIUM,
        assignee: Some(worker.to_string()),
        task_type: TaskType::Task,
        epic: Some("cas-4c77".to_string()),
        branch: None,
        updated_at: None,
        epic_verification_owner: None,
    }];
    data.epic_tasks = vec![TaskSummary {
        id: "cas-4c77".to_string(),
        title: "Dosha recipes epic".to_string(),
        status: TaskStatus::InProgress,
        priority: Priority::HIGH,
        assignee: None,
        task_type: TaskType::Epic,
        epic: None,
        branch: Some(epic_branch.to_string()),
        updated_at: None,
        epic_verification_owner: None,
    }];
    let config = default_config();

    let prompt = generate_prompt(
        &event,
        &data,
        &data,
        "supervisor",
        &config,
        SupervisorCli::Grok,
        SupervisorCli::Grok,
        &HashSet::new(),
        None,
    )
    .expect("AwaitingMerge idle must produce a supervisor prompt");

    assert_eq!(prompt.target, "supervisor");
    assert!(prompt.text.contains("cas-8eff"), "{}", prompt.text);
    let factory_branch = format!("factory/{worker}");
    assert!(
        prompt.text.contains(&factory_branch),
        "must name source factory branch: {}",
        prompt.text
    );
    assert!(
        prompt.text.contains(epic_branch),
        "must name merge target epic branch: {}",
        prompt.text
    );

    let lower = prompt.text.to_lowercase();
    assert!(
        !lower.contains("poll") || lower.contains("do not poll"),
        "must not introduce a polling loop: {}",
        prompt.text
    );
    assert!(
        !lower.contains("assign"),
        "AwaitingMerge must not be worded as idle-needing-assign: {}",
        prompt.text
    );
}

// app-test #[test]
pub fn merge_verdict_owns_completion_across_harnesses_and_targets() {
    for supervisor_cli in [
        SupervisorCli::Claude,
        SupervisorCli::Codex,
        SupervisorCli::Grok,
        SupervisorCli::OpenCode,
    ] {
        for worker_cli in [
            SupervisorCli::Claude,
            SupervisorCli::Codex,
            SupervisorCli::Grok,
            SupervisorCli::OpenCode,
        ] {
            for target in ["epic/harness-prefix", "main"] {
                let worker = "worker";
                let task_id = "cas-fa1c-prefix";
                let event = DirectorEvent::WorkerIdle {
                    worker: worker.to_string(),
                    active_task: Some(ActiveLeaseSummary {
                        task_id: task_id.to_string(),
                        task_title: "Harness prefix relay".to_string(),
                        task_status: TaskStatus::AwaitingMerge,
                        close_rejected_reason: Some("MERGE REQUIRED".to_string()),
                    }),
                };
                let mut data = make_data(0);
                data.agents[0].name = worker.to_string();
                data.agent_id_to_name
                    .insert("sess-id-abc123".to_string(), worker.to_string());
                data.in_progress_tasks = vec![TaskSummary {
                    id: task_id.to_string(),
                    title: "Harness prefix relay".to_string(),
                    status: TaskStatus::AwaitingMerge,
                    priority: Priority::MEDIUM,
                    assignee: Some(worker.to_string()),
                    task_type: TaskType::Task,
                    epic: Some("cas-fa1c-epic".to_string()),
                    branch: None,
                    updated_at: None,
                    epic_verification_owner: None,
                }];
                data.epic_tasks = vec![TaskSummary {
                    id: "cas-fa1c-epic".to_string(),
                    title: "Harness prefix epic".to_string(),
                    status: TaskStatus::InProgress,
                    priority: Priority::HIGH,
                    assignee: None,
                    task_type: TaskType::Epic,
                    epic: None,
                    branch: Some(target.to_string()),
                    updated_at: None,
                    epic_verification_owner: None,
                }];
                let prompt = generate_prompt(
                    &event,
                    &data,
                    &data,
                    "supervisor",
                    &default_config(),
                    supervisor_cli,
                    worker_cli,
                    &HashSet::new(),
                    None,
                )
                .expect("parked delivery needs a merge relay");
                let body = prompt.text.split("\n---\n").next().unwrap();
                let prefix = supervisor_cli.backend().capabilities().tool_prefix;
                assert!(
                    body.contains(&format!("{prefix}task action=show id={task_id}")),
                    "{body}"
                );
                // pin: the merge verdict, not a second close command, owns completion.
                assert!(
                    body.contains("The merge verdict closes or reopens the task"),
                    "{body}"
                );
                assert!(!body.contains("task action=close"), "{body}");
                assert!(!body.contains("Supervisor escape hatch"), "{body}");
            }
        }
    }
}

/// cas-c145 characterization: non-merge close rejections keep the
/// informational wording (not the merge-queue template).
// app-test #[test]
pub fn test_c145_non_merge_close_rejection_stays_informational() {
    let rejection = "CODE REVIEW REQUIRED";
    let event = DirectorEvent::WorkerIdle {
        worker: "swift-fox".to_string(),
        active_task: Some(ActiveLeaseSummary {
            task_id: "cas-9999".to_string(),
            task_title: "Lint gate".to_string(),
            task_status: TaskStatus::InProgress,
            close_rejected_reason: Some(rejection.to_string()),
        }),
    };
    let data = make_data(0);
    let config = default_config();

    let prompt = generate_prompt(
        &event,
        &data,
        &data,
        "supervisor",
        &config,
        codex(),
        codex(),
        &HashSet::new(),
        None,
    )
    .unwrap();

    assert!(prompt.text.contains(rejection));

    assert!(
        !prompt.text.contains("factory/swift-fox"),
        "non-merge rejection must not use the merge-queue template: {}",
        prompt.text
    );
}

/// cas-627f: the flagship close-rejected notification, exercised end to
/// end through BOTH pipeline steps a live director tick actually runs:
/// `revalidate_event_for_delivery_with_focus` (delivery-time recheck) THEN
/// `generate_prompt`. Before the cas-627f fix, `active_lease` for a
/// parked `AwaitingMerge` task resolved to `None` once
/// `park_task_awaiting_merge` released the lease (confirmed P1,
/// docs/reviews/2026-07-07-cas-b646-epic.md). The current detector carries
/// that resolved parked-task state in the event. This distinction matters:
/// an event enqueued with no task must now be dropped if an assignment
/// lands later, while a close-rejected event that already named its parked
/// task must survive and remain actionable.
// app-test #[test]
pub fn test_worker_idle_awaiting_merge_close_rejected_survives_revalidate_and_names_task() {
    let event = DirectorEvent::WorkerIdle {
        worker: "swift-fox".to_string(),
        active_task: Some(ActiveLeaseSummary {
            task_id: "cas-1234".to_string(),
            task_title: "Fix close gate".to_string(),
            task_status: TaskStatus::AwaitingMerge,
            close_rejected_reason: Some("MERGE REQUIRED".to_string()),
        }),
    };
    let mut data = make_data(0);
    data.in_progress_tasks = vec![TaskSummary {
        id: "cas-1234".to_string(),
        title: "Fix close gate".to_string(),
        status: TaskStatus::AwaitingMerge,
        priority: Priority::MEDIUM,
        assignee: Some("swift-fox".to_string()),
        task_type: TaskType::Task,
        epic: None,
        branch: None,
        updated_at: None,
        epic_verification_owner: None,
    }];
    data.agents[0].active_lease = Some(ActiveLeaseSummary {
        task_id: "cas-1234".to_string(),
        task_title: "Fix close gate".to_string(),
        task_status: TaskStatus::AwaitingMerge,
        close_rejected_reason: Some("MERGE REQUIRED".to_string()),
    });
    let config = default_config();

    let revalidated =
        revalidate_event_for_delivery_with_focus(&event, &data, "supervisor", None)
            .expect("close-rejected WorkerIdle must survive delivery-time revalidation");

    let prompt = generate_prompt(
        &revalidated,
        &data,
        &data,
        "supervisor",
        &config,
        codex(),
        codex(),
        &HashSet::new(),
        None,
    )
    .expect("close-rejected WorkerIdle must produce an operator notification");

    assert_eq!(prompt.target, "supervisor");
    assert!(prompt.text.contains("cas-1234"), "{}", prompt.text);
    assert!(
        prompt.text.to_lowercase().contains("awaiting_merge")
            || prompt.text.contains("AwaitingMerge"),
        "notification must name the AwaitingMerge status: {}",
        prompt.text
    );

    // cas-e48f (deliberately updated from cas-ed6c's original assertion
    // here, which expected `retract_worker`): a MERGE-REQUIRED alert's
    // staleness is about THIS TASK's live merge state, not the named
    // worker's assignment state — `worker_now_has_real_assignment`
    // would wrongly retract a still-outstanding merge alert if the
    // worker got reassigned elsewhere, and would wrongly PRESERVE a
    // stale one if the merge landed with the worker still idle (the
    // literal live incident cas-e48f fixes). It must now carry
    // `retract_task` instead, and must NOT also carry `retract_worker`
    // (a merge alert tagged with the worker-assignment predicate would
    // silence itself for the wrong reason).
    assert_eq!(
        prompt.retract_task.as_deref(),
        Some("cas-1234"),
        "MERGE-REQUIRED WorkerIdle prompt must carry retract_task, keyed on task_id"
    );
    assert_eq!(
        prompt.retract_worker, None,
        "MERGE-REQUIRED WorkerIdle prompt must NOT also carry retract_worker — \
             that predicate is wrong for this alert class (see cas-e48f)"
    );
}

// app-test #[test]
pub fn cas_4b26f_staged_batch_suppresses_merge_nag() {
    let dir = tempfile::tempdir().unwrap();
    let cas_root = dir.path().join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    let store = crate::store::open_task_store_cached(&cas_root).unwrap();
    let mut task = cas_types::Task::new("cas-b401".into(), "Batch delivery".into());
    task.status = TaskStatus::AwaitingMerge;
    let mut value = serde_json::to_value(task).unwrap();
    value["deliverables"]["integration_batch"] = serde_json::json!({
        "branch":"batch/X", "tip":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "base":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        "delivered_head":"cccccccccccccccccccccccccccccccccccccccc",
        "supervisor_id":"supervisor", "recorded_at":chrono::Utc::now()
    });
    store.add(&serde_json::from_value(value).unwrap()).unwrap();
    let event = DirectorEvent::WorkerIdle { worker:"worker".into(), active_task:Some(ActiveLeaseSummary {
        task_id:"cas-b401".into(), task_title:"Batch delivery".into(), task_status:TaskStatus::AwaitingMerge,
        close_rejected_reason:Some("MERGE REQUIRED".into()),
    }) };
    assert!(matches!(check_merge_alert_freshness(&event, &make_data(0), dir.path()), MergeAlertFreshness::Stale));
}
