//! Fixtures shared by `mcp_tests::premerge_verification` and `cas-cli/src/mcp_app_tests/premerge_verification.rs`.

use std::path::{Path, PathBuf};
use cas_types::{Task, Verification, VerificationDispatch};
use crate::bounded_process::Command;
use crate::CasCore;
use crate::tools::core::workflow::premerge_verification::git;
use crate::test_env_guard::TestEnvGuard;

pub fn run(repo: &Path, args: &[&str]) -> String {
    git(repo, &["-c", "user.name=t", "-c", "user.email=t@example.invalid"].iter().chain(args).copied().collect::<Vec<_>>()).unwrap()
}

pub fn commit_file(repo: &Path, path: &str, body: &str, message: &str) -> String {
    let file = repo.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, body).unwrap();
    run(repo, &["add", "-A"]);
    run(repo, &["commit", "-q", "-m", message]);
    run(repo, &["rev-parse", "HEAD"])
}

pub fn record_supervisor_rejection(root: &Path, verdict: &Verification, dispatch: &VerificationDispatch) {
    let mut connection = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    let transaction = connection.transaction().unwrap();
    cas_store::add_verification_with_conn(&transaction, verdict).unwrap();
    assert!(cas_store::resolve_verification_dispatch_with_conn(
        &transaction, &dispatch.id, &dispatch.owner_agent_id, None, true,
    ).unwrap().is_some());
    transaction.commit().unwrap();
}

pub struct BatchDelivery {
    pub _env: TestEnvGuard,
    pub dir: tempfile::TempDir,
    pub root: PathBuf,
    pub core: CasCore,
    pub task: Task,
    pub source: String,
    pub target: String,
}

/// An awaiting-merge delivery whose standard review is required in batch mode.
pub fn batch_delivery(id: &str) -> BatchDelivery {
    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    run(repo, &["init", "-q", "-b", "main"]);
    run(repo, &["config", "user.name", "Fixture"]);
    run(repo, &["config", "user.email", "fixture@example.invalid"]);
    let target = commit_file(repo, ".gitignore", ".cas/\n", "base");
    run(repo, &["checkout", "-q", "-b", "factory/w"]);
    let source = commit_file(repo, "work.txt", "delivery\n", "delivery");
    run(repo, &["checkout", "-q", "main"]);
    let root = crate::store::init_cas_dir(repo).unwrap();
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='fixture'\n[qa]\nmode='batch'\nvisual_gate='delivery'\n[verification]\nenabled=true\nadvisory_only=false\n").unwrap();
    env.set("CAS_ROOT", &root);
    let core = CasCore::with_daemon(root.clone(), None, None);
    core.set_agent_id_for_testing("candidate-owner".into());
    core.open_agent_store().unwrap().register(&cas_types::Agent::new_with_role(
        "candidate-owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
    )).unwrap();
    let mut task = Task::new(id.into(), "Slow immutable candidate".into());
    task.origin_project = Some("fixture".into());
    task.status = cas_types::TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(source.clone());
    task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: cas_types::WorkTarget { repo_selector: "project:fixture".into(), target_branch: "main".into() },
        branch: "factory/w".into(), assignee: "worker".into(), base_sha: target.clone(),
    });
    core.open_task_store().unwrap().add(&task).unwrap();
    BatchDelivery { _env: env, dir, root, core, task, source, target }
}

pub fn landed(repo: &Path, source: &str, target: &str) -> bool {
    Command::new("git").current_dir(repo).args(["merge-base", "--is-ancestor", source, target])
        .status().unwrap().success()
}
