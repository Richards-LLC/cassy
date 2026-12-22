//! MCP tests from `crates/cas-mcp-server/src/tools/core/workflow/verification_tools.rs` that need the `cas` application.

use cas_types::{Agent, AgentRole, Task, TaskStatus, VerificationProofBoundary, VerificationStatus};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ErrorCode};

use crate::mcp::CasCore;
use crate::mcp::tools::core::workflow::verification_tools::verification_receipt;
use crate::mcp::tools::{VerificationListRequest, VerificationShowRequest};
use crate::test_env_guard::TestEnvGuard;

fn fixture(
    env: &mut TestEnvGuard,
) -> (
    tempfile::TempDir,
    CasCore,
    Task,
    cas_types::VerificationDispatch,
) {
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    env.set("CAS_ROOT", &root);
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    let core = CasCore::with_daemon(root.clone(), None, None);
    let agents = core.open_agent_store().unwrap();
    agents
        .register(&Agent::new_with_role(
            "review-supervisor".into(),
            "supervisor".into(),
            AgentRole::Supervisor,
        ))
        .unwrap();
    core.set_agent_id_for_testing("review-supervisor".into());
    let mut task = Task::new("cas-5dc0-fixture".into(), "Review lifecycle fixture".into());
    task.status = TaskStatus::AwaitingMerge;
    task.assignee = Some("implementer".into());
    task.deliverables.factory_branch_anchor = Some("a".repeat(40));
    task.deliverables.parked_branch = Some("factory/implementer".into());
    core.open_task_store().unwrap().add(&task).unwrap();
    let dispatch = cas_store::create_verification_dispatch_bound(
        &root,
        &task.id,
        "implementer",
        "review-supervisor",
        &VerificationProofBoundary {
            receipt_id: Some(cas_store::delivery_cycles(&root, &task.id).unwrap().pop().unwrap().cycle_id),
            ..VerificationProofBoundary::task()
        },
        chrono::Utc::now() + chrono::Duration::minutes(10),
        false,
    )
    .unwrap();
    (dir, core, task, dispatch)
}

#[tokio::test]
async fn cas_ce3e_dead_active_verifier_allows_supervisor_verdict() {
    let mut env = TestEnvGuard::temp_home();
    let (_dir, core, task, dispatch) = fixture(&mut env);
    let mut process = crate::bounded_process::Command::new("sh")
        .args(["-c", "exit 0"]).spawn().unwrap();
    let mut child = Agent::new_sub_agent(
        "exited-verifier".into(), "task-verifier".into(), "review-supervisor".into(),
    );
    child.pid = Some(process.id());
    crate::mcp::daemon::stamp_pid_fingerprint(&mut child, process.id());
    process.wait().unwrap();
    core.open_agent_store().unwrap().register(&child).unwrap();
    let issued = cas_store::issue_verifier_capability(
        &core.cas_root, &task.id, "review-supervisor",
    ).unwrap();
    cas_store::bind_verifier_capability(&core.cas_root, &issued.token, &child.id).unwrap();
    cas_store::claim_verification_dispatch(
        &core.cas_root, &task.id, "review-supervisor", &child.id, &issued.capability.id,
    ).unwrap();
    let input = cas_core::hooks::HookInput {
        hook_event_name: "PreToolUse".into(),
        session_id: "review-supervisor".into(),
        agent_role: Some("supervisor".into()),
        cwd: core.cas_root.parent().unwrap().to_string_lossy().into_owned(),
        tool_name: Some("Agent".into()),
        tool_use_id: Some("replacement-verifier".into()),
        tool_input: Some(serde_json::json!({
            "subagent_type":"task-verifier", "prompt":format!("Verify task {}", task.id),
        })),
        ..Default::default()
    };
    let hook = crate::hooks::handlers::handle_pre_tool_use(&input, Some(&core.cas_root)).unwrap();
    assert_ne!(serde_json::to_value(hook).unwrap()["hookSpecificOutput"]["permissionDecision"], "deny");
    let result = core.cas_verification_add(Parameters(
        serde_json::from_value(serde_json::json!({
            "task_id":task.id,"dispatch_id":dispatch.id,
            "coverage":r#"{"task goal":"findings"}"#, "status":"rejected","summary":"Recover after verifier exit",
            "issues":"[{\"file\":\"src/lib.rs\",\"category\":\"correctness\",\"impact\":\"correctness\",\"problem\":\"incomplete\",\"triage\":{\"reach\":\"secondary\",\"repro\":\"cargo test lib fails\"}}]"
        })).unwrap(),
    )).await.expect("an exited verifier cannot block a supervisor verdict");
    assert_ne!(result.is_error, Some(true), "{result:?}");
    let recorded = cas_store::get_verification_for_dispatch(&core.cas_root, &dispatch.id)
        .unwrap().unwrap();
    assert_eq!(recorded.status, VerificationStatus::Rejected);
    assert_eq!(recorded.provenance, cas_types::VerificationProvenance::SupervisorDirect);
}

#[tokio::test]
async fn verification_receipts_budget_approvals_and_keep_rejections_complete() {
    let mut env = TestEnvGuard::temp_home();
    for status in ["approved", "rejected"] {
        let (_dir, core, task, dispatch) = fixture(&mut env);
        let summary = format!("Review starts. {}Next action: inspect the recorded evidence.", "Evidence. ".repeat(180));
        let mut request = serde_json::json!({
            "task_id": task.id, "dispatch_id": dispatch.id, "status": status, "summary": summary, "coverage": r#"{"task goal":"findings"}"#,
            "issues": if status == "approved" {
                r#"[{"category":"maintenance","problem":"Optional improvement","severity":"warning"}]"#
            } else { "[]" },
        });
        let add = core.cas_verification_add(Parameters(serde_json::from_value(request.clone()).unwrap())).await.unwrap();
        let latest = core.cas_verification_latest(Parameters(VerificationListRequest {
            task_id: task.id.clone(), limit: None,
        })).await.unwrap();
        let verdict = cas_store::get_verification_for_dispatch(&core.cas_root, &dispatch.id).unwrap().unwrap();
        let evidence = format!("verification action=show id={}", verdict.id);
        for response in [add, latest] {
            let text = &response.content[0].as_text().unwrap().text;
            assert!(text.find(&evidence).unwrap() < text.find("Review starts.").unwrap());
            if status == "approved" {
                assert!(text.chars().count() <= 1_000, "{}", text.chars().count());
            } else {
                assert!(text.contains(&summary));
            }
        }
        let expanded = core.cas_verification_show(Parameters(VerificationShowRequest { id: verdict.id.clone() })).await.unwrap();
        assert!(expanded.content[0].as_text().unwrap().text.contains(&summary));
        if status == "approved" {
            let held = format!("Merge refused. {}\n[G-155] Retry the exact merge.", "Gate detail. ".repeat(100));
            let text = verification_receipt(format!("Verification {}", verdict.id), &verdict, &held);
            assert!(text.contains(&held));

            request["summary"] = serde_json::json!("Conflicting verdict");
            let refusal = core.cas_verification_add(Parameters(serde_json::from_value(request).unwrap())).await.unwrap_err();
            assert_eq!(refusal.code, ErrorCode::INVALID_PARAMS);
            assert_eq!(crate::gates::codes_in(&refusal.message), ["G-155"]);
            let next_action = format!("task action=request_changes id={} reason=\"<repair>\"", task.id);
            assert!(refusal.message.contains(&next_action));
        }
    }
}

#[tokio::test]
async fn review_impact_controls_verdict_and_one_followup_cas_8e19() {
    let mut env = TestEnvGuard::temp_home();
    let reproduced = serde_json::json!({"reach":"secondary", "repro":"cargo test view: expected 2, got 3"});
    // cas-0afd5: Nov 29 rejections on reach:theoretical findings now merge.
    for (impact, triage, submitted, expected) in [
        ("improvement", &reproduced, "rejected", VerificationStatus::Approved),
        ("correctness", &reproduced, "approved", VerificationStatus::Rejected),
        ("safety", &reproduced, "approved", VerificationStatus::Rejected),
        ("signal", &reproduced, "rejected", VerificationStatus::Approved),
        ("user_experience", &reproduced, "rejected", VerificationStatus::Approved),
        ("correctness", &serde_json::json!({"reach":"theoretical"}), "rejected", VerificationStatus::Approved),
    ] {
        let (_dir, core, task, dispatch) = fixture(&mut env);
        let mut findings = vec![serde_json::json!({"file":"src/view.rs", "category":"missing_validation",
            "problem":"A smaller implementation suffices", "severity":"blocking", "impact":"improvement"})];
        findings.push(serde_json::json!({"file":"src/view.rs", "category":"fixture_fidelity",
            "problem":"The observed result differs", "severity":"warning", "impact":impact, "triage":triage}));
        let request = serde_json::json!({"task_id":task.id, "dispatch_id":dispatch.id,
            "coverage":r#"{"task goal":"findings"}"#, "status":submitted, "summary":"Review finding", "issues":serde_json::to_string(&findings).unwrap()});
        for _ in 0..2 {
            core.cas_verification_add(Parameters(serde_json::from_value(request.clone()).unwrap())).await.unwrap();
        }
        let verdict = cas_store::get_verification_for_dispatch(&core.cas_root, &dispatch.id).unwrap().unwrap();
        assert_eq!(verdict.status, expected, "{impact}");
        assert!(!verdict.issues[0].is_blocking());
        // cas-3492: ver-fdc890b0f96c stored approved with "N blocking".
        assert_eq!(verdict.blocking_count() == 0, expected == VerificationStatus::Approved, "{impact}");
        let tasks = core.open_task_store().unwrap().list(None).unwrap();
        let followups: Vec<_> = tasks.iter().filter(|row| row.id == format!("{}-improvements", task.id)).collect();
        assert_eq!(followups.len(), 1);
        assert_eq!(followups[0].priority, cas_types::Priority(4));
        assert!(followups[0].assignee.is_none());
        let saved: Vec<serde_json::Value> = followups[0].description.lines()
            .filter_map(|line| serde_json::from_str(line).ok()).collect();
        // GH #2969: a non-blocking defect or improvement files under any class name; the rest never do.
        let files = expected == VerificationStatus::Approved && matches!(impact, "improvement" | "correctness");
        assert_eq!(saved.len(), 1 + usize::from(files), "{impact}");
        assert!(saved.iter().all(|issue| issue["impact"] == "improvement" || issue["impact"] == impact));
        assert!(tasks.iter().all(|row| !row.id.contains("-finding-")), "{impact}");
    }
}

#[tokio::test]
async fn test_shape_findings_warn_and_only_correctness_rejects_cas_a368c() {
    let mut env = TestEnvGuard::temp_home();
    let reproduced = serde_json::json!({"reach":"secondary", "repro":"cargo test hub::projects"});
    let signal = |line: u32| serde_json::json!({"file":"cas-cli/src/hub/projects.rs", "line":line,
        "category":"missing_validation", "severity":"blocking", "impact":"signal", "triage":reproduced,
        "problem":"The regression test counts a post-selection callback, never Git processes"});
    let correctness = serde_json::json!({"file":"cas-cli/src/hub/projects.rs", "line":112,
        "category":"missing_validation", "severity":"blocking", "impact":"correctness", "triage":reproduced,
        "problem":"A repository Git rejects now resolves as a launch target"});
    let wording = serde_json::json!({"file":"docs/product-overview.d/cas-5805.md", "line":3,
        "category":"readability", "severity":"warning", "impact":"improvement", "problem":"Claim overstates"});
    let unrated_warning = serde_json::json!({"file":"docs/guide.md", "category":"readability",
        "severity":"warning", "problem":"Claim overstates"});
    let unrated_blocking = serde_json::json!({"file":"cas-cli/src/hub/projects.rs", "line":112,
        "category":"missing_validation", "severity":"blocking", "triage":reproduced,
        "problem":"A repository Git rejects now resolves as a launch target"});
    // cas-91713 + cas-a791: rocketship-template ver-ff7ac598912f approved itself while
    // AC2 (Stripe replay) was NOT VERIFIED and every finding was a code read;
    // ver-a09b544c5a16 kept theoretical findings blocking on rejected verdicts.
    let code_read = |impact: Option<&str>, severity: &str, journey: &str| serde_json::json!({
        "file":"src/billing/stripe.rs", "category":"missing_validation", "severity":"blocking",
        "impact":impact, "triage":{"severity":severity, "reach":"main", "journey":journey},
        "problem":"Webhook replay is never reconciled against the ledger"});
    let replayed = serde_json::json!({"file":"src/billing/stripe.rs", "category":"missing_validation",
        "severity":"blocking", "impact":"correctness", "problem":"Webhook replay credits twice",
        "triage":{"reach":"main", "journey":"stripe-replay", "repro":"replay evt_1 twice; the ledger credits twice"}});
    let broken = code_read(Some("correctness"), "broken", "stripe-replay");
    let verified = "Code VERIFIED; regression test shape differs";
    // The ver-befd2314d4bf summary shape; CRLF used to redact it before the guard read it.
    let not_verified = "1. VERIFIED — Credit debits are transactional.\r\n2. NOT VERIFIED — Reconciliation can falsely confirm cancellation.";
    let quoted = "AC1: VERIFIED — the report displays `NOT VERIFIED` for incomplete work";
    let money_on_main = code_read(Some("correctness"), "money", "checkout");
    use cas_types::{IssueSeverity::{Blocking, Warning}, VerificationStatus::{Approved, Rejected}};
    let mut rows = vec![
        (verified, vec![signal(564)], Approved, 0, vec![Warning]),
        (verified, vec![signal(563), wording.clone()], Approved, 0, vec![Warning, Warning]),
        (verified, vec![unrated_warning.clone()], Approved, 0, vec![Warning]),
        (verified, vec![unrated_blocking], Approved, 0, vec![Blocking]),
        (verified, vec![correctness.clone(), signal(512), wording], Rejected, 1, vec![Blocking, Warning, Warning]),
        (not_verified, vec![broken.clone()], Rejected, 0, vec![Warning]),
        (verified, vec![money_on_main.clone()], Rejected, 0, vec![Warning]),
        // Sanitizing keeps 128 issues; the 129th still holds the rejection.
        (verified, [vec![unrated_warning; 128], vec![money_on_main]].concat(), Rejected, 0, vec![Warning; 128]),
        (verified, vec![code_read(Some("correctness"), "data_loss", "refunds")], Approved, 0, vec![Warning]),
        (verified, vec![replayed, broken.clone(), code_read(None, "broken", "stripe-replay")], Rejected, 1, vec![Blocking, Warning, Warning]),
    ];
    // cas-6443: dispatch vdispatch-d62011e6 lost two blockers to a warning's `minor`.
    let worded = |severity: &str, impact: &str, triage: serde_json::Value| serde_json::json!({"file":"scripts/check-assignee-matching.py",
        "line":75, "severity":severity, "category":"lint misses renamed assignee bindings", "code":"", "impact":impact,
        "problem":"The lint misses a renamed binding", "suggestion":"Follow the binding", "triage":triage});
    let blocker = worded("blocking", "correctness", serde_json::json!({"journey":null, "severity":"broken", "reach":"main",
        "likelihood":"common_path", "repro":"call lint() on a let match binding", "regression":"repair 4774890365"}));
    let minor = worded("warning", "improvement", serde_json::json!({"journey":null, "severity":"minor", "reach":"theoretical",
        "likelihood":"common_path", "repro":"None: read the listed lines"}));
    let unknown = worded("blocking", "correctness", serde_json::json!({"severity":"critical", "reach":"everywhere",
        "likelihood":"often", "repro":"call lint()"}));
    rows.push((verified, vec![blocker.clone(), blocker, minor], Rejected, 2, vec![Blocking, Blocking, Warning]));
    rows.push((verified, vec![unknown], Rejected, 1, vec![Blocking]));
    rows.push((verified, vec![code_read(Some("correctness"), "critical", "checkout")], Rejected, 0, vec![Warning]));
    // G-172: identifiers, labels and chained criteria cannot hide a NOT VERIFIED verdict.
    for summary in [
        "AC2 EMAIL_VERIFIED gate: NOT VERIFIED — the flag is never set",
        "AC2 EmailStatus.VERIFIED gate: NOT VERIFIED — the flag is never set",
        "AC2 `EmailStatus.VERIFIED` gate: NOT VERIFIED — the flag is never set",
        "AC2 Status::VERIFIED gate: NOT VERIFIED — the flag is never set",
        "AC2 VERIFIED badge — NOT VERIFIED",
        "AC1 VERIFIED; AC2 NOT VERIFIED",
        "AC2: `NOT VERIFIED — the closing backtick is missing",
    ] {
        rows.push((summary, vec![broken.clone()], Rejected, 0, vec![Warning]));
    }
    for summary in [quoted, "AC1: VERIFIED — the report displays NOT VERIFIED for incomplete work"] {
        rows.push((summary, vec![broken.clone(), code_read(None, "broken", "stripe-replay")], Approved, 0, vec![Warning, Blocking]));
    }
    for (summary, issues, expected, blocking, severities) in rows {
        let (dir, core, task, dispatch) = fixture(&mut env);
        std::fs::create_dir_all(dir.path().join("docs/qa")).unwrap();
        std::fs::write(dir.path().join("docs/qa/journeys.yaml"),
            "main_journeys: [checkout]\njourneys:\n- id: checkout\n  status: live\n").unwrap();
        let request = serde_json::json!({"task_id":task.id, "dispatch_id":dispatch.id, "coverage":r#"{"task goal":"findings"}"#, "status":"rejected",
            "summary":summary, "issues":serde_json::to_string(&issues).unwrap()});
        core.cas_verification_add(Parameters(serde_json::from_value(request).unwrap())).await.unwrap();
        let verdict = cas_store::get_verification_for_dispatch(&core.cas_root, &dispatch.id).unwrap().unwrap();
        assert_eq!((verdict.status, verdict.blocking_count()), (expected, blocking), "{summary} {}", issues[0]);
        assert_eq!(verdict.issues.iter().map(|issue| issue.severity).collect::<Vec<_>>(), severities, "{summary}");
    }
    let (_dir, core, task, dispatch) = fixture(&mut env);
    for (unreadable, named) in [
        (serde_json::json!({"problem":"No class"}), "item 1 is missing required field(s) `category`"),
        (serde_json::json!({"category":"scope", "problem":7}), "item 1 field `problem` must be a string, got 7"),
    ] {
        let issues = serde_json::json!([signal(1), unreadable]).to_string();
        let request = serde_json::json!({"task_id":task.id, "dispatch_id":dispatch.id, "status":"rejected", "summary":verified, "issues":issues});
        let refusal = core.cas_verification_add(Parameters(serde_json::from_value(request).unwrap())).await.unwrap_err();
        assert!(refusal.message.contains(named), "{}", refusal.message);
    }
}

#[tokio::test]
async fn nit_doc_and_production_defect_file_one_task_cas_3865() {
    let mut env = TestEnvGuard::temp_home();
    let (_dir, core, task, dispatch) = fixture(&mut env);
    let findings = serde_json::json!([
        {"file":"src/view.rs", "category":"todo_comment", "problem":"Comment narrates the code", "severity":"warning", "impact":"improvement"},
        {"file":"src/send.rs", "category":"queue-time state trusted at delivery", "problem":"Sends a cancelled quote", "severity":"warning", "impact":"correctness"},
        {"file":"src/spawn.rs", "category":"narrower scope than its caller", "problem":"Skips a non-default parent", "severity":"warning", "impact":"improvement"},
        {"file":"docs/guide.md", "category":"correctness", "problem":"Doc names a stale flag", "severity":"blocking", "impact":"correctness"},
        {"file":"src/view.rs", "category":"missing_edge_case", "problem":"Empty input panics", "severity":"blocking", "impact":"correctness"},
        {"file":"src/hooks/handlers_tests/basic.rs", "category":"correctness", "problem":"Test helper skips a case", "severity":"blocking", "impact":"correctness"},
    ]);
    let request = serde_json::json!({"task_id":task.id, "dispatch_id":dispatch.id,
        "coverage":r#"{"task goal":"findings"}"#, "status":"rejected", "summary":"Review finding", "issues":serde_json::to_string(&findings).unwrap()});
    core.cas_verification_add(Parameters(serde_json::from_value(request).unwrap())).await.unwrap();
    let verdict = cas_store::get_verification_for_dispatch(&core.cas_root, &dispatch.id).unwrap().unwrap();
    assert_eq!(verdict.status, VerificationStatus::Approved);
    assert_eq!(verdict.issues.len(), 6);
    let store = core.open_task_store().unwrap();
    let followups: Vec<_> = store.list(None).unwrap().into_iter().filter(|row| row.id != task.id).collect();
    assert_eq!(followups.len(), 1);
    assert_eq!(followups[0].id, format!("{}-improvements", task.id));
    let saved: Vec<serde_json::Value> = followups[0].description.lines()
        .filter_map(|line| serde_json::from_str(line).ok()).collect();
    // A defect named by its failure class files too, not only the fixed categories (GH #2969).
    let mut filed: Vec<_> = saved.iter().map(|issue| (issue["file"].as_str().unwrap(), issue["category"].as_str().unwrap())).collect();
    filed.sort();
    assert_eq!(filed, [("src/send.rs", "queue-time state trusted at delivery"),
        ("src/spawn.rs", "narrower scope than its caller"), ("src/view.rs", "missing_edge_case")]);
    assert!(followups[0].labels.iter().any(|label| label == "reach:theoretical"));
    let deps = store.get_dependencies(&followups[0].id).unwrap();
    assert!(deps.iter().any(|dep| dep.to_id == task.id && dep.dep_type == cas_types::DependencyType::DiscoveredFrom));
    store.delete(&followups[0].id).unwrap();
    let mut targeted = task.clone();
    targeted.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:cas-src".into(), target_branch: "main".into(),
    });
    core.record_review_improvements(&targeted).unwrap();
    assert_eq!(store.get(&followups[0].id).unwrap().deliverables.work_target, targeted.deliverables.work_target);
}

#[tokio::test]
async fn train_owner_answers_peer_dispatch_without_publisher_takeover_cas_9e52() {
    use crate::cloud::{CloudConfig, CloudSyncer, CloudSyncerConfig, SyncQueue};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let mut env = TestEnvGuard::temp_home();
    let (_builder_dir, builder, mut task, dispatch) = fixture(&mut env);
    let builder_agents = builder.open_agent_store().unwrap();
    let mut delegate = builder_agents.get("review-supervisor").unwrap();
    delegate.machine_id = Some("builder-machine".into());
    delegate.factory_session = Some("builder-session".into());
    builder_agents.update(&delegate).unwrap();
    let project = "peer-verification-fixture";
    std::fs::write(builder.cas_root.join("config.toml"), format!("[project]\ncanonical_id='{project}'\n")).unwrap();
    let mut train = Task::new("cas-9e52-train".into(), "Peer-owned train".into());
    train.task_type = cas_types::TaskType::Epic;
    train.origin_project = Some(project.into());
    train.epic_verification_owner = Some("train-owner".into());
    task.origin_project = Some(project.into());
    let tasks = builder.open_task_store().unwrap();
    tasks.add(&train).unwrap();
    tasks.update(&task).unwrap();
    tasks.add_dependency(&cas_types::Dependency::new(task.id.clone(), train.id.clone(), cas_types::DependencyType::ParentChild)).unwrap();
    let mut child = Agent::new_sub_agent("peer-verifier".into(), "task-verifier".into(), "review-supervisor".into());
    child.machine_id = Some("builder-machine".into());
    cas_store::issue_and_bind_server_verifier_handoff(&builder.cas_root, &task.id, &dispatch.id, "peer-review", &child).unwrap();
    let verifier = CasCore::with_daemon(builder.cas_root.clone(), None, None);
    verifier.set_agent_id_for_testing(child.id.clone());
    let question = serde_json::json!({
        "task_id":task.id, "dispatch_id":dispatch.id, "status":"supervisor_call",
        "summary":"May release batch QA own the remaining installed journey?",
    });
    verifier.cas_verification_add(Parameters(serde_json::from_value(question).unwrap())).await.unwrap();
    let call = builder.open_verification_store().unwrap().get_for_task(&task.id).unwrap().into_iter()
        .find(|v| v.status == VerificationStatus::SupervisorCall).unwrap();
    assert_eq!(call.dispatch_id.as_deref(), Some(dispatch.id.as_str()));

    let request = serde_json::json!({
        "task_id":task.id, "dispatch_id":dispatch.id, "status":"supervisor_call",
        "summary":"Release batch QA owns the installed journey; continue the independent review.",
    });

    // Real Cloud task reconciliation between separate stores. Dispatch and
    // child bearer authority stay on the builder; no row is hand-copied.
    let server = MockServer::start().await;
    Mock::given(method("GET")).and(path("/api/sync/pull"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "tasks":[tasks.get(&train.id).unwrap(), tasks.get(&task.id).unwrap()],
            "pulled_at":"2026-11-21T15:00:00Z", "status":"ok",
        }))).mount(&server).await;
    let owner_dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(owner_dir.path()).unwrap();
    std::fs::write(root.join("config.toml"), format!("[project]\ncanonical_id='{project}'\n")).unwrap();
    let queue = std::sync::Arc::new(SyncQueue::open(&root).unwrap());
    queue.init().unwrap();
    let syncer = CloudSyncer::new_for_project(queue, CloudConfig {
        endpoint:server.uri(), token:Some("fixture-token".into()), ..Default::default()
    }, CloudSyncerConfig::default(), project.into(), &root);
    let owner = CasCore::with_daemon(root.clone(), None, None);
    let owner_tasks = owner.open_task_store().unwrap();
    let pull = syncer.pull(&*crate::store::open_store_local(&root).unwrap(), &*owner_tasks,
        &*crate::store::open_rule_store_local(&root).unwrap(), &*crate::store::open_skill_store_local(&root).unwrap(),
        &*crate::store::open_spec_store(&root).unwrap(), &*crate::store::open_event_store(&root).unwrap(),
        &*crate::store::open_prompt_store(&root).unwrap(), &*crate::store::open_file_change_store(&root).unwrap(),
        &*crate::store::open_commit_link_store(&root).unwrap()).unwrap();
    assert!(pull.errors.is_empty(), "{:?}", pull.errors);
    assert_eq!(owner_tasks.get(&task.id).unwrap().id, task.id);
    owner_tasks.add_dependency(&cas_types::Dependency::new(task.id.clone(), train.id.clone(), cas_types::DependencyType::ParentChild)).unwrap();
    let mut owner_agent = Agent::new_with_role("train-owner".into(), "train-owner".into(), AgentRole::Supervisor);
    owner_agent.machine_id = Some("owner-machine".into());
    owner.open_agent_store().unwrap().register(&owner_agent).unwrap();
    owner.set_agent_id_for_testing(owner_agent.id.clone());
    assert!(cas_store::get_verification_dispatch(&root, &dispatch.id).is_err());
    let response = owner.cas_verification_add(Parameters(serde_json::from_value(request.clone()).unwrap())).await;
    assert!(response.is_ok(), "authorized train owner could not answer the exact peer question: {response:?}");
    assert!(owner.open_verification_store().unwrap().get_for_task(&task.id).unwrap().is_empty());
    // Lost-response retry must reuse the same logical authorization.
    owner.cas_verification_add(Parameters(serde_json::from_value(request.clone()).unwrap())).await.unwrap();
    let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    let payload: String = conn.query_row("SELECT payload FROM peer_message_outbox", [], |row| row.get(0)).unwrap();
    let count: i64 = conn.query_row("SELECT count(*) FROM peer_message_outbox", [], |row| row.get(0)).unwrap();
    assert_eq!(count, 1);
    let sent: crate::cloud::peer_mailbox::PeerSend = serde_json::from_str(&payload).unwrap();
    let mail_json = serde_json::json!({
        "id":"owner-answer", "project_id":project, "recipient_agent_id":delegate.id,
        "sender_agent_id":owner_agent.id, "sender_name":owner_agent.name,
        "sender_machine_id":"owner-machine", "sender_session":"owner-session",
        "created_at":chrono::Utc::now().to_rfc3339(), "body":sent.body,
    });
    let mail: crate::cloud::peer_mailbox::ClaimedPeerMessage = serde_json::from_value(mail_json.clone()).unwrap();
    let (_, body) = crate::cloud::peer_mailbox::split_message_intent(&mail.body);
    let (tag, encoded) = body.lines().next().unwrap().split_once(' ').unwrap();
    let encoded: serde_json::Value = serde_json::from_str(encoded).unwrap();
    // Authenticated identity and exact question/boundary are independent
    // constraints. None of these altered claims may admit authority.
    for (field, value) in [
        ("owner", "another-owner"), ("generation", "stale-generation"),
        ("dispatch", "another-dispatch"), ("task", "another-task"),
        ("question", "another-question"), ("summary", "another-question-body"),
        ("boundary", "another-boundary"), ("responder", "another-supervisor"),
    ] {
        let mut altered = mail.clone();
        let mut content = encoded.clone();
        content["question"][field] = value.into();
        altered.body = format!("{tag} {content}");
        let outcome = crate::cloud::peer_mailbox::verification_answers::ingest(&builder.cas_root, &delegate, &altered);
        assert!(!matches!(outcome, Ok(None)), "accepted altered {field}");
    }
    let mut foreign = mail.clone();
    foreign.sender_agent_id = "another-supervisor".into();
    assert!(matches!(crate::cloud::peer_mailbox::verification_answers::ingest(&builder.cas_root, &delegate, &foreign).unwrap(),
        Some(crate::cloud::peer_mailbox::PeerAckOutcome::Rejected)));
    let mut changed_train = train.clone();
    changed_train.epic_verification_owner = Some("new-owner".into());
    tasks.update(&changed_train).unwrap();
    assert!(matches!(crate::cloud::peer_mailbox::verification_answers::ingest(&builder.cas_root, &delegate, &mail).unwrap(),
        Some(crate::cloud::peer_mailbox::PeerAckOutcome::Rejected)));
    changed_train.epic_verification_owner = train.epic_verification_owner.clone();
    tasks.update(&changed_train).unwrap();
    let builder_conn = rusqlite::Connection::open(builder.cas_root.join("cas.db")).unwrap();
    builder_conn.execute("UPDATE verification_dispatches SET state='invalidated' WHERE id=?1", [&dispatch.id]).unwrap();
    assert!(matches!(crate::cloud::peer_mailbox::verification_answers::ingest(&builder.cas_root, &delegate, &mail).unwrap(),
        Some(crate::cloud::peer_mailbox::PeerAckOutcome::Rejected)));
    builder_conn.execute("UPDATE verification_dispatches SET state='claimed' WHERE id=?1", [&dispatch.id]).unwrap();
    builder.cas_verification_add(Parameters(serde_json::from_value(request.clone()).unwrap())).await.unwrap();

    // Exercise the production polling duty and HTTP mailbox contract, not
    // a hand-copied dispatch or a direct call that skips mailbox admission.
    Mock::given(method("POST")).and(path("/api/peer-messages/claim"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"messages":[mail_json],"status":"ok"}))).mount(&server).await;
    Mock::given(method("POST")).and(path("/api/peer-messages/ack"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"results":[{"id":"owner-answer","status":200}]}))).mount(&server).await;
    Mock::given(method("GET")).and(path("/api/agents"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"agents":[],"status":"ok"}))).mount(&server).await;
    std::fs::write(builder.cas_root.join("cloud.json"), serde_json::to_vec(&CloudConfig {
        endpoint:server.uri(), token:Some("fixture-token".into()), ..Default::default()
    }).unwrap()).unwrap();
    let builder_root = builder.cas_root.clone();
    let report = tokio::task::spawn_blocking(move || crate::cloud::peer_mailbox::PeerMailboxRuntime::start(
        &builder_root, "builder-session").unwrap().tick_blocking()).await.unwrap();
    assert!(report.errors.is_empty(), "{report:?}");
    assert_eq!(report.delivered, 1);
    builder.cas_verification_add(Parameters(serde_json::from_value(request.clone()).unwrap())).await.unwrap();
    builder.cas_verification_add(Parameters(serde_json::from_value(request.clone()).unwrap())).await.unwrap();
    let answer = cas_store::get_verification_for_dispatch(&builder.cas_root, &dispatch.id).unwrap().unwrap();
    assert_eq!(answer.summary, request["summary"].as_str().unwrap());
    assert_eq!(answer.provenance, cas_types::VerificationProvenance::SupervisorDirect);
    let continued = cas_store::get_verification_dispatch(&builder.cas_root, &dispatch.id).unwrap();
    assert_eq!(continued.state, cas_types::VerificationDispatchState::Pending);
    assert!(continued.verifier_agent_id.is_none());
    assert!(continued.capability_id.is_none());
    assert!(verifier.cas_verification_add(Parameters(serde_json::from_value(request).unwrap())).await.is_err());
    assert!(crate::cloud::peer_mailbox::train_parks::authorize(&builder.cas_root, &tasks.get(&task.id).unwrap(), &delegate).is_ok());
    let history = builder.open_verification_store().unwrap().get_for_task(&task.id).unwrap();
    assert_eq!(history.iter().filter(|v| v.status == VerificationStatus::SupervisorCall).count(), 2);
    assert_eq!(owner_tasks.get(&train.id).unwrap().epic_verification_owner, Some(owner_agent.id));
    assert_eq!(tasks.get(&train.id).unwrap().epic_verification_owner.as_deref(), Some("train-owner"));
}

#[tokio::test]
async fn cas_5dc0_first_add_binds_the_unique_active_dispatch_without_retry() {
    let mut env = TestEnvGuard::temp_home();
    let (_dir, core, task, dispatch) = fixture(&mut env);
    let summary = "Independent review completed. ".repeat(100);
    let result = core
        .cas_verification_add(Parameters(
            serde_json::from_value(serde_json::json!({
                "task_id":task.id,"status":"approved","summary":summary
            }))
            .unwrap(),
        ))
        .await
        .expect("first add must bind the one active dispatch");
    assert_ne!(result.is_error, Some(true), "{result:?}");
    let recorded = cas_store::get_verification_for_dispatch(&core.cas_root, &dispatch.id)
        .unwrap()
        .unwrap();
    assert_eq!(recorded.dispatch_id.as_deref(), Some(dispatch.id.as_str()));
    let conn = rusqlite::Connection::open(core.cas_root.join("cas.db")).unwrap();
    let stamp = crate::mcp::tools::core::workflow::premerge_verification::cycle::stamp(&conn, &recorded.id).unwrap().unwrap();
    assert_eq!(stamp.registry_version, Some(crate::gates::registry_version_in_force()));
    assert_eq!(stamp.cycle_id, dispatch.receipt_id.clone().unwrap());
    assert_eq!(stamp.approved_anchor, task.deliverables.factory_branch_anchor.clone().unwrap());
    assert_eq!(stamp.dispatch_id, dispatch.id);
    assert_eq!(stamp.verdict_id, recorded.id);
    // cas-c8ae: the approval travels with the task row for other machines.
    let carried = core.open_task_store().unwrap().get(&task.id).unwrap().deliverables.premerge_approval.unwrap();
    assert_eq!((carried.verdict_id, carried.dispatch_id, carried.approved_anchor),
        (recorded.id.clone(), dispatch.id.clone(), stamp.approved_anchor.clone()));

    let text = |result: CallToolResult| {
        result
            .content
            .into_iter()
            .filter_map(|content| {
                if let rmcp::model::ContentBlock::Text(text) = content {
                    Some(text.text)
                } else {
                    None
                }
            })
            .collect::<String>()
    };
    let receipt = text(result);
    let latest = text(
        core.cas_verification_latest(Parameters(VerificationListRequest {
            task_id: task.id.clone(),
            limit: None,
        }))
        .await
        .unwrap(),
    );
    let full = text(
        core.cas_verification_show(Parameters(VerificationShowRequest {
            id: recorded.id.clone(),
        }))
        .await
        .unwrap(),
    );
    eprintln!(
        "VERIFICATION_REPLAY summary_bytes={} receipt_bytes={} latest_bytes={} full_bytes={}",
        summary.len(),
        receipt.len(),
        latest.len(),
        full.len()
    );
    for compact in [&receipt, &latest] {
        assert!(
            compact.len() <= 2000,
            "successful verification repeats proof: {compact}"
        );
        assert!(compact.contains(&recorded.id));
        assert!(
            compact.contains("action=show"),
            "full proof needs a retrieval command"
        );
    }
    assert!(full.contains(&summary), "full proof must remain lossless");
    // A terminal or missing dispatch is never silently inferred as new authority.
    assert!(
        core.cas_verification_add(Parameters(
            serde_json::from_value(serde_json::json!({
                "task_id":task.id,"status":"approved","summary":"Unbound duplicate"
            }))
            .unwrap()
        ))
        .await
        .is_err()
    );
}

#[tokio::test]
async fn cas_5dc0_request_changes_recovers_a_blocked_parked_verifier_failure() {
    let mut env = TestEnvGuard::temp_home();
    let (_dir, core, task, dispatch) = fixture(&mut env);
    let findings = "Correction required with detailed findings. ".repeat(75);
    let failure = core.cas_verification_add(Parameters(serde_json::from_value(serde_json::json!({
        "task_id":task.id,"dispatch_id":dispatch.id,"coverage":r#"{"task goal":"findings"}"#, "status":"rejected","summary":findings
    })).unwrap())).await.unwrap();
    assert!(
        format!("{failure:?}").contains(&findings),
        "failure findings must stay complete"
    );
    let tasks = core.open_task_store().unwrap();
    let mut blocked = tasks.get(&task.id).unwrap();
    blocked.status = TaskStatus::Blocked;
    tasks.update(&blocked).unwrap();
    let result = core
        .cas_task_request_changes(Parameters(crate::mcp::tools::TaskRequestChangesRequest { class_audit: None,
            id: task.id.clone(),
            reason: "Fix the rejected delivery while keeping its ownership".into(),
        }))
        .await
        .expect("blocked parked deliveries need the same audited correction exit");
    assert_ne!(result.is_error, Some(true), "{result:?}");
    // cas-cff4: the output states what was sent, never implying a handoff.
    let output = format!("{result:?}");
    assert!(output.contains("Assignee implementer NOT notified"), "{output}");
    let reopened = tasks.get(&task.id).unwrap();
    assert_eq!(reopened.status, TaskStatus::Open);
    assert_eq!(reopened.assignee, task.assignee);
    assert!(reopened.deliverables.factory_branch_anchor.is_none());
    assert!(
        reopened
            .deliverables
            .historical_factory_branch_anchors
            .contains(&"a".repeat(40))
    );
    assert!(!reopened.pending_verification);
    assert_eq!(
        cas_store::get_verification_dispatch(&core.cas_root, &dispatch.id)
            .unwrap()
            .state,
        cas_types::VerificationDispatchState::Invalidated
    );
}
