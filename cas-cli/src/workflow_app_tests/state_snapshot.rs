//! `state_snapshot` through the `cas` application: hooks, MCP and the factory queue.

use crate::state_snapshot::*;
use crate::types::{AgentRole, AgentStatus, TaskStatus};
use crate::{harness_policy, store};
use anyhow::Context;
use fs2::FileExt;
use rusqlite::{Connection, OptionalExtension, params};
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use crate::hooks::handlers::handlers_middle::factory_inbox::surface_factory_inbox;
use cas_core::hooks::HookInput;
use cas_store::QueueOrigin;

fn input(event: &str) -> HookInput {
    serde_json::from_value(serde_json::json!({
        "session_id": "snapshot-session", "hook_event_name": event,
        "agent_role": "supervisor", "agent_id": "supervisor@snapshot-factory",
        "prompt": "continue", "cwd": "/tmp", "tool_name": "Bash"
    }))
    .unwrap()
}

fn env(root: &Path) -> crate::test_env_guard::TestEnvGuard {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_ROOT", root);
    env.set("CAS_AGENT_NAME", "snapshot-supervisor");
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_SESSION", "snapshot-factory");
    env.set("CAS_FACTORY_SUPERVISOR_CLI", "claude");
    env.remove(crate::internal_llm::INTERNAL_LLM_ENV);
    env
}

fn snapshot_part(text: &str) -> &str {
    let start = text.find("<cas-state>").expect("state block");
    &text[start..text[start..].find("</cas-state>").unwrap() + start + "</cas-state>".len()]
}

fn snapshot_fields(text: &str) -> &str {
    let mut lines = snapshot_part(text).splitn(3, '\n');
    let _ = lines.next();
    let stamp = lines.next().unwrap().trim_matches(['[', ']']);
    let (time, _) = stamp.rsplit_once(' ').unwrap();
    assert!(chrono::NaiveTime::parse_from_str(time, "%I:%M %p").is_ok());
    lines.next().unwrap()
}

#[test]
fn claude_snapshot_is_bounded_shared_and_reset_after_start_compaction_clear() {
    let temp = tempfile::tempdir().unwrap();
    let mut env = env(temp.path());
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    for n in 0..40 {
        queue
            .enqueue_with_session(
                "worker",
                "supervisor",
                &crate::supervisor_message_wakes::attach_waking_kind(
                    &format!("{n} {}", "界".repeat(500)),
                    "ask",
                ),
                "snapshot-factory",
            )
            .unwrap();
    }
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    let mut held =
        crate::types::Task::new("cas-snapshot-merge".into(), "conflict fixture".into());
    held.status = TaskStatus::AwaitingMerge;
    held.deliverables.merge_conflicted = true;
    tasks.add(&held).unwrap();
    let mut train =
        crate::types::Task::new("cas-snapshot-train".into(), "train fixture".into());
    train.task_type = crate::types::TaskType::Epic;
    train.labels.push("release-train".into());
    tasks.add(&train).unwrap();
    let mut worker = crate::types::Agent::new_with_role(
        "snapshot-worker-id".into(),
        "snapshot-worker".into(),
        AgentRole::Worker,
    );
    worker.factory_session = Some("snapshot-factory".into());
    worker.active_tasks = 1;
    crate::store::open_agent_store(&root)
        .unwrap()
        .register(&worker)
        .unwrap();
    let red = queue.enqueue_with_session("lifecycle-wake:ci-red-run:factory/snapshot:head", "supervisor",
        "<ci-red-run branch=\"factory/snapshot\" head_sha=\"abc\" run_id=\"42\">fixture</ci-red-run>", "snapshot-factory").unwrap();
    Connection::open(root.join("cas.db"))
        .unwrap()
        .execute(
            "UPDATE prompt_queue SET created_at=?1 WHERE id=?2",
            params![
                (chrono::Utc::now() - chrono::Duration::hours(2)).to_rfc3339(),
                red
            ],
        )
        .unwrap();
    let reminder = crate::store::open_reminder_store(&root)
        .unwrap()
        .create_with_scope(
            "snapshot-supervisor",
            None,
            "watch merge",
            cas_store::ReminderTriggerType::Event,
            None,
            Some("task_completed"),
            Some(&serde_json::json!({"task_id":held.id})),
            0,
            Some("snapshot-factory"),
            None,
            false,
            None,
        )
        .unwrap();
    let transcript = temp.path().join("snapshot.jsonl");
    fs::write(&transcript, "{\"type\":\"assistant\",\"message\":{\"usage\":{\"input_tokens\":100000,\"cache_read_input_tokens\":125000}}}\n").unwrap();
    let mut prompt = input("UserPromptSubmit");
    prompt.transcript_path = Some(transcript.display().to_string());
    let first = surface_factory_inbox(Some(&root), &prompt).unwrap();
    let snapshot = snapshot_part(&first);
    assert!(snapshot.chars().count() <= 1000);
    assert!(snapshot.contains(&held.id));
    assert!(!snapshot.contains(&train.id));
    assert!(
        snapshot
            .lines()
            .find(|line| line.starts_with("ci:"))
            .unwrap()
            .contains(&format!("msg {red}"))
    );
    assert_eq!(
        snapshot
            .lines()
            .find(|line| line.starts_with("workers:"))
            .unwrap()
            .split(|c: char| !c.is_ascii_digit())
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>(),
        ["1", "0", "0", "0"]
    );
    assert_eq!(
        snapshot_fields(snapshot).lines().filter(|line| line.contains(':')).count(),
        6
    );
    let again = surface_factory_inbox(Some(&root), &prompt);
    assert!(!again.as_deref().unwrap_or("").contains("<cas-state>"));
    assert!(
        snapshot
            .lines()
            .find(|line| line.starts_with("next:"))
            .unwrap()
            .contains(&format!("reminder {reminder}"))
    );
    // The transcript above carries 225K of input, which the snapshot must not echo.
    assert!(!snapshot.lines().any(|line| line.starts_with("context:")));
    let mut tool = input("PostToolUse");
    tool.transcript_path = Some(transcript.display().to_string());
    assert!(
        !crate::hooks::turn_context::fallback_context(&root, &tool)
            .as_deref()
            .unwrap_or("")
            .contains("<cas-state>")
    );
    for source in ["startup", "compact", "clear"] {
        let start: HookInput = serde_json::from_value(serde_json::json!({
            "session_id": "snapshot-session", "hook_event_name": "SessionStart",
            "agent_role": "supervisor", "source": source
        }))
        .unwrap();
        crate::hooks::handle_session_start(&start, Some(&root)).unwrap();
        let fallback = crate::hooks::turn_context::fallback_context(&root, &tool).unwrap();
        assert_eq!(snapshot_fields(&fallback), snapshot_fields(snapshot));
        assert!(surface(&root, &tool).is_none());
    }
    let compact = input("PreCompact");
    crate::hooks::handle_pre_compact(&compact, Some(&root)).unwrap();
    assert_eq!(snapshot_fields(&surface(&root, &tool).unwrap()), snapshot_fields(snapshot));
    let child: HookInput = serde_json::from_value(serde_json::json!({
        "session_id":"snapshot-session", "agent_role":"supervisor", "agent_id":"child-hex"
    }))
    .unwrap();
    let old = OpenOptions::new()
        .write(true)
        .open(receipt_path(&root, &tool.session_id, "snapshot-supervisor"))
        .unwrap();
    old.try_lock_exclusive().unwrap();
    assert!(reset(&root, &tool).is_none());
    assert!(surface(&root, &child).is_none());
    assert!(surface(&root, &tool).is_some());
    let mut delivered =
        crate::types::Task::new("cas-snapshot-delivered".into(), "delivered fixture".into());
    delivered.branch = Some("factory/snapshot".into());
    delivered.deliverables.factory_branch_anchor = Some("abc".into());
    delivered.status = TaskStatus::Closed;
    delivered.closed_at = Some(chrono::Utc::now());
    tasks.add(&delivered).unwrap();
    let resolved = surface(&root, &tool).unwrap();
    assert!(
        !resolved
            .lines()
            .find(|line| line.starts_with("ci:"))
            .unwrap()
            .contains(&format!("msg {red}"))
    );
    assert!(!resolved.contains("can start now"));
    for n in 0..4 {
        tasks
            .add(&crate::types::Task::new(format!("cas-snapshot-open-{n}"), "open fixture".into()))
            .unwrap();
    }
    let offered = surface(&root, &tool).unwrap();
    assert_eq!(
        offered.lines().filter(|line| line.starts_with("can start now")).collect::<Vec<_>>(),
        ["can start now: cas-snapshot-open-0 (files unknown), cas-snapshot-open-1 (files unknown), \
          cas-snapshot-open-2 (files unknown) (+1 more)"]
    );
    let line = || {
        let state = cas_workflow::state_snapshot::render(&root, "snapshot-factory", "snapshot-supervisor").unwrap();
        state.text.lines().filter(|line| line.starts_with("can start now")).map(str::to_owned).collect::<Vec<_>>()
    };
    let change = |id: &str, edit: &dyn Fn(&mut crate::types::Task)| {
        let mut task = tasks.get(id).unwrap();
        edit(&mut task);
        tasks.update(&task).unwrap();
    };
    // The answer is reused for a minute while no task starts or ends, so a
    // new priority waits for the next read.
    change("cas-snapshot-open-3", &|task| task.priority = crate::types::Priority(0));
    assert_eq!(line(), offered.lines().filter(|line| line.starts_with("can start now")).collect::<Vec<_>>());
    // A start is a new read: the started task leaves the line.
    let start = |id: &str, worker: &'static str| {
        change(id, &|task| {
            task.status = TaskStatus::InProgress;
            task.assignee = Some(worker.into());
        });
    };
    start("cas-snapshot-open-0", "snapshot-worker");
    assert_eq!(
        line(),
        ["can start now: cas-snapshot-open-3 (files unknown), cas-snapshot-open-1 (files unknown), \
          cas-snapshot-open-2 (files unknown)"]
    );
    // No free worker slot at the next start: the line is gone.
    let mut busy = crate::types::Agent::new_with_role("busy-id".into(), "busy-worker".into(), AgentRole::Worker);
    busy.pid = Some(std::process::id());
    crate::store::open_agent_store(&root).unwrap().register(&busy).unwrap();
    let capacity = |limit| {
        let mut config = crate::config::Config::load(&root).unwrap();
        config.factory.get_or_insert_with(Default::default).max_workers = Some(limit);
        config.save(&root).unwrap();
    };
    capacity(1);
    start("cas-snapshot-open-1", "busy-worker");
    assert!(line().is_empty(), "{:?}", line());

    let session = "snapshot-factory";
    let supervisor = "snapshot-supervisor";
    let mut metadata = crate::ui::factory::session::create_metadata(
        session, std::process::id(), supervisor, &[], None, None, None,
    );
    let manager = crate::ui::factory::SessionManager::new();
    manager.save_metadata(&metadata).unwrap();
    let observed = chrono::Utc::now();
    let wait = |minute| {
        let now = observed + chrono::Duration::minutes(minute);
        let state = host::render_at(&root, session, supervisor, now).unwrap();
        state.text.lines().find(|line| line.contains("staff_ready")).map(str::to_owned)
    };
    let first = "cas-snapshot-open-2";
    let second = "cas-snapshot-open-3";
    record_approved(&root, session, &[first.into()]).unwrap();
    assert_eq!(wait(0), None);
    capacity(4);
    // The higher-priority backlog task is outside the first approval.
    assert_eq!(wait(10).unwrap(), "1 approved ready with capacity · oldest cas-snapshot-open-2 0m · run staff_ready");
    record_approved(&root, session, &[second.into()]).unwrap();
    assert_eq!(wait(14).unwrap(), "2 approved ready with capacity · oldest cas-snapshot-open-2 4m · run staff_ready");
    change(first, &|task| task.status = TaskStatus::Blocked);
    assert!(wait(16).unwrap().contains("oldest cas-snapshot-open-3 2m"));
    change(second, &|task| task.assignee = Some("pending-worker".into()));
    assert_eq!(wait(20), None);
    change(second, &|task| task.assignee = None);
    assert!(wait(24).unwrap().contains("oldest cas-snapshot-open-3 0m"));
    start(second, "pending-worker");
    change(first, &|task| task.status = TaskStatus::Open);
    assert!(wait(30).unwrap().contains("oldest cas-snapshot-open-2 0m"));
    capacity(1);
    assert_eq!(wait(33), None);
    capacity(4);
    assert!(wait(34).unwrap().contains("oldest cas-snapshot-open-2 0m"));
    // Only the other batch observes this loss of capacity between snapshots.
    capacity(1);
    record_approved(&root, session, &[second.into()]).unwrap();
    capacity(4);
    assert!(wait(40).unwrap().contains("oldest cas-snapshot-open-2 0m"));
    change(first, &|task| task.labels.push(cas_store::FIXY_DRAFT_HOLD.into()));
    assert_eq!(wait(44), None);
    change(first, &|task| task.labels.clear());
    assert!(wait(45).unwrap().contains("oldest cas-snapshot-open-2 0m"));
    change(first, &|task| task.labels.push(cas_store::FIXY_DRAFT_HOLD.into()));
    record_approved(&root, session, &[first.into()]).unwrap();
    change(first, &|task| task.labels.clear());
    assert!(wait(50).unwrap().contains("oldest cas-snapshot-open-2 0m"));
    change(first, &|task| task.title = if cfg!(target_os = "macos") { "Linux: only" } else { "macOS: only" }.into());
    assert_eq!(wait(51), None);
    change(first, &|task| task.title = "Local".into());
    assert!(wait(52).unwrap().contains("oldest cas-snapshot-open-2 0m"));
    let proc = temp.path().join("proc");
    fs::create_dir_all(proc.join("pressure")).unwrap();
    fs::write(proc.join("pressure/cpu"), "some avg10=99.99").unwrap();
    let _pressure = crate::factory_build_guard::host_fixture::HostFixture::new(&root, &proc);
    env.remove("CAS_FACTORY_BUILD_GUARD");
    assert_eq!(wait(53), None);
    env.set("CAS_FACTORY_BUILD_GUARD", "off");
    assert!(wait(55).unwrap().contains("oldest cas-snapshot-open-2 0m"));
    // A fresh launch with the same name inherits neither approvals nor age.
    metadata.created_at = chrono::DateTime::UNIX_EPOCH.to_rfc3339();
    manager.save_metadata(&metadata).unwrap();
    assert_eq!(wait(60), None);
    record_approved(&root, session, &[first.into()]).unwrap();
    assert!(wait(61).unwrap().contains("oldest cas-snapshot-open-2 0m"));
}

#[test]
fn state_snapshot_errors_are_visible_and_failed_unlink_still_resets() {
    let temp = tempfile::tempdir().unwrap();
    let _env = env(temp.path());
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let hook = input("PostToolUse");
    assert!(surface(&root, &hook).unwrap().starts_with("<cas-state>"));
    assert!(surface(&root, &hook).is_none());
    let path = receipt_path(&root, &hook.session_id, "snapshot-supervisor");
    let previous = fs::read_to_string(&path).unwrap();
    let lock = OpenOptions::new().write(true).open(&path).unwrap();
    lock.try_lock_exclusive().unwrap();
    let error = crate::hooks::turn_context::fallback_context(&root, &hook).unwrap();
    assert!(error.contains("receipt_lock"));
    drop(lock);
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(reset(&root, &hook).is_none());
    assert!(surface(&root, &hook).unwrap().contains("receipt_open"));
    fs::remove_dir(&path).unwrap();
    fs::write(&path, &previous).unwrap();
    assert!(surface(&root, &hook).unwrap().starts_with("<cas-state>"));
    assert!(surface(&root, &hook).is_none());
    let current = fs::read_to_string(&path).unwrap();
    fs::write(&path, [0xff]).unwrap();
    assert!(surface(&root, &hook).unwrap().contains("receipt_read"));
    fs::write(&path, &current).unwrap();
    let marker = reset_path(&root, &path);
    fs::remove_file(&marker).unwrap();
    fs::create_dir(&marker).unwrap();
    let compact = input("PreCompact");
    let output =
        serde_json::to_value(crate::hooks::handle_pre_compact(&compact, Some(&root)).unwrap())
            .unwrap();
    assert!(output.to_string().contains("reset_write"));
    assert!(surface(&root, &hook).unwrap().contains("reset_read"));
    fs::remove_dir(&marker).unwrap();
    assert!(surface(&root, &hook).unwrap().starts_with("<cas-state>"));
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    let mut held =
        crate::types::Task::new("cas-invalid-merge-state".into(), "held merge".into());
    held.status = TaskStatus::AwaitingMerge;
    tasks.add(&held).unwrap();
    Connection::open(root.join("cas.db")).unwrap().execute("INSERT INTO task_execution_states(task_id,state,updated_at) VALUES (?1,'invalid-json',CURRENT_TIMESTAMP)", [&held.id]).unwrap();
    let snapshot = surface(&root, &hook).unwrap();
    let merge = snapshot
        .lines()
        .find(|line| line.starts_with("merge:"))
        .unwrap();
    assert!(merge.contains("merge_state_read"));
    assert!(merge.len() > "merge:".len());
    assert!(surface(&root, &hook).is_none());
    let db = root.join("cas.db");
    fs::rename(&db, root.join("cas.db.saved")).unwrap();
    assert!(surface(&root, &hook).unwrap().contains("snapshot_render"));
}

#[test]
fn asks_survive_surfacing_until_reply_or_task_action_and_operator_blockers_stay_whole() {
    let temp = tempfile::tempdir().unwrap();
    let _env = env(temp.path());
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let ask = queue
        .enqueue_with_session(
            "worker",
            "supervisor",
            &crate::supervisor_message_wakes::attach_waking_kind("choose retry", "ask"),
            "snapshot-factory",
        )
        .unwrap();
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    let mut task =
        crate::types::Task::new("cas-snapshot-blocked".into(), "blocked fixture".into());
    task.status = TaskStatus::InProgress;
    tasks.add(&task).unwrap();
    let blocker_body = "BLOCKER PAYLOAD: retain every byte";
    let blocker = crate::prompt_revalidation::attach_blocker_envelope(
        blocker_body,
        "worker",
        Some(&task.id),
    );
    let blocker_id = queue
        .enqueue_with_session("worker", "supervisor", &blocker, "snapshot-factory")
        .unwrap();
    let operator_body = "OPERATOR PAYLOAD: retain every byte";
    queue
        .enqueue_urgent_with_outcome(
            "phone",
            "supervisor",
            operator_body,
            Some("snapshot-factory"),
            None,
            None,
            false,
            Some(&QueueOrigin::PairedDevice {
                device_id: "phone".into(),
            }),
        )
        .unwrap();
    let prompt = input("UserPromptSubmit");
    let before =
        render(&root, "snapshot-factory", "snapshot-supervisor").unwrap();
    assert!(
        before.text.contains(&format!("msg {ask},")),
        "{}",
        before.text
    );
    assert!(
        before.text.contains(&format!("msg {blocker_id},")),
        "{}",
        before.text
    );
    let surfaced = surface_factory_inbox(Some(&root), &prompt).unwrap();
    assert!(surfaced.contains(operator_body));
    assert!(surfaced.contains(&blocker));
    assert!(surfaced.contains(&format!("(msg {ask})")));
    assert!(!surfaced.contains("choose retry"));
    let after =
        render(&root, "snapshot-factory", "snapshot-supervisor").unwrap();
    assert_eq!(
        before.hash, after.hash,
        "a display receipt cannot answer an ask"
    );
    let reply = queue
        .enqueue_with_session("supervisor", "worker", "use retry=3", "snapshot-factory")
        .unwrap();
    queue
        .acknowledge_for_recipients(ask, &["supervisor".into()], Some(reply))
        .unwrap();
    let answered =
        render(&root, "snapshot-factory", "snapshot-supervisor").unwrap();
    assert_ne!(answered.hash, before.hash);
    assert!(!answered.text.contains(&format!("msg {ask},")));
    task.status = TaskStatus::Blocked;
    tasks.update(&task).unwrap();
    task.status = TaskStatus::InProgress;
    tasks.update(&task).unwrap();
    let resumed =
        render(&root, "snapshot-factory", "snapshot-supervisor").unwrap();
    assert_ne!(resumed.hash, answered.hash);
    assert!(resumed.text.lines().any(|line| line == "asks: none"));
    let stop: HookInput = serde_json::from_value(serde_json::json!({
        "session_id":"snapshot-session", "hook_event_name":"Stop", "agent_role":"supervisor", "stop_hook_active":true
    })).unwrap();
    let output = crate::hooks::handle_stop(&stop, Some(&root)).unwrap();
    assert!(output.system_message.is_none());
    assert!(resumed.text.lines().any(|line| line == "next: none"));
    let db = Connection::open(root.join("cas.db")).unwrap();
    let stalls = [6 * 60, 1].map(|minutes: i64| {
        let stall = crate::prompt_revalidation::attach_blocker_envelope(
            &format!("<worker-attention kind=\"supervisor_stalled\" worker=\"supervisor\" notification_id=\"{minutes}\">\nSupervisor actionable-idle for 10m.\n</worker-attention>"),
            "ready work", None,
        );
        let id = queue.enqueue_with_session("lifecycle-wake:worker-attention", "supervisor", &stall, "snapshot-factory").unwrap();
        db.execute("UPDATE prompt_queue SET created_at=?1 WHERE id=?2",
            params![(chrono::Utc::now() - chrono::Duration::minutes(minutes)).to_rfc3339(), id]).unwrap();
        id
    });
    let stalled = render(&root, "snapshot-factory", "snapshot-supervisor").unwrap();
    assert!(!stalled.text.contains(&format!("msg {},", stalls[0])), "{}", stalled.text);
    assert!(stalled.text.contains(&format!("msg {},", stalls[1])), "{}", stalled.text);
    crate::supervisor_notices::enqueue(
        &root,
        &crate::supervisor_notices::Recipient {
            id: "snapshot-supervisor-id".into(),
            name: "snapshot-supervisor".into(),
            session: Some("snapshot-factory".into()),
        },
        "blocker",
        "producer blocker notice",
        "snapshot-notice-blocker",
    )
    .unwrap();
    let notice: i64 = db.query_row("SELECT id FROM prompt_queue WHERE source LIKE 'supervisor-notice:%' ORDER BY id DESC LIMIT 1", [], |row| row.get(0)).unwrap();
    let outstanding =
        render(&root, "snapshot-factory", "snapshot-supervisor").unwrap();
    assert!(
        outstanding.text.contains(&format!("msg {notice},")),
        "{}",
        outstanding.text
    );
    let notice_body = queue.queued_prompt(notice).unwrap().unwrap().prompt;
    assert!(
        surface_factory_inbox(Some(&root), &prompt)
            .unwrap()
            .contains(&notice_body)
    );
    let notice_reply = queue
        .enqueue_with_session(
            "snapshot-supervisor",
            "worker",
            "resolved",
            "snapshot-factory",
        )
        .unwrap();
    queue
        .acknowledge_for_recipients(notice, &["snapshot-supervisor".into()], Some(notice_reply))
        .unwrap();
    let mut sender = crate::types::Agent::new_with_role(
        "snapshot-supervisor-id".into(),
        "snapshot-supervisor".into(),
        AgentRole::Supervisor,
    );
    sender.factory_session = Some("snapshot-factory".into());
    crate::store::open_agent_store(&root)
        .unwrap()
        .register(&sender)
        .unwrap();
    let mut worker = crate::types::Agent::new_with_role(
        "snapshot-worker-id".into(),
        "snapshot-worker".into(),
        AgentRole::Worker,
    );
    worker.factory_session = Some("snapshot-factory".into());
    let agents = crate::store::open_agent_store(&root).unwrap();
    agents.register(&worker).unwrap();
    task.status = TaskStatus::Blocked;
    tasks.update(&task).unwrap();
    let supervisor_queue = crate::store::open_supervisor_queue_store(&root).unwrap();
    use crate::mcp::tools::core::task::lifecycle::supervisor_push::{
        LifecycleTransition, emit_task_lifecycle_transition,
    };
    emit_task_lifecycle_transition(
        supervisor_queue.as_ref(),
        Some(queue.as_ref()),
        agents.as_ref(),
        &task.id,
        &task.title,
        TaskStatus::InProgress,
        TaskStatus::Blocked,
        &worker.name,
        Some("fixture blocker"),
        LifecycleTransition::Blocked,
        &task.updated_at.to_rfc3339(),
    )
    .unwrap();
    let relay = queue
        .peek_all(30)
        .unwrap()
        .into_iter()
        .find(|row| cas_types::parse_lifecycle_envelope(&row.prompt).is_some())
        .unwrap();
    assert_eq!(relay.origin, Some(QueueOrigin::Daemon));
    let shown = surface_factory_inbox(Some(&root), &prompt).unwrap();
    assert!(shown.contains(&relay.prompt));
    assert!(
        render(&root, "snapshot-factory", "snapshot-supervisor")
            .unwrap()
            .text
            .contains(&format!("msg {},", relay.id))
    );
    queue
        .acknowledge_for_recipients(
            relay.id,
            &["snapshot-supervisor".into()],
            Some(notice_reply),
        )
        .unwrap();
    task.status = TaskStatus::InProgress;
    tasks.update(&task).unwrap();
    let peer = crate::cloud::peer_mailbox::PeerEnvelope {
        id: "cloud-ask-snapshot".into(),
        sender_name: "remote-peer".into(),
        sender_agent_id: "remote-peer-id".into(),
        machine: "other-machine".into(),
        session: Some("remote-session".into()),
        repo: "fixture-repo".into(), project_name: None,
        in_reply_to: None,
        kind: Some(crate::cloud::peer_mailbox::PeerMessageKind::Ask),
        scope: crate::cloud::peer_mailbox::PeerScope::Project,
        user: None,
    };
    let id = queue
        .enqueue_with_session(
            "peer:remote-peer@other-machine",
            "snapshot-supervisor",
            &crate::cloud::peer_mailbox::render_envelope(&peer),
            "snapshot-factory",
        )
        .unwrap();
    queue.ack(id).unwrap();
    assert!(
        render(&root, "snapshot-factory", "snapshot-supervisor")
            .unwrap()
            .text
            .contains(&format!("msg {id},"))
    );
    let message = crate::cloud::peer_mailbox::PeerSend {
        project_id: "fixture-project-id".into(),
        sender_agent_id: sender.id.clone(),
        recipient_agent_id: peer.sender_agent_id.clone(),
        body: "use retry=3".into(),
        summary: Some("retry answer".into()),
        in_reply_to: Some(peer.id.clone()),
        dedupe_key: "snapshot-peer-answer".into(),
        scope: crate::cloud::peer_mailbox::PeerScope::Project,
        recipient_project_id: None,
    };
    let outbox =
        crate::cloud::peer_mailbox::enqueue_notice(&root, message.clone(), &peer.sender_name)
            .unwrap();
    let payload: String = db
        .query_row(
            "SELECT payload FROM peer_message_outbox WHERE id=?1",
            [outbox],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<crate::cloud::peer_mailbox::PeerSend>(&payload).unwrap(),
        message
    );
    assert!(
        render(&root, "snapshot-factory", "snapshot-supervisor")
            .unwrap()
            .text
            .contains(&format!("msg {id},"))
    );
    let receipt = crate::cloud::peer_mailbox::SendReceipt {
        id: "cloud-answer-snapshot".into(),
        status: "queued".into(),
    };
    db.execute(
        "UPDATE peer_message_outbox SET state='sent', attempts=1, cloud_id=?2, last_error=NULL, next_attempt_at=?3 WHERE id=?1 AND state='pending'",
        params![outbox, receipt.id, chrono::Utc::now().timestamp() + 120],
    ).unwrap();
    assert!(
        !render(&root, "snapshot-factory", "snapshot-supervisor")
            .unwrap()
            .text
            .contains(&format!("msg {id},"))
    );

    let state = || render(&root, "snapshot-factory", "snapshot-supervisor").unwrap().text;
    let ask_line = |text: &str| {
        text.lines()
            .find(|line| line.starts_with("asks:"))
            .unwrap()
            .to_string()
    };
    let enqueue_ask = |body: &str| {
        queue
            .enqueue_with_session(
                "worker",
                "supervisor",
                &crate::supervisor_message_wakes::attach_waking_kind(body, "ask"),
                "snapshot-factory",
            )
            .unwrap()
    };
    let acked_only = enqueue_ask("acked without a reply");
    let unanswered = enqueue_ask("nobody has answered this");
    let shown = ask_line(&state());
    assert!(shown.contains(&format!("msg {acked_only},")), "{shown}");
    assert!(shown.contains(&format!("msg {unanswered},")), "{shown}");
    queue
        .acknowledge_for_recipients(acked_only, &["supervisor".into()], None)
        .unwrap();
    let shown = ask_line(&state());
    assert!(!shown.contains(&format!("msg {acked_only},")), "{shown}");
    assert!(shown.contains(&format!("msg {unanswered},")), "{shown}");

    // A cancelled task emits no started/completed event, so only its
    // terminal status can settle the blocked relay about it.
    let emit_blocked = |fixture: &crate::types::Task| -> i64 {
        emit_task_lifecycle_transition(
            supervisor_queue.as_ref(),
            Some(queue.as_ref()),
            agents.as_ref(),
            &fixture.id,
            &fixture.title,
            TaskStatus::InProgress,
            TaskStatus::Blocked,
            &worker.name,
            Some("fixture blocker"),
            LifecycleTransition::Blocked,
            &fixture.updated_at.to_rfc3339(),
        )
        .unwrap();
        queue
            .peek_all(100)
            .unwrap()
            .into_iter()
            .find(|row| {
                cas_types::parse_lifecycle_envelope(&row.prompt)
                    .is_some_and(|event| event.task_id == fixture.id)
            })
            .unwrap()
            .id
    };
    let mut cancelled =
        crate::types::Task::new("cas-snapshot-cancelled".into(), "cancelled fixture".into());
    cancelled.status = TaskStatus::Blocked;
    tasks.add(&cancelled).unwrap();
    let mut live = crate::types::Task::new("cas-snapshot-live".into(), "live fixture".into());
    live.status = TaskStatus::Blocked;
    tasks.add(&live).unwrap();
    let cancelled_relay = emit_blocked(&cancelled);
    let live_relay = emit_blocked(&live);
    let shown = ask_line(&state());
    for id in [unanswered, cancelled_relay, live_relay] {
        assert!(shown.contains(&format!("msg {id},")), "{shown}");
    }
    cancelled.status = TaskStatus::Cancelled;
    tasks.update(&cancelled).unwrap();
    let shown = ask_line(&state());
    assert!(
        !shown.contains(&format!("msg {cancelled_relay},")),
        "{shown}"
    );
    for id in [unanswered, live_relay] {
        assert!(shown.contains(&format!("msg {id},")), "{shown}");
    }

    // "Changes requested" holds only at the rejected tip; a re-park at a
    // new tip leaves the flag behind but not the merge row.
    let merge_line = |text: &str| {
        text.lines()
            .find(|line| line.starts_with("merge:"))
            .unwrap()
            .to_string()
    };
    let mut repaired =
        crate::types::Task::new("cas-snapshot-repair".into(), "repair fixture".into());
    repaired.status = TaskStatus::AwaitingMerge;
    repaired.deliverables.factory_branch_anchor = Some("rejected-tip".into());
    repaired.deliverables.premerge_repair = Some(cas_types::PremergeRepair {
        dispatch_id: "vd-fixture".into(),
        rejected_anchor: "rejected-tip".into(),
        repair_cycle: 1,
        acceptance: None,
    });
    tasks.add(&repaired).unwrap();
    assert!(merge_line(&state()).contains(&repaired.id));
    repaired.deliverables.factory_branch_anchor = Some("repaired-tip".into());
    tasks.update(&repaired).unwrap();
    assert!(!merge_line(&state()).contains(&repaired.id));
}

#[test]
fn peer_answer_woken_by_its_wake_line_surfaces_its_body() {
    let temp = tempfile::tempdir().unwrap();
    let _env = env(temp.path());
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let body = "I set factory.supervisor_wake_input_budget = 500000 on soundwave";
    let prompt = format!(
        "<cas-peer-message v=\"1\" id=\"43a0bfeb\" from=\"agile-hawk-33\" from_agent=\"a1\" \
         machine=\"soundwave\" repo=\"cas-src\" in_reply_to=\"db4ae45a\" kind=\"answer\" scope=\"user\"/>\n\
         Supervisor agile-hawk-33@soundwave of another project of your account.\n\n{body}"
    );
    let id = match queue
        .enqueue_idempotent(
            "peer:agile-hawk-33@soundwave",
            "snapshot-supervisor",
            &prompt,
            Some("snapshot-factory"),
            Some("peer agile-hawk-33@soundwave: Done"),
            None,
            "peer:43a0bfeb",
            Some(&QueueOrigin::Daemon),
        )
        .unwrap()
    {
        cas_store::EnqueueIdempotentResult::Created(id) => id,
        other => panic!("{other:?}"),
    };
    let row = queue.peek_all(10).unwrap().into_iter().find(|row| row.id == id).unwrap();
    let mut hook = input("UserPromptSubmit");
    hook.user_prompt = Some(wake_line(&row));
    let surfaced = surface_factory_inbox(Some(&root), &hook).unwrap_or_default();
    assert!(surfaced.contains(body), "{surfaced}");
}

#[test]
fn codex_director_wake_carries_its_action_and_leaves_the_notice_readable() {
    let temp = tempfile::tempdir().unwrap();
    let mut env = env(temp.path());
    env.set("CAS_FACTORY_SUPERVISOR_CLI", "codex");
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let body = "Detached job 194ae509 exited (observed 2027-01-02T17:43:28+00:00) with EXIT 1. Log: /w/target/worker-check.log\n\
        liveness: waiting_for_input (turn_duration 549s ago)\n\
        Worker zealous-owl-79 is idle while task cas-1d525f97 (Target the failing spec) is still in_progress.\n\
        Next action: message zealous-owl-79 or reassign cas-1d525f97.";
    let id = queue
        .enqueue_urgent_with_outcome("director", "snapshot-supervisor", body, Some("snapshot-factory"),
            Some("Director prompt"), None, false, Some(&QueueOrigin::Daemon))
        .unwrap()
        .id();
    let line = wake_line(&queue.queued_prompt(id).unwrap().unwrap());
    assert_eq!(line, format!(
        "wake: director · EXIT 1 · message zealous-owl-79 or reassign cas-1d525f97 (msg {id}) · state below"
    ));

    let mut hook = input("UserPromptSubmit");
    hook.user_prompt = Some(line);
    let surfaced = surface_factory_inbox(Some(&root), &hook).unwrap_or_default();
    assert!(!surfaced.contains("Worker zealous-owl-79 is idle"), "{surfaced}");
    let read = queue.poll_named_for_recipient("snapshot-supervisor", Some("snapshot-factory"), &[id]).unwrap();
    assert_eq!(read.len(), 1);
    assert_eq!(read[0].prompt, body);
}

#[test]
fn an_automatic_merge_hold_stays_in_state_and_the_inbox_while_a_refusal_wakes() {
    let temp = tempfile::tempdir().unwrap();
    let _env = env(temp.path());
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let mut supervisor = crate::types::Agent::new_with_role(
        "snapshot-supervisor-id".into(),
        "snapshot-supervisor".into(),
        AgentRole::Supervisor,
    );
    supervisor.factory_session = Some("snapshot-factory".into());
    crate::store::open_agent_store(&root).unwrap().register(&supervisor).unwrap();
    let mut task = crate::types::Task::new("cas-held-merge".into(), "held merge fixture".into());
    task.status = TaskStatus::AwaitingMerge;
    crate::store::open_task_store_local(&root).unwrap().add(&task).unwrap();
    let kinds = || -> Vec<Option<String>> {
        let db = Connection::open(root.join("cas.db")).unwrap();
        let mut statement = db
            .prepare("SELECT kind FROM prompt_queue WHERE source LIKE 'supervisor-notice:%' ORDER BY id")
            .unwrap();
        let rows: Vec<Option<String>> = statement
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        rows
    };
    let publish = |detail: &str, no_action: bool| {
        crate::supervisor_notices::publish_merge_outcome(
            &root,
            Some("snapshot-supervisor"),
            detail,
            "cas-held-merge:tip:awaiting_merge",
            serde_json::json!({"task_id":"cas-held-merge","task_status":"awaiting_merge","no_action":no_action}),
        )
        .unwrap();
    };
    let hook = input("UserPromptSubmit");
    assert!(!snapshot_part(&surface_factory_inbox(Some(&root), &hook).unwrap()).contains(&task.id));

    publish("Merge held for factory/held; the merge continues automatically.", true);
    assert_eq!(kinds(), vec![Some("state:merge_outcome_held".to_string())]);
    let polled = queue.poll_unseen_for_recipient("snapshot-supervisor", Some("snapshot-factory"), 10).unwrap();
    assert!(polled.iter().any(|row| row.prompt.contains("continues automatically")), "{polled:?}");
    let bar = || render(&root, "snapshot-factory", "snapshot-supervisor").unwrap().text;
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    let mut park = |anchor: String| {
        task.deliverables.factory_branch_anchor = Some(anchor);
        tasks.update(&task).unwrap();
    };
    tasks.patch_execution_state("cas-held-merge", &serde_json::json!({"merge_hold": {
        "owner": "Ben", "reason": "GitHub review", "supervisor": "snapshot-supervisor",
        "until": chrono::Utc::now() + chrono::Duration::hours(1), "anchor": "a".repeat(40),
    }})).unwrap();
    park("a".repeat(40));
    assert!(bar().contains("cas-held-merge GitHub review"), "{}", bar());
    park("b".repeat(40));
    assert!(!bar().contains("GitHub review"), "{}", bar());
    assert!(!bar().contains("held, continues automatically"), "no dispatch or retry stands behind the hold: {}", bar());
    let retry = root.join("merge-ci-retries").join("cas-held-merge.json");
    std::fs::create_dir_all(retry.parent().unwrap()).unwrap();
    std::fs::write(&retry, "{}").unwrap();
    assert!(bar().contains("cas-held-merge held, continues automatically"), "{}", bar());
    std::fs::remove_file(&retry).unwrap();
    assert!(!bar().contains("held, continues automatically"), "{}", bar());
    cas_store::create_verification_dispatch_bound(
        &root, &task.id, "snapshot-supervisor-id", "snapshot-supervisor-id",
        &cas_types::VerificationProofBoundary::task(),
        chrono::Utc::now() + chrono::Duration::minutes(10), false,
    ).unwrap();
    let held = surface_factory_inbox(Some(&root), &hook).unwrap();
    assert!(snapshot_part(&held).contains("cas-held-merge held, continues automatically"), "{held}");

    publish("Merge refused for factory/held; resolve the refusal.", false);
    assert_eq!(kinds(), vec![Some("state:merge_outcome_held".to_string()), None]);
    let refused = surface_factory_inbox(Some(&root), &hook).unwrap();
    assert!(!snapshot_part(&refused).contains("held, continues automatically"), "{refused}");
}

#[test]
fn an_unchanged_watchdog_repeat_shows_in_state_until_its_message_is_read() {
    let temp = tempfile::tempdir().unwrap();
    let _env = env(temp.path());
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let send = |target: &str, session: &str, text: &str| {
        queue.enqueue_with_session("worker", target, text, session).unwrap()
    };
    for n in 0..1001 {
        send("snapshot-supervisor", "snapshot-factory", &format!("earlier unread {n}"));
    }
    let older = send("snapshot-supervisor", "snapshot-factory", "please read");
    let newer = send("snapshot-supervisor", "snapshot-factory", "please read");
    let other_recipient = send("snapshot-worker", "snapshot-factory", "please read");
    let other_session = send("snapshot-supervisor", "other-factory", "please read");
    for (id, target, session) in [
        (older, "snapshot-supervisor", "snapshot-factory"),
        (newer, "snapshot-supervisor", "snapshot-factory"),
        (other_recipient, "snapshot-worker", "snapshot-factory"),
        (other_session, "snapshot-supervisor", "other-factory"),
    ] {
        queue
            .enqueue_idempotent(
                "delivery-watchdog-unchanged",
                target,
                &format!("Delivery watchdog: message {id} is still unread."),
                Some(session),
                None,
                None,
                &format!("delivery-watchdog-unchanged:{id}"),
                Some(&QueueOrigin::Daemon),
            )
            .unwrap();
    }
    let state = || render(&root, "snapshot-factory", "snapshot-supervisor").unwrap().text;
    let both = format!("watchdog: 2 unread, unchanged · oldest msg {older}");
    assert!(state().contains(&both), "{}", state());

    let read = |id: i64| {
        queue
            .poll_named_for_recipient("snapshot-supervisor", Some("snapshot-factory"), &[id])
            .unwrap()
    };
    assert_eq!(read(older).len(), 1);
    let one = format!("watchdog: 1 unread, unchanged · oldest msg {newer}");
    assert!(state().contains(&one), "{}", state());

    assert_eq!(read(newer).len(), 1);
    assert!(!state().contains("watchdog:"), "{}", state());
}

#[test]
fn notice_wake_line_names_kind_and_task_within_the_cap() {
    let temp = tempfile::tempdir().unwrap();
    let mut env = env(temp.path());
    env.set("CAS_FACTORY_SUPERVISOR_CLI", "codex");
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let recipient = crate::supervisor_notices::Recipient {
        id: "snapshot-supervisor-id".into(),
        name: "snapshot-supervisor".into(),
        session: Some("snapshot-factory".into()),
    };
    let cases = [
        ("merge_outcome", "Task cas-59521 dispatch vdispatch-1: approved; the merge landed automatically.".to_string(), Some("cas-59521")),
        ("premerge_verification", "Task cas-b0e7a dispatch vdispatch-fc985b49d64414bca89fdb1269953a6a: supervisor_call. Resolve this verdict.".to_string(), Some("cas-b0e7a")),
        ("premerge_candidate_ready", format!("Candidate ready for cas-c8ed5 {}", "x".repeat(300)), Some("cas-c8ed5")),
        ("merge_outcome", "Merge refused for factory/zealous-finch-28 (receipt 6fbec103); task status now `closed`.".to_string(), None),
    ];
    for (index, (kind, detail, _)) in cases.iter().enumerate() {
        crate::supervisor_notices::enqueue(&root, &recipient, kind, detail, &format!("notice-wake-{index}")).unwrap();
    }
    let rows: Vec<_> = queue
        .peek_all(50)
        .unwrap()
        .into_iter()
        .filter(|row| row.source.starts_with("supervisor-notice:"))
        .collect();
    assert_eq!(rows.len(), cases.len());
    for (row, (kind, _, task)) in rows.iter().zip(&cases) {
        let line = wake_line(row);
        let head = match task {
            Some(task) => format!("wake: {kind} {task}"),
            None => format!("wake: {kind}"),
        };
        assert_eq!(line.split(" · ").next(), Some(head.as_str()), "{line}");
        assert!(line.chars().count() <= 120, "{line}");
        assert_eq!(
            crate::hooks::handlers::handlers_middle::factory_inbox::wake_line_id(&line),
            Some(row.id),
            "{line}"
        );
    }

    let dispatch = "vdispatch-fc985b49d64414bca89fdb1269953a6a";
    let advisory = |occurrence: &str, header: &str| {
        let detail = format!("{header}\nReviewer words: cas-9999 (x): approved\nFindings: []");
        crate::supervisor_notices::enqueue(&root, &recipient, "advisory_verification", &detail, occurrence).unwrap();
        queue.peek_all(50).unwrap().into_iter().max_by_key(|row| row.id).unwrap()
    };
    for status in ["approved", "rejected", "supervisor_call", "pending", "error", "skipped"] {
        let row = advisory(status, &format!("Advisory review for cas-201b43b3 ({dispatch}): {status}"));
        assert_eq!(
            wake_line(&row),
            format!("wake: advisory_verification cas-201b43b3 · {status} (msg {}) · state below", row.id)
        );
    }
    for (header, task) in [
        (format!("Advisory review for cas-201b43b3 ({dispatch}): approved by the author"), " cas-201b43b3"),
        (format!("Advisory review for cas-201b43b3 ({dispatch})"), " cas-201b43b3"),
        ("Review text: approved".to_string(), ""),
    ] {
        let mut row = advisory(&header, &header);
        row.id = 4_358_014;
        let line = wake_line(&row);
        assert_eq!(
            line,
            format!("wake: advisory_verification{task} · run inbox_poll notification_id=4358014 (msg 4358014) · state below")
        );
        assert!(line.chars().count() <= 120, "{line}");
    }

    Connection::open(root.join("cas.db")).unwrap().execute("DELETE FROM prompt_queue", []).unwrap();
    let rejected = advisory("turn", &format!("Advisory review for cas-201b43b3 ({dispatch}): rejected"));
    crate::supervisor_notices::enqueue(&root, &recipient, "merge_outcome", "Merge refused for factory/other.", "turn-merge").unwrap();
    let mut hook = input("UserPromptSubmit");
    let typed = format!("{}\n<cas-state>\nmerge: none\n</cas-state>", wake_line(&rejected));
    assert!(typed.contains("cas-201b43b3 · rejected (msg"), "{typed}");
    hook.user_prompt = Some(typed);
    let surfaced = surface_factory_inbox(Some(&root), &hook).unwrap();
    assert!(surfaced.contains("Merge refused for factory/other."), "{surfaced}");
    assert!(!surfaced.contains(&format!("(message {}", rejected.id)), "{surfaced}");
    let read = queue
        .poll_named_for_recipient("snapshot-supervisor", Some("snapshot-factory"), &[rejected.id])
        .unwrap();
    assert!(read[0].prompt.contains("): rejected\nReviewer words"), "{read:?}");
}

#[test]
fn re_parked_and_approved_delivery_drops_stale_changes_requested_and_ci_red_run() {
    let temp = tempfile::tempdir().unwrap();
    let _env = env(temp.path());
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    fs::write(root.join("config.toml"), "[verification]\nadvisory_only=false\n").unwrap();
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    let events = crate::store::open_event_store(&root).unwrap();
    let db = Connection::open(root.join("cas.db")).unwrap();

    let mut supervisor = crate::types::Agent::new_with_role(
        "snapshot-supervisor-id".into(),
        "snapshot-supervisor".into(),
        AgentRole::Supervisor,
    );
    supervisor.factory_session = Some("snapshot-factory".into());
    crate::store::open_agent_store(&root)
        .unwrap()
        .register(&supervisor)
        .unwrap();

    let branch = "factory/keen-crow-65";
    let old_tip = "48db0cbdb1000000000000000000000000000001";
    let new_tip = "9dc3ffe5b733494d01824459916c9a717ff9b7e0";
    let final_tip = "5d461492ec5454e6fefac00729e86de9a8a59109";
    let unparked_tip = "7777777777777777777777777777777777777777";

    let mut prior = crate::types::Task::new("cas-68d8-prior".into(), "older closed task".into());
    prior.branch = Some(branch.into());
    prior.deliverables.parked_branch = Some(branch.into());
    prior.deliverables.factory_branch_anchor =
        Some("1111111111111111111111111111111111111111".into());
    prior.status = TaskStatus::Closed;
    prior.closed_at = Some(chrono::Utc::now() - chrono::Duration::hours(2));
    tasks.add(&prior).unwrap();

    let mut delivery =
        crate::types::Task::new("cas-68d8-delivery".into(), "re-parked delivery".into());
    delivery.branch = Some(branch.into());
    delivery.deliverables.parked_branch = Some(branch.into());
    delivery.acceptance_criteria = "original AC1".into();
    delivery.status = TaskStatus::AwaitingMerge;
    delivery.deliverables.factory_branch_anchor = Some(old_tip.into());
    tasks.add(&delivery).unwrap();

    let enqueue_red = |red_branch: &str, head: &str, run_id: u64, age_secs: i64| -> i64 {
        let id = queue
            .enqueue_with_session(
                &format!("lifecycle-wake:ci-red-run:{red_branch}:{head}"),
                "supervisor",
                &format!(
                    "<ci-red-run branch=\"{red_branch}\" head_sha=\"{head}\" run_id=\"{run_id}\">CI failed</ci-red-run>"
                ),
                "snapshot-factory",
            )
            .unwrap();
        if age_secs > 0 {
            db.execute(
                "UPDATE prompt_queue SET created_at=?1 WHERE id=?2",
                params![
                    (chrono::Utc::now() - chrono::Duration::seconds(age_secs)).to_rfc3339(),
                    id
                ],
            )
            .unwrap();
        }
        id
    };

    let finish_dispatch = |dispatch_id: &str, state: &str, verdict_id: &str, status: &str| {
        let now = chrono::Utc::now().to_rfc3339();
        db.execute(
            "UPDATE verification_dispatches SET state=?1, resolved_at=?2 WHERE id=?3",
            params![state, now, dispatch_id],
        )
        .unwrap();
        db.execute(
            "INSERT INTO verifications (id,task_id,agent_id,verification_type,status,summary,files_reviewed,created_at,dispatch_id)
             VALUES (?1,?2,'reviewer','task',?3,'verdict','[]',?4,?5)",
            params![verdict_id, delivery.id, status, now, dispatch_id],
        )
        .unwrap();
    };

    let field_line = |prefix: &str| -> String {
        render(&root, "snapshot-factory", "snapshot-supervisor")
            .unwrap()
            .text
            .lines()
            .find(|line| line.starts_with(prefix))
            .unwrap()
            .to_string()
    };

    let red_old = enqueue_red(branch, old_tip, 100, 120);
    let d1 = cas_store::create_verification_dispatch_bound(
        &root,
        &delivery.id,
        &supervisor.id,
        &supervisor.id,
        &cas_types::VerificationProofBoundary::task(),
        chrono::Utc::now() + chrono::Duration::minutes(10),
        false,
    )
    .unwrap();
    finish_dispatch(&d1.id, "invalidated", "ver-d1", "rejected");
    delivery.deliverables.delivery_cycle = 1;
    delivery.deliverables.premerge_repair = Some(cas_types::PremergeRepair {
        dispatch_id: d1.id.clone(),
        rejected_anchor: old_tip.into(),
        repair_cycle: 1,
        acceptance: Some(cas_types::acceptance_digest(&delivery.acceptance_criteria)),
    });
    tasks.update(&delivery).unwrap();

    let merge = field_line("merge:");
    let ci = field_line("ci:");
    assert!(
        merge.contains("cas-68d8-delivery changes requested"),
        "{merge}"
    );
    assert!(ci.contains(&format!("msg {red_old}")), "{ci}");

    delivery.deliverables.factory_branch_anchor = Some(new_tip.into());
    tasks.update(&delivery).unwrap();
    assert_eq!(field_line("merge:"), "merge: none");
    assert_eq!(field_line("ci:"), "ci: none");

    let red_new = enqueue_red(branch, new_tip, 101, 60);
    let d2 = cas_store::create_verification_dispatch_bound(
        &root,
        &delivery.id,
        &supervisor.id,
        &supervisor.id,
        &cas_types::VerificationProofBoundary::task(),
        chrono::Utc::now() + chrono::Duration::minutes(10),
        false,
    )
    .unwrap();
    finish_dispatch(&d2.id, "invalidated", "ver-d2", "rejected");
    crate::supervisor_notices::publish_merge_outcome(
        &root,
        Some(&supervisor.id),
        "Review rejected the delivery, so its queued merge was dropped.",
        &format!("{}:retired", d2.id),
        serde_json::json!({"task_id": delivery.id, "dispatch_id": d2.id}),
    )
    .unwrap();
    delivery.deliverables.delivery_cycle = 2;
    delivery.deliverables.premerge_repair = Some(cas_types::PremergeRepair {
        dispatch_id: d2.id.clone(),
        rejected_anchor: new_tip.into(),
        repair_cycle: 2,
        acceptance: Some(cas_types::acceptance_digest(&delivery.acceptance_criteria)),
    });
    tasks.update(&delivery).unwrap();

    let merge = field_line("merge:");
    let ci = field_line("ci:");
    assert!(
        merge.contains("cas-68d8-delivery changes requested"),
        "{merge}"
    );
    assert!(ci.contains(&format!("msg {red_new}")), "{ci}");
    assert!(!ci.contains(&format!("msg {red_old}")), "{ci}");

    let art_store = cas_store::SqliteArtifactStore::open(&root).unwrap();
    let repair_art = art_store
        .record_local(&cas_store::NewArtifact {
            id: "art-6ef5state".into(),
            task_id: delivery.id.clone(),
            name: "backfill.sql".into(),
            mime: "application/octet-stream".into(),
            size_bytes: 32,
            sha256: "a".repeat(64),
        })
        .unwrap();
    assert!(field_line("merge:").contains("cas-68d8-delivery changes requested"));
    let art_decision = cas_types::Event::new(
        cas_types::EventType::TaskNoteAdded,
        cas_types::EventEntityType::Task,
        &delivery.id,
        "Accept backfill.sql",
    )
    .with_metadata(serde_json::json!({
        "note_type": "decision",
        "supervisor_decision": "Accept backfill.sql for same-commit re-review",
    }));
    events.record(&art_decision).unwrap();
    assert_eq!(field_line("merge:"), "merge: none");
    art_store
        .revoke(&repair_art.id, &supervisor.id, "revoked")
        .unwrap();
    assert!(field_line("merge:").contains("cas-68d8-delivery changes requested"));

    delivery.acceptance_criteria = "amended AC1".into();
    tasks.update(&delivery).unwrap();
    let decision = cas_types::Event::new(
        cas_types::EventType::TaskNoteAdded,
        cas_types::EventEntityType::Task,
        &delivery.id,
        "Amended AC1",
    )
    .with_metadata(serde_json::json!({
        "note_type": "decision",
        "supervisor_decision": "re-review against amended AC1",
        "acceptance": cas_types::acceptance_digest(&delivery.acceptance_criteria),
    }));
    events.record(&decision).unwrap();
    assert_eq!(field_line("merge:"), "merge: none");

    let d3 = cas_store::create_verification_dispatch_bound(
        &root,
        &delivery.id,
        &supervisor.id,
        &supervisor.id,
        &cas_types::VerificationProofBoundary::task(),
        chrono::Utc::now() + chrono::Duration::minutes(10),
        false,
    )
    .unwrap();
    assert_eq!(field_line("merge:"), "merge: none");
    finish_dispatch(&d3.id, "resolved", "ver-d3", "rejected");
    assert!(
        field_line("merge:").contains("cas-68d8-delivery changes requested"),
        "{}",
        field_line("merge:")
    );

    let review_again = || {
        cas_store::create_verification_dispatch_bound(
            &root,
            &delivery.id,
            &supervisor.id,
            &supervisor.id,
            &cas_types::VerificationProofBoundary::task(),
            chrono::Utc::now() + chrono::Duration::minutes(10),
            false,
        )
    };
    assert!(review_again().unwrap_err().to_string().contains("G-172"));
    let allowed = crate::mcp::test_fixtures::memory_lifecycle_regressions::policy_operator_message(
        temp.path(),
        &format!("one more round on {}", delivery.id),
    );
    let ruling = cas_types::Event::new(
        cas_types::EventType::TaskNoteAdded,
        cas_types::EventEntityType::Task,
        &delivery.id,
        "One more round",
    )
    .with_metadata(serde_json::json!({
        "note_type": "decision",
        "supervisor_decision": format!("approach: keep the amended AC1 is right operator #{allowed}"),
    }));
    events.record(&ruling).unwrap();
    let d4 = review_again().unwrap();
    assert_eq!(field_line("merge:"), "merge: none");
    finish_dispatch(&d4.id, "resolved", "ver-d4", "approved");
    crate::supervisor_notices::enqueue_once(
        &root,
        &crate::supervisor_notices::Recipient::agent(&supervisor),
        "premerge_verification",
        &format!(
            "Task {} dispatch {}: Approved; automatic merge held on CI.",
            delivery.id, d4.id
        ),
        &format!("{}:approved", d4.id),
        Some(serde_json::json!({
            "task_id": delivery.id,
            "dispatch_id": d4.id,
            "delivery_status": "approved",
            "reason": cas_types::CI_PENDING_RETRY_ARMED,
        })),
    )
    .unwrap();
    let retry = root
        .join("merge-ci-retries")
        .join(format!("{}.json", delivery.id));
    fs::create_dir_all(retry.parent().unwrap()).unwrap();
    fs::write(&retry, "{}").unwrap();

    let merge = field_line("merge:");
    assert!(!merge.contains("changes requested"), "{merge}");
    assert!(
        merge.contains("cas-68d8-delivery held, continues automatically"),
        "{merge}"
    );
    fs::remove_file(&retry).unwrap();
    assert_eq!(field_line("merge:"), "merge: none");

    delivery.deliverables.factory_branch_anchor = Some(final_tip.into());
    tasks.update(&delivery).unwrap();
    assert_eq!(field_line("ci:"), "ci: none");

    let red_unparked = enqueue_red(branch, unparked_tip, 102, 0);
    delivery.notes = "progress note without moving anchor".into();
    tasks.update(&delivery).unwrap();
    let ci = field_line("ci:");
    assert!(ci.contains(&format!("msg {red_unparked}")), "{ci}");

    let serial_branch = "factory/serial-worker";
    let sha_a = "aaaaaaa000000000000000000000000000000001";
    let sha_b = "bbbbbbb000000000000000000000000000000002";
    let sha_c = "ccccccc000000000000000000000000000000003";
    let sha_b2 = "bbbbbbb000000000000000000000000000000004";

    let mut serial_a =
        crate::types::Task::new("cas-68d8-serial-a".into(), "serial task A".into());
    serial_a.branch = Some(serial_branch.into());
    serial_a.deliverables.parked_branch = Some(serial_branch.into());
    serial_a.status = TaskStatus::AwaitingMerge;
    serial_a.deliverables.factory_branch_anchor = Some(sha_a.into());
    tasks.add(&serial_a).unwrap();

    let mut serial_b =
        crate::types::Task::new("cas-68d8-serial-b".into(), "serial task B".into());
    serial_b.branch = Some(serial_branch.into());
    serial_b.status = TaskStatus::InProgress;
    tasks.add(&serial_b).unwrap();

    let red_serial_b = enqueue_red(serial_branch, sha_b, 200, 30);
    serial_a.status = TaskStatus::Closed;
    serial_a.closed_at = Some(chrono::Utc::now());
    tasks.update(&serial_a).unwrap();
    let ci = field_line("ci:");
    assert!(ci.contains(&format!("msg {red_serial_b}")), "{ci}");

    serial_b.status = TaskStatus::AwaitingMerge;
    serial_b.deliverables.parked_branch = Some(serial_branch.into());
    serial_b.deliverables.factory_branch_anchor = Some(sha_b.into());
    tasks.update(&serial_b).unwrap();

    let mut serial_c =
        crate::types::Task::new("cas-68d8-serial-c".into(), "serial task C".into());
    serial_c.branch = Some(serial_branch.into());
    serial_c.status = TaskStatus::AwaitingMerge;
    tasks.add(&serial_c).unwrap();
    serial_c.deliverables.factory_branch_anchor = Some(sha_c.into());
    tasks.update(&serial_c).unwrap();
    let ci = field_line("ci:");
    assert!(ci.contains(&format!("msg {red_serial_b}")), "{ci}");

    serial_b.deliverables.factory_branch_anchor = Some(sha_b2.into());
    tasks.update(&serial_b).unwrap();
    let ci = field_line("ci:");
    assert!(!ci.contains(&format!("msg {red_serial_b}")), "{ci}");

    let order_branch = "factory/order-worker";
    let red_higher_run =
        enqueue_red(order_branch, "ddddddd000000000000000000000000000000001", 300, 0);
    let red_lower_run =
        enqueue_red(order_branch, "eeeeeee000000000000000000000000000000002", 250, 0);
    let ci = field_line("ci:");
    assert!(ci.contains(&format!("msg {red_higher_run}")), "{ci}");
    assert!(!ci.contains(&format!("msg {red_lower_run}")), "{ci}");
}
