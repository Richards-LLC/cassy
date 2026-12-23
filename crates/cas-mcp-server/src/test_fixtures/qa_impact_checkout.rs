//! Fixtures shared by `mcp_tests::qa_impact_checkout` and `cas-cli/src/mcp_app_tests/qa_impact_checkout.rs`.

use std::path::Path;
use cas_types::Task;
use crate::{CasCore, CasService};

pub fn git(repo: &Path, args: &[&str]) {
    let output = crate::bounded_process::Command::new("git").arg("-C").arg(repo).args(args)
        .env("GIT_AUTHOR_NAME", "Fixture").env("GIT_AUTHOR_EMAIL", "fixture@example.test")
        .env("GIT_COMMITTER_NAME", "Fixture").env("GIT_COMMITTER_EMAIL", "fixture@example.test")
        .output().unwrap();
    assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
}

pub fn registry(repo: &Path, id: &str) {
    std::fs::create_dir_all(repo.join("docs/qa")).unwrap();
    std::fs::write(repo.join("docs/qa/journeys.yaml"), format!(
        "version: 1\nupdated: '2026-11-21'\nmain_journeys: [{id}]\nsurfaces: ['app/**']\ninvariants:\n  ARRIVED: {{statement: Arrived, check: Read state}}\njourneys:\n- id: {id}\n  status: live\n  entry: {{url: /feature, trigger: Open}}\n  steps: [Arrive]\n  owners: ['app/**']\n  invariants: [ARRIVED]\n"
    )).unwrap();
}

pub fn fixture(env: &mut crate::test_env_guard::TestEnvGuard) -> (tempfile::TempDir, CasService, Task, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-qb", "main"]);
    std::fs::write(repo.join(".gitignore"), ".cas/\n").unwrap();
    git(repo, &["add", ".gitignore"]);
    git(repo, &["commit", "-qm", "base without metadata"]);
    let root = repo.join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='worker-metadata-fixture'\n[verification]\nenabled=false\n").unwrap();
    let worker = root.join("worktrees/reader");
    std::fs::create_dir_all(worker.parent().unwrap()).unwrap();
    git(repo, &["worktree", "add", "-qb", "factory/reader", worker.to_str().unwrap()]);
    registry(&worker, "WORKER-J");
    std::fs::write(worker.join("docs/PRODUCT_OVERVIEW.md"), "# Worker product\n").unwrap();
    std::fs::create_dir_all(worker.join("app")).unwrap();
    std::fs::write(worker.join("app/feature.rs"), "pub fn feature() {}\n").unwrap();
    git(&worker, &["add", "."]);
    git(&worker, &["commit", "-qm", "worker metadata"]);
    // Start creates its lane from the declared target, whose metadata is
    // newer than the primary checkout's currently checked-out main.
    git(&worker, &["branch", "epic/metadata"]);
    env.set("CAS_ROOT", &root);
    env.set("CAS_CLONE_PATH", &worker);
    env.set("CAS_AGENT_NAME", "reader");
    env.set("CAS_AGENT_ROLE", "worker");
    let core = CasCore::with_daemon(root, None, None);
    let mut agent = cas_types::Agent::new_with_role("reader-session".into(), "reader".into(), cas_types::AgentRole::Worker);
    agent.metadata.insert("clone_path".into(), worker.display().to_string());
    agent.pid = Some(std::process::id());
    core.open_agent_store().unwrap().register(&agent).unwrap();
    core.set_agent_id_for_testing(agent.id.clone());
    let mut task = Task::new("cas-metadata".into(), "Inspect app/feature.rs".into());
    task.assignee = Some(agent.name);
    task.origin_project = Some("worker-metadata-fixture".into());
    task.acceptance_criteria = "The feature path uses its own registry".into();
    task.notes = "Repro: caller supplied fixture".into();
    task.labels = vec!["from-finding".into(), "severity:broken".into(), "reach:secondary".into()];
    task.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:worker-metadata-fixture".into(), target_branch: "epic/metadata".into(),
    });
    core.open_task_store().unwrap().add(&task).unwrap();
    (dir, CasService::new(core, #[cfg(feature = "mcp-proxy")] None), task, worker)
}
