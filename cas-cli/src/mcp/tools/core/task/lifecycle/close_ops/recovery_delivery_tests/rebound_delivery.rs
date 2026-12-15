use crate::mcp::tools::core::task::lifecycle::close_ops::recovery_delivery_tests::*;

/// GH #1944 (cas-f45f): the worker's own commit, recorded in this task's
/// delivery cycle when it was made, names the regression it fixes. Start and
/// close read it as this task's work; an unrecorded commit naming another
/// task still refuses.
#[tokio::test]
async fn recorded_own_commit_naming_another_task_stays_this_delivery_gh1944() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env);
    let repo = f.dir.path();
    let tasks = open_task_store(&repo.join(".cas")).unwrap();
    git(&f.worker_path, &["reset", "-q", "--hard", "main"]);
    let base = git(repo, &["rev-parse", "main"]);
    let mut task = start_on_lane(tasks.as_ref(), &base);
    // Each commit-hook anchor write appends to the open delivery cycle.
    for (file, subject) in [
        ("a.rs", "fix(post-chat): answer the hook question (cas-c6e1-fixture)"),
        ("b.rs", "fix(post-chat): a vague answer still answers the hook question (cas-7ecf)"),
        ("c.rs", "test(post-chat): cover the vague answer (cas-c6e1-fixture)"),
    ] {
        task.deliverables.factory_branch_anchor = Some(commit_file(&f.worker_path, file, subject));
        tasks.update(&task).unwrap();
    }
    let task = tasks.get(TASK).unwrap();
    let delivery = task_attribution::started_delivery(repo, &task).unwrap().unwrap();
    assert_eq!(delivery.commits.len(), 3, "{:?}", delivery.commits);
    task_commit_identity_in_repo(repo, &task, None).unwrap();

    // GH #2043: recycling may reopen the task. Its recorded commits and
    // original start must survive the real restart path without rewriting Git.
    let boundary = task.deliverables.factory_branch_start.clone();
    let tip = git(&f.worker_path, &["rev-parse", "HEAD"]);
    let mut reopened = task.clone();
    reopened.status = TaskStatus::Open;
    tasks.update(&reopened).unwrap();
    env.set("CAS_AGENT_ROLE", "worker");
    let restarted = text(f.core.cas_task_start_with_options(Parameters(
        crate::mcp::tools::TaskStartRequest { id: TASK.into(), brief: Some(true), force: None },
    )).await.unwrap());
    let resumed = tasks.get(TASK).unwrap();
    assert_eq!(resumed.status, TaskStatus::InProgress, "{restarted}");
    assert_eq!(resumed.deliverables.factory_branch_start, boundary);
    assert_eq!(git(&f.worker_path, &["rev-parse", "HEAD"]), tip);

    commit_file(&f.worker_path, "d.rs", "fix(cas-dddd): unrecorded other task");
    assert!(task_attribution::started_delivery(repo, &task).is_err());
}

/// GH #1988 (cas-f45f): a replacement lane imports the task's reviewed
/// hotfix with `--no-ff`. One imported commit is another task's reused red
/// test, which the supervisor granted. The rebind's delivery read must find
/// the merge, not drop it for that granted commit.
#[tokio::test]
async fn granted_commit_inside_no_ff_import_keeps_the_merge_gh1988() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env);
    let repo = f.dir.path();
    let cas_dir = repo.join(".cas");
    let tasks = open_task_store(&cas_dir).unwrap();
    let base = git(repo, &["rev-parse", "main"]);
    git(repo, &["switch", "-qc", "hotfix", "main"]);
    let reused = commit_file(repo, "red.rs", "test(cas-f4a2): replay the folded member");
    commit_file(repo, "fix.rs", "fix(cas-c6e1-fixture): judge own paths by net range");
    git(repo, &["switch", "-q", "main"]);
    git(&f.worker_path, &["reset", "-q", "--hard", "main"]);
    git(&f.worker_path, &["merge", "-q", "--no-ff", "hotfix", "-m", "Merge cas-c6e1-fixture repair"]);
    let merge = git(&f.worker_path, &["rev-parse", "HEAD"]);
    let task = start_on_lane(tasks.as_ref(), &base);
    assert!(task_attribution::started_delivery(repo, &task).is_err(), "ungranted import refuses");

    env.set("CAS_AGENT_ROLE", "supervisor");
    let supervisor = CasCore::with_daemon(cas_dir.clone(), None, None);
    supervisor.set_agent_id_for_testing("supervisor-session".into());
    supervisor.cas_task_request_changes(Parameters(crate::mcp::tools::TaskRequestChangesRequest { class_audit: None,
        id: TASK.into(),
        reason: format!("Reuse the red test merge_source={reused}"),
    })).await.unwrap();
    let granted = tasks.get(TASK).unwrap();
    let delivery = task_attribution::started_delivery(repo, &granted).unwrap().unwrap();
    assert_eq!(delivery.commits, vec![merge.clone()]);
    // Exercise rebind itself, including its branch/checkout/lease fences.
    let replacement = format!("{BRANCH}-{TASK}-recovery");
    git(&f.worker_path, &["switch", "-qc", &replacement]);
    supervisor.rebind_task_branch(TASK, &replacement, "Approve the authorized merged repair").unwrap();
    let rebound = tasks.get(TASK).unwrap();
    assert_eq!(rebound.deliverables.factory_branch_start.unwrap().branch, replacement);
    assert_eq!(git(&f.worker_path, &["rev-parse", "HEAD"]), merge);
}

/// GH #1593/#2159/#2197: an audited fresh task branch can replace a retired
/// park or a refused first park, without replacing a live review or park.
#[tokio::test]
async fn blocked_retarget_rebind_publishes_and_reparks_gh1593() {
    for case in ["retargeted", "park-refused", "pending-review", "blocked-park", "parked"] {
        let mut env = TestEnvGuard::temp_home();
        let mut f = fixture_with_surface(&mut env, "docs/delivery.md", false);
        let repo = f.dir.path();
        let root = repo.join(".cas");
        let tasks = open_task_store(&root).unwrap();
        let agents = open_agent_store(&root).unwrap();
        let mut worker = agents.get("recovery-session").unwrap();
        worker.metadata.insert("clone_path".into(), f.worker_path.display().to_string());
        agents.update(&worker).unwrap();
        env.set("CAS_AGENT_ROLE", "worker");
        env.set("CAS_AGENT_NAME", WORKER);
        env.set("CAS_AGENT_ID", "recovery-session");
        env.set("CAS_CLONE_PATH", &f.worker_path);
        git(&f.worker_path, &["reset", "-q", "--hard", "main"]);
        let mut task = start_on_lane(tasks.as_ref(), &git(repo, &["rev-parse", "main"]));
        task.depth = cas_types::TaskDepth::Light;
        task.demo_statement.clear();
        tasks.update(&task).unwrap();
        std::fs::create_dir_all(f.worker_path.join("docs")).unwrap();
        f.final_tip = commit_file(&f.worker_path, "docs/delivery.md", &format!("fix({TASK}): own delivery"));
        let original_tip = f.final_tip.clone();
        let mut captured = tasks.get(TASK).unwrap();
        captured.deliverables.factory_branch_anchor = Some(original_tip.clone());
        tasks.update(&captured).unwrap();
        let remote = tempfile::tempdir().unwrap();
        git(remote.path(), &["init", "-q", "--bare"]);
        git(repo, &["remote", "add", "origin", remote.path().to_str().unwrap()]);
        git(repo, &["push", "-q", "origin", "main", BRANCH]);
        if case != "park-refused" { close(&f).await; }
        let supervisor = CasCore::with_daemon(root.clone(), None, None);
        supervisor.set_agent_id_for_testing("supervisor-session".into());
        let target = if matches!(case, "retargeted" | "pending-review") {
            git(repo, &["switch", "-qc", "staging", "main"]);
            commit_file(repo, "target.txt", "staging base");
            git(repo, &["push", "-q", "origin", "staging"]);
            git(repo, &["switch", "-q", "main"]);
            env.set("CAS_AGENT_ROLE", "supervisor");
            supervisor.cas_task_update_with_target(
                serde_json::from_value(serde_json::json!({"id": TASK})).unwrap(),
                None, Some("staging"), true, Some("Carry the parked delivery to staging"), None,
            ).await.unwrap();
            "staging"
        } else { "main" };
        if case != "parked" {
            let mut held = tasks.get(TASK).unwrap();
            held.status = TaskStatus::Blocked;
            tasks.update(&held).unwrap();
        }
        if case == "pending-review" {
            cas_store::create_verification_dispatch(&root, TASK, "recovery-session", "supervisor-session",
                chrono::Utc::now() + chrono::Duration::hours(1)).unwrap();
        }
        let replacement = format!("{BRANCH}-{TASK}-r2");
        git(&f.worker_path, &["switch", "-qc", &replacement, target]);
        git(&f.worker_path, &["cherry-pick", &original_tip]);
        let before = tasks.get(TASK).unwrap();
        env.set("CAS_AGENT_ROLE", "supervisor");
        let result = supervisor.rebind_task_branch(TASK, &replacement, "Approve the fresh replacement delivery");
        let permitted = matches!(case, "retargeted" | "park-refused");
        assert_eq!(result.is_ok(), permitted, "{case}: {result:?}");
        if !permitted {
            assert_eq!(result.unwrap_err().code, rmcp::model::ErrorCode::INVALID_PARAMS);
            assert_eq!(serde_json::to_value(tasks.get(TASK).unwrap()).unwrap(), serde_json::to_value(before).unwrap());
            continue;
        }
        let rebound = tasks.get(TASK).unwrap();
        assert_eq!(rebound.deliverables.factory_branch_start.as_ref().unwrap().branch, replacement);
        assert!(rebound.deliverables.parked_branch.is_none());
        assert!(rebound.deliverables.historical_factory_branch_anchors.contains(&original_tip));
        env.set("CAS_AGENT_ROLE", "worker");
        f.core.cas_task_start_with_options(Parameters(crate::mcp::tools::TaskStartRequest {
            id: TASK.into(), brief: Some(true), force: None,
        })).await.unwrap();
        let hook = serde_json::from_value(serde_json::json!({
            "session_id":"recovery-session", "cwd":f.worker_path,
            "tool_name":"Bash", "tool_input":{"command":"git push -u origin HEAD"},
        })).unwrap();
        let guard = crate::hooks::handle_pre_tool_use(&hook, Some(&root)).unwrap();
        assert_eq!(serde_json::to_value(guard).unwrap().pointer("/hookSpecificOutput/permissionDecision")
            .and_then(serde_json::Value::as_str), Some("allow"));
        git(&f.worker_path, &["push", "-q", "-u", "origin", "HEAD"]);
        f.final_tip = git(&f.worker_path, &["rev-parse", "HEAD"]);
        let parked = close(&f).await;
        assert_eq!(parked.deliverables.parked_branch.as_deref(), Some(replacement.as_str()));
        assert_eq!(parked.deliverables.factory_branch_start.as_ref().unwrap().work_target.target_branch, target);
        assert_eq!(git(repo, &["rev-parse", BRANCH]), original_tip);
        assert_eq!(git(repo, &["rev-parse", &format!("origin/{BRANCH}")]), original_tip);
        assert_eq!(git(repo, &["rev-parse", &format!("origin/{replacement}")]), f.final_tip);
    }
}

/// GH #1888 (cas-f45f): the returned task's start records the worker lane,
/// while task start cut an empty `factory/<worker>-<task>` ref at the target
/// tip and checked it out. A ref merely named for the task is not its
/// delivery: close checks measure the recorded lane.
#[tokio::test]
async fn empty_per_task_ref_does_not_replace_the_recorded_lane_gh1888() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env);
    let repo = f.dir.path();
    let tasks = open_task_store(&repo.join(".cas")).unwrap();
    let task = start_on_lane(tasks.as_ref(), &git(repo, &["rev-parse", "main"]));
    let per_task = crate::factory_isolation::worker_task_branch(WORKER, TASK);
    git(&f.worker_path, &["switch", "-qc", &per_task, "main"]);
    assert_eq!(close_measured_factory_branch(repo, &task, WORKER), BRANCH);
}

/// GH #1962: a resumed delivery owns its implementation between a temporary
/// journey edit and its revert; the final tree owes no proof for that journey.
#[tokio::test]
async fn resumed_retargeted_delivery_uses_complete_net_scope_cas_ded9() {
    async fn status(core: &CasCore, state: &str) {
        core.cas_task_update(Parameters(serde_json::from_value(serde_json::json!({
            "id": TASK, "status": state,
        })).unwrap())).await.unwrap();
    }
    async fn start(core: &CasCore) {
        core.cas_task_start_with_options(Parameters(crate::mcp::tools::TaskStartRequest {
            id: TASK.into(), brief: Some(true), force: None,
        })).await.unwrap();
    }
    let mut env = TestEnvGuard::temp_home();
    let mut f = fixture_with_surface(&mut env, "note.txt", false);
    let repo = f.dir.path().to_path_buf();
    let root = repo.join(".cas");
    let tasks = open_task_store(&root).unwrap();
    let agents = open_agent_store(&root).unwrap();
    let mut worker = agents.get("recovery-session").unwrap();
    worker.metadata.insert("clone_path".into(), f.worker_path.display().to_string());
    agents.update(&worker).unwrap();
    env.set("CAS_AGENT_ROLE", "worker");
    let earlier = chrono::Utc::now() - chrono::Duration::hours(2);
    env.set("GIT_AUTHOR_DATE", earlier.to_rfc3339());
    env.set("GIT_COMMITTER_DATE", earlier.to_rfc3339());
    git(&f.worker_path, &["reset", "--hard", "main"]);
    let journey = "shared.journey.ts";
    let original = "const run = async () => {};\ntest('shared callback', run);\n";
    std::fs::write(f.worker_path.join(journey), original).unwrap();
    std::fs::create_dir_all(f.worker_path.join("changelog.d")).unwrap();
    std::fs::write(f.worker_path.join("changelog.d/README.md"), "Release fragments.\n").unwrap();
    git(&f.worker_path, &["add", "."]);
    git(&f.worker_path, &["commit", "-qm", "baseline shared callback"]);
    let base = git(&f.worker_path, &["rev-parse", "HEAD"]);
    git(&repo, &["reset", "--hard", &base]);
    git(&repo, &["branch", "epic/old", &base]);
    git(&repo, &["update-ref", "refs/remotes/origin/main", &base]);
    let mut task = tasks.get(TASK).unwrap();
    task.created_at = earlier - chrono::Duration::hours(1);
    task.depth = cas_types::TaskDepth::Light;
    task.demo_statement.clear();
    task.deliverables.factory_branch_anchor = None;
    task.deliverables.historical_factory_branch_anchors.clear();
    task.deliverables.parked_branch = Some(BRANCH.into());
    task.deliverables.work_target.as_mut().unwrap().target_branch = "epic/old".into();
    task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: task.deliverables.work_target.clone().unwrap(),
        assignee: WORKER.into(), branch: BRANCH.into(), base_sha: base.clone(),
    });
    // Creation time is immutable on update; seed the older task through add.
    tasks.delete(TASK).unwrap();
    tasks.add(&task).unwrap();
    std::fs::write(f.worker_path.join(journey), original.replace("shared callback", "temporary callback")).unwrap();
    git(&f.worker_path, &["add", journey]);
    git(&f.worker_path, &["commit", "-qm", &format!("test({TASK}): temporary journey edit")]);
    let edit = git(&f.worker_path, &["rev-parse", "HEAD"]);
    task.deliverables.factory_branch_anchor = Some(edit.clone());
    tasks.update(&task).unwrap();
    status(&f.core, "blocked").await;
    let supervisor = CasCore::with_daemon(root.clone(), None, None);
    supervisor.set_agent_id_for_testing("supervisor-session".into());
    env.set("CAS_AGENT_ROLE", "supervisor");
    // e5c1 rebinds empty sources; this nonempty retarget retains its audit.
    supervisor.cas_task_update_with_target(
        serde_json::from_value(serde_json::json!({"id": TASK})).unwrap(),
        None, Some("main"), true,
        Some("Retarget the resumed delivery to the current train"), None,
    ).await.unwrap();
    env.set("CAS_AGENT_ROLE", "worker");
    status(&f.core, "open").await;
    start(&f.core).await;
    let resumed = tasks.get(TASK).unwrap();
    assert_eq!(resumed.deliverables.factory_branch_start.as_ref().unwrap().work_target.target_branch, "epic/old");
    assert_eq!(resumed.deliverables.work_target.as_ref().unwrap().target_branch, "main");
    // A target-sync merge imports a sibling, splitting attribution ranges.
    std::fs::write(repo.join("sibling.py"), "sibling = True\n").unwrap();
    git(&repo, &["add", "sibling.py"]);
    git(&repo, &["commit", "-qm", "fix(cas-beef): sibling delivery"]);
    git(&repo, &["update-ref", "refs/remotes/origin/main", "main"]);
    git(&f.worker_path, &["merge", "--no-ff", "main", "-m", "merge current target"]);
    std::fs::write(f.worker_path.join("parser.py"), "supported = True\n").unwrap();
    let fragment = format!("changelog.d/{TASK}.md");
    std::fs::write(f.worker_path.join(&fragment), "### Fixed — Checks\n\n- **Resume delivery checks** — Preserve the delivered parser correction.\n").unwrap();
    git(&f.worker_path, &["add", "parser.py", &fragment]);
    git(&f.worker_path, &["commit", "-qm", "fix(parser): retain implementation"]);
    // A source task named as context is not a foreign ownership claim.
    std::fs::write(f.worker_path.join(journey), original.replace("shared callback", "ported callback")).unwrap();
    git(&f.worker_path, &["add", journey]);
    git(&f.worker_path, &["commit", "-qm", "test(journeys): port barrier from cas-e074"]);
    status(&f.core, "blocked").await;
    status(&f.core, "open").await;
    start(&f.core).await;
    std::fs::write(f.worker_path.join(journey), original).unwrap();
    git(&f.worker_path, &["add", journey]);
    git(&f.worker_path, &["commit", "-qm", "test(journeys): restore the released journey"]);
    f.final_tip = git(&f.worker_path, &["rev-parse", "HEAD"]);
    git(&repo, &["update-ref", &format!("refs/remotes/origin/{BRANCH}"), &f.final_tip]);
    // Match commit-time capture: retain the old checkpoint and record the
    // actual pushed delivery, rather than testing an unrelated stale anchor.
    let mut current = tasks.get(TASK).unwrap();
    current.deliverables.historical_factory_branch_anchors.push(edit);
    current.deliverables.factory_branch_anchor = Some(f.final_tip.clone());
    tasks.update(&current).unwrap();
    let history = agents.get_lease_history(TASK, None).unwrap();
    // Durable-anchor fallback must cover the same full first-parent delivery
    // even when old installed metadata cannot validate the original start.
    let window = resolve_task_commit_receipt_window(current.created_at, &history,
        task_commit_identity(&current, Some(f.final_tip.clone())));
    let ranges = task_attribution::range_bounds(&repo, "main", &window, Some(&f.final_tip)).unwrap();
    let paths = task_attribution::paths(&repo, "main", &window, Some(&f.final_tip)).unwrap();
    let required = crate::factory_worker_check::stability::required(
        &repo, &f.final_tip, "main", &paths, Some(&ranges));
    assert!(paths.contains(&"parser.py".into()) && paths.contains(&fragment), "{ranges:?}: {paths:?}");
    assert!(!paths.contains(&"sibling.py".into()));
    assert!(required.unwrap().is_empty());
    let parked = close(&f).await;
    assert_eq!(parked.deliverables.factory_branch_anchor.as_deref(), Some(f.final_tip.as_str()));
    // Surviving ambiguous callbacks still fail closed, unlike the reverted edit.
    std::fs::write(f.worker_path.join(journey), original.replace("shared callback", "actual callback")).unwrap();
    git(&f.worker_path, &["add", journey]);
    git(&f.worker_path, &["commit", "-qm", "test: actual changed callback"]);
    let ambiguous = git(&f.worker_path, &["rev-parse", "HEAD"]);
    assert!(crate::factory_worker_check::stability::required(&repo, &ambiguous, "main",
        &[journey.into()], Some(&[(base, ambiguous.clone())])).is_err());
    std::fs::write(f.worker_path.join("foreign.py"), "foreign = True\n").unwrap();
    git(&f.worker_path, &["add", "foreign.py"]);
    git(&f.worker_path, &["commit", "-qm", "fix(cas-beef): foreign delivery"]);
    let mut active = current;
    active.status = TaskStatus::InProgress;
    assert!(task_commit_identity_in_repo(&repo, &active, None).is_err());
}

#[tokio::test]
async fn missing_stability_proof_warns_and_parks_without_override_gh2041() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture_with_surface(&mut env, "note.txt", false);
    let repo = f.dir.path();
    git(&f.worker_path, &["reset", "--hard", "main"]);
    let tasks = open_task_store(&repo.join(".cas")).unwrap();
    start_on_lane(tasks.as_ref(), &git(repo, &["rev-parse", "main"]));
    std::fs::write(f.worker_path.join("owned.test.js"), "test('custom config case', () => {});\n").unwrap();
    git(&f.worker_path, &["add", "owned.test.js"]);
    git(&f.worker_path, &["commit", "-qm", "test(cas-c6e1-fixture): custom config case"]);
    let tip = git(&f.worker_path, &["rev-parse", "HEAD"]);
    git(repo, &["update-ref", &format!("refs/remotes/origin/{BRANCH}"), &tip]);
    let parked = text(f.core.cas_task_close(Parameters(TaskCloseRequest {
        id: TASK.into(), reason: Some("Custom runner config delivery".into()),
        commit_receipt: Some(tip.clone()), supervisor_override: None,
        no_delivery: None, stranded_branch_override: None, search_manifest: None,
    })).await.unwrap());
    assert_eq!(tasks.get(TASK).unwrap().status, TaskStatus::AwaitingMerge, "{parked}");
    assert!(crate::gates::codes_in(&tasks.get(TASK).unwrap().notes).contains(&"G-61"));
    assert!(crate::factory_worker_check::PassingTests::new(&repo.join(".cas"), &f.worker_path, &tip)
        .packages().is_empty());
}

/// The request arguments of the command a refusal emits (its backticked span
/// containing every needle); prose and reason wording stay free to change.
fn emitted_command(refusal: &str, needles: &[&str]) -> Option<serde_json::Map<String, serde_json::Value>> {
    let command = refusal.split('`').find(|part| needles.iter().all(|needle| part.contains(needle)))?;
    let mut arguments = serde_json::Map::new();
    for token in shell_words::split(command).unwrap() {
        if let Some((key, value)) = token.split_once('=') {
            if key == "action" { continue; }
            arguments.insert(key.into(), if key == "supervisor_override" {
                serde_json::Value::Bool(value.parse().unwrap())
            } else { value.into() });
        }
    }
    Some(arguments)
}

/// pulse-card PR638: a worker anchor and a foreign test follow-up are already
/// integrated, but neither merge CI nor a supervisor's note is a review verdict.
#[tokio::test]
async fn contained_pr_accepts_authenticated_supervisor_review_cas_b73e() {
    let mut env = TestEnvGuard::temp_home();
    for history in ["review", "typed-error", "legacy-error", "typed-rejected", "absent"] {
    let f = fixture_with_surface(&mut env, "service.py", false);
    let repo = f.dir.path();
    let root = repo.join(".cas");
    let tasks = open_task_store(&root).unwrap();
    let base = git(repo, &["rev-parse", "main"]);
    std::fs::write(f.worker_path.join("followup.test.py"), "assert True\n").unwrap();
    git(&f.worker_path, &["add", "followup.test.py"]);
    git(&f.worker_path, &["commit", "-qm", "test(cas-other): PR-only follow-up"]);
    let pr_head = git(&f.worker_path, &["rev-parse", "HEAD"]);
    git(repo, &["merge", "--no-ff", BRANCH, "-m", "Merge PR638"]);
    // The PR follow-up belongs to the integrated PR, not the parked worker
    // delivery. Keep the worker branch at its actual immutable receipt.
    git(&f.worker_path, &["reset", "--hard", &f.final_tip]);
    let merged = git(repo, &["rev-parse", "main"]);
    git(repo, &["update-ref", "refs/remotes/origin/main", &merged]);
    let origin = repo.join(".git/contained-origin.git");
    git(repo, &["init", "-q", "--bare", origin.to_str().unwrap()]);
    git(repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(repo, &["push", "-q", "origin", "main", BRANCH]);
    let mut task = tasks.get(TASK).unwrap();
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(f.final_tip.clone());
    task.deliverables.parked_branch = Some(BRANCH.into());
    task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: task.deliverables.work_target.clone().unwrap(),
        assignee: WORKER.into(), branch: BRANCH.into(), base_sha: base,
    });
    task.deliverables.delivery_pr_number = Some(638);
    task.notes = "no changelog: disposable recovery fixture; supervisor read the diff".into();
    tasks.update(&task).unwrap();
    let config = root.join("config.toml");
    std::fs::write(&config, std::fs::read_to_string(&config).unwrap()
        .replace("enabled=false", "enabled=true")
        .replace("mode='per_task'", "mode='batch'")).unwrap();
    env.set("CAS_AGENT_ROLE", "supervisor");
    let supervisor = CasCore::with_daemon(root.clone(), None, None);
    supervisor.set_agent_id_for_testing("supervisor-session".into());
    let request = || Parameters(TaskCloseRequest {
        id: TASK.into(), reason: Some("Recover integrated PR delivery".into()),
        commit_receipt: Some(f.final_tip.clone()), supervisor_override: None,
        no_delivery: None, stranded_branch_override: None, search_manifest: None,
    });
    let verifications = supervisor.open_verification_store().unwrap();
    let mut prior_error = None;
    if history.ends_with("error") || history.ends_with("rejected") {
        let dispatch = history.starts_with("typed").then(|| {
            let proof = crate::mcp::tools::core::task::lifecycle::repository_proof::capture_repository_proof_at_target(
                repo, "main", vec![f.final_tip.clone()],
            ).unwrap();
            cas_store::create_verification_dispatch_bound(
                &root, TASK, "supervisor-session", "supervisor-session",
                &cas_types::VerificationProofBoundary::task_at(proof),
                chrono::Utc::now() + chrono::Duration::minutes(10), false,
            ).unwrap()
        });
        let mut error = cas_types::Verification::new("ver-bwrap-error".into(), TASK.into());
        error.status = if history.ends_with("rejected") { VerificationStatus::Rejected } else { VerificationStatus::Error };
        error.summary = "Reviewer sandbox startup failed before review".into();
        error.dispatch_id = dispatch.as_ref().map(|dispatch| dispatch.id.clone());
        if dispatch.is_some() {
            error.provenance = cas_types::VerificationProvenance::SupervisorDirect;
            error.agent_id = Some("supervisor-session".into());
            error.issuer_agent_id = error.agent_id.clone();
            verifications.add(&error).unwrap();
        } else {
            error.provenance = cas_types::VerificationProvenance::System;
            cas_store::add_system_verification(&root, &error).unwrap();
        }
        if let Some(dispatch) = dispatch {
            let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
            cas_store::resolve_verification_dispatch_with_conn(
                &conn, &dispatch.id, "supervisor-session", None, true,
            ).unwrap();
        }
        prior_error = Some(serde_json::to_value(error).unwrap());
    }
    let dispatch_before = cas_store::get_latest_verification_dispatch(&root, TASK).unwrap();
    let held = text(supervisor.cas_task_close(request()).await.unwrap());
    assert!(crate::gates::codes_in(&held).contains(&"G-70"), "{held}");
    assert_eq!(tasks.get(TASK).unwrap().status, TaskStatus::AwaitingMerge);
    assert_eq!(serde_json::to_value(cas_store::get_latest_verification_dispatch(&root, TASK).unwrap()).unwrap(), serde_json::to_value(&dispatch_before).unwrap());
    if history == "typed-rejected" {
        // A rejection keeps its authority: G-70 recommends no override, the
        // override itself is refused, and the verdict survives both. The route
        // it names declines the delivery so a correction is reviewed again.
        assert!(emitted_command(&held, &["supervisor_override=true"]).is_none(), "{held}");
        let overridden = text(supervisor.cas_task_close(Parameters(TaskCloseRequest {
            id: TASK.into(), reason: Some("Reviewed the integrated historical delivery".into()),
            commit_receipt: Some(f.final_tip.clone()), supervisor_override: Some(true),
            no_delivery: None, stranded_branch_override: None, search_manifest: None,
        })).await.unwrap());
        assert!(crate::gates::codes_in(&overridden).contains(&"G-70"), "{overridden}");
        assert_eq!(tasks.get(TASK).unwrap().status, TaskStatus::AwaitingMerge);
        assert_eq!(verifications.get_latest_for_task(TASK).unwrap().unwrap().status, VerificationStatus::Rejected);
        let route = emitted_command(&held, &["task action=request_changes"]).unwrap_or_else(|| panic!("{held}"));
        supervisor.cas_task_request_changes(Parameters(serde_json::from_value(route.into()).unwrap())).await.unwrap();
        assert_ne!(tasks.get(TASK).unwrap().status, TaskStatus::AwaitingMerge);
        continue;
    }
    if history != "review" {
        // Replay the machine command actually emitted by G-70, including its
        // reason; changes to human prose or reason wording cannot break this.
        let arguments = emitted_command(&held, &["task action=close", "supervisor_override=true"]).unwrap();
        let replay = || Parameters(serde_json::from_value::<TaskCloseRequest>(arguments.clone().into()).unwrap());
        assert_eq!(replay().0.id, TASK);
        assert_eq!(replay().0.commit_receipt.as_deref(), Some(f.final_tip.as_str()));
        assert_eq!(replay().0.supervisor_override, Some(true));
        // An environment role cannot give the worker supervisor authority.
        let _ = f.core.cas_task_close(replay()).await;
        assert_eq!(tasks.get(TASK).unwrap().status, TaskStatus::AwaitingMerge);
        // Missing integration refuses without discarding the original Error.
        git(repo, &["reset", "--hard", &task.deliverables.factory_branch_start.as_ref().unwrap().base_sha]);
        git(repo, &["push", "-q", "--force", "origin", "main"]);
        let _ = supervisor.cas_task_close(replay()).await;
        assert_ne!(tasks.get(TASK).unwrap().status, TaskStatus::Closed);
        git(repo, &["reset", "--hard", &merged]);
        git(repo, &["push", "-q", "--force", "origin", "main"]);
        let output = text(supervisor.cas_task_close(replay()).await.unwrap());
        assert_eq!(tasks.get(TASK).unwrap().status, TaskStatus::Closed, "{history}: {output}");
        let latest = verifications.get_latest_for_task(TASK).unwrap().unwrap();
        assert_eq!(latest.status, VerificationStatus::Skipped);
        assert_eq!(latest.agent_id.as_deref(), Some("supervisor-session"));
        assert!(tasks.get(TASK).unwrap().notes.contains(arguments["reason"].as_str().unwrap()));
        if let Some(error) = prior_error {
            assert_eq!(serde_json::to_value(verifications.get("ver-bwrap-error").unwrap()).unwrap(), error);
        }
        assert!(!matches!(verifications.get_latest_for_task(TASK).unwrap(), Some(verdict) if verdict.status == VerificationStatus::Approved));
        assert_eq!(serde_json::to_value(cas_store::get_latest_verification_dispatch(&root, TASK).unwrap()).unwrap(), serde_json::to_value(dispatch_before).unwrap());
        continue;
    }
    let contained = supervisor.worktree_merge(
        BRANCH, false, Some(TASK), true, Some(false), false, None,
    ).await.unwrap();
    assert_ne!(contained.is_error, Some(true), "{contained:?}");
    assert_eq!(git(repo, &["rev-parse", "main"]), merged);
    assert!(cas_store::get_latest_verification_dispatch(&root, TASK).unwrap().is_none());
    let review = || Parameters(serde_json::from_value(serde_json::json!({
        "task_id": TASK, "dispatch_id": null, "status": "approved", "summary": "Reviewed integrated PR delivery"
    })).unwrap());
    // A source that is merely parked cannot take this post-integration path.
    git(repo, &["update-ref", "refs/heads/main", &task.deliverables.factory_branch_start.as_ref().unwrap().base_sha]);
    git(repo, &["push", "-q", "--force", "origin", "main"]);
    assert!(supervisor.cas_verification_add(review()).await.is_err());
    assert!(cas_store::get_latest_verification_dispatch(&root, TASK).unwrap().is_none());
    git(repo, &["reset", "--hard", &merged]);
    git(repo, &["push", "-q", "--force", "origin", "main"]);
    // A prior verdict is substantive review history, not a missing review.
    let verifications = supervisor.open_verification_store().unwrap();
    let mut prior = cas_types::Verification::new("ver-prior-review".into(), TASK.into());
    prior.status = VerificationStatus::Rejected;
    verifications.add(&prior).unwrap();
    assert!(supervisor.cas_verification_add(review()).await.is_err());
    assert!(cas_store::get_latest_verification_dispatch(&root, TASK).unwrap().is_none());
    verifications.delete(&prior.id).unwrap();
    let recorded = supervisor.cas_verification_add(review()).await
        .expect("contained delivery must accept an authenticated review");
    assert_ne!(recorded.is_error, Some(true), "{recorded:?}");
    let dispatch = cas_store::get_latest_verification_dispatch(&root, TASK).unwrap().unwrap();
    let proof = dispatch.repository.as_ref().unwrap();
    assert_eq!(proof.head_commit, merged);
    assert_eq!(proof.target_branch.as_deref(), Some("main"));
    assert_eq!(proof.anchor_commits, vec![f.final_tip.clone()]);
    git(repo, &["merge-base", "--is-ancestor", &pr_head, &proof.head_commit]);
    let verdict = cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap().unwrap();
    assert_eq!(verdict.status, VerificationStatus::Approved);
    assert_eq!(verdict.provenance, cas_types::VerificationProvenance::SupervisorDirect);
    let closed = text(supervisor.cas_task_close(request()).await.unwrap());
    assert_eq!(tasks.get(TASK).unwrap().status, TaskStatus::Closed, "{closed}");
    }
}
