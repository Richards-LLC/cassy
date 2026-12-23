// Drives `cas_factory_runtime::factory::daemon::runtime::queue_and_events::message_attention_tests` through hosts only this application installs.

use crate::ui::factory::daemon::runtime::queue_and_events::message_attention_tests::*;
use crate::ui::factory::daemon::runtime::queue_and_events::*;
use cas_types::{EventType, Task, TaskStatus};
use crate::bounded_process::Command;
use crate::store::{AgentStore, TaskStore, open_agent_store};
use crate::ui::factory::daemon::runtime::test_mcp_hooks::{LifecycleTransition, test_hooks};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

#[test]
fn cas_07ee_merged_delivery_no_longer_needs_attention() {
    let _env = env();
    let mut f = Fixture::new();
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git")
            .args(args)
            .current_dir(f.root.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.email", "test@example.invalid"]);
    git(&["config", "user.name", "Cassy Test"]);
    std::fs::write(f.root.path().join("base.txt"), "base\n").unwrap();
    git(&["add", "base.txt"]);
    git(&["commit", "-qm", "base"]);
    git(&["checkout", "-qb", "factory/worker"]);
    std::fs::write(f.root.path().join("delivery.txt"), "already merged\n").unwrap();
    git(&["add", "delivery.txt"]);
    git(&["commit", "-qm", "delivery"]);
    let tip = git(&["rev-parse", "HEAD"]);
    git(&["checkout", "-q", "main"]);
    git(&["merge", "--no-ff", "--no-edit", "factory/worker"]);
    let mut task = Task::new("cas-07ee".into(), "delivery".into());
    task.assignee = Some("worker".into());
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.parked_branch = Some("factory/worker".into());
    crate::store::open_task_store_local(&f.cas_dir)
        .unwrap()
        .add(&task)
        .unwrap();
    let envelope = crate::prompt_revalidation::MergeRequestEnvelope {
        task_id: task.id.clone(),
        branch_tip: tip,
        target_branch: "main".into(),
        target_branch_tip: "old-target".into(),
        anchor_tip: None,
        commits_not_on_target_base: 1,
        pr_number: None,
        source_freshness_unavailable: None,
    };
    assert!(matches!(
        crate::prompt_revalidation::queued_merge_request_decision(
            f.root.path(),
            Some(&task),
            &envelope
        ),
        crate::prompt_revalidation::MergeRequestDecision::AlreadyIntegrated { .. }
    ));
    let body =
        crate::prompt_revalidation::attach_merge_request_envelope("status: ready", &envelope);
    f.aged("worker", "supervisor", &body);
    assert!(
        f.scan().is_empty(),
        "the requested commit is already on the real Git target"
    );
}

#[test]
fn cas_521d_merge_request_stops_alerting_after_its_task_changes_state() {
    let _env = env();
    // Each case starts with its own queue and notification history.
    for handled in [false, true] {
        let mut f = Fixture::new();
        let before_message = chrono::Utc::now() - chrono::Duration::seconds(1200);
        let mut task = Task::new("cas-521d-transition".into(), "Parked delivery".into());
        task.status = TaskStatus::AwaitingMerge;
        task.assignee = Some("worker".into());
        task.created_at = before_message;
        task.updated_at = before_message;
        crate::store::open_task_store_local(&f.cas_dir)
            .unwrap()
            .add(&task)
            .unwrap();

        let envelope = crate::prompt_revalidation::MergeRequestEnvelope {
            task_id: task.id.clone(),
            branch_tip: "a".repeat(40),
            target_branch: "epic/test".into(),
            target_branch_tip: "b".repeat(40),
            anchor_tip: None,
            commits_not_on_target_base: 1,
            pr_number: None,
            source_freshness_unavailable: None,
        };
        let body = crate::prompt_revalidation::attach_merge_request_envelope(
            "Please merge this parked delivery",
            &envelope,
        );
        let id = f.aged("worker", "supervisor", &body);

        // The supervisor's decision reopens the task for corrective work. The
        // queued merge request stays unread, but its task lifecycle proves it was
        // handled; it must no longer feed a supervisor_unread alert.
        if handled {
            task.status = TaskStatus::InProgress;
            crate::store::open_task_store_local(&f.cas_dir)
                .unwrap()
                .update(&task)
                .unwrap();
        }
        assert!(
            f.queue
                .queued_prompt(id)
                .unwrap()
                .is_some_and(|row| row.acked_at.is_none()),
            "the lifecycle action must not fake an explicit message acknowledgement"
        );
        assert_eq!(f.scan().is_empty(), handled, "only a handled merge request loses its alert");
    }
}

#[test]
fn cas_07ee_teammate_surface_confirms_supervisor_and_never_alerts() {
    let _env = env();
    let mut f = Fixture::new();
    let body = "ready: request 2574 complete";
    let id = f.aged("worker", "supervisor", body);
    assert!(f.queue.claim_recipient_transport(id, SUPERVISOR).unwrap());
    let input = cas_core::hooks::types::HookInput {
        session_id: "sup-session".into(),
        agent_role: Some("supervisor".into()),
        agent_id: Some(format!("supervisor@{SESSION}")),
        agent_type: Some("team-lead".into()),
        ..Default::default()
    };
    let prompt = format!(
        "<teammate-message teammate_id=\"worker\">\n[cas #{id} worker-authored 0s first]\n\n{body}\n</teammate-message>"
    );
    test_hooks().record_turn_prompt_envelopes(
        &f.cas_dir, &input, &prompt,
    );
    let report = f.queue.message_delivery_report(id).unwrap().unwrap();
    assert_eq!(report.stage, cas_store::DeliveryStage::Confirmed);
    assert!(f.scan().is_empty());
}

#[tokio::test]
async fn cas_07ee_explicit_reply_confirms_the_referenced_row() {
    let _env = env();
    let mut f = Fixture::new();
    let id = f.aged("supervisor", "worker", "Please perform request 2574");
    let service = test_hooks().service_for(&f.cas_dir, "worker-id".into());
    let request = serde_json::from_value(serde_json::json!({
        "action":"message", "target":"supervisor", "in_reply_to":id,
        "summary":"request complete", "message":"Your request 2574 is complete"
    }))
    .unwrap();
    service.coordination(rmcp::handler::server::wrapper::Parameters(request))
        .await
        .unwrap();
    assert!(
        f.queue
            .message_delivery_report(id)
            .unwrap()
            .unwrap()
            .confirmed_at
            .is_some()
    );
    assert!(f.scan().is_empty());
}

#[tokio::test]
async fn cas_07ee_note_reference_is_row_bound_even_after_summary_truncation() {
    let _env = env();
    for spelling in ["#", "notification_id="] {
        let mut f = Fixture::new();
        let id = f.aged(
            "supervisor",
            "worker",
            "Please implement the narrow drift rule",
        );
        crate::store::open_task_store_local(&f.cas_dir)
            .unwrap()
            .add(&Task::new("cas-other".into(), "implementation".into()))
            .unwrap();
        let core = test_hooks().core(f.cas_dir.clone());
        core.set_agent_id("worker-id".into());
        let request = serde_json::json!({
            "id":"cas-other", "note_type":"progress",
            "note":format!("{} Applied the instruction in {spelling}{id}.", "implementation detail ".repeat(8))
        });
        core.task_notes(request)
            .await
            .unwrap();
        let events = crate::store::open_event_store(&f.cas_dir)
            .unwrap()
            .list_by_type(EventType::TaskNoteAdded, 10)
            .unwrap();
        assert!(
            !events[0].summary.contains(&format!("{spelling}{id}")),
            "exercise summary truncation"
        );
        assert!(
            f.scan().is_empty(),
            "the attributed full note cites exactly this row"
        );
        assert!(
            f.queue
                .message_delivery_report(id)
                .unwrap()
                .unwrap()
                .confirmed_at
                .is_none()
        );
    }
}

#[tokio::test]
async fn gh_2568_supervisor_scope_answer_retires_unconfirmed_request_alarm() {
    let _env = env();
    for (case, kind, alarms_expected) in [
        ("legacy answer", None, false),
        ("typed answer", Some("answer"), false),
        ("supervisor alias", Some("answer"), false),
        ("status", Some("status"), true),
        ("ask", Some("ask"), true),
        ("other recipient", Some("answer"), true),
        ("forged author", Some("answer"), true),
        ("other session", Some("answer"), true),
        ("before handoff", Some("answer"), true),
    ] {
        let mut f = Fixture::new();
        let id = handed_off_row(&f, "worker", SUPERVISOR);
        let conn = rusqlite::Connection::open(f.cas_dir.join("cas.db")).unwrap();
        conn.execute(
            "UPDATE prompt_queue SET prompt=?1, target=?2 WHERE id=?3",
            rusqlite::params![
                "Grant producer scope for cas-00c6: queue_and_events.rs and prompt_queue_store.rs",
                if case == "supervisor alias" { "supervisor" } else { SUPERVISOR },
                id,
            ],
        ).unwrap();
        if case == "supervisor alias" {
            conn.execute(
                "UPDATE prompt_queue_recipient_seen SET recipient='supervisor' WHERE prompt_id=?",
                [id],
            ).unwrap();
        }
        let context = message_attention::AttentionInputs::from_daemon(&f.daemon);
        let candidates = crate::ui::factory::daemon::runtime::poison_sweep_jobs::read_bounces(
            &context,
            &HashMap::new(),
            cas_mux::SupervisorCli::Codex,
        );
        let pending = candidates.into_iter().find(|candidate| candidate.row.id == id).unwrap();
        let service = test_hooks().service_for(&f.cas_dir, format!("{SUPERVISOR}-id"));
        let request = serde_json::from_value(serde_json::json!({
            "action":"message", "target":"worker", "kind":kind,
            "summary":"Scope granted", "message":"Granted the requested producer scope."
        })).unwrap();
        service.coordination(rmcp::handler::server::wrapper::Parameters(request)).await.unwrap();
        let update = match case {
            "other recipient" => Some("target='other-worker'".to_string()),
            "forged author" => Some("origin_agent_id='worker-id'".to_string()),
            "other session" => Some("factory_session='other-session'".to_string()),
            "before handoff" => Some(format!("created_at='{}'", (chrono::Utc::now() - chrono::Duration::seconds(700)).to_rfc3339())),
            _ => None,
        };
        if let Some(update) = update {
            conn.execute(&format!("UPDATE prompt_queue SET {update} WHERE source='supervisor'"), []).unwrap();
        }
        let report = f.queue.message_delivery_report(id).unwrap().unwrap();
        assert!(report.confirmed_at.is_none());
        assert_eq!(report.confirmation_source, cas_store::ConfirmationSource::Unconfirmed);
        assert_eq!(report.recipient_receipt, Some(cas_store::SurfacingSource::TransportClaimed), "{case}");
        crate::ui::factory::daemon::runtime::poison_sweep_jobs::write_bounce(
            &context, pending, Arc::new(std::sync::atomic::AtomicBool::new(true)),
        );
        let alarms = f.scan();
        assert_eq!(alarms.iter().any(|row| row.source == "delivery-watchdog"), alarms_expected, "{case}");
        if !alarms_expected {
            assert!(f.queue.enqueue_delivery_stalled_bounce(id, SESSION, "stale snapshot", "stale alarm").unwrap().is_none());
            assert!(f.queue.message_delivery_report(id).unwrap().unwrap().confirmed_at.is_none());
            f.queue.ack(id).unwrap();
            assert!(f.queue.message_delivery_report(id).unwrap().unwrap().confirmed_at.is_some());
            assert!(f.scan().is_empty());
        }
    }
}

#[tokio::test]
async fn supervisor_answer_retires_only_the_request_it_answers() {
    let _env = env();
    let f = Fixture::new();
    let [oldest, middle, newest] = [0; 3].map(|_| handed_off_row(&f, "worker", SUPERVISOR));
    let service = test_hooks().service_for(&f.cas_dir, format!("{SUPERVISOR}-id"));
    let retired = |id| f.queue.recipient_action_satisfies_alarm(id).unwrap();
    for (step, (in_reply_to, expect_retired)) in [
        (Some(newest), [false, false]),
        (None, [false, true]),
        (None, [true, true]),
    ].into_iter().enumerate() {
        let request = serde_json::from_value(serde_json::json!({
            "action": "message", "target": "worker", "in_reply_to": in_reply_to,
            "summary": "Unrelated", "message": format!("The build number is {step}.")
        })).unwrap();
        service.coordination(rmcp::handler::server::wrapper::Parameters(request)).await.unwrap();
        assert_eq!([retired(oldest), retired(middle)], expect_retired, "step {step}");
    }
}

#[test]
fn cas_6d5c_task_lifecycle_retires_only_the_related_workers_alarms() {
    let _env = env();
    for (transition, status, case, actor) in [
        (
            LifecycleTransition::AwaitingMerge,
            TaskStatus::AwaitingMerge,
            "current",
            "worker",
        ),
        (
            LifecycleTransition::Closed,
            TaskStatus::Closed,
            "current",
            "worker",
        ),
        (
            LifecycleTransition::Closed,
            TaskStatus::Closed,
            "other actor",
            SUPERVISOR,
        ),
        (
            LifecycleTransition::Closed,
            TaskStatus::Closed,
            "before handoff",
            "worker",
        ),
        (
            LifecycleTransition::Closed,
            TaskStatus::Closed,
            "other factory",
            "worker",
        ),
    ] {
        let mut f = Fixture::new();
        let acted = handed_off_row(&f, "supervisor", "worker");
        let unrelated = handed_off_row(&f, "supervisor", "worker");
        rusqlite::Connection::open(f.cas_dir.join("cas.db"))
            .unwrap()
            .execute(
                "UPDATE prompt_queue SET prompt='Continue cas-0cdaa-other' WHERE id=?",
                [unrelated],
            )
            .unwrap();
        let tasks = crate::store::open_task_store_local(&f.cas_dir).unwrap();
        let mut task = Task::new("cas-0cdaa".into(), "Message decision work".into());
        tasks.add(&task).unwrap();
        task.status = status;
        tasks.update(&task).unwrap();
        let agents = open_agent_store(&f.cas_dir).unwrap();
        test_hooks().emit_task_lifecycle_transition(
            crate::store::open_supervisor_queue_store(&f.cas_dir)
                .unwrap()
                .as_ref(),
            Some(f.queue.as_ref()),
            agents.as_ref(),
            &task.id,
            &task.title,
            TaskStatus::Open,
            status,
            actor,
            None,
            transition,
            "lifecycle-after-handoff",
        )
        .unwrap();
        let conn = rusqlite::Connection::open(f.cas_dir.join("cas.db")).unwrap();
        if case == "before handoff" {
            conn.execute(
                "UPDATE supervisor_queue SET created_at=? WHERE event_type='task_lifecycle'",
                [(chrono::Utc::now() - chrono::Duration::seconds(700)).to_rfc3339()],
            )
            .unwrap();
        } else if case == "other factory" {
            conn.execute(
                "UPDATE supervisor_queue SET payload=json_set(payload, '$.factory_session', 'other-factory') WHERE event_type='task_lifecycle'",
                [],
            ).unwrap();
        }
        let retires = case == "current";
        let context = message_attention::AttentionInputs::from_daemon(&f.daemon);
        let bounces = crate::ui::factory::daemon::runtime::poison_sweep_jobs::read_bounces(
            &context,
            &HashMap::new(),
            cas_mux::SupervisorCli::Codex,
        );
        assert_eq!(
            !bounces.iter().any(|row| row.row.id == acted),
            retires,
            "{transition:?}/{case}: only related recipient lifecycle retires the alarm"
        );
        assert!(
            bounces.iter().any(|row| row.row.id == unrelated),
            "unrelated work, including a task-id prefix, must still alert"
        );
        let idle = crate::ui::factory::daemon::runtime::delivery_probe_jobs::read_idle_unread(&context, SUPERVISOR);
        assert_eq!(
            !idle.iter().any(|row| row.row.id == acted),
            retires,
            "{case}"
        );
        assert!(idle.iter().any(|row| row.row.id == unrelated));
        assert_eq!(
            f.queue
                .enqueue_delivery_stalled_bounce(acted, SESSION, "stale scan", "stale alarm",)
                .unwrap()
                .is_none(),
            retires,
            "atomic bounce write must recheck the lifecycle: {case}"
        );
        assert!(
            !f.scan().is_empty(),
            "genuinely unread unrelated task still alerts"
        );
        assert!(
            f.queue
                .message_delivery_report(acted)
                .unwrap()
                .unwrap()
                .confirmed_at
                .is_none(),
            "alarm suppression must not manufacture a message read receipt"
        );
    }
}
