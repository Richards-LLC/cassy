//! Unit tests for the cas-95ce factory-branch merge-state close
//! gate ([`run_factory_branch_merge_gate`]). The gate sits at
//! `cas_task_close` line ~183, immediately after the existing
//! [`check_unmerged_epic_branches`] guard for epic-type tasks, and
//! BEFORE the close review policy / `supervisor_override` plumbing.
//!
//! Most tests isolate the merge-state helper. The missing-lane scope
//! repair regression also exercises the real update and close handlers.
//! Why the other tests use helpers:
//!
//! - The integration call site is mechanical (one
//!   `pattern-match { Proceed => {} | Reject(msg) => return tool_error(msg) }`
//!   block, mirroring the cas-code-review gate at line ~815).
//! - Bypass-immunity is enforced **structurally**: the gate
//!   function does not consume the bypass flag, and it runs at
//!   the merge-state insertion (currently `cas_task_close`
//!   ~line 184) — strictly upstream of the supervisor override
//!   evaluation. The test sets `req.supervisor_override = Some(true)` and confirms the gate
//!   still rejects, demonstrating bypass cannot reach this layer.
//!
//! Test layout mirrors the merge-state gate tests above.
use super::*;
use crate::test_env_guard::TestEnvGuard;
use crate::bounded_process::Command;
use tempfile::TempDir;

// A newly created epic exists only on origin; the worker's old parent
// and its prior review cycle must not supply integration evidence.
#[tokio::test]
async fn retargeted_remote_only_epic_parks_unmerged_delivery_cas_1cc7() {
    use crate::CasService;
    use cas_store::TaskStore;
    use cas_types::{Agent, AgentRole, WorkTarget};

    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    let dir = init_factory_repo("retarget-worker");
    let p = dir.path();
    let bare = tempfile::tempdir().unwrap();
    git(bare.path(), &["init", "-q", "--bare"]);
    git(
        p,
        &["remote", "add", "origin", bare.path().to_str().unwrap()],
    );
    git(p, &["branch", "epic/previous-cas-new-parent", "main"]);
    git(
        p,
        &["push", "-q", "origin", "main:epic/current-cas-new-parent"],
    );
    let branch = "factory/retarget-worker-cas-retarget";
    git(p, &["checkout", "-q", "-b", branch]);
    std::fs::write(p.join("delivery.rs"), "// cas-retarget delivery\n").unwrap();
    git(p, &["add", "delivery.rs"]);
    git(p, &["commit", "-q", "-m", "fix(cas-retarget): delivery"]);
    git(p, &["push", "-q", "origin", branch]);
    let tip = rev_parse_local(p, branch);
    let root = p.join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("config.toml"),
        "[project]\ncanonical_id = \"cas-retarget-fixture\"\n[verification]\nenabled = false\n",
    )
    .unwrap();
    env.set("CAS_ROOT", &root);
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    let core = CasCore::with_daemon(root.clone(), None, None);
    let store = core.open_task_store().unwrap();
    store.init().unwrap();
    let agents = core.open_agent_store().unwrap();
    agents.init().unwrap();
    agents
        .register(&Agent::new_with_role(
            "retarget-supervisor".into(),
            "supervisor".into(),
            AgentRole::Supervisor,
        ))
        .unwrap();
    core.set_agent_id_for_testing("retarget-supervisor".into());
    let mut task = Task::new("cas-retarget".into(), "Retargeted delivery".into());
    task.status = TaskStatus::InProgress;
    task.task_type = TaskType::Bug;
    task.assignee = Some("retarget-worker".into());
    task.risk = vec![TaskRisk::None];
    task.deliverables.factory_branch_anchor = Some(tip.clone());
    task.deliverables.parked_branch = Some(branch.into());
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:cas-retarget-fixture".into(),
        target_branch: "main".into(),
    });
    store.add(&task).unwrap();
    for (id, target) in [
        ("cas-old-parent", "main"),
        ("cas-new-parent", "epic/current-cas-new-parent"),
    ] {
        let mut epic = Task::new(id.into(), "Parent epic".into());
        epic.task_type = TaskType::Epic;
        if id == "cas-new-parent" {
            epic.branch = Some("epic/previous-cas-new-parent".into());
        }
        epic.deliverables.work_target = Some(WorkTarget {
            repo_selector: "project:cas-retarget-fixture".into(),
            target_branch: target.into(),
        });
        store.add(&epic).unwrap();
    }
    let supervisor_service = CasService::new(core, None);
    for request in [
        serde_json::json!({"action":"dep_add", "id":task.id, "to_id":"cas-old-parent", "dep_type":"parent"}),
        serde_json::json!({"action":"dep_remove", "id":task.id, "to_id":"cas-old-parent", "dep_type":"parent"}),
        serde_json::json!({"action":"dep_add", "id":task.id, "to_id":"cas-new-parent", "dep_type":"parent"}),
        serde_json::json!({"action":"update", "id":task.id, "target_branch":"epic/current-cas-new-parent"}),
    ] {
        let response = supervisor_service
            .task(Parameters(serde_json::from_value(request).unwrap()))
            .await
            .unwrap();
        assert_ne!(response.is_error, Some(true), "{response:?}");
    }
    assert!(!git_ref_exists(p, "epic/current-cas-new-parent"));
    assert!(!git_commit_is_ancestor(
        p,
        &tip,
        "origin/epic/current-cas-new-parent"
    ));
    agents
        .register(&Agent::new_with_role(
            "retarget-worker-id".into(),
            "retarget-worker".into(),
            AgentRole::Worker,
        ))
        .unwrap();
    env.set("CAS_AGENT_ROLE", "worker");
    let worker = CasCore::with_daemon(root.clone(), None, None);
    worker.set_agent_id_for_testing("retarget-worker-id".into());
    let service = CasService::new(worker, None);
    let response = service
        .task(Parameters(
            serde_json::from_value(
                serde_json::json!({"action":"close", "id":task.id, "reason":"ready for review"}),
            )
            .unwrap(),
        ))
        .await
        .unwrap();
    assert_eq!(
        store.get(&task.id).unwrap().status,
        TaskStatus::AwaitingMerge,
        "{response:?}"
    );
    assert_eq!(response.is_error, Some(true));
    assert!(response.content.iter().any(|content| matches!(content, rmcp::model::ContentBlock::Text(text) if text.text.lines().any(crate::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff))));
    let message = format!("{response:?}");
    assert!(
        message.contains("epic/current-cas-new-parent")
            && !message.contains("epic/previous-cas-new-parent"),
        "close must name the same effective target as show: {message}"
    );

    // A previously inherited child target also follows the renamed lane.
    let mut parked = store.get(&task.id).unwrap();
    parked
        .deliverables
        .work_target
        .as_mut()
        .unwrap()
        .target_branch = "epic/previous-cas-new-parent".into();
    store.update(&parked).unwrap();
    let shown = service
        .task(Parameters(
            serde_json::from_value(
                serde_json::json!({"action":"show", "id":task.id, "brief":true}),
            )
            .unwrap(),
        ))
        .await
        .unwrap();
    let shown = format!("{shown:?}");
    assert!(
        shown.contains("Target: project:cas-retarget-fixture @ epic/current-cas-new-parent"),
        "{shown}"
    );
    let epic = store.get("cas-new-parent").unwrap();
    let target = effective_close_work_target(&parked, Some(&epic)).unwrap();
    assert_eq!(target.target_branch, "epic/current-cas-new-parent");
    git(
        p,
        &[
            "push",
            "-q",
            "origin",
            &format!("{tip}:refs/heads/epic/current-cas-new-parent"),
        ],
    );
    let outcome =
        run_factory_branch_merge_gate(&parked, &base_req(&task.id), &target.target_branch, p);
    assert!(
        matches!(
            outcome,
            MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_)
        ),
        "merged delivery must pass the renamed target's ancestry gate: {outcome:?}"
    );

    // A frozen delivery target is repaired explicitly by its supervisor.
    let update = serde_json::json!({"action":"update", "id":task.id, "target_branch":"epic/current-cas-new-parent"});
    let refused = service
        .task(Parameters(serde_json::from_value(update.clone()).unwrap()))
        .await
        .unwrap_err();
    assert!(refused.message.contains("proof_scope_fix"), "{refused:?}");
    let mut repair = update;
    repair["proof_scope_fix"] = serde_json::json!(true);
    repair["reason"] = serde_json::json!("repair inherited target after epic rename");
    let refused = service
        .task(Parameters(serde_json::from_value(repair.clone()).unwrap()))
        .await
        .unwrap_err();

    assert_eq!(
        store.get(&task.id).unwrap().deliverables.work_target,
        parked.deliverables.work_target
    );
    env.set("CAS_AGENT_ROLE", "supervisor");
    let repaired = supervisor_service
        .task(Parameters(serde_json::from_value(repair).unwrap()))
        .await
        .unwrap();
    assert_ne!(repaired.is_error, Some(true), "{repaired:?}");
    let repaired = store.get(&task.id).unwrap();
    assert_eq!(repaired.status, TaskStatus::AwaitingMerge);
    assert!(repaired.same_parked_source(&parked));
    assert_eq!(
        repaired.deliverables.work_target.unwrap().target_branch,
        "epic/current-cas-new-parent"
    );
    let updated = supervisor_service.task(Parameters(serde_json::from_value(serde_json::json!({"action":"update", "id":"cas-new-parent", "target_branch":"epic/current-cas-new-parent"})).unwrap())).await.unwrap();
    assert_ne!(updated.is_error, Some(true), "{updated:?}");
    assert_eq!(
        store.get("cas-new-parent").unwrap().branch.as_deref(),
        Some("epic/current-cas-new-parent")
    );
}

pub fn git_command(dir: &std::path::Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@test")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@test")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null");
    command
}

pub fn git(dir: &std::path::Path, args: &[&str]) {
    let status = git_command(dir, args).status().expect("git");
    assert!(status.success(), "git {args:?} failed");
}

/// Build a repo with `main` carrying one seed commit, branch off
/// into `factory/<worker>`, and return the tempdir on the worker
/// branch. Caller adds whatever commits it wants on top.
fn init_factory_repo(worker: &str) -> TempDir {
    init_factory_repo_with_parent(worker, "main")
}

/// Same as [`init_factory_repo`] but the initial (parent) branch is
/// named `parent_branch` instead of the hardcoded `main` — used by
/// cas-c631's regression coverage to simulate a local-only
/// `epic/<slug>` parent branch.
fn init_factory_repo_with_parent(worker: &str, parent_branch: &str) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", parent_branch]);
    std::fs::write(p.join("seed.txt"), "seed\n").unwrap();
    git(p, &["add", "seed.txt"]);
    git(p, &["commit", "-q", "-m", "seed"]);
    git(p, &["checkout", "-q", "-b", &format!("factory/{worker}")]);
    dir
}

fn worker_task(assignee: &str) -> Task {
    Task {
        id: "cas-test1".to_string(),
        title: "worker task".to_string(),
        status: TaskStatus::InProgress,
        assignee: Some(assignee.to_string()),
        ..Default::default()
    }
}

fn base_req(id: &str) -> TaskCloseRequest {
    TaskCloseRequest {
        no_delivery: None,
        stranded_branch_override: None,
        id: id.to_string(),
        reason: None,
        supervisor_override: None,
        search_manifest: None,
        commit_receipt: None,
    }
}

/// Execute the machine calls in the epic timeout refusal, including every
/// advertised alternative, so guidance cannot offer an unusable escape.
#[tokio::test]
async fn epic_timeout_recovery_commands_execute_cas_bf13() {
    use crate::CasService;
    use cas_types::{Agent, AgentRole, VerificationProofBoundary};

    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    let (dir, _bare) = handoff_repo();
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    git(p, &["branch", "-D", "factory/worker"]);
    git(p, &["branch", "epic/timeout"]);
    git(p, &["push", "-q", "origin", "epic/timeout"]);
    let receipt = rev_parse_local(p, "origin/main");
    let cas_dir = crate::store::init_cas_dir(p).unwrap();
    env.set("CAS_ROOT", &cas_dir);
    std::fs::write(cas_dir.join("config.toml"), "[verification]\nenabled = true\n").unwrap();
    let core = CasCore::with_daemon(cas_dir.clone(), None, None);
    let actor = "cas-bf13-supervisor";
    core.open_agent_store().unwrap().register(&Agent::new_with_role(
        actor.into(), "supervisor".into(), AgentRole::Supervisor,
    )).unwrap();
    core.set_agent_id_for_testing(actor.into());
    let store = core.open_task_store().unwrap();
    let mut epic = Task::new("cas-bf13-epic".into(), "Timed-out epic".into());
    epic.task_type = TaskType::Epic;
    epic.status = TaskStatus::InProgress;
    epic.branch = Some("epic/timeout".into());
    epic.epic_verification_owner = Some(actor.into());
    epic.risk = vec![TaskRisk::None];
    store.add(&epic).unwrap();
    let service = CasService::new(core, None);
    let create_dispatch = |deadline| cas_store::create_verification_dispatch_bound(
        &cas_dir, &epic.id, "task-verifier", actor,
        &VerificationProofBoundary::task(), deadline, true,
    ).unwrap();
    let stale = create_dispatch(chrono::Utc::now() - chrono::Duration::minutes(1));
    cas_store::timeout_verification_dispatch(&cas_dir, &epic.id, chrono::Utc::now()).unwrap();
    let current = create_dispatch(chrono::Utc::now() + chrono::Duration::minutes(1));
    let stale_verdict = serde_json::from_value(serde_json::json!({
        "action": "add", "task_id": epic.id, "dispatch_id": stale.id,
        "status": "approved", "verification_type": "epic", "summary": "Reviewed old epic",
    })).unwrap();
    let old_result = service.verification(Parameters(stale_verdict)).await.unwrap();
    assert_ne!(old_result.is_error, Some(true), "{old_result:?}");
    assert_eq!(cas_store::get_verification_dispatch(&cas_dir, &current.id).unwrap().state,
        cas_types::VerificationDispatchState::Pending);
    cas_store::timeout_verification_dispatch(
        &cas_dir, &epic.id, chrono::Utc::now() + chrono::Duration::minutes(2),
    ).unwrap();
    let request = serde_json::json!({
        "action": "close", "id": epic.id, "supervisor_override": true,
        "commit_receipt": receipt,
        "reason": format!("shipped; verifier dispatch {} timed out", current.id),
    });
    let response = service.task(Parameters(serde_json::from_value(request).unwrap())).await.unwrap();
    assert_eq!(response.is_error, Some(true), "an unshipped epic cannot waive review");
    let text = response.content.iter().filter_map(|content| match content {
        rmcp::model::ContentBlock::Text(text) => Some(text.text.as_str()), _ => None,
    }).collect::<Vec<_>>().join("\n");
    // Backtick-delimited MCP payloads are the refusal's copyable interface.
    // Consume parameters, not prose; fill only the documented placeholders.
    let fields = regex::Regex::new(r#"(\w+)=("[^"]*"|<[^>]*>|[^\s]+)"#).unwrap();
    let commands: Vec<_> = text.split('`').skip(1).step_by(2).filter_map(|command| {
        let tool = command.split_whitespace().next()?;
        (tool.ends_with("verification") || tool.ends_with("task")).then(|| {
            let mut args = serde_json::Map::new();
            for capture in fields.captures_iter(command) {
                let key = &capture[1];
                let value = capture[2].trim_matches('"');
                args.insert(key.into(), match key {
                    "supervisor_override" => serde_json::json!(value == "true"),
                    "commit_receipt" => serde_json::json!(receipt),
                    "summary" => serde_json::json!("Reviewed assembled epic"),
                    _ => serde_json::json!(value),
                });
            }
            (tool.ends_with("verification"), serde_json::Value::Object(args))
        })
    }).collect();
    // Try every advertised alternate escape before recording the verdict.
    for (_, args) in commands.iter().filter(|(verification, args)| !verification && args.get("supervisor_override").is_some()) {
        let result = service.task(Parameters(serde_json::from_value(args.clone()).unwrap())).await.unwrap();
        assert_ne!(result.is_error, Some(true), "advertised recovery failed: {result:?}");
    }
    let verdicts: Vec<_> = commands.iter().filter(|(verification, _)| *verification).collect();
    assert_eq!(verdicts.len(), 1, "one exact-dispatch recovery command");
    for (_, args) in verdicts {
        assert_eq!(args["dispatch_id"], current.id);
        let result = service.verification(Parameters(serde_json::from_value(args.clone()).unwrap())).await.unwrap();
        assert_ne!(result.is_error, Some(true), "{result:?}");
    }
    let verdict = cas_store::get_verification_for_dispatch(&cas_dir, &current.id).unwrap().unwrap();
    assert_eq!(verdict.verification_type, VerificationType::Epic);
    assert_eq!(verdict.provenance, cas_types::VerificationProvenance::SupervisorDirect);
    for (_, args) in commands.iter().filter(|(verification, args)| !verification && args.get("supervisor_override").is_none()) {
        let result = service.task(Parameters(serde_json::from_value(args.clone()).unwrap())).await.unwrap();
        assert_ne!(result.is_error, Some(true), "{result:?}");
    }
    assert_eq!(store.get(&epic.id).unwrap().status, TaskStatus::Closed);
    assert_eq!(cas_store::get_verification_dispatch(&cas_dir, &stale.id).unwrap().state,
        cas_types::VerificationDispatchState::Resolved);
}
// --- cas-e33f (GH #1004): close after a worker → supervisor handoff -----

/// A `main` repo with a bare `origin` (so the trunk target is
/// remote-backed, the shape the GH #1004 staging target had) and a
/// worker branch `factory/worker` carrying one task commit.
fn handoff_repo() -> (TempDir, TempDir) {
    let bare = tempfile::tempdir().unwrap();
    git(bare.path(), &["init", "-q", "--bare"]);
    let dir = init_factory_repo("worker");
    let p = dir.path();
    git(p, &["remote", "add", "origin", bare.path().to_str().unwrap()]);
    git(p, &["push", "-q", "origin", "main"]);
    std::fs::write(p.join("delivery.rs"), "// task delivery\n").unwrap();
    git(p, &["add", "delivery.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task delivery"]);
    (dir, bare)
}

// --- cas-e74c (GH #80 / #62 symptoms 3-4): delivery-scoped guard -------
//
// The guard used to evaluate the worker's ENTIRE registered lane
// branch. Three real deadlocks followed: a cherry-pick delivery from a
// reused lane could never close even with a valid, target-reachable
// `commit_receipt`; a zero-commit task inherited the lane's unrelated
// commits; and work done on a clean task-local branch, merged before
// close, still bounced because the guard keyed on the lane name.

/// Commit with an explicit committer/author date so a test can place
/// commits before or after a task's attribution window.
fn git_at(dir: &std::path::Path, args: &[&str], date: &str) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@test")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@test")
        .env("GIT_AUTHOR_DATE", date)
        .env("GIT_COMMITTER_DATE", date)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .status()
        .expect("git");
    assert!(status.success(), "git {args:?} failed");
}

fn commit_file_at(dir: &std::path::Path, name: &str, body: &str, date: &str) {
    std::fs::write(dir.join(name), body).unwrap();
    git_at(dir, &["add", name], date);
    git_at(dir, &["commit", "-q", "-m", &format!("feat: {name}")], date);
}

fn window_at(epoch: i64, basis: &'static str) -> TaskCommitReceiptWindow {
    TaskCommitReceiptWindow {
        supervisor_override_reason: None,
        not_before: chrono::DateTime::from_timestamp(epoch, 0).unwrap(),
        basis,
        task_floor: chrono::DateTime::from_timestamp(epoch, 0).unwrap(),
        identity: TaskCommitIdentity::default(),
    }
}

fn head_sha(dir: &std::path::Path) -> String {
    let out = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(dir)
        .output()
        .expect("git rev-parse");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

pub fn commit_local(p: &std::path::Path, path: &str, message: &str) -> String {
    std::fs::write(p.join(path), format!("// {message}\n")).unwrap();
    git(p, &["add", path]);
    git(p, &["commit", "-q", "-m", message]);
    rev_parse_local(p, "HEAD")
}

/// cas-bdd2: the cas-cee5 cost shape. A four-path delivery is followed by
/// a long merge-heavy history: every merge rewrites a line beside each
/// delivered line, so each path's ownership walk takes `merge-base --all`
/// and two union diffs at every merge. Count real merge-base commands
/// across paths instead of asserting elapsed time on a loaded runner.
#[test]
fn multi_path_delivery_across_a_merge_heavy_history_fits_a_tight_budget_cas_bdd2() {
    const TRACE: &str = "CAS_TEST_BDD2_GIT_TRACE";
    const MERGES: usize = 150;
    let Some(trace) = std::env::var_os(TRACE) else {
        // Git tracing is confined to this child, not the parallel suite's
        // process environment. Reuse this case rather than add a helper test.
        let capture = tempfile::tempdir().unwrap();
        let trace = capture.path().join("git-trace.jsonl");
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tools::core::task::lifecycle::close_ops::merge_state_gate_tests::multi_path_delivery_across_a_merge_heavy_history_fits_a_tight_budget_cas_bdd2",
                "--nocapture",
            ])
            .env(TRACE, &trace)
            .env("GIT_TRACE2_EVENT", &trace)
            .output().unwrap();
        assert!(child.status.success(), "{}\n{}",
            String::from_utf8_lossy(&child.stdout), String::from_utf8_lossy(&child.stderr));
        // The child truncates the trace just before its measured section,
        // so a merge-base event proves the filter matched and the body ran.
        let events = std::fs::read_to_string(&trace).expect("child must execute the regression");
        assert!(events.lines().any(|line| {
            serde_json::from_str::<serde_json::Value>(line).expect("Git Trace2 JSON")["argv"][1] == "merge-base"
        }), "child must execute the regression");
        return;
    };
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let files = ["a.rs", "b.rs", "c.rs", "d.rs"];
    // The counter line predates the delivery; the delivery owns only the
    // line it adds, which every later merge leaves in place.
    for file in files {
        std::fs::write(p.join(file), "counter = 0;\n").unwrap();
    }
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "baseline counters"]);
    for file in files {
        std::fs::write(p.join(file), format!("delivered_{file}();\ncounter = 0;\n")).unwrap();
    }
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "cas-test1: four-path delivery"]);
    let delivery = head_sha(p);
    let mut stream = String::new();
    let mut mark = 1;
    let mut mainline = delivery.clone();
    let blob = |file: &str, counter: usize| format!("delivered_{file}();\ncounter = {counter};\n");
    for index in 0..MERGES {
        let side = mark;
        stream.push_str(&format!("commit refs/heads/side\nmark :{side}\n"));
        stream.push_str("committer fixture <fixture@example.test> 1767225600 +0000\n");
        let message = format!("side {index}\n");
        stream.push_str(&format!("data {}\n{message}from {mainline}\n", message.len()));
        for file in files {
            let content = blob(file, index + 1);
            stream.push_str(&format!("M 100644 inline {file}\ndata {}\n{content}\n", content.len()));
        }
        let merge = mark + 1;
        stream.push_str(&format!("commit refs/heads/merge-heavy\nmark :{merge}\n"));
        stream.push_str("committer fixture <fixture@example.test> 1767225600 +0000\n");
        let message = format!("merge side {index}\n");
        stream.push_str(&format!("data {}\n{message}from {mainline}\nmerge :{side}\n", message.len()));
        for file in files {
            let content = blob(file, index + 1);
            stream.push_str(&format!("M 100644 inline {file}\ndata {}\n{content}\n", content.len()));
        }
        mainline = format!(":{merge}");
        mark += 2;
    }
    let mut import = crate::bounded_process::Command::new("git")
        .args(["fast-import", "--quiet"])
        .current_dir(p)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        import.stdin.take().unwrap().write_all(stream.as_bytes()).unwrap();
    }
    assert!(import.wait().unwrap().success(), "fast-import failed");
    // Exclude fixture setup. Seed one path so concurrent cache misses in
    // the subsequent four-path call cannot change the operation count.
    // Without the cas-bdd2 memo, each remaining path repeats every merge.
    std::fs::write(&trace, "").unwrap();
    let first_path = vec![files[0].to_string()];
    assert_eq!(
        delivery_content_presence_on_target_for_paths(p, &delivery, "merge-heavy", Some(&first_path), false, &[], ContentBoundary::Delivery),
        DeliveryContentPresence::Present { paths: first_path },
    );
    let presence = delivery_content_presence_on_target(p, &delivery, "merge-heavy");
    assert_eq!(
        presence,
        DeliveryContentPresence::Present {
            paths: files.iter().map(|file| file.to_string()).collect()
        }
    );
    let events = std::fs::read_to_string(trace).unwrap();
    let merge_bases = events.lines().map(|line| {
        serde_json::from_str::<serde_json::Value>(line).expect("Git Trace2 JSON")
    }).filter(|event| {
        event["event"] == "start"
            && event["argv"][1] == "merge-base" && event["argv"][2] == "--all"
    }).count();
    assert!((1..=MERGES).contains(&merge_bases),
        "{merge_bases} merge-base calls for {MERGES} merges across {} paths; expected shared memoization",
        files.len());
}

// --- cas-2938: squash-equivalent live-ref convergence -------------------

fn rev_parse_local(dir: &std::path::Path, refname: &str) -> String {
    let out = crate::bounded_process::Command::new("git")
        .args(["rev-parse", refname])
        .current_dir(dir)
        .output()
        .expect("git rev-parse");
    assert!(out.status.success(), "rev-parse {refname} failed");
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    // cas-84b3: callers compare receipts against this independently
    // measured id; a short id would let a truncated receipt pass.
    assert_eq!(sha.len(), 40, "rev-parse {refname} must yield a full commit id: {sha}");
    sha
}

pub mod park;
#[cfg(test)]
mod merge_gate;
#[cfg(test)]
mod supervisor_close;
#[cfg(test)]
mod attribution;
#[cfg(test)]
mod delivery_content;
#[cfg(test)]
mod awaiting_merge_anchor;
