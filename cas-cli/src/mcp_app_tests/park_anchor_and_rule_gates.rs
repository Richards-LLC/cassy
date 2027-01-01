//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/merge_state_gate_tests/park.rs` that need the `cas` application.

use cas_types::TaskStatus;
use rmcp::handler::server::wrapper::Parameters;

use crate::git_evidence::git_commit_is_ancestor;
use crate::mcp::tools::core::task::lifecycle::close_ops::lifecycle_race_hook;
use crate::mcp::tools::core::task::lifecycle::close_ops::merge_state_gate_tests::park::{
    AnchorChoice, close_text, unpushed_anchor_fixture,
};
use crate::mcp::tools::core::task::lifecycle::close_ops::merge_state_gate_tests::{
    git, git_command, rev_parse_local,
};

#[tokio::test]
async fn cas_44e93_reclose_from_pushed_tip_reanchors_unpushed_anchor() {
    let fixture = unpushed_anchor_fixture(TaskStatus::AwaitingMerge, AnchorChoice::Local);
    git(fixture.dir.path(), &["reset", "-q", "--hard", &fixture.pushed]);
    let (is_error, text) = close_text(&fixture).await;
    assert_eq!(is_error, Some(true), "{text}");
    assert!(text.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{text}");
    let stored = fixture.store.get(&fixture.task_id).unwrap();
    assert_eq!(stored.status, TaskStatus::AwaitingMerge, "{text}");
    assert_eq!(
        stored.deliverables.factory_branch_anchor.as_deref(),
        Some(fixture.pushed.as_str()),
        "{}",
        stored.notes
    );
}

#[tokio::test]
async fn cas_44e93_pushed_descendant_still_advances_parked_anchor() {
    let fixture = unpushed_anchor_fixture(TaskStatus::AwaitingMerge, AnchorChoice::Pushed);
    git(fixture.dir.path(), &["push", "-q", "origin", &fixture.branch]);
    let (is_error, text) = close_text(&fixture).await;
    assert_eq!(is_error, Some(true), "{text}");
    assert!(text.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{text}");
    let stored = fixture.store.get(&fixture.task_id).unwrap();
    assert_eq!(
        stored.deliverables.factory_branch_anchor.as_deref(),
        Some(fixture.local.as_str()),
        "{}",
        stored.notes
    );
}

#[tokio::test]
async fn same_tip_repark_wait_answers_committed_cas_b780() {
    let fixture = unpushed_anchor_fixture(TaskStatus::AwaitingMerge, AnchorChoice::Pushed);
    git(fixture.dir.path(), &["reset", "-q", "--hard", &fixture.pushed]);
    let mut task = fixture.store.get(&fixture.task_id).unwrap();
    task.notes = "Additional review evidence at the unchanged delivery tip".into();
    fixture.store.update(&task).unwrap();
    let cycle = task.deliverables.delivery_cycle;
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel();
    lifecycle_race_hook::before_queue_handoff(&task.id, move || {
        let _ = entered_tx.send(());
        let _ = resume_rx.recv();
    });
    let service = fixture.service.clone();
    let sender = service.clone();
    let arguments = serde_json::json!({"action":"close", "id":task.id, "reason":"Review evidence updated"});
    let request = serde_json::from_value(arguments.clone()).unwrap();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    let mut dispatch = tokio::spawn(async move {
        service.call_with_deadline("task", arguments.as_object(),
            std::time::Duration::from_secs(55), async move {
                let result = sender.task(Parameters(request)).await;
                let _ = done_tx.send(());
                result
            }).await
    });
    tokio::select! {
        reached = tokio::time::timeout(std::time::Duration::from_secs(120), entered_rx) => {
            reached.expect("checked re-park must reach the follow-up barrier").unwrap();
        }
        result = &mut dispatch => panic!("close returned before its follow-up barrier: {result:?}"),
    }
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(56)).await;
    let answer = dispatch.await.unwrap().unwrap();
    tokio::time::resume();
    let _ = resume_tx.send(());
    done_rx.await.unwrap();
    fixture.service.tool_work.wait_idle().await;

    assert_eq!(answer.is_error, Some(false));
    let data = answer.structured_content.unwrap();
    assert_eq!(data["mutation_outcome"], "COMMITTED");
    assert_eq!(data["task_id"], task.id);
    let continuation = data["continuation_id"].as_str().unwrap();
    let parked = fixture.store.get(&task.id).unwrap();
    assert_eq!(parked.status, TaskStatus::AwaitingMerge);
    assert_eq!(parked.deliverables.factory_branch_anchor.as_deref(), Some(fixture.pushed.as_str()));
    assert_eq!(parked.deliverables.delivery_cycle, cycle);
    let marker = format!("CLOSE_OUTCOME: continuation={continuation}");
    assert_eq!(parked.notes.matches(&marker).count(), 1);
    assert!(!parked.notes.contains("code=continuation_lost"));
}

/// GH #3030: earlier gates spent the response budget, so the merge check of an
/// unchanged pushed delivery was refused and the worker had to close again.
#[tokio::test]
async fn slow_earlier_gates_do_not_refuse_a_valid_park_cas_847d102b() {
    let fixture = unpushed_anchor_fixture(TaskStatus::InProgress, AnchorChoice::Pushed);
    git(fixture.dir.path(), &["push", "-q", "origin", &fixture.branch]);
    let arguments = serde_json::json!({"action":"close", "id":fixture.task_id, "reason":"Delivered"});
    let request = serde_json::from_value(arguments.clone()).unwrap();
    let sender = fixture.service.clone();
    let budget = std::time::Duration::from_millis(20);
    let answer = fixture.service.call_with_deadline("task", arguments.as_object(), budget, async move {
        tokio::time::sleep(budget * 5).await;
        sender.task(Parameters(request)).await
    }).await.unwrap();
    assert_eq!(answer.structured_content.unwrap()["mutation_outcome"], "IN_PROGRESS");
    fixture.service.tool_work.wait_idle().await;

    let parked = fixture.store.get(&fixture.task_id).unwrap();
    assert_eq!(parked.status, TaskStatus::AwaitingMerge, "{}", parked.notes);
    assert_eq!(parked.deliverables.factory_branch_anchor.as_deref(), Some(fixture.local.as_str()));
}

#[tokio::test(flavor = "multi_thread")]
async fn routed_park_evidence_reaches_the_peer_reviewer_cas_e571() {
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let server = MockServer::start().await;
    let mut fixture = unpushed_anchor_fixture(TaskStatus::InProgress, AnchorChoice::Pushed);
    git(fixture.dir.path(), &["push", "-q", "origin", &fixture.branch]);
    let root = fixture.dir.path().join(".cas");
    std::fs::write(root.join("cloud.json"),
        serde_json::json!({"endpoint": server.uri(), "token": "test-token"}).to_string()).unwrap();
    let mut task = fixture.store.get(&fixture.task_id).unwrap();
    task.notes = format!(
        "BUILD_ROUTE: {}",
        serde_json::json!({"key": "build-route:p:cas-anchor", "source_machine_id": "routing-peer",
            "sender_agent_id": "s", "recipient_agent_id": "r", "recipient": "w@here",
            "free_slots": 1, "load_per_cpu": null}),
    );
    fixture.store.update(&task).unwrap();
    let worker_evidence =
        crate::mcp::tools::core::task::lifecycle::qa_evidence_gate::task_evidence_dir(&root, &task).unwrap();
    let ledger = crate::qa_ledger::scaffold(&task, &[], &fixture.local).into_bytes();
    let evidence: [(&str, Vec<u8>); 4] = [
        ("LEDGER.md", ledger),
        ("qa/bundle.json", br#"{"captures":["shot.png"]}"#.to_vec()),
        ("qa/captures/shot.png", b"\x89PNG capture".to_vec()),
        ("qa/captures/empty.log", Vec::new()),
    ];
    for (index, (name, bytes)) in evidence.iter().enumerate() {
        let file = worker_evidence.join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, bytes).unwrap();
        if bytes.is_empty() {
            continue;
        }
        let leaf = std::path::Path::new(name).file_name().unwrap().to_str().unwrap();
        let blob = format!("{}/blob/{index}", server.uri());
        Mock::given(method("POST")).and(path("/api/artifacts/begin"))
            .and(body_partial_json(serde_json::json!({"name": leaf})))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "artifact_id": format!("cloud-{index}"), "upload_url": blob, "required_headers": {}})))
            .expect(1).mount(&server).await;
        Mock::given(method("PUT")).and(path(format!("/blob/{index}")))
            .respond_with(ResponseTemplate::new(200)).expect(1).mount(&server).await;
        Mock::given(method("POST")).and(path(format!("/api/artifacts/cloud-{index}/complete")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"url": null})))
            .expect(1).mount(&server).await;
    }

    let (is_error, text) = close_text(&fixture).await;
    assert_eq!(is_error, Some(true), "{text}");
    assert!(text.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{text}");
    let mut parked = fixture.store.get(&fixture.task_id).unwrap();
    assert_eq!(parked.status, TaskStatus::AwaitingMerge, "{}", parked.notes);

    // The routing machine holds only the synced task row, targeting its
    // own fixture checkout.
    parked.deliverables.work_target = None;
    let reviewer = crate::artifacts::proof::PeerReviewer::new(&server.uri(), parked);
    let reviewer_evidence = reviewer.evidence_dir();
    fixture._env.set("CAS_ROOT", &reviewer.root);
    fixture._env.set("CAS_AGENT_ROLE", "supervisor");
    let reviewer = std::sync::Arc::new(reviewer);
    let attempt = |reviewer: std::sync::Arc<crate::artifacts::proof::PeerReviewer>| {
        tokio::task::spawn_blocking(move || reviewer.attempt())
    };
    let refusal = attempt(reviewer.clone()).await.unwrap().unwrap_err();
    assert!(refusal.contains(&worker_evidence.display().to_string())
        && refusal.contains(&reviewer_evidence.display().to_string()), "{refusal}");

    for (index, (_, bytes)) in evidence.iter().enumerate().filter(|(_, (_, bytes))| !bytes.is_empty()) {
        let blob = format!("{}/blob/{index}", server.uri());
        Mock::given(method("GET")).and(path(format!("/api/artifacts/cloud-{index}/url")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "artifact_id": format!("cloud-{index}"), "url": blob, "size_bytes": bytes.len()})))
            .mount(&server).await;
        Mock::given(method("GET")).and(path(format!("/blob/{index}")))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes.clone()))
            .mount(&server).await;
    }
    attempt(reviewer.clone()).await.unwrap().expect("review dispatches once the bytes arrive");
    for (name, bytes) in &evidence {
        assert_eq!(&std::fs::read(reviewer_evidence.join(name)).unwrap(), bytes, "{name}");
    }
}

#[tokio::test]
async fn cas_b0a5_park_replaces_orphaned_anchor_with_pushed_amended_tip() {
    for status in [TaskStatus::InProgress, TaskStatus::AwaitingMerge] {
        let fixture = unpushed_anchor_fixture(status, AnchorChoice::Local);
        let repo = fixture.dir.path();
        let orphaned_anchor = fixture.local.clone();
        git(
            repo,
            &["commit", "--amend", "-q", "-m", "fix: amended after commit hook"],
        );
        let pushed_tip = rev_parse_local(repo, &fixture.branch);
        assert_ne!(
            pushed_tip, orphaned_anchor,
            "amend must rewrite the recorded commit"
        );
        git(repo, &["push", "-q", "--force", "origin", &fixture.branch]);
        git(repo, &["fetch", "-q", "origin"]);
        let remote = format!("origin/{}", fixture.branch);
        assert_eq!(rev_parse_local(repo, &remote), pushed_tip);
        assert!(!git_commit_is_ancestor(repo, &orphaned_anchor, &remote));
        let refs = git_command(
            repo,
            &[
                "for-each-ref",
                "--format=%(refname)",
                "--contains",
                &orphaned_anchor,
            ],
        )
        .output()
        .unwrap();
        assert!(refs.status.success());
        assert!(
            String::from_utf8_lossy(&refs.stdout).trim().is_empty(),
            "the pre-amend anchor must not be reachable from any ref"
        );

        let (is_error, text) = close_text(&fixture).await;
        assert_eq!(is_error, Some(true), "{text}");
        assert!(text.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{text}");
        let stored = fixture.store.get(&fixture.task_id).unwrap();
        assert_eq!(stored.status, TaskStatus::AwaitingMerge, "{text}");
        assert_eq!(
            stored.deliverables.factory_branch_anchor.as_deref(),
            Some(pushed_tip.as_str()),
            "status {status:?}: {}",
            stored.notes
        );
    }
}
