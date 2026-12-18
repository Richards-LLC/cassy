//! `factory_binary_skew` through the `cas` application: the MCP front's
//! serving state and the supervisor's loaded-build badge.

use crate::factory_binary_skew::*;
use crate::store::open_agent_store;
use cas_store::{HistoryStore, SqliteHistoryStore, SupervisorQueueStore};
use cas_types::{Agent, AgentRole};
use chrono::Utc;

struct DaemonChild(std::process::Child);

impl Drop for DaemonChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn fixture() -> (tempfile::TempDir, std::path::PathBuf, Agent, DaemonChild) {
    let dir = tempfile::TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    let child = DaemonChild(
        crate::bounded_process::Command::new("sleep")
            .arg("120")
            .spawn()
            .unwrap(),
    );
    let mut epoch = crate::history::epochs::current_daemon_epoch(&Utc::now().to_rfc3339(), option_env!("CAS_GIT_HASH"));
    epoch.pid = Some(child.0.id().into());
    epoch.version = Some("9.99.1".into());
    SqliteHistoryStore::open(&root)
        .unwrap()
        .record_epoch(&epoch)
        .unwrap();
    let mut worker =
        Agent::new_with_role("worker-old".into(), "old-worker".into(), AgentRole::Worker);
    worker.factory_session = Some("factory-release".into());
    worker.pid = Some(std::process::id());
    cas_runtime::server_signals::stamp_pid_fingerprint(&mut worker, std::process::id());
    let store = open_agent_store(&root).unwrap();
    store.register(&worker).unwrap();
    assert_ne!(worker.pid, Some(child.0.id()));
    (dir, root, worker, child)
}

#[test]
fn confirmed_front_reports_backend_version_and_rejects_reused_pid_cas_81c4() {
    let (_dir, root, mut worker, child) = fixture();
    let front = std::process::id();
    let harness = crate::agent_id::get_parent_of_pid(front).unwrap();
    worker.pid = Some(harness);
    cas_runtime::server_signals::stamp_pid_fingerprint(&mut worker, harness);
    open_agent_store(&root).unwrap().update(&worker).unwrap();
    let path = root.join("mcp-fronts").join(format!("{front}.json"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut report = serde_json::json!({"front_pid":front, "harness_pid":harness,
        "backend_pid":child.0.id(), "front_version":"9.99.1", "backend_version":"9.99.7",
        "deferred":"busy",
        "harness_starttime":cas_runtime::server_signals::read_pid_starttime(harness).unwrap(),
        "front_starttime":cas_runtime::server_signals::read_pid_starttime(front).unwrap(),
        "backend_starttime":cas_runtime::server_signals::read_pid_starttime(child.0.id()).unwrap()});
    for (front_version, current) in [("9.99.1", false), ("9.99.7", true), ("9.99.9", false)] {
        report["front_version"] = serde_json::json!(front_version);
        std::fs::write(&path, serde_json::to_vec(&report).unwrap()).unwrap();
        let snapshot = snapshot_with_installed(&root, "9.99.7", Utc::now()).unwrap();
        let server = snapshot.servers.iter().find(|server| server.pid == child.0.id()).unwrap();
        assert_eq!(server.version.as_deref(), Some("9.99.7"));
        assert_eq!(server.front_version.as_deref(), Some(front_version));
        assert_eq!(server.is_installed_build("9.99.7", server.build.as_deref()), current, "{server:?}");
        if !current {
            let badge = crate::ui::factory::daemon::runtime::supervisor_commands::loaded_badge(server).unwrap();
            assert!(badge.contains("9.99.7") && badge.contains(front_version), "{badge}");
        }
    }
    // An old front may still be serving while its replacement is deferred.
    let mut legacy = report.clone();
    legacy.as_object_mut().unwrap().remove("harness_starttime");
    for state in [&report, &legacy] {
        std::fs::write(&path, serde_json::to_vec(state).unwrap()).unwrap();
        let serving = crate::mcp::serving_state(&root, front).unwrap();
        assert_eq!(serving.backend_version, "9.99.7");
        assert_eq!(serving.front_version, "9.99.9");
        assert_eq!(serving.deferred.as_deref(), Some("busy"));
    }
    // Invalid present fields may never silently opt into legacy handling.
    let stamp = &report["harness_starttime"];
    let duplicate = format!(r#"{stamp},"harness_starttime":{stamp}"#);
    for invalid in ["null", "1.5", "0", &duplicate] {
        let json = legacy.to_string().replacen('{', &format!(r#"{{"harness_starttime":{invalid},"#), 1);
        std::fs::write(&path, json).unwrap();
        assert!(crate::mcp::serving_state(&root, front).is_none());
    }
    for stamp in ["front_starttime", "backend_starttime", "harness_starttime"] {
        let mut report = report.clone();
        report[stamp] = serde_json::json!(u64::MAX);
        std::fs::write(&path, serde_json::to_vec(&report).unwrap()).unwrap();
        let stale = snapshot_with_installed(&root, "9.99.7", Utc::now()).unwrap();
        assert!(stale.servers.iter().all(|server| server.version.as_deref() != Some("9.99.7")),
            "a recycled {stamp} must not lend its committed serving version: {stale:?}");
    }
}

#[test]
fn worker_status_flags_live_old_mcp_against_installed_binary() {
    let (_dir, root, worker, child) = fixture();
    assert!(
        epoch_live_parent(
            child.0.id(),
            &(Utc::now() - chrono::Duration::seconds(60)).to_rfc3339()
        )
        .is_none()
    );
    let snapshot = snapshot_with_installed(&root, "9.99.2", Utc::now()).unwrap();
    assert_eq!(snapshot.servers[0].pid, child.0.id());
    // cas-2d41: the between-task recycle asks this same question.
    assert!(agent_mcp_older_than(&root, "9.99.2", "old-worker"));
    assert!(!agent_mcp_older_than(&root, "9.99.1", "old-worker"));
    let status = render(&snapshot, Some("factory-release"));

    // Eager MCP registration records the server PID itself. Both roster
    // shapes must identify this same live daemon epoch.
    let mut direct = Agent::new_with_role(
        "worker-direct".into(),
        "direct-worker".into(),
        AgentRole::Worker,
    );
    direct.factory_session = Some("factory-release".into());
    direct.pid = Some(child.0.id());
    cas_runtime::server_signals::stamp_pid_fingerprint(&mut direct, child.0.id());
    open_agent_store(&root).unwrap().register(&direct).unwrap();
    let snapshot = snapshot_with_installed(&root, "9.99.2", Utc::now()).unwrap();
    assert!(
        snapshot
            .servers
            .iter()
            .any(|row| row.name == "direct-worker" && row.pid == child.0.id() && row.older),
        "{:?}",
        snapshot.servers
    );

    // The bounded scan must retain the newest live epoch after more than
    // 4096 older history rows have accumulated.
    let history = SqliteHistoryStore::open(&root).unwrap();
    let old_start = Utc::now() - chrono::Duration::days(30);
    for index in 0..4096 {
        let at = (old_start + chrono::Duration::seconds(index)).to_rfc3339();
        let mut old = crate::history::epochs::current_daemon_epoch(&at, option_env!("CAS_GIT_HASH"));
        old.pid = Some(500_000 + index);
        old.ended_at = Some(at.clone());
        old.recorded_at = at;
        history.record_epoch(&old).unwrap();
    }
    let snapshot = snapshot_with_installed(&root, "9.99.2", Utc::now()).unwrap();
    assert_eq!(
        snapshot.servers.iter().filter(|row| row.older).count(),
        2,
        "{:?}",
        snapshot.servers
    );

    // A dead/reused PID cannot borrow a historical version and generate
    // a false alert for another process.
    let mut reused = worker;
    reused.pid_starttime = Some(u64::MAX);
    open_agent_store(&root).unwrap().update(&reused).unwrap();
    let snapshot = snapshot_with_installed(&root, "9.99.2", Utc::now()).unwrap();
    assert!(
        snapshot.servers.iter().all(|row| row.name != "old-worker")
            && snapshot
                .servers
                .iter()
                .any(|row| row.name == "direct-worker" && row.older),
        "{:?}",
        snapshot.servers
    );
}

#[test]
fn post_install_sends_one_supervisor_notice_with_stale_session_names() {
    let (_dir, root, _worker, _child) = fixture();
    let mut supervisor = Agent::new_with_role(
        "supervisor-old".into(),
        "release-supervisor".into(),
        AgentRole::Supervisor,
    );
    supervisor.factory_session = Some("factory-release".into());
    open_agent_store(&root)
        .unwrap()
        .register(&supervisor)
        .unwrap();
    assert_eq!(notify_after_install(&root, "9.99.2").unwrap(), 1);
    assert_eq!(notify_after_install(&root, "9.99.2").unwrap(), 1);
    let queue = crate::store::open_supervisor_queue_store(&root).unwrap();
    let rows = queue.list_pending(&supervisor.id).unwrap();
    assert_eq!(
        rows.len(),
        1,
        "a release retry must not duplicate the notice"
    );
    let payload = &rows[0].payload;
    assert!(payload.contains("old-worker"), "{payload}");
    assert!(payload.contains("factory-release"), "{payload}");
    let pq = crate::store::open_prompt_queue_store(&root).unwrap();
    assert!(
        pq.peek_for_targets(&[&supervisor.name], Some("factory-release"), 10)
            .unwrap()
            .is_empty(),
        "factory_binary_skew must be inbox-only"
    );
    let polled = pq
        .poll_unseen_for_recipient(&supervisor.name, Some("factory-release"), 10)
        .unwrap();
    assert_eq!(polled.len(), 1);
    assert_eq!(polled[0].kind.as_deref(), Some("state:factory_binary_skew"));
}
