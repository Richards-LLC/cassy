//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/recovery_delivery_tests.rs` that need the `cas` application.

use cas_types::TaskStatus;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::ErrorCode;

use crate::mcp::CasCore;
use crate::mcp_app_tests::recovery_delivery::{
    BRANCH, TASK, WORKER, commit_file, fixture, git, parked_for,
};
use crate::store::open_task_store;
use crate::test_env_guard::TestEnvGuard;

#[tokio::test]
async fn request_changes_accepts_missing_class_audit_cas_09b9() {
    use std::io::Write;
    use crate::mcp::host::task_tests::poll_ci_failure_count;
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env);
    let repo = f.dir.path();
    let root = repo.join(".cas");
    let tasks = open_task_store(&root).unwrap();
    let mut task = tasks.get(TASK).unwrap();
    // Lane attribution applies to train deliveries too, not just PRs to main.
    git(repo, &["branch", "epic/class-audit", "main"]);
    task.deliverables.work_target.as_mut().unwrap().target_branch = "epic/class-audit".into();
    task.deliverables.parked_branch = Some(BRANCH.into());
    task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: task.deliverables.work_target.clone().unwrap(),
        assignee: WORKER.into(),
        branch: BRANCH.into(),
        base_sha: git(repo, &["rev-parse", "main"]),
    });
    task.deliverables.factory_branch_anchor = Some(f.final_tip.clone());
    task.status = TaskStatus::AwaitingMerge;
    tasks.update(&task).unwrap();
    git(repo, &["remote", "add", "origin", "https://github.com/example/class-audit.git"]);
    let gh = root.join("gh");
    let runs = serde_json::json!({"workflow_runs":[{
        "id":91,"name":"CI","event":"push","head_branch":BRANCH,
        "head_sha":f.final_tip,"html_url":"https://example.invalid/run/91",
        "status":"completed","conclusion":"failure"
    }]});
    for (name, value) in [
        ("runs.json", runs),
        ("branch.json", serde_json::json!({"commit":{"sha":f.final_tip}})),
        ("artifacts.json", serde_json::json!({"artifacts":[{
            "id":901,"name":"lane-impact-91-shard-1","size_in_bytes":4096,"expired":false
        }]})),
    ] { std::fs::write(root.join(name), serde_json::to_vec(&value).unwrap()).unwrap(); }
    let script = format!(r#"#!/bin/sh
case "$*" in
  'repo view example/class-audit '*) printf '%s' '{{"nameWithOwner":"example/class-audit"}}' ;;
  *'/actions/runs/91/artifacts'*) cat '{root}/artifacts.json' ;;
  *'/actions/artifacts/'*'/zip'*) cat '{root}/receipt.zip' ;;
  *'/actions/runs/91/jobs'*) printf '%s' '{{"jobs":[{{"name":"Scoped Validation — impact tests 1/1","conclusion":"failure"}}]}}' ;;
  *'/branches/'*) cat '{root}/branch.json' ;;
  *'/actions/runs'*) cat '{root}/runs.json' ;;
  'api graphql '*'pr0: pullRequests'*) printf '%s' '{{"data":{{"repository":{{"pr0":{{"nodes":[]}}}}}}}}' ;;
  'api graphql '*) printf '%s' '{{"data":{{"repository":{{"pullRequests":{{"nodes":[]}}}}}}}}' ;;
  'run view 91 '*) printf 'test log_only::decoy ... FAILED\nLane impact: caused by this delivery: log_only::decoy\n' ;;
  *) printf 'Unexpected gh request: %s\n' "$*" >&2; exit 97 ;;
esac
"#, root=root.display());
    crate::test_paths::warm_stub(&gh, &script);
    env.set(crate::github_issue_attach::GH_BIN_ENV, &gh);
    // Consume the producer's output so this seam cannot invent a lane schema.
    let producer = root.join("ci-test-impact.py");
    std::fs::write(&producer, include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../scripts/ci-test-impact.py"))).unwrap();
    std::fs::write(root.join("ci_download.py"), include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../scripts/ci_download.py"))).unwrap();
    std::fs::write(root.join("ci_rust_inputs.py"), include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../scripts/ci_rust_inputs.py"))).unwrap();
    let lane_path = root.join("lane.json");
    let output = crate::bounded_process::Command::new("python3")
        .arg(producer)
        .args(["lane", "--phase", "plan", "--base-sha", &f.predecessor, "--out"])
        .arg(&lane_path)
        .current_dir(&f.worker_path)
        .output()
        .unwrap();
    assert!(output.status.success(), "lane plan: {}", String::from_utf8_lossy(&output.stderr));
    let lane: serde_json::Value = serde_json::from_slice(&std::fs::read(lane_path).unwrap()).unwrap();
    assert_eq!(lane["plan"]["head"], f.final_tip);
    let write_receipt = |head: &str, caused: bool, artifact_id: u64| {
        std::fs::write(root.join("artifacts.json"), serde_json::to_vec(&serde_json::json!({"artifacts":[{
            "id":artifact_id,"name":"lane-impact-91-shard-1","size_in_bytes":4096,"expired":false
        }]})).unwrap()).unwrap();
        let file = std::fs::File::create(root.join("receipt.zip")).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let mut lane = lane.clone();
        if head != f.final_tip {
            lane["plan"]["head"] = head.into();
        }
        for (name, data) in [
            ("lane.json", lane),
            ("shard-attribution.json", serde_json::json!({
                "base":"base","status":if caused {"caused"} else {"inherited"},
                "caused":if caused {serde_json::json!([
                    {"binary":"cas","test":"ui::list::sorts"},
                    {"binary":"cas","test":"ui::list::filters"}
                ])} else {serde_json::json!([])},
                "inherited":[{"binary":"cas","test":"inherited::decoy"}]
            })),
        ] {
            zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(&serde_json::to_vec(&data).unwrap()).unwrap();
        }
        zip.finish().unwrap();
    };
    let failure_count = || poll_ci_failure_count(&root, repo, "class-audit-session", BRANCH);
    // Inherited-only receipts and stale-head receipts do not trigger, even
    // when log text appears to attribute a named failure to this delivery.
    for (head, caused, artifact_id) in [(f.final_tip.as_str(), false, 901), (f.predecessor.as_str(), true, 902)] {
        write_receipt(head, caused, artifact_id);
        assert_eq!(failure_count(), 1);
        assert!(tasks.get_execution_state(TASK).unwrap().is_none_or(|state|
            state.get("failing_tests").is_none()));
    }
    write_receipt(&f.final_tip, true, 903);
    assert_eq!(failure_count(), 1);
    assert_eq!(tasks.get_execution_state(TASK).unwrap().unwrap_or_default()["failing_tests"],
        serde_json::json!(["ui::list::sorts", "ui::list::filters"]));
    // The merge-queue producer uses this same sink. Its distinct name and a
    // repeated lane name must survive another lane poll without duplicates.
    cas_review_facts::failing_tests::record_failing_tests(&root, TASK,
        &["ui::grid::renders".into(), "ui::list::sorts".into()]);
    let expected = serde_json::json!(["ui::list::sorts", "ui::list::filters", "ui::grid::renders"]);
    assert_eq!(tasks.get_execution_state(TASK).unwrap().unwrap()["failing_tests"], expected);
    assert_eq!(failure_count(), 1);
    assert_eq!(tasks.get_execution_state(TASK).unwrap().unwrap()["failing_tests"], expected);
    let supervisor = CasCore::with_daemon(root.clone(), None, None);
    supervisor.set_agent_id_for_testing("supervisor-session".into());
    env.set("CAS_AGENT_ROLE", "supervisor");
    let request = |class: Option<&str>| {
        Parameters(crate::mcp::tools::TaskRequestChangesRequest {
            id: TASK.into(),
            reason: "Keep the commits; fix the failing tests".into(),
            class_audit: class.map(String::from),
        })
    };
    for class in [
        None,
        Some("not a filter"),
        Some("test(gates::)"),
        Some("test(ui::list::)"),
        Some("test(=ui::list::sorts) | test(=ui::list::filters)"),
        Some("test(ui::list::) & test(sorts)"),
    ] {
        let mut parked = tasks.get(TASK).unwrap();
        parked.status = TaskStatus::AwaitingMerge;
        tasks.update(&parked).unwrap();
        // Each filter is its own case, not another round of one delivery.
        crate::store::open_event_store(&root).unwrap();
        rusqlite::Connection::open(root.join("cas.db")).unwrap()
            .execute("DELETE FROM events WHERE entity_id = ?1", [TASK]).unwrap();
        supervisor.cas_task_request_changes(request(class)).await.unwrap();
        assert_eq!(tasks.get(TASK).unwrap().status, TaskStatus::Open);
        assert!(tasks.get_execution_state(TASK).unwrap().unwrap().get("class_audit").is_none());
    }
    let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    for sql in crate::migration::MIGRATIONS.iter().find(|m| m.id == 268).unwrap().up {
        conn.execute_batch(sql).unwrap();
    }
    env.remove("CAS_FACTORY_SESSION");
    let mut repair = tasks.get(TASK).unwrap();
    repair.status = TaskStatus::Open;
    repair.assignee = None;
    tasks.update(&repair).unwrap();
    let service = crate::mcp::CasService::new(
        supervisor.clone(),
        #[cfg(feature = "mcp-proxy")]
        None,
    );
    let spawn = |class: Option<&str>| serde_json::from_value(serde_json::json!({
        "action": "spawn_workers", "count": 1, "cli": "claude", "force": true,
        "task_id": TASK, "spawn_brief": "Repair the recorded failure class.",
        "class_audit": class,
    })).unwrap();
    let queue = crate::store::open_spawn_queue_store(&root).unwrap();
    let refused = service.factory(Parameters(spawn(None))).await.unwrap_err();
    assert_eq!(refused.code, ErrorCode::INVALID_PARAMS);
    assert_eq!(queue.pending_count().unwrap(), 0);
    assert!(tasks.get_execution_state(TASK).unwrap().unwrap().get("class_audit").is_none());
    let accepted = service.factory(Parameters(spawn(Some("  test(ui::list::) | test(ui::grid::)  "))))
        .await.unwrap();
    assert_ne!(accepted.is_error, Some(true));
    let queued = queue.peek(10).unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].task_id.as_deref(), Some(TASK));
    assert_eq!(tasks.get_execution_state(TASK).unwrap().unwrap()["class_audit"],
        "test(ui::list::) | test(ui::grid::)");
    repair.status = TaskStatus::AwaitingMerge;
    tasks.update(&repair).unwrap();
    supervisor.cas_task_request_changes(request(Some("test(ui::list::) | test(ui::grid::)"))).await.unwrap();
    assert_eq!(tasks.get(TASK).unwrap().status, TaskStatus::Open);
    let state = tasks.get_execution_state(TASK).unwrap().unwrap();
    assert_eq!(state["class_audit"], "test(ui::list::) | test(ui::grid::)");
    // A repeat decline that omits the class keeps the stored one: the park obligation survives.
    let mut parked = tasks.get(TASK).unwrap();
    parked.status = TaskStatus::AwaitingMerge;
    tasks.update(&parked).unwrap();
    supervisor.cas_task_request_changes(request(None)).await.unwrap();
    let state = tasks.get_execution_state(TASK).unwrap().unwrap();
    assert_eq!(state["class_audit"], "test(ui::list::) | test(ui::grid::)");
    // Cap the combined identities, after deduplication, preserving earlier
    // producer names when more than twenty distinct failures are reported.
    let mut overflow = vec!["ui::list::sorts".to_string()];
    overflow.extend((0..21).map(|index| format!("ui::grid::case_{index}")));
    cas_review_facts::failing_tests::record_failing_tests(&root, TASK, &overflow);
    let mut expected = vec!["ui::list::sorts".to_string(), "ui::list::filters".into(), "ui::grid::renders".into()];
    expected.extend((0..17).map(|index| format!("ui::grid::case_{index}")));
    assert_eq!(tasks.get_execution_state(TASK).unwrap().unwrap()["failing_tests"], serde_json::json!(expected));
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parked_close_survives_worker_shutdown_cas_d893() {
    use std::io::{Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::time::Duration;
    use crate::mcp::CasService;
    const NAME: &str = "mcp_app_tests::recovery_delivery_close::parked_close_survives_worker_shutdown_cas_d893";
    if let Some(root) = std::env::var_os("CAS_D893_CHILD") {
        let fail_sync = std::env::var_os("CAS_D893_FAIL_SYNC").is_some();
        let inline = std::env::var_os("CAS_D893_INLINE").is_some();
        let _env = TestEnvGuard::new();
        let root = std::path::PathBuf::from(root);
        let core = CasCore::with_daemon(root.clone(), None, None);
        core.set_agent_id_for_testing("recovery-session".into());
        let hook_root = root.clone();
        crate::mcp::tools::core::task::lifecycle::close_ops::lifecycle_race_hook::after_park(TASK, move || {
            let mut control = UnixStream::connect(hook_root.join("close.sock")).unwrap();
            control.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
            control.write_all(b"P").unwrap();
            control.read_exact(&mut [0]).unwrap();
            if fail_sync {
                // The real peer publisher now sees a missing host binding.
                // This occurs after the durable park, beyond close preflight.
                let agents = crate::store::open_agent_store(&hook_root).unwrap();
                let mut worker = agents.get("recovery-session").unwrap();
                worker.metadata.insert("train_owner".into(), "missing-owner".into());
                agents.register(&worker).unwrap();
            }
        });
        let tip = git(root.parent().unwrap(), &["rev-parse", BRANCH]);
        let handler = core.clone();
        let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
        let args = serde_json::json!({"action":"close", "id":TASK});
        service.call_with_deadline_and_grace("task", args.as_object(), Duration::from_secs(45),
            if inline { Duration::from_secs(45) } else { Duration::ZERO },
            async move { handler.cas_task_close(Parameters(crate::mcp::tools::TaskCloseRequest {
                no_delivery: None, id: TASK.into(), reason: Some("Recovered final pushed tip".into()),
                commit_receipt: Some(tip), supervisor_override: None, stranded_branch_override: None,
                search_manifest: None,
            })).await }).await.unwrap();
        let mut outcome = UnixStream::connect(root.join("close.sock")).unwrap();
        outcome.write_all(b"A").unwrap();
        service.tool_work.wait_idle().await;
        outcome.write_all(b"D").unwrap();
        // The supervisor kills the same process only after its outcome is safe.
        std::future::pending::<()>().await;
        return;
    }
    let mut env = TestEnvGuard::temp_home();
    for (fail_sync, inline) in [(false, false), (true, false), (true, true)] {
        let f = fixture(&mut env);
        let root = f.dir.path().join(".cas");
        let listener = UnixListener::bind(root.join("close.sock")).unwrap();
        listener.set_nonblocking(true).unwrap();
        use crate::mcp::host::task_tests::{WorkerShutdown, close_worker};
        let mut app = close_worker(root.clone());
        let mut child_env = vec![("CAS_D893_CHILD".into(), root.to_string_lossy().into_owned()),
            ("CAS_ROOT".into(), root.to_string_lossy().into_owned())];
        if fail_sync { child_env.push(("CAS_D893_FAIL_SYNC".into(), "1".into())); }
        if inline { child_env.push(("CAS_D893_INLINE".into(), "1".into())); }
        let pty = cas_mux::Pty::spawn(WORKER, cas_mux::PtyConfig {
            command: std::env::current_exe().unwrap().to_string_lossy().into_owned(),
            args: vec![NAME.into(), "--exact".into(), "--nocapture".into()],
            cwd: Some(f.worker_path.clone()), env: child_env, env_remove: vec![], rows: 24, cols: 80,
        }).unwrap();
        let pid = pty.process_group_id().unwrap();
        app.adopt_worker_pane_for_test(cas_mux::Pane::with_pty(WORKER, cas_mux::PaneKind::Worker,
            pty, 24, 80, cas_mux::SupervisorCli::Codex).unwrap());
        let accept = || {
            let deadline = std::time::Instant::now() + Duration::from_secs(60);
            loop {
                match listener.accept() {
                    Ok((stream, _)) => {
                        // macOS inherits the listener's O_NONBLOCK; the read
                        // timeout only bounds a blocking stream.
                        stream.set_nonblocking(false).unwrap();
                        stream.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
                        return stream;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(std::time::Instant::now() < deadline, "child handshake timed out");
                        std::thread::park_timeout(Duration::from_millis(10));
                    }
                    Err(e) => panic!("{e}"),
                }
            }
        };
        let mut parked = accept();
        parked.read_exact(&mut [0]).unwrap();
        assert_eq!(open_task_store(&root).unwrap().get(TASK).unwrap().status, TaskStatus::AwaitingMerge);
        let answered = || {
            let mut stream = accept();
            let mut byte = [0];
            stream.read_exact(&mut byte).unwrap();
            assert_eq!(&byte, b"A");
            stream
        };
        // The inline row stops before a late journal exists, proving that
        // shutdown admission cannot race the handler's first durable park.
        let outcome = if inline { None } else { Some(answered()) };
        let stop = app.shutdown_worker(WORKER, false).await;
        if stop.is_ok() {
            crate::mcp::tools::service::close_continuation::recover(&root);
            panic!("shutdown discarded a live close: {}", open_task_store(&root).unwrap().get(TASK).unwrap().notes);
        }
        assert!(stop.unwrap_err().to_string().contains("code=worker_close_pending"));
        assert!(app.shutdown_worker(WORKER, true).await.unwrap_err().to_string().contains("code=worker_close_pending"));
        assert!(app.shutdown_worker_for_recycle(WORKER).await.unwrap_err().to_string().contains("code=worker_close_pending"));
        assert_eq!(unsafe { libc::kill(pid as i32, 0) }, 0);
        parked.write_all(b"R").unwrap();
        let mut outcome = outcome.unwrap_or_else(answered);
        let mut byte = [0];
        outcome.read_exact(&mut byte).unwrap();
        assert_eq!(&byte, b"D");
        app.shutdown_worker(WORKER, true).await.unwrap();
        // Recovery can replay safely, without another close or duplicate notes.
        for _ in 0..2 { crate::mcp::tools::service::close_continuation::recover(&root); }
        let task = open_task_store(&root).unwrap().get(TASK).unwrap();
        assert_eq!(task.status, TaskStatus::AwaitingMerge);
        assert_eq!(task.notes.matches("CLOSE_OUTCOME:").count(), 1, "{}", task.notes);
        assert!(!task.notes.contains("code=continuation_lost"), "{}", task.notes);
        if fail_sync {
            assert!(task.notes.contains("code=park_publication_failed"), "{}", task.notes);
            let journals = std::fs::read_dir(root.join("close-continuations")).unwrap()
                .map(|entry| entry.unwrap().path()).filter(|path| path.extension().is_some_and(|s| s == "json"))
                .collect::<Vec<_>>();
            assert_eq!(journals.len(), 1);
            let journal: serde_json::Value = serde_json::from_slice(&std::fs::read(&journals[0]).unwrap()).unwrap();
            assert_eq!(journal["retry_peer_park"], true);
            assert_eq!(journal["failed"], true);
            let queue = crate::store::open_supervisor_queue_store(&root).unwrap();
            let notices = queue.list_pending("supervisor-session").unwrap();
            assert_eq!(notices.iter().filter(|n| serde_json::from_str::<serde_json::Value>(&n.payload).unwrap()["context"]["code"] == "close_continuation_failed").count(), 1);
            // A later delivery never inherits this old publication promise.
            let mut next = task.clone();
            next.status = TaskStatus::InProgress;
            next.deliverables.delivery_cycle += 1;
            open_task_store(&root).unwrap().update(&next).unwrap();
            for _ in 0..2 { crate::mcp::tools::service::close_continuation::recover(&root); }
            let next = open_task_store(&root).unwrap().get(TASK).unwrap();
            assert_eq!(next.status, TaskStatus::InProgress);
            assert_eq!(next.notes.matches("CLOSE_RECOVERY_OUTCOME:").count(), 1);
            assert!(next.notes.contains("code=park_publication_superseded"));
            assert!(!journals[0].exists());
        } else {
            let notices = crate::store::open_supervisor_queue_store(&root).unwrap()
                .list_pending("supervisor-session").unwrap();
            assert!(!notices.iter().any(|n| serde_json::from_str::<serde_json::Value>(&n.payload).unwrap()["context"]["code"] == "close_continuation_failed"));
        }
    }
}

#[tokio::test]
async fn merge_before_park_refuses_new_review_cas_d22c() {
    let mut env = TestEnvGuard::temp_home();
    let (f, supervisor, tasks) = parked_for(&mut env, "main").await;
    let repo = f.dir.path();
    git(repo, &["config", "user.name", "Fixture"]);
    git(repo, &["config", "user.email", "fixture@example.invalid"]);
    let mut task = tasks.get(TASK).unwrap();
    task.status = TaskStatus::InProgress;
    task.deliverables.parked_branch = None;
    task.deliverables.factory_branch_anchor = None;
    tasks.update(&task).unwrap();

    let error = supervisor.worktree_merge(BRANCH, false, Some(TASK), true, Some(false), false, None)
        .await.unwrap_err();
    let reason = error.data.as_ref().and_then(|data| data["reason"].as_str());
    assert_eq!(reason, Some("delivery_not_parked"), "{error:?}");
    assert!(cas_store::get_latest_verification_dispatch(&repo.join(".cas"), TASK).unwrap().is_none());
}

#[tokio::test]
async fn green_unmerged_delivery_wakes_supervisor_once_after_five_minutes_cas_30c2() {
    let mut env = TestEnvGuard::temp_home();
    let (f, supervisor, tasks) = parked_for(&mut env, "main").await;
    let repo = f.dir.path();
    let root = repo.join(".cas");
    let sweep = |tip: &str, green_for_minutes: i64| {
        let run = serde_json::json!({
            "id": 1, "name": "CI", "head_branch": BRANCH, "head_sha": tip,
            "html_url": "https://github.test/runs/1", "status": "completed",
            "conclusion": "success", "event": "push",
            "updated_at": (chrono::Utc::now() - chrono::Duration::minutes(green_for_minutes)).to_rfc3339(),
        });
        crate::mcp::host::task_tests::wake_green_unmerged(&root, "reconcile-fixture", run);
        crate::store::open_prompt_queue_store(&root).unwrap().peek_all(50).unwrap()
            .into_iter().filter(|row| row.prompt.contains("kind=\"green_unmerged_delivery\"")).count()
    };
    assert_eq!(sweep(&f.final_tip, 1), 0, "green for a minute is not yet stale");
    // A pre-park hold can outlive the preparation even while the server lives.
    let receipts = root.join("merge-receipts");
    std::fs::create_dir_all(&receipts).unwrap();
    let path = receipts.join("752eb9f8.json");
    std::fs::write(&path, serde_json::json!({
        "task_id": TASK, "state": "held", "process_id": std::process::id(),
        "receipt_id": "752eb9f8", "task_status": "in_progress",
        "result": {"error": {"data": {"reason": "candidate_preparation_pending"}}}
    }).to_string()).unwrap();
    assert_eq!(sweep(&f.final_tip, 10), 0, "live preparation");
    std::fs::File::open(path).unwrap().set_modified(
        std::time::SystemTime::now() - std::time::Duration::from_secs(67)
    ).unwrap();
    assert_eq!(sweep(&f.final_tip, 10), 1);
    assert_eq!(sweep(&f.final_tip, 11), 1, "one wake per task and tip");
    let stalled = || crate::store::open_prompt_queue_store(&root).unwrap().peek_all(50).unwrap()
        .iter().filter(|row| row.prompt.contains("candidate preparation")
            && row.prompt.contains("752eb9f8")).count();
    assert_eq!(stalled(), 1);

    // cas-dab0755f: the new tip changes Rust and carries the lane script the
    // pre-review gate runs, so the wake judges its hold with the gate's own plan.
    let lane_runs = root.join("lane-runs.txt");
    std::fs::create_dir_all(f.worker_path.join("scripts")).unwrap();
    std::fs::write(f.worker_path.join("scripts/ci-test-impact.py"), format!(r#"import json, sys
open({runs:?}, "a").write("plan\n")
suite = lambda target, names: {{"args": ["nextest", "run", "-p", "cas", *target, "-E", names], "command": "nextest run -p cas " + " ".join(target) + " -E '" + names + "'"}}
worker = [suite(["--lib"], "test(alpha::) | test(beta::)"), suite(["--test", "integration_contracts"], "test(gamma::)")]
json.dump({{"split": {{"worker": worker, "unrun": []}}}}, open(sys.argv[sys.argv.index("--out") + 1], "w"))
"#, runs = lane_runs.display().to_string())).unwrap();
    std::fs::write(f.worker_path.join("other.rs"), "pub fn other() {}\n").unwrap();
    git(&f.worker_path, &["add", "scripts/ci-test-impact.py", "other.rs"]);
    let refused = commit_file(&f.worker_path, "other.py", "fix(cas-other): unrelated work");
    git(repo, &["update-ref", &format!("refs/remotes/origin/{BRANCH}"), &refused]);
    crate::factory_delivery_wake::follow_parked_pushes(&root, "reconcile-fixture").unwrap();
    assert_eq!(tasks.get(TASK).unwrap().deliverables.factory_branch_anchor.as_deref(), Some(f.final_tip.as_str()));
    assert_eq!(sweep(&refused, 10), 2, "a published tip the anchor did not follow wakes too");
    assert_eq!(stalled(), 1, "the hold belongs only to the parked tip");
    let newest = || {
        let notice = crate::store::open_supervisor_queue_store(&root).unwrap().list_pending("supervisor-session").unwrap()
            .into_iter().map(|row| (row.id, serde_json::from_str::<serde_json::Value>(&row.payload).unwrap()))
            .filter(|(_, payload)| payload["kind"] == "green_unmerged_delivery").max_by_key(|(id, _)| *id).unwrap().1;
        (notice["context"]["basis"].as_str().unwrap().to_owned(), notice["context"]["merge_requested"] == true)
    };
    assert_eq!(newest(), ("unattempted".into(), true));

    // ver-80c7285019be: a review that ended before CI went green is still this
    // delivery's outcome. It is named, and the merge is not asked for again.
    let rejected = cas_store::create_verification_dispatch(&root, TASK, "supervisor-session", "supervisor-session",
        chrono::Utc::now() - chrono::Duration::minutes(60)).unwrap();
    let mut verdict = cas_types::Verification::new("ver-rejected-early".into(), TASK.into());
    verdict.status = cas_types::VerificationStatus::Rejected;
    verdict.provenance = cas_types::VerificationProvenance::SupervisorDirect;
    verdict.agent_id = Some("supervisor-session".into());
    verdict.issuer_agent_id = verdict.agent_id.clone();
    verdict.dispatch_id = Some(rejected.id.clone());
    cas_store::VerificationStore::add(&cas_store::SqliteVerificationStore::open(&root).unwrap(), &verdict).unwrap();
    let db = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    cas_store::resolve_verification_dispatch_with_conn(&db, &rejected.id, "supervisor-session", None, true).unwrap();
    let ago = |minutes| (chrono::Utc::now() - chrono::Duration::minutes(minutes)).to_rfc3339();
    db.execute("UPDATE verification_dispatches SET requested_at = ?2, resolved_at = ?3 WHERE id = ?1",
        rusqlite::params![rejected.id, ago(60), ago(50)]).unwrap();
    assert_eq!(sweep(&refused, 10), 3, "review rejected before green");
    assert_eq!(newest(), ("review_rejected".into(), false));

    // cas-dab0755f: #602042 asked for a merge the tests_not_run hold had already refused at this tip.
    let hold = |id: &str, data: serde_json::Value, message: &str| std::fs::write(receipts.join(format!("{id}.json")), serde_json::json!({
        "task_id": TASK, "state": "held", "process_id": std::process::id(), "receipt_id": id, "task_status": "awaiting_merge",
        "result": {"error": {"code": -32602, "data": data, "message": message}},
    }).to_string()).unwrap();
    hold("cffa1c0b", serde_json::json!({
        "reason": "tests_not_run", "commit": refused, "suites": ["cas --lib", "cas integration_contracts"],
    }), "PRE-MERGE VERIFICATION: task cas-c6e1: review not started. These suites have no passing run.\n\n[G-104]");
    assert_eq!(sweep(&refused, 10), 4);
    assert_eq!(newest(), ("held".into(), false));
    // ver-ed83642a18fe: a QA walk is not a test run.
    cas_store::note_delivery_reason(&root, TASK, &cas_store::DeliveryReason::QaWalkReceived, Some(&refused), "supervisor-session");
    assert_eq!(sweep(&refused, 11), 4, "one wake per hold, and QA does not clear it");
    let pass = |package: &str, harness: Option<&str>, filter: &str| crate::factory_worker_check::record_passing_harness_test_for_tests(
        &root, &f.worker_path, &refused, package, harness, filter);
    pass("widget", None, "test(alpha::) | test(beta::)");
    pass("cas", None, "test(alpha::)");
    pass("cas", Some("integration_contracts"), "test(gamma::)");
    assert_eq!(sweep(&refused, 10), 4, "test(beta::) has not run, and another crate's run is not this one's");
    supervisor.cas_task_notes(Parameters(crate::mcp::tools::TaskNotesRequest {
        id: TASK.into(), note_type: "decision".into(), note: "tests not run: cas: needs a GPU".into(),
        reason: None, supervisor_override: None,
    })).await.unwrap();
    assert_eq!(sweep(&refused, 10), 5, "the supervisor's ruling admits the review, as the gate reads it");
    assert_eq!(newest(), ("hold_cleared".into(), true));
    let plans = || std::fs::read_to_string(&lane_runs).unwrap_or_default().lines().count();
    assert_eq!(plans(), 1, "the gate's plan is computed once on the hold, then reused");

    // G-95 leaves only its merge receipt, which holds until the peer answers.
    // A worker-only merge names no task, and the store holds more than 64 receipts.
    for n in 0..65 {
        std::fs::write(receipts.join(format!("filler-{n}.json")),
            serde_json::json!({"task_id": "cas-filler", "state": "completed"}).to_string()).unwrap();
    }
    let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    for statement in crate::migration::MIGRATIONS.iter().find(|migration| migration.name == "peer_message_outbox").unwrap().up {
        conn.execute(statement, []).unwrap();
    }
    crate::mcp::test_fixtures::peer_ask_gate::sent_ask_from(&conn, "supervisor-session", "ask-95",
        &format!("CAS_MERGE_HOLD {{\"task_id\":\"{TASK}\"}}\nPlease review {TASK} before I merge it."));
    let service = crate::mcp::tools::service::CasService::new(supervisor.clone(), #[cfg(feature = "mcp-proxy")] None);
    let merging = supervisor.clone();
    let merge = serde_json::json!({"action": "worktree_merge", "id": WORKER});
    let refusal = service.call_with_deadline("factory", merge.as_object(), std::time::Duration::from_secs(60), async move {
        merging.worktree_merge(WORKER, false, None, false, None, false, None).await
    }).await;
    service.tool_work.wait_idle().await;
    assert_eq!(sweep(&refused, 10), 6, "{refusal:?}");
    assert_eq!(newest(), ("held".into(), false));
    assert_eq!(sweep(&refused, 11), 6);
    conn.execute("INSERT INTO prompt_queue (source, target, prompt) VALUES ('peer:lively-cheetah-57@prowl', 'supervisor-session',
        '<cas-peer-message v=\"1\" id=\"r1\" from=\"lively-cheetah-57\" from_agent=\"p\" machine=\"prowl\" repo=\"cas\" in_reply_to=\"ask-95\" kind=\"answer\"/>')",
        []).unwrap();
    assert_eq!(sweep(&refused, 10), 7, "the linked answer clears the hold");
    assert_eq!(newest(), ("hold_cleared".into(), true));

    // #602062: a review this host does not hold already approved the tip.
    let mut task = tasks.get(TASK).unwrap();
    task.deliverables.premerge_approval = Some(cas_types::PortablePremergeApproval {
        verdict_id: "ver-1425d930a5e2".into(), dispatch_id: "vdispatch-f5410dd7".into(),
        approved_anchor: refused.clone(), delivery_cycle: task.deliverables.delivery_cycle,
    });
    tasks.update(&task).unwrap();
    assert_eq!(sweep(&refused, 10), 8);
    assert_eq!(newest(), ("peer_approved".into(), false));

    // A rejected review on the anchor does not hide the newer hold that followed it.
    let mut task = tasks.get(TASK).unwrap();
    task.deliverables.premerge_repair = Some(cas_types::PremergeRepair {
        dispatch_id: "vdispatch-0b7e".into(), rejected_anchor: f.final_tip.clone(),
        repair_cycle: task.deliverables.delivery_cycle, acceptance: None,
    });
    tasks.update(&task).unwrap();
    hold("a172f00d", serde_json::json!({"reason": "release_freeze"}), "Release freeze holds every merge.\n\n[G-172]");
    std::fs::write(receipts.join("a172f00d.active"), "\"a172f00d\"").unwrap();
    assert_eq!(sweep(&refused, 10), 9);
    assert_eq!(newest(), ("hold_unassessed".into(), false));
    let cited = crate::store::open_supervisor_queue_store(&root).unwrap().list_pending("supervisor-session").unwrap()
        .into_iter().filter_map(|row| serde_json::from_str::<serde_json::Value>(&row.payload).ok())
        .filter(|payload| payload["kind"] == "green_unmerged_delivery").last().unwrap()["context"]["receipt"].clone();
    assert_eq!(cited, "a172f00d", "the unassessed hold cites its receipt");
    assert_eq!(plans(), 1, "no poll ran the plan again");
}
