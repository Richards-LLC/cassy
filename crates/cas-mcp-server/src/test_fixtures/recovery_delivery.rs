//! Fixtures shared by `mcp_tests::recovery_delivery` and `cas-cli/src/mcp_app_tests/recovery_delivery.rs`.

use crate::store::{
    open_agent_store, open_rule_store, open_skill_store, open_store, open_task_store,
    open_worktree_store,
};
use crate::test_env_guard::TestEnvGuard;
use cas_types::{Agent, AgentRole, TaskRisk, WorkTarget};
use std::path::Path;
use cas_types::{Task, TaskStatus, VerificationStatus};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use crate::CasCore;
use crate::tools::TaskCloseRequest;

pub const TASK: &str = "cas-c6e1-fixture";

pub const WORKER: &str = "recovered-worker";

pub const BRANCH: &str = "factory/recovered-worker";

pub const OLD_BRANCH: &str = "factory/dead-worker";

pub fn git(repo: &Path, args: &[&str]) -> String {
    let output = crate::bounded_process::Command::new("git")
        .args(args)
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "CAS Test")
        .env("GIT_AUTHOR_EMAIL", "cas@example.test")
        .env("GIT_COMMITTER_NAME", "CAS Test")
        .env("GIT_COMMITTER_EMAIL", "cas@example.test")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

pub struct Recovery {
    pub dir: tempfile::TempDir,
    pub core: CasCore,
    pub worker_path: std::path::PathBuf,
    pub old: String,
    pub predecessor: String,
    pub final_tip: String,
}

pub fn fixture(env: &mut TestEnvGuard) -> Recovery {
    fixture_with_surface(env, "footer.css", false)
}

pub fn fixture_with_surface(env: &mut TestEnvGuard, surface: &str, evidence_gate: bool) -> Recovery {
    let (original_body, recovered_body) = match surface {
        "footer.css" => (".footer { gap: 4px; }\n", ".footer { gap: 8px; }\n"),
        path if path.ends_with(".ts") => (
            "logger.debug(\"render started\");\n",
            "logger.debug(\"render completed\");\n",
        ),
        _ => (
            "println!(\"status: waiting\");\n",
            "println!(\"status: ready\");\n",
        ),
    };
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join(".gitignore"), ".cas/\n").unwrap();
    git(repo, &["add", ".gitignore"]);
    git(repo, &["commit", "-q", "-m", "seed"]);
    git(repo, &["checkout", "-q", "-b", OLD_BRANCH]);
    std::fs::create_dir_all(repo.join(surface).parent().unwrap()).unwrap();
    std::fs::write(repo.join(surface), original_body).unwrap();
    git(repo, &["add", surface]);
    git(
        repo,
        &[
            "commit",
            "-q",
            "-m",
            "fix(cas-c6e1-fixture): original delivery",
        ],
    );
    let old = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-q", "-b", BRANCH]);
    std::fs::write(repo.join(surface), recovered_body).unwrap();
    git(repo, &["add", surface]);
    git(
        repo,
        &[
            "commit",
            "-q",
            "-m",
            "fix(cas-c6e1-fixture): recovered delivery",
        ],
    );
    let predecessor = git(repo, &["rev-parse", "HEAD"]);
    // The last commit merges unrelated, already-integrated epic content;
    // the delivered web tree stays identical to the predecessor, but QA
    // must still bind to the explicit final receipt, never that predecessor.
    git(repo, &["checkout", "-q", "main"]);
    std::fs::write(repo.join("epic.txt"), "current epic\n").unwrap();
    git(repo, &["add", "epic.txt"]);
    git(
        repo,
        &["commit", "-q", "-m", "chore(cas-other): epic update"],
    );
    git(repo, &["checkout", "-q", BRANCH]);
    git(
        repo,
        &[
            "merge",
            "-q",
            "--no-ff",
            "main",
            "-m",
            "merge current epic for cas-c6e1-fixture",
        ],
    );
    let final_tip = git(repo, &["rev-parse", "HEAD"]);
    // Remote refs provide a pushed delivery without any network dependency.
    git(
        repo,
        &[
            "update-ref",
            &format!("refs/remotes/origin/{BRANCH}"),
            &final_tip,
        ],
    );
    git(repo, &["update-ref", "refs/remotes/origin/main", "main"]);
    let cas_dir = repo.join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    env.set("CAS_ROOT", &cas_dir);
    env.set("CAS_FACTORY_MODE", "1");
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    std::fs::write(cas_dir.join("config.toml"),
        format!("[project]\ncanonical_id=\"cas-c6e1-fixture-project\"\n[verification]\nenabled=false\n[qa]\nmode='per_task'\nevidence_gate={evidence_gate}\n")).unwrap();
    open_store(&cas_dir).unwrap().init().unwrap();
    open_rule_store(&cas_dir).unwrap().init().unwrap();
    open_skill_store(&cas_dir).unwrap().init().unwrap();
    open_worktree_store(&cas_dir).unwrap().init().unwrap();
    // A real linked worker worktree is required for close's execution-root
    // validation; using the main checkout would test a different failure.
    git(repo, &["checkout", "-q", "main"]);
    let worker_path = cas_dir.join("worktrees").join(WORKER);
    std::fs::create_dir_all(worker_path.parent().unwrap()).unwrap();
    git(
        repo,
        &[
            "worktree",
            "add",
            "-q",
            worker_path.to_str().unwrap(),
            BRANCH,
        ],
    );
    std::fs::create_dir_all(worker_path.join(".cas")).unwrap();
    std::fs::write(
        worker_path.join(".cas/config.toml"),
        "[project]\ncanonical_id=\"cas-c6e1-fixture-project\"\n",
    )
    .unwrap();
    let tasks = open_task_store(&cas_dir).unwrap();
    tasks.init().unwrap();
    let agents = open_agent_store(&cas_dir).unwrap();
    agents.init().unwrap();
    agents
        .register(&Agent::new_with_role(
            "recovery-session".into(),
            WORKER.into(),
            AgentRole::Worker,
        ))
        .unwrap();
    agents
        .register(&Agent::new_with_role(
            "supervisor-session".into(),
            "supervisor".into(),
            AgentRole::Supervisor,
        ))
        .unwrap();
    let mut task = Task::new(TASK.into(), "Recover machine footer delivery".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some(WORKER.into());
    task.risk = vec![TaskRisk::None];
    task.demo_statement = "Read the machine footer with its status".into();
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:cas-c6e1-fixture-project".into(),
        target_branch: "main".into(),
    });
    // Exactly the incident: stale old-worker branch and new worker's
    // commit-hook predecessor anchor coexist before close with final receipt.
    task.deliverables.parked_branch = Some(OLD_BRANCH.into());
    task.deliverables.factory_branch_anchor = Some(predecessor.clone());
    task.deliverables
        .historical_factory_branch_anchors
        .push(old.clone());
    tasks.add(&task).unwrap();
    agents
        .try_claim(
            TASK,
            "recovery-session",
            1800,
            Some("authenticated recovery"),
        )
        .unwrap();
    let core = CasCore::with_daemon(cas_dir, None, None);
    core.set_agent_id_for_testing("recovery-session".into());
    Recovery {
        dir,
        core,
        worker_path,
        old,
        predecessor,
        final_tip,
    }
}

pub fn text(result: CallToolResult) -> String {
    result
        .content
        .into_iter()
        .filter_map(|content| match content {
            rmcp::model::ContentBlock::Text(text) => Some(text.text),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub async fn close_result(fixture: &Recovery) -> CallToolResult {
    fixture
        .core
        .cas_task_close(Parameters(TaskCloseRequest {
            no_delivery: None,
            id: TASK.into(),
            reason: Some("Recovered final pushed tip".into()),
            commit_receipt: Some(fixture.final_tip.clone()),
            supervisor_override: None,
            stranded_branch_override: None,
            search_manifest: None,
        }))
        .await
        .unwrap()
}

pub async fn close_output(fixture: &Recovery) -> String {
    text(close_result(fixture).await)
}

/// Point the fixture task's recorded start at `base` on the worker lane,
/// with no parked or anchored delivery yet.
pub fn start_on_lane(tasks: &dyn cas_store::TaskStore, base: &str) -> Task {
    let mut task = tasks.get(TASK).unwrap();
    task.deliverables.parked_branch = None;
    task.deliverables.factory_branch_anchor = None;
    task.deliverables.historical_factory_branch_anchors.clear();
    task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: task.deliverables.work_target.clone().unwrap(),
        assignee: WORKER.into(), branch: BRANCH.into(), base_sha: base.into(),
    });
    tasks.update(&task).unwrap();
    task
}

pub fn commit_file(path: &Path, file: &str, subject: &str) -> String {
    std::fs::write(path.join(file), format!("{subject}\n")).unwrap();
    git(path, &["add", file]);
    git(path, &["commit", "-qm", subject]);
    git(path, &["rev-parse", "HEAD"])
}

/// Resolve the current review first, then let the expired one report last.
pub fn record_late_verdict(
    root: &Path,
    owner: &str,
    current: cas_types::Verification,
    late: VerificationStatus,
) -> cas_types::Verification {
    use cas_store::VerificationStore;

    let store = cas_store::SqliteVerificationStore::open(root).unwrap();
    let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    let task = current.task_id.clone();
    let now = chrono::Utc::now();
    let old = cas_store::create_verification_dispatch(root, &task, owner, owner, now).unwrap();
    cas_store::timeout_verification_dispatch(root, &task, now).unwrap().unwrap();
    let new = cas_store::create_verification_dispatch(
        root, &task, owner, owner, now + chrono::Duration::minutes(10),
    ).unwrap();
    let mut prior = cas_types::Verification::new(format!("{}-late", current.id), task.clone());
    prior.verification_type = current.verification_type;
    prior.status = late;
    for (dispatch, mut row) in [(new, current), (old, prior)] {
        row.provenance = cas_types::VerificationProvenance::SupervisorDirect;
        row.agent_id = Some(owner.into());
        row.issuer_agent_id = row.agent_id.clone();
        row.dispatch_id = Some(dispatch.id.clone());
        store.add(&row).unwrap();
        cas_store::resolve_verification_dispatch_with_conn(&conn, &dispatch.id, owner, None, true).unwrap();
    }
    let history = store.get_latest_for_task(&task).unwrap().unwrap();
    assert_eq!(history.status, late);
    history
}
