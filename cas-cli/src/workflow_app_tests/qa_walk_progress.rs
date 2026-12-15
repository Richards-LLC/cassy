//! `qa_walk_progress` through the `cas` application: worker liveness and
//! factory session metadata come from the application.

use crate::mcp::tools::service::worker_liveness;
use crate::qa_walk_progress::*;
use crate::ui::factory;
use cas_types::{TaskStatus, TaskType};
use chrono::{DateTime, Utc};
use std::path::Path;

/// A native transcript's liveness summary while its tool is still executing.
fn busy_summary(transcript: &Path, now: DateTime<Utc>) -> String {
    worker_liveness::observe(
        cas_mux::SupervisorCli::Codex,
        Some(transcript),
        worker_liveness::ProcessEvidence {
            alive: Some(true),
            cpu_busy: Some(true),
            detail: "native tool execution".into(),
        },
        now,
        300,
    )
    .summary("walk")
}

/// Writes the session's focus and held workers to its factory metadata.
fn session_writer(session: &str, workers: &[String]) -> impl FnMut(Option<String>, Vec<String>) {
    let mut metadata = factory::create_metadata(session, 1, "supervisor", workers, None, None, None);
    let path = factory::metadata_path(session);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    move |focus, held| {
        metadata.pinned_epic_id = focus;
        metadata.held_workers = held;
        std::fs::write(&path, serde_json::to_vec(&metadata).unwrap()).unwrap();
    }
}

#[test]
fn qa_output_flat_while_native_execution_continues_then_record_clears_it() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = tmp.path().join("LEDGER.md");
    let now: DateTime<Utc> = "2026-11-06T12:08:00Z".parse().unwrap();
    std::fs::write(
        &ledger,
        "progress_at: 2026-11-06T12:00:00.000Z\ncells=1; PASS=0; FAIL=1\n",
    )
    .unwrap();
    let transcript = tmp.path().join("busy.jsonl");
    std::fs::write(
        &transcript,
        serde_json::json!({"timestamp": now, "type": "event_msg",
        "payload": {"type": "turn_started"}})
        .to_string(),
    )
    .unwrap();
    let busy = busy_summary(&transcript, now);
    assert_eq!(progress(&ledger, now).unwrap().1, 480);
    // Reformatting/replacing the file (fresh mtime) is not a result.
    std::fs::write(
        &ledger,
        "# reformatted\nprogress_at: 2026-11-06T12:00:00.000Z\ncells=1; PASS=0; FAIL=1\n",
    )
    .unwrap();
    assert_eq!(progress(&ledger, now).unwrap().1, 480);
    std::fs::write(
        &ledger,
        "progress_at: 2026-11-06T12:08:00.000Z\ncells=1; PASS=0; FAIL=1\n",
    )
    .unwrap();
    assert_eq!(progress(&ledger, now).unwrap().1, 0);
    assert!(busy.contains("liveness: executing"));
    for invalid in [
        "cells=1",
        "progress_at: unknown",
        "progress_at: 2026-11-06T12:09:00Z",
    ] {
        std::fs::write(&ledger, invalid).unwrap();
        assert!(progress(&ledger, now).is_none());
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(tmp.path(), tmp.path().join("escape")).unwrap();
        assert_eq!(
            ledgers(&tmp.path().canonicalize().unwrap()),
            vec![ledger.canonicalize().unwrap()]
        );
    }
}

#[test]
fn qa_critical_path_requires_one_remaining_scoped_lane_and_eligible_idle_worker() {
    use cas_store::TaskStore;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = tempfile::tempdir().unwrap();
    let cas_dir = crate::store::init_cas_dir(project.path()).unwrap();
    crate::config::Config::default().save(&cas_dir).unwrap();
    let session = "qa-progress-fixture";
    env.set("CAS_FACTORY_SESSION", session);
    let now: DateTime<Utc> = "2026-11-06T12:08:00Z".parse().unwrap();
    let tasks = cas_store::SqliteTaskStore::open(&cas_dir).unwrap();
    let agents = crate::store::open_agent_store(&cas_dir).unwrap();
    let mut epic = cas_types::Task::new("cas-epic".into(), "QA epic".into());
    epic.task_type = TaskType::Epic;
    tasks.add(&epic).unwrap();
    let mut lane = cas_types::Task::new("cas-walk".into(), "edit lane".into());
    lane.assignee = Some("walker".into());
    lane.labels.push("qa".into());
    let mut second = cas_types::Task::new("cas-second".into(), "second QA lane".into());
    second.labels.push("qa".into());
    let mut reserved =
        cas_types::Task::new("cas-reserved".into(), "assigned non-QA work".into());
    reserved.assignee = Some("helper".into());
    for task in [&lane, &second, &reserved] {
        tasks.add(task).unwrap();
        tasks
            .add_dependency(&cas_types::Dependency::new(
                task.id.clone(),
                epic.id.clone(),
                cas_types::DependencyType::ParentChild,
            ))
            .unwrap();
    }
    for name in ["walker", "helper"] {
        let mut agent = cas_types::Agent::new(name.into(), name.into());
        agent.role = cas_types::AgentRole::Worker;
        agent.factory_session = Some(session.into());
        agents.register(&agent).unwrap();
    }
    let account = cas_dir.join("account");
    let sessions = account.join("sessions/2026/11/06");
    std::fs::create_dir_all(&sessions).unwrap();
    let id = "019f84af-3121-7950-ba14-b01db2dad6c7";
    let clone = project.path().canonicalize().unwrap();
    let meta = serde_json::json!({"timestamp": now, "type": "session_meta", "payload": {"session_id":id, "cwd":clone, "originator":"codex-tui", "source":"cli"}});
    let done = serde_json::json!({"timestamp": now, "type":"event_msg", "payload":{"type":"task_complete"}});
    std::fs::write(
        sessions.join(format!("rollout-2026-11-06T12-08-00-{id}.jsonl")),
        format!("{meta}\n{done}\n"),
    )
    .unwrap();
    let mut helper = agents.get("helper").unwrap();
    helper.cc_session_id = Some(id.into());
    helper.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
    helper.metadata.insert("worker_cli".into(), "codex".into());
    helper
        .metadata
        .insert("clone_path".into(), clone.to_str().unwrap().into());
    helper.metadata.insert(
        "worker_account_dir".into(),
        account.to_str().unwrap().into(),
    );
    let workers = ["walker".into(), "helper".into()];
    let mut write_session = session_writer(session, &workers);
    let artifact_dir = crate::config::project_factory_artifacts_root(&cas_dir,
        &crate::config::resolved_factory_artifacts_root(None)).join(&lane.id);
    std::fs::create_dir_all(&artifact_dir).unwrap();
    for (case, status, expected) in [
        ("one", TaskStatus::InProgress, true),
        ("flat", TaskStatus::InProgress, true),
        ("resumed", TaskStatus::InProgress, true),
        ("legacy", TaskStatus::InProgress, true),
        ("multiple", TaskStatus::InProgress, false),
        ("pending", TaskStatus::Open, false),
        ("blocked", TaskStatus::Blocked, false),
        ("foreign epic", TaskStatus::InProgress, false),
        ("unfocused", TaskStatus::InProgress, false),
        ("held helper", TaskStatus::InProgress, false),
        ("held lane", TaskStatus::InProgress, false),
        ("assigned helper", TaskStatus::InProgress, false),
        ("foreign helper", TaskStatus::InProgress, false),
        ("pending message", TaskStatus::InProgress, false),
    ] {
        let ledger = match case {
            "flat" | "held lane" => "progress_at: 2026-11-06T12:00:00Z\ncells=1; PASS=0; FAIL=1\n",
            "legacy" => "cells=1; PASS=0; FAIL=1\n",
            _ => "progress_at: 2026-11-06T12:08:00Z\ncells=1; PASS=0; FAIL=1\n",
        };
        std::fs::write(artifact_dir.join("LEDGER.md"), ledger).unwrap();
        lane.status = status;
        second.status = if case == "multiple" {
            TaskStatus::Open
        } else {
            TaskStatus::Closed
        };
        reserved.status = if case == "assigned helper" {
            TaskStatus::Open
        } else {
            TaskStatus::Closed
        };
        for task in [&lane, &second, &reserved] {
            tasks.update(task).unwrap();
        }
        let focus = match case {
            "unfocused" => None,
            "foreign epic" => Some("cas-other".into()),
            _ => Some(epic.id.clone()),
        };
        let held = match case {
            "held helper" => vec!["helper".into()],
            "held lane" => vec!["walker".into()],
            _ => vec![],
        };
        write_session(focus, held);
        helper.factory_session = Some(
            if case == "foreign helper" {
                "other-session"
            } else {
                session
            }
            .into(),
        );
        agents.update(&helper).unwrap();
        if case == "pending message" {
            crate::store::open_prompt_queue_store(&cas_dir)
                .unwrap()
                .enqueue_with_session("supervisor", "helper", "reserved work", session)
                .unwrap();
        }
        let report = read(&cas_dir, Some(session), now).unwrap();
        assert_eq!(
            report.advisories.len(),
            if case == "flat" { 2 } else { usize::from(expected) },
            "{case}: {report:?}"
        );
        if expected {
            assert!(report.render().contains(&helper.name));
        }
    }
}
