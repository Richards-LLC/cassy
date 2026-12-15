//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/merge_state_gate_tests/park.rs` that need the `cas` application.

use cas_types::{Rule, TaskStatus};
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
async fn close_parks_rule_198_sites_without_source_markers_cas_ec75() {
    let fixture = unpushed_anchor_fixture(TaskStatus::InProgress, AnchorChoice::Pushed);
    let root = fixture.dir.path();
    let rules = crate::store::open_rule_store(&root.join(".cas")).unwrap();
    rules.init().unwrap();
    let scope = "Do not add comments in source or tests";
    let mut rule = Rule::new("rule-198".into(), scope.into());
    rule.stakeholder = Some(cas_types::StakeholderAttribution {
        approval: None,
        name: "Operator".into(),
        quote: scope.into(),
        scope: scope.into(),
    });
    rules.add(&rule).unwrap();
    std::fs::write(root.join("delivery.rs"), "fn send() {}\n").unwrap();
    std::fs::write(root.join("delivery_test.rs"), "fn test_send() {}\n").unwrap();
    git(root, &["add", "delivery.rs", "delivery_test.rs"]);
    git(root, &["commit", "-q", "-m", "fix(cas-anchor): rule-driven sites"]);
    git(root, &["push", "-q", "origin", &fixture.branch]);
    let test_site = serde_json::json!({
        "rule_id": rule.id, "path": "delivery_test.rs", "anchor": "fn test_send() {}",
    });
    let brief_sites = serde_json::json!([{
        "rule_id": rule.id, "path": "delivery.rs", "anchor": "fn send() {}", "scope": scope,
    }, test_site]);
    let mut task = fixture.store.get(&fixture.task_id).unwrap();
    task.description = "Apply rule-198 to the send path and its test.".into();
    task.notes = format!("[2026-11-30 12:00] 📌 SPAWN BRIEF Apply rule-198.\nRule-driven sites: {brief_sites}");
    fixture.store.update(&task).unwrap();

    for (recorded_scope, accepted) in [(None, false), (Some("All code and documentation"), false), (Some(scope), true)] {
        let reason = recorded_scope.map_or_else(|| "ready".into(), |recorded_scope| {
            let mut site = test_site.clone();
            site["scope"] = recorded_scope.into();
            format!("ready\nRule-driven sites: [{}]", site)
        });
        let response = fixture.service.task(Parameters(serde_json::from_value(serde_json::json!({
            "action":"close", "id":fixture.task_id, "reason":reason,
        })).unwrap())).await.unwrap();
        let text = response.content.iter().filter_map(|item| match item {
            rmcp::model::ContentBlock::Text(text) => Some(text.text.as_str()), _ => None,
        }).collect::<Vec<_>>().join("\n");
        let stored = fixture.store.get(&fixture.task_id).unwrap();
        assert_eq!(!crate::gates::codes_in(&text).contains(&"G-48"), accepted, "{text}");
        if accepted {
            assert_eq!(stored.status, TaskStatus::AwaitingMerge, "{text}");
            assert_eq!(stored.deliverables.parked_close_reason.as_deref(), Some(reason.as_str()));
        } else {
            assert_eq!(stored.status, TaskStatus::InProgress, "{text}");
        }
    }
}

/// cas-d8295: only stakeholder rules make a citation rule-driven, and a
/// bulleted declaration is enforced rather than skipped.
#[tokio::test]
async fn rule_gate_ignores_process_rules_and_enforces_bulleted_sites_cas_d8295() {
    let fixture = unpushed_anchor_fixture(TaskStatus::InProgress, AnchorChoice::Pushed);
    let root = fixture.dir.path();
    let rules = crate::store::open_rule_store(&root.join(".cas")).unwrap();
    rules.init().unwrap();
    rules.add(&Rule::new("rule-176".into(), "Release flow: one cycle".into())).unwrap();
    for (id, scope, paths) in [
        ("rule-177", "Only the SMS send path", ""),
        ("rule-178", "Open the PR to develop", ""),
        ("rule-179", "Only the SMS send path", "**/*.rs"),
    ] {
        let mut rule = Rule::new(id.into(), scope.into());
        rule.paths = paths.into();
        rule.stakeholder = Some(cas_types::StakeholderAttribution {
            approval: None,
            name: "Ben".into(), quote: scope.into(), scope: scope.into(),
        });
        rules.add(&rule).unwrap();
    }
    std::fs::write(root.join("delivery_test.rs"), "fn test_send() {}\n").unwrap();
    git(root, &["add", "delivery_test.rs"]);
    git(root, &["commit", "-q", "-m", "fix(cas-anchor): rule-driven sites"]);
    git(root, &["push", "-q", "origin", &fixture.branch]);
    let bulleted = concat!(
        "Apply rule-177.\n- Rule-driven sites: [",
        "{\"rule_id\":\"rule-177\",\"path\":\"delivery_test.rs\",\"anchor\":\"fn stale_test() {}\",\"scope\":\"Only the SMS send path\"}]"
    );
    // A refused close stays open, so the parking process-rule case runs last.
    for (description, brief, refused) in [
        ("Apply rule-177.", bulleted, true),
        ("Repair the queue.", "Apply rule-179 to the SMS send path.", true),
        ("Repair the queue (one cycle, rule-176).", "Open the PR to develop (rule-178).", false),
    ] {
        let mut task = fixture.store.get(&fixture.task_id).unwrap();
        task.description = description.into();
        task.notes = format!("[2026-11-03 12:00] 📌 SPAWN BRIEF {brief}");
        fixture.store.update(&task).unwrap();
        let (_, text) = close_text(&fixture).await;
        assert_eq!(crate::gates::codes_in(&text).contains(&"G-48"), refused, "{text}");
        let expected = if refused { TaskStatus::InProgress } else { TaskStatus::AwaitingMerge };
        assert_eq!(fixture.store.get(&fixture.task_id).unwrap().status, expected, "{text}");
    }
}

// cas-44e93 AC2: once an unpushed anchor was recorded, re-closing from
// the pushed tip moves the anchor there; no request_changes needed.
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

// cas-44e93 AC3: a pushed descendant of a pushed anchor still advances.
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

/// GH #2097: checked evidence-only retries at the same durable tip must
/// report COMMITTED while their remaining close work is still held.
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

/// cas-e571 (the cas-0fc56 incident): a build routed here from another
/// machine parks, and that machine's pre-merge review finds its whole
/// evidence tree (the ledger, nested qa/ captures and empty files)
/// byte-identical where its verifier reads. Before the bytes can be
/// fetched, the review refuses loudly, naming both evidence directories.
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

/// cas-b0a5: an amended commit hook anchor is now unreachable, while the
/// replacement task tip is pushed. Both a first park and a re-close must
/// bind to that pushed tip instead of preserving the orphaned SHA.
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
