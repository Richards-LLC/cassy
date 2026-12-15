use super::*;

/// cas-44e93: a per-task factory branch pushed once (`pushed`), with a
/// local-only child commit (`local`) checked out — the cas-e460 shape.
struct UnpushedAnchorFixture {
    _env: TestEnvGuard,
    dir: TempDir,
    _bare: TempDir,
    store: std::sync::Arc<dyn cas_store::TaskStore>,
    service: crate::mcp::CasService,
    task_id: String,
    branch: String,
    pushed: String,
    local: String,
}

fn unpushed_anchor_fixture(status: TaskStatus, recorded_anchor: AnchorChoice) -> UnpushedAnchorFixture {
    use cas_types::{Agent, AgentRole, WorkTarget};

    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "worker");
    let dir = init_factory_repo("anchor-worker");
    let p = dir.path();
    let bare = tempfile::tempdir().unwrap();
    git(bare.path(), &["init", "-q", "--bare"]);
    git(p, &["remote", "add", "origin", bare.path().to_str().unwrap()]);
    git(p, &["push", "-q", "origin", "main"]);
    let task_id = "cas-anchor".to_string();
    let branch = format!("factory/anchor-worker-{task_id}");
    git(p, &["checkout", "-q", "-b", &branch]);
    std::fs::write(p.join("delivery.rs"), "// cas-anchor delivery\n").unwrap();
    git(p, &["add", "delivery.rs"]);
    git(p, &["commit", "-q", "-m", "fix(cas-anchor): delivery"]);
    git(p, &["push", "-q", "origin", &branch]);
    let pushed = rev_parse_local(p, &branch);
    std::fs::write(p.join("delivery.rs"), "// cas-anchor delivery, local follow-up\n").unwrap();
    git(p, &["commit", "-q", "-am", "fix(cas-anchor): local follow-up"]);
    let local = rev_parse_local(p, &branch);
    let root = p.join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("config.toml"),
        "[project]\ncanonical_id = \"cas-anchor-fixture\"\n[verification]\nenabled = false\n",
    )
    .unwrap();
    env.set("CAS_ROOT", &root);
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    let core = CasCore::with_daemon(root, None, None);
    let store = core.open_task_store().unwrap();
    store.init().unwrap();
    let agents = core.open_agent_store().unwrap();
    agents.init().unwrap();
    agents
        .register(&Agent::new_with_role(
            "anchor-worker-id".into(),
            "anchor-worker".into(),
            AgentRole::Worker,
        ))
        .unwrap();
    core.set_agent_id_for_testing("anchor-worker-id".into());
    let mut task = Task::new(task_id.clone(), "Anchor delivery".into());
    task.status = status;
    task.task_type = TaskType::Bug;
    task.assignee = Some("anchor-worker".into());
    task.risk = vec![TaskRisk::None];
    task.deliverables.factory_branch_anchor = Some(match recorded_anchor {
        AnchorChoice::Pushed => pushed.clone(),
        AnchorChoice::Local => local.clone(),
    });
    task.deliverables.parked_branch = Some(branch.clone());
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:cas-anchor-fixture".into(),
        target_branch: "main".into(),
    });
    store.add(&task).unwrap();
    UnpushedAnchorFixture {
        _env: env,
        dir,
        _bare: bare,
        store,
        service: crate::mcp::CasService::new(core, None),
        task_id,
        branch,
        pushed,
        local,
    }
}

#[derive(Clone, Copy)]
enum AnchorChoice {
    Pushed,
    Local,
}

async fn close_text(fixture: &UnpushedAnchorFixture) -> (Option<bool>, String) {
    let response = fixture
        .service
        .task(Parameters(
            serde_json::from_value(serde_json::json!({
                "action": "close",
                "id": fixture.task_id,
                "reason": "ready for review",
            }))
            .unwrap(),
        ))
        .await
        .unwrap();
    let text = response
        .content
        .iter()
        .filter_map(|content| match content {
            rmcp::model::ContentBlock::Text(text) => Some(text.text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    (response.is_error, text)
}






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

// cas-44e93 AC1: cas-e460 closed with a local-only child of its pushed
// tip checked out and parked that commit, which origin never had.
#[tokio::test]
async fn cas_44e93_close_refuses_local_only_tip_naming_pushed_tip() {
    let fixture = unpushed_anchor_fixture(TaskStatus::InProgress, AnchorChoice::Pushed);
    assert!(!git_commit_is_ancestor(
        fixture.dir.path(),
        &fixture.local,
        &format!("origin/{}", fixture.branch)
    ));
    let (is_error, text) = close_text(&fixture).await;
    assert_eq!(is_error, Some(true), "{text}");
    assert!(text.contains(&fixture.pushed), "refusal must name the pushed tip: {text}");
    let stored = fixture.store.get(&fixture.task_id).unwrap();
    assert_ne!(stored.status, TaskStatus::AwaitingMerge, "{text}");
    assert_ne!(
        stored.deliverables.factory_branch_anchor.as_deref(),
        Some(fixture.local.as_str()),
        "a commit origin does not have must never become the delivery anchor"
    );
}

// cas-176e (GH #2136): a branch origin never had parks nothing, and the
// refusal names the push that creates it.
#[tokio::test]
async fn cas_176e_close_refuses_never_pushed_branch_naming_push() {
    let fixture = unpushed_anchor_fixture(TaskStatus::InProgress, AnchorChoice::Pushed);
    let p = fixture.dir.path();
    git(p, &["push", "-q", "origin", "--delete", &fixture.branch]);
    git(p, &["update-ref", "-d", &format!("refs/remotes/origin/{}", fixture.branch)]);
    let (is_error, text) = close_text(&fixture).await;
    assert_eq!(is_error, Some(true), "{text}");
    assert!(text.contains(&format!("push -u origin {}", fixture.branch)), "{text}");
    let stored = fixture.store.get(&fixture.task_id).unwrap();
    assert_ne!(stored.status, TaskStatus::AwaitingMerge, "{text}");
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

#[tokio::test]
async fn ordinary_reopen_keeps_unreviewed_merge_request_actionable_cas_1cc7() {
    use crate::prompt_revalidation::{
        MergeRequestDecision, MergeRequestDelivery, MergeRequestEnvelope,
        merge_request_delivery_decision,
    };
    use cas_store::TaskStore;
    use cas_types::{Agent, AgentRole};

    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    let dir = TempDir::new().unwrap();
    let core = CasCore::with_daemon(dir.path().to_path_buf(), None, None);
    let store = core.open_task_store().unwrap();
    store.init().unwrap();
    let agents = core.open_agent_store().unwrap();
    agents.init().unwrap();
    agents
        .register(&Agent::new_with_role(
            "reopen-supervisor".into(),
            "supervisor".into(),
            AgentRole::Supervisor,
        ))
        .unwrap();
    core.set_agent_id_for_testing("reopen-supervisor".into());
    let mut task = Task::new("cas-unreviewed".into(), "Premature close recovery".into());
    task.status = TaskStatus::Closed;
    task.assignee = Some("worker".into());
    let tip = "4".repeat(40);
    task.deliverables.factory_branch_anchor = Some(tip.clone());
    task.deliverables.historical_factory_branch_anchors = vec!["2".repeat(40)];
    store.add(&task).unwrap();
    core.cas_task_reopen(Parameters(TaskReopenRequest {
        id: task.id.clone(),
        reason: Some("This unmerged tip has never been reviewed".into()),
    }))
    .await
    .unwrap();
    let reopened = store.get(&task.id).unwrap();
    let envelope = MergeRequestEnvelope {
        task_id: task.id,
        branch_tip: tip,
        target_branch: "epic/new-target".into(),
        target_branch_tip: "b".repeat(40),
        anchor_tip: None,
        commits_not_on_target_base: 8,
        pr_number: None,
        source_freshness_unavailable: None,
    };
    assert_eq!(
        merge_request_delivery_decision(
            Some(&reopened),
            &envelope,
            &MergeRequestDecision::Pending {
                target_tip: envelope.target_branch_tip.clone()
            }
        ),
        MergeRequestDelivery::Deliver
    );
    // A later actual review rejection of that same recovered tip must
    // now suppress it, and the disposition must survive the store roundtrip.
    let mut reviewed = reopened.clone();
    reviewed.status = TaskStatus::AwaitingMerge;
    reviewed.deliverables.factory_branch_anchor = Some(envelope.branch_tip.clone());
    store.update(&reviewed).unwrap();
    cas_store::request_changes_for_parked_delivery(
        dir.path(),
        &reviewed.id,
        "reopen-supervisor",
        "Reviewed delivery needs corrective work",
    )
    .unwrap();
    let reviewed = store.get(&reviewed.id).unwrap();
    assert_eq!(
        merge_request_delivery_decision(
            Some(&reviewed),
            &envelope,
            &MergeRequestDecision::Unverifiable
        ),
        MergeRequestDelivery::SuppressRequestChanges {
            status: TaskStatus::Open
        }
    );
    let mut declined = envelope;
    declined.branch_tip = "2".repeat(40);
    assert_eq!(
        merge_request_delivery_decision(
            Some(&reopened),
            &declined,
            &MergeRequestDecision::Unverifiable
        ),
        MergeRequestDelivery::SuppressRequestChanges {
            status: TaskStatus::Open
        }
    );
}

#[test]
fn remote_only_target_needs_known_integration_cas_1cc7() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let bare = tempfile::tempdir().unwrap();
    git(bare.path(), &["init", "-q", "--bare"]);
    git(
        p,
        &["remote", "add", "origin", bare.path().to_str().unwrap()],
    );
    git(p, &["push", "-q", "origin", "main:epic/remote-only"]);
    std::fs::write(p.join("delivery.rs"), "// cas-test1\n").unwrap();
    git(p, &["add", "delivery.rs"]);
    git(p, &["commit", "-q", "-m", "fix(cas-test1): delivery"]);
    let task = worker_task("worker");
    let request = base_req(&task.id);
    assert!(matches!(
        run_factory_branch_merge_gate(&task, &request, "epic/remote-only", p),
        MergeStateGateOutcome::Reject(_)
    ));
    git(p, &["push", "-q", "origin", "HEAD:epic/remote-only"]);
    assert!(matches!(
        run_factory_branch_merge_gate(&task, &request, "epic/remote-only", p),
        MergeStateGateOutcome::Proceed
    ));
    assert!(matches!(
        run_factory_branch_merge_gate(&task, &request, "epic/missing-target", p),
        MergeStateGateOutcome::Unresolved(_)
    ));
}

/// The serving 3.56 shape used this legacy counter as merge evidence.
/// A missing local epic is Unknown, never an integrated delivery.
#[test]
#[should_panic(expected = "legacy missing-ref count allowed an unmerged delivery")]
fn cas_4d67_old_merge_count_shape_failure_control() {
    let dir = init_factory_repo("worker");
    let repo = dir.path();
    let bare = tempfile::tempdir().unwrap();
    git(bare.path(), &["init", "-q", "--bare"]);
    git(repo, &["remote", "add", "origin", bare.path().to_str().unwrap()]);
    git(repo, &["push", "-q", "origin", "main:epic/remote-only"]);
    std::fs::write(repo.join("delivery.rs"), "pub fn delivery() {}\n").unwrap();
    git(repo, &["add", "delivery.rs"]);
    git(repo, &["commit", "-q", "-m", "fix(cas-test1): delivery"]);
    assert!(matches!(known_unmerged_factory_commits(repo, "factory/worker", "origin/epic/remote-only"),
        KnownUnmergedCount::KnownPositive(1)));
    let legacy_count = count_unmerged_factory_commits(repo, "factory/worker", "epic/remote-only");
    assert!(legacy_count > 0, "legacy missing-ref count allowed an unmerged delivery");
}

fn close_relay_fixture_cas_3a82(
    root: &std::path::Path,
) -> (CasCore, cas_store::SqliteTaskStore, cas_store::SqliteSupervisorQueueStore, Task) {
    use cas_store::{AgentStore, PromptQueueStore, SupervisorQueueStore, TaskStore};
    use cas_types::{Agent, AgentRole};

    let agents = cas_store::SqliteAgentStore::open(root).unwrap();
    agents.init().unwrap();
    for (id, name, role) in [
        ("relay-supervisor-id", "relay-supervisor", AgentRole::Supervisor),
        ("relay-worker-id", "relay-worker", AgentRole::Worker),
    ] {
        let mut agent = Agent::new_with_role(id.into(), name.into(), role);
        agent.factory_session = Some("relay-fixture-session".into());
        agents.register(&agent).unwrap();
    }
    let queue = cas_store::SqliteSupervisorQueueStore::open(root).unwrap();
    queue.init().unwrap();
    cas_store::SqlitePromptQueueStore::open(root).unwrap().init().unwrap();
    let tasks = cas_store::SqliteTaskStore::open(root).unwrap();
    tasks.init().unwrap();
    let mut task = Task::new("cas-3a82-fixture".into(), "Single park relay".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some("relay-worker".into());
    tasks.add(&task).unwrap();
    let core = CasCore::with_daemon(root.to_path_buf(), None, None);
    core.set_agent_id_for_testing("relay-worker-id".into());
    (core, tasks, queue, task)
}

#[test]
fn parked_anchor_advance_replaces_completion_wakes_cas_f16b() {
    use cas_store::{PromptQueueStore, ReminderStatus, ReminderTriggerType, TaskStore};
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "relay-fixture-session");
    let dir = TempDir::new().unwrap();
    let repo = dir.path();
    std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
    std::fs::write(repo.join(".github/workflows/ci.yml"), "name: CI\non: push\n").unwrap();
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["commit", "--allow-empty", "-qm", "base"]);
    let root = repo.join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id = \"fixture\"\n").unwrap();
    let (core, tasks, _, mut task) = close_relay_fixture_cas_3a82(&root);
    let branch = crate::factory_isolation::worker_task_branch("relay-worker", &task.id);
    git(repo, &["checkout", "-qb", &branch]);
    let first = commit_local(repo, "delivery.rs", "first delivery");
    let origin = dir.path().join("origin.git");
    git(repo, &["init", "--bare", "-q", origin.to_str().unwrap()]);
    git(repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(repo, &["push", "-q", "origin", "main", &branch]);
    task.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:fixture".into(), target_branch: "main".into(),
    });
    tasks.update(&task).unwrap();
    task = tasks.get(&task.id).unwrap();
    core.park_task_awaiting_merge(&tasks, &task, &task, &task, "MERGE REQUIRED", "delivery ready",
        Some(first.clone()), false, Some(branch.clone()), None, ParkSource::Delivery).unwrap();
    let parked = tasks.get(&task.id).unwrap();
    assert_eq!(parked.deliverables.published_delivery.as_ref().unwrap().commit, first);
    let reminders = crate::store::open_reminder_store(&root).unwrap();
    assert_eq!(reminders.list_all_pending().unwrap().len(), 2);
    let manual = reminders.create_with_scope("relay-supervisor-id", None, "manual old-SHA watch",
        ReminderTriggerType::Event, None, Some("ci_completed"),
        Some(&serde_json::json!({"sha": first, "workflow":"Release"})), 0,
        Some("relay-fixture-session"), None, true, Some(&task.id)).unwrap();
    let next = commit_local(repo, "correction.rs", &format!("fix({}): review correction", task.id));
    core.advance_awaiting_merge_anchor(&tasks, &parked, repo, "main", Some(&next)).unwrap();
    assert_eq!(tasks.get(&task.id).unwrap().deliverables.factory_branch_anchor.as_deref(), Some(first.as_str()));
    git(repo, &["push", "-q", "origin", &branch]);
    core.advance_awaiting_merge_anchor(&tasks, &parked, repo, "main", Some(&next)).unwrap();
    let advanced = tasks.get(&task.id).unwrap();
    assert_eq!(advanced.deliverables.factory_branch_anchor.as_deref(), Some(next.as_str()));
    assert_eq!(advanced.deliverables.published_delivery.as_ref().unwrap().commit, next);
    let history = reminders.list_for_task(&task.id).unwrap();
    let automatic: Vec<_> = history.iter().filter(|row| row.trigger_filter.as_ref()
        .is_some_and(|filter| filter["delivery_wake"] == true)).collect();
    assert_eq!(automatic.iter().filter(|row| row.status == ReminderStatus::Pending
        && row.trigger_filter.as_ref().and_then(|filter| filter.get("sha").or_else(|| filter.get("commit")))
            == Some(&serde_json::Value::String(next.clone()))).count(), 2);
    assert_eq!(automatic.iter().filter(|row| row.status == ReminderStatus::Cancelled).count(), 2);
    assert_eq!(history.iter().find(|row| row.id == manual).unwrap().status, ReminderStatus::Pending);
    core.advance_awaiting_merge_anchor(&tasks, &advanced, repo, "main", Some(&next)).unwrap();
    assert_eq!(reminders.list_for_task(&task.id).unwrap().len(), history.len());
    crate::mcp::host::task_tests::sweep_progress(&root, "relay-fixture-session", chrono::Utc::now());
    let prompts = cas_store::SqlitePromptQueueStore::open(&root).unwrap().peek_all(20).unwrap();
    assert!(prompts.iter().all(|row| !row.source.starts_with(&format!("lifecycle-wake:{}:", crate::factory_delivery_wake::MISSING_WAKE))));
    // A failed eligibility fetch cannot advance even when a cached ref names the continuation.
    let unknown = commit_local(repo, "unknown.rs", &format!("fix({}): unknown publication", task.id));
    git(repo, &["update-ref", &format!("refs/remotes/origin/{branch}"), &unknown]);
    git(repo, &["remote", "set-url", "origin", repo.join("missing-origin.git").to_str().unwrap()]);
    core.advance_awaiting_merge_anchor(&tasks, &advanced, repo, "main", Some(&unknown)).unwrap();
    let mut local = tasks.get(&task.id).unwrap();
    assert_eq!(local.deliverables.factory_branch_anchor.as_deref(), Some(next.as_str()));
    assert_eq!(local.deliverables.published_delivery.as_ref().unwrap().commit, next);
    local.delivery_mode = cas_types::DeliveryMode::LocalMerge;
    tasks.update(&local).unwrap();
    let local = tasks.get(&task.id).unwrap();
    let local_tip = commit_local(repo, "local.rs", &format!("fix({}): local-only continuation", task.id));
    core.advance_awaiting_merge_anchor(&tasks, &local, repo, "main", Some(&local_tip)).unwrap();
    let local = tasks.get(&task.id).unwrap();
    assert_eq!(local.deliverables.factory_branch_anchor.as_deref(), Some(local_tip.as_str()));
    assert!(local.deliverables.published_delivery.is_none());
}

/// GH #2332: cas-179d, moved with `transfer adopt_branch`, was answered
/// with DELIVERY_WAKE_MISSING on its first park. Its wakes were armed,
/// 0.6 s after the park committed; a watchdog sweep in that window saw an
/// awaiting-merge delivery with no wake yet. A park is observable only
/// once its own arming has had time to finish.
#[test]
fn adopted_park_arms_its_wakes_and_no_sweep_calls_them_missing_gh2332() {
    use cas_store::{AgentStore, PromptQueueStore, ReminderStatus, TaskStore};
    use cas_types::{Agent, AgentRole};
    const SESSION: &str = "relay-fixture-session";
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", SESSION);
    let dir = TempDir::new().unwrap();
    let repo = dir.path();
    std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
    std::fs::write(repo.join(".github/workflows/ci.yml"), "name: CI\non: push\n").unwrap();
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["commit", "--allow-empty", "-qm", "base"]);
    let root = repo.join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    let (core, tasks, _, mut task) = close_relay_fixture_cas_3a82(&root);
    let branch = crate::factory_isolation::worker_task_branch("relay-worker", &task.id);
    git(repo, &["checkout", "-qb", &branch]);
    let first = commit_local(repo, "delivery.rs", "first delivery");
    let origin = dir.path().join("origin.git");
    git(repo, &["init", "--bare", "-q", origin.to_str().unwrap()]);
    git(repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(repo, &["push", "-q", "origin", "main", &branch]);
    task.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:fixture".into(), target_branch: "main".into(),
    });
    tasks.update(&task).unwrap();
    task = tasks.get(&task.id).unwrap();
    core.park_task_awaiting_merge(&tasks, &task, &task, &task, "MERGE REQUIRED", "delivery ready",
        Some(first.clone()), false, Some(branch.clone()), None, ParkSource::Delivery).unwrap();
    // `transfer adopt_branch` hands the parked lane to another worker.
    let mut adopter = Agent::new_with_role("adopter-id".into(), "adopter".into(), AgentRole::Worker);
    adopter.factory_session = Some(SESSION.into());
    crate::store::open_agent_store(&root).unwrap().register(&adopter).unwrap();
    let mut task = tasks.get(&task.id).unwrap();
    task.status = TaskStatus::InProgress;
    task.assignee = Some("adopter".into());
    task.deliverables.record_handoff_branch("factory/relay-worker");
    task.deliverables.parked_branch = Some(branch.clone());
    task.deliverables.mint_or_append(&first);
    tasks.update(&task).unwrap();
    let task = tasks.get(&task.id).unwrap();
    let second = commit_local(repo, "adopted.rs", "adopted correction");
    git(repo, &["push", "-q", "origin", &branch]);
    core.set_agent_id_for_testing("adopter-id".into());
    // The watchdog samples between the park's commit and its arming.
    let hook_root = root.clone();
    crate::mcp::tools::core::task::lifecycle::close_ops::lifecycle_race_hook::after_park(&task.id, move || {
        crate::mcp::host::task_tests::sweep_progress(&hook_root, SESSION, chrono::Utc::now());
    });
    core.park_task_awaiting_merge(&tasks, &task, &task, &task, "MERGE REQUIRED", "delivery ready",
        Some(second.clone()), false, Some(branch.clone()), None, ParkSource::Delivery).unwrap();
    let reminders = crate::store::open_reminder_store(&root).unwrap();
    let armed = reminders.list_for_task(&task.id).unwrap().into_iter().filter(|row| row.status == ReminderStatus::Pending
        && row.trigger_filter.as_ref().and_then(|filter| filter.get("sha").or_else(|| filter.get("commit")))
            == Some(&serde_json::Value::String(second.clone()))).count();
    assert_eq!(armed, 2, "the adopted park arms both wakes for its own SHA");
    let prompts = cas_store::SqlitePromptQueueStore::open(&root).unwrap().peek_all(20).unwrap();
    assert!(prompts.iter().all(|row| !row.source.starts_with(&format!("lifecycle-wake:{}:", crate::factory_delivery_wake::MISSING_WAKE))),
        "a sweep inside the arming window reported a wake that was about to exist: {prompts:?}");
}

#[test]
fn park_with_epic_inherited_target_arms_completion_wakes_cas_f16b() {
    use cas_store::TaskStore;
    let _env = TestEnvGuard::temp_home();
    for (branch, binding, expected) in [
        (Some("epic/inherited"), Some("main"), "epic/inherited"),
        (None, Some("staging"), "staging"),
        (Some("epic/legacy"), None, "epic/legacy"),
    ] {
        let dir = TempDir::new().unwrap();
        let repo = dir.path();
        std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
        std::fs::write(repo.join(".github/workflows/ci.yml"), "name: CI\non: push\n").unwrap();
        git(repo, &["init", "-q", "-b", "main"]);
        git(repo, &["commit", "--allow-empty", "-qm", "delivery"]);
        let tip = rev_parse_local(repo, "HEAD");
        let root = repo.join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        let (core, tasks, _, task) = close_relay_fixture_cas_3a82(&root);
        let mut epic = Task::new("cas-f16b-parent".into(), "Inherited delivery target".into());
        epic.task_type = TaskType::Epic;
        epic.branch = branch.map(str::to_string);
        epic.deliverables.work_target = binding.map(|target| cas_types::WorkTarget {
            repo_selector: "project:fixture".into(), target_branch: target.into(),
        });
        tasks.add(&epic).unwrap();
        tasks.add_dependency(&cas_types::Dependency::new(task.id.clone(), epic.id,
            cas_types::DependencyType::ParentChild)).unwrap();
        assert!(task.deliverables.work_target.is_none() && task.branch.is_none());
        core.park_task_awaiting_merge(&tasks, &task, &task, &task, "MERGE REQUIRED", "delivery ready",
            Some(tip.clone()), false, Some("factory/relay-worker".into()), None, ParkSource::Delivery).unwrap();
        let watches = crate::store::open_reminder_store(&root).unwrap().list_all_pending().unwrap();
        assert_eq!(watches.len(), 2, "{expected}");
        assert!(watches.iter().all(|row| row.owner_id == "relay-supervisor-id" && row.target_id == "relay-supervisor-id"));
        assert!(watches.iter().any(|row| row.trigger_event.as_deref() == Some("branch_contained_in")
            && row.trigger_filter.as_ref().unwrap()["target_branch"] == expected
            && row.trigger_filter.as_ref().unwrap()["commit"] == tip));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn ct2_p1_park_sends_one_relay_after_upkeep_notes() {
    use cas_store::{PromptQueueStore, SupervisorQueueStore, TaskStore};

    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "relay-fixture-session");
    for final_append in [false, true] {
        let dir = TempDir::new().unwrap();
        let repo = dir.path().join("project");
        std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
        std::fs::write(repo.join(".github/workflows/ci.yml"), "name: CI\non: push\n").unwrap();
        let root = repo.join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("config.toml"), "[project]\ncanonical_id = \"fixture\"\n").unwrap();
        let (core, tasks, queue, mut task) = close_relay_fixture_cas_3a82(&root);
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "--allow-empty", "-qm", "base"]);
        let origin = dir.path().join("origin.git");
        git(dir.path(), &["init", "--bare", "-q", origin.to_str().unwrap()]);
        git(&repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["checkout", "-qb", "factory/relay-worker-cas-3a82"]);
        git(&repo, &["commit", "--allow-empty", "-qm", "delivery"]);
        git(&repo, &["push", "-q", "origin", "factory/relay-worker-cas-3a82"]);
        if final_append {
            // A rejected follow-up leaves cached origin and the prior push intact.
            // Neither establishes publication of the new task tip.
            use std::os::unix::fs::PermissionsExt;
            let hook = origin.join("hooks/pre-receive");
            std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
            git(&repo, &["commit", "--allow-empty", "-qm", "follow-up"]);
            assert!(!git_command(&repo, &["push", "origin", "factory/relay-worker-cas-3a82"])
                .output().unwrap().status.success());
            std::fs::remove_file(&hook).unwrap();
        }
        let tip = String::from_utf8(git_command(&repo, &["rev-parse", "HEAD"]).output().unwrap().stdout).unwrap().trim().to_string();
        env.set_current_dir(&repo);
        task.deliverables.work_target = Some(cas_types::WorkTarget {
            repo_selector: "project:fixture".into(), target_branch: "main".into(),
        });
        tasks.update(&task).unwrap();
        task = tasks.get(&task.id).unwrap();
        // Deterministically interleave the writes a long close can encounter:
        // its upkeep audits, a receipt imported by another store connection,
        // and another append after the last upkeep audit but before parking.
        let receipts = cas_store::SqliteTaskStore::open(&root).unwrap();
        let mut upkeep = CloseNoteTracker::new(&tasks, &task);
        upkeep.record(&mut task, "UPKEEP: registry checked");
        receipts.append_trusted_note(&task.id, "Receipt imported during close").unwrap();
        upkeep.record(&mut task, "UPKEEP: documentation checked");
        assert!(tasks.get(&task.id).unwrap().notes.contains("UPKEEP: documentation checked"),
            "an intervening receipt note must not prevent close's own upkeep audit");
        if final_append {
            receipts.append_trusted_note(&task.id, "Final receipt imported before park").unwrap();
        } else {
            // A close-owned idempotent flag projection can move only the
            // store clock. The visible InProgress task remains unchanged.
            persist_close_flags(&tasks, &task, |current| current.pending_verification = false).unwrap();
            let expected = serde_json::to_value(&task).unwrap();
            let current = serde_json::to_value(tasks.get(&task.id).unwrap()).unwrap();
            let changed: Vec<_> = expected.as_object().unwrap().iter()
                .filter_map(|(field, value)| (current.get(field) != Some(value)).then_some(field.as_str()))
                .collect();
            assert_eq!(changed, vec!["updated_at"], "audit the actual snapshot difference");
        }
        // Anchor advancement is an unpersisted close-owned change. It must
        // be written against the original snapshot, not mistaken for a
        // conflicting change made by another actor.
        let mut parking = task.clone();
        parking.deliverables.factory_branch_anchor = Some(tip.clone());
        parking.notes.push_str("\n\nDelivery anchor advanced during close");
        core.park_task_awaiting_merge(
            &tasks, &parking, &task, &task, "MERGE REQUIRED", "delivery is ready for merge",
            Some(tip.clone()), false, Some("factory/relay-worker-cas-3a82".into()),
            Some("PASS delivery-tip: relay fixture"), ParkSource::Delivery,
        ).unwrap();
        let parked = tasks.get(&task.id).unwrap();
        if final_append {
            assert!(parked.deliverables.published_delivery.is_none(),
                "the remote rejected this tip, despite an older cached origin ref");
            // Resume the peer-merge portion with the rejected follow-up now published.
            git(&repo, &["push", "-q", "origin", "factory/relay-worker-cas-3a82"]);
        } else {
            let publication = parked.deliverables.published_delivery.as_ref()
                .expect("a real origin observation survives task-store serialization");
            assert_eq!(publication.branch, "factory/relay-worker-cas-3a82");
            assert_eq!(publication.commit, tip);
            assert_eq!(publication.work_target, parked.deliverables.work_target);
            assert_eq!(publication.delivery_cycle, parked.deliverables.delivery_cycle);
        }
        let watches = crate::store::open_reminder_store(&root).unwrap().list_all_pending().unwrap();
        assert_eq!(watches.len(), 2);
        for watch in &watches {
            assert_eq!(watch.owner_id, "relay-supervisor-id");
            assert_eq!(watch.target_id, "relay-supervisor-id");
            assert_eq!(watch.task_id.as_deref(), Some(task.id.as_str()));
            assert!(watch.cross_session);
        }
        assert!(watches.iter().any(|watch| watch.trigger_event.as_deref() == Some("ci_completed")
            && watch.trigger_filter.as_ref().unwrap()["sha"] == tip
            && watch.trigger_filter.as_ref().unwrap()["workflow"] == "CI"));
        assert!(watches.iter().any(|watch| watch.trigger_event.as_deref() == Some("branch_contained_in")
            && watch.trigger_filter.as_ref().unwrap()["commit"] == tip
            && watch.trigger_filter.as_ref().unwrap()["target_branch"] == "main"));
        assert_eq!(parked.status, TaskStatus::AwaitingMerge);
        for note in ["UPKEEP: registry checked", "Receipt imported during close",
            "UPKEEP: documentation checked", "Final receipt imported before park",
            "Delivery anchor advanced during close"]
        {
            assert_eq!(parked.notes.matches(note).count(),
                usize::from(final_append || note != "Final receipt imported before park"),
                "park must retain each intervening audit exactly once: {note}");
        }
        assert_eq!(
            parked.deliverables.parked_close_reason.as_deref(),
            Some("PASS delivery-tip: relay fixture"),
            "cas-eda0: the park keeps the worker's close reason for Cassy's own close"
        );
        let relays = queue.peek("relay-supervisor-id", 10).unwrap();
        assert_eq!(relays.len(), 1, "one park must produce one supervisor relay: {relays:?}");
        let payload: serde_json::Value = serde_json::from_str(&relays[0].payload).unwrap();
        assert_eq!(payload["transition"], "task_awaiting_merge");
        assert_eq!(payload["task_id"], task.id);
        assert_eq!(payload["branch_tip"], tip);
        let prompts = cas_store::SqlitePromptQueueStore::open(&root).unwrap().peek_all(10).unwrap();
        assert_eq!(prompts.len(), 1);
        assert!(prompts[0].prompt.contains("task_awaiting_merge"));

        // A real peer request reuses the park's durable edges. The peer
        // merges in a separate clone and publishes to the shared origin.
        let agents = crate::store::open_agent_store(&root).unwrap();
        let mut peer = cas_types::Agent::new_with_role("peer-id".into(), "relay-peer".into(), cas_types::AgentRole::Supervisor);
        peer.factory_session = Some("peer-session".into());
        agents.register(&peer).unwrap();
        let sender = CasCore::with_daemon(root.clone(), None, None);
        sender.set_agent_id_for_testing("relay-supervisor-id".into());
        #[cfg(feature = "mcp-proxy")]
        let service = crate::mcp::tools::CasService::new(sender, None);
        #[cfg(not(feature = "mcp-proxy"))]
        let service = crate::mcp::tools::CasService::new(sender);
        let request = serde_json::from_value(serde_json::json!({
            "action":"message", "target":"relay-peer", "merge_request":true,
            "task_id":task.id, "summary":"delivery ready", "message":"Merge the recorded delivery.",
        })).unwrap();
        let sent = service.coordination(Parameters(request)).await.unwrap();
        assert_ne!(sent.is_error, Some(true));
        let reminders = crate::store::open_reminder_store(&root).unwrap();
        assert_eq!(reminders.list_for_task(&task.id).unwrap().len(), 2);
        let peer_repo = dir.path().join("peer");
        git(dir.path(), &["clone", "-q", "--branch", "main", origin.to_str().unwrap(), peer_repo.to_str().unwrap()]);
        git(&peer_repo, &["commit", "--allow-empty", "-qm", "main advanced before merge"]);
        git(&peer_repo, &["merge", "--no-ff", "-qm", "peer landing", "origin/factory/relay-worker-cas-3a82"]);
        git(&peer_repo, &["push", "-q", "origin", "main"]);
        let landed = String::from_utf8(git_command(&peer_repo, &["rev-parse", "HEAD"]).output().unwrap().stdout).unwrap().trim().to_string();
        git(&peer_repo, &["commit", "--allow-empty", "-qm", "later target activity"]);
        git(&peer_repo, &["push", "-q", "origin", "main"]);
        let watch = reminders.list_for_task(&task.id).unwrap().into_iter()
            .find(|watch| watch.trigger_event.as_deref() == Some("branch_contained_in")).unwrap();
        let mut ready = crate::mcp::host::task_tests::probe_external_reminder(&repo, &watch);
        assert_eq!(ready.len(), 1);
        let wake = ready.remove(0);
        assert_ne!(wake.compared_sha(), landed);
        assert_eq!(wake.landed_sha(), Some(landed.as_str()));
        let prompts = crate::store::open_prompt_queue_store(&root).unwrap();
        for _ in 0..2 {
            wake.fire(&root, "relay-fixture-session", "relay-supervisor-id", "relay-supervisor");
        }
        let fired = reminders.list_for_task(&task.id).unwrap().into_iter()
            .filter(|row| row.status == cas_store::ReminderStatus::Fired).collect::<Vec<_>>();
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].fired_event.as_ref().unwrap()["data"]["landed_sha"], landed);
        let wakes = prompts.peek_all(20).unwrap().into_iter().filter(|row|
            cas_store::parse_reminder_delivery_id(&row.prompt) == Some(watch.id)).collect::<Vec<_>>();
        assert_eq!(wakes.len(), 1);
        assert_eq!(wakes[0].target, "relay-supervisor");
        assert!(wakes[0].prompt.contains(&landed));

        cas_store::request_changes_for_parked_delivery(
            &root, &task.id, "relay-supervisor-id", "Correct the delivery before parking again",
        ).unwrap();
        let mut stale_close = task.clone();
        append_close_decision_note(&tasks, &mut stale_close, "stale pre-park audit");
        assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::Open);
        let refused = core.park_task_awaiting_merge(
            &tasks, &stale_close, &stale_close, &stale_close, "MERGE REQUIRED", "stale close still running",
            Some(tip.clone()), false, Some("factory/relay-worker-cas-3a82".into()),
            Some("PASS delivery-tip: stale close"), ParkSource::Delivery,
        ).expect_err("GH #1276: a stale close cannot erase the review rejection");
        assert!(refused.to_string().contains("task changed"));
        let reopened = tasks.get(&task.id).unwrap();
        assert_eq!(reopened.status, TaskStatus::Open);
        assert!(reopened.notes.contains("Correct the delivery"));
        assert!(reopened.deliverables.factory_branch_anchor.is_none());
        assert_eq!(queue.peek("relay-supervisor-id", 10).unwrap().len(), 1,
            "a refused park cannot enqueue another relay");
    }
}

#[test]
fn park_note_refresh_preserves_concurrent_task_corrections_cas_62e0f() {
    use cas_store::{SupervisorQueueStore, TaskStore};

    let _env = TestEnvGuard::temp_home();
    let dir = TempDir::new().unwrap();
    let (core, tasks, queue, mut original) = close_relay_fixture_cas_3a82(dir.path());
    original.notes = "Original timeline".into();
    let edits: [(&str, fn(&mut Task)); 6] = [
        ("status", |task| task.status = TaskStatus::Open),
        ("assignee", |task| task.assignee = Some("replacement-worker".into())),
        ("proof scope", |task| task.proof_targets = vec!["new proof target".into()]),
        ("acceptance", |task| task.acceptance_criteria = "Corrected acceptance".into()),
        ("delivery", |task| task.deliverables.factory_branch_anchor = Some("replacement-tip".into())),
        ("timeline rewrite", |task| task.notes = "Original timeline corrected".into()),
    ];
    for (field, edit) in edits {
        tasks.update(&original).unwrap();
        let snapshot = tasks.get(&original.id).unwrap();
        let mut corrected = snapshot.clone();
        corrected.notes.push_str("\n\nConcurrent audit");
        edit(&mut corrected);
        tasks.update(&corrected).unwrap();
        let corrected = tasks.get(&original.id).unwrap();

        let refused = core.park_task_awaiting_merge(
            &tasks, &snapshot, &snapshot, &snapshot, "MERGE REQUIRED", "stale close",
            Some("delivery-tip".into()), false, Some("factory/relay-worker-cas-3a82".into()),
            Some("PASS delivery-tip: stale close"), ParkSource::Delivery,
        ).expect_err(field);
        assert!(refused.to_string().contains("task changed"), "{field}: {refused}");
        assert_eq!(serde_json::to_value(tasks.get(&original.id).unwrap()).unwrap(),
            serde_json::to_value(corrected).unwrap(), "park overwrote {field}");
        assert!(queue.peek("relay-supervisor-id", 10).unwrap().is_empty(),
            "refused {field} correction must not relay a park");
    }
}

/// cas-0ba7 (cas-f705, cas-7ba8): a park woke its merge owner at once, but
/// its row reached Cloud only on the daemon's next 60 s tick, so the owner's
/// merge was refused as "Cloud reports in_progress". The park itself must
/// publish its row, in-budget or late, before anyone is woken.
#[tokio::test]
async fn park_publishes_its_row_to_cloud_instead_of_waiting_for_the_tick_cas_0ba7() {
    use cas_store::TaskStore;
    use std::io::Read;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let _env = TestEnvGuard::temp_home();
    let (project, team) = ("park-publish-project", "park-publish-team");
    let push_path = format!("/api/teams/{team}/sync/push");
    let server = MockServer::start().await;
    Mock::given(method("POST")).and(path(push_path.clone()))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "synced": {"tasks": {"inserted": 0, "updated": 1, "skipped": 0}}
        })))
        .mount(&server).await;
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    std::fs::write(root.join("config.toml"), format!("[project]\ncanonical_id = \"{project}\"\n")).unwrap();
    crate::cloud::CloudConfig {
        endpoint: server.uri(), token: Some("test-token".into()),
        team_id: Some(team.into()), team_only: true, ..Default::default()
    }.save_to_cas_dir(root).unwrap();
    let (core, local, _, mut task) = close_relay_fixture_cas_3a82(root);
    task.origin_project = Some(project.into());
    local.update(&task).unwrap();
    let syncing = crate::store::open_task_store(root).unwrap();
    let task = syncing.get(&task.id).unwrap();
    let mut unrelated = Task::new("cas-0ba7-unrelated".into(), "Unrelated queued task".into());
    unrelated.origin_project = Some(project.into());
    syncing.add(&unrelated).unwrap();

    core.park_task_awaiting_merge(
        syncing.as_ref(), &task, &task, &task, "MERGE REQUIRED", "delivery ready",
        Some("delivery-tip".into()), false, Some("factory/relay-worker-cas-0ba7".into()),
        None, ParkSource::Delivery,
    ).unwrap();

    let pushes: Vec<_> = server.received_requests().await.unwrap().into_iter()
        .filter(|request| request.url.path() == push_path).collect();
    assert_eq!(pushes.len(), 1, "the park must publish its own row");
    let mut body = String::new();
    flate2::read::GzDecoder::new(pushes[0].body.as_slice()).read_to_string(&mut body).unwrap();
    let body: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["tasks"].as_array().unwrap().len(), 1, "an unrelated queued task rode along");
    assert_eq!(body["tasks"][0]["id"], task.id);
    assert_eq!(body["tasks"][0]["status"], "awaiting_merge");
    let still_queued: Vec<_> = crate::cloud::SyncQueue::open(root).unwrap()
        .pending_for_team(team, usize::MAX, i32::MAX).unwrap().into_iter()
        .filter(|item| item.entity_type == crate::cloud::EntityType::Task)
        .map(|item| item.entity_id).collect();
    assert_eq!(still_queued, [unrelated.id], "the published row leaves the queue; the other stays");
}

#[tokio::test]
async fn ct2_p1_real_close_refusal_has_no_lifecycle_relay() {
    use cas_store::{PromptQueueStore, SupervisorQueueStore, TaskStore};

    let _env = TestEnvGuard::temp_home();
    let dir = TempDir::new().unwrap();
    let (core, tasks, queue, task) = close_relay_fixture_cas_3a82(dir.path());
    let mut request = base_req(&task.id);
    request.supervisor_override = Some(true);
    request.reason = Some("worker cannot grant its own override".into());
    let response = core.cas_task_close(Parameters(request)).await.unwrap();
    assert_eq!(response.is_error, Some(true));
    assert!(response.content.iter().any(|content| match content {
        rmcp::model::ContentBlock::Text(text) => text.text.contains("supervisor"),
        _ => false,
    }), "the worker must receive the actual refusal: {response:?}");
    assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::InProgress);
    assert!(queue.peek("relay-supervisor-id", 10).unwrap().is_empty());
    assert!(cas_store::SqlitePromptQueueStore::open(dir.path()).unwrap().peek_all(10).unwrap().is_empty());
}

#[tokio::test]
async fn close_ops_post_release_pending_refuses_epic() {
    use cas_store::TaskStore;
    let _env = TestEnvGuard::temp_home();
    let dir = TempDir::new().unwrap();
    let cas = dir.path().join(".cas");
    std::fs::create_dir_all(&cas).unwrap();
    let (core, tasks, _, mut epic) = close_relay_fixture_cas_3a82(&cas);
    epic.task_type = TaskType::Epic;
    tasks.update(&epic).unwrap();
    std::fs::write(cas.join("config.toml"), "[qa.post_release]\ncommand = './check'\n").unwrap();
    let result = core.cas_task_close(Parameters(base_req(&epic.id))).await.unwrap();
    assert_eq!(result.is_error,Some(true));
    assert!(result.content.iter().any(|c| matches!(c,rmcp::model::ContentBlock::Text(t) if t.text.contains("POST-RELEASE CHECK pending"))),"{result:?}");
    assert_eq!(tasks.get(&epic.id).unwrap().status,TaskStatus::InProgress);
}
