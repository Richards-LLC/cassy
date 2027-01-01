//! Fixtures shared by `mcp_tests::no_code_close` and `cas-cli/src/mcp_app_tests/no_code_close.rs`.

use cas_types::{Task, TaskStatus, TaskType};
use rmcp::handler::server::wrapper::Parameters;
use crate::{CasCore, CasService};
use crate::store::{
    open_agent_store, open_rule_store, open_skill_store, open_store, open_task_store,
    open_worktree_store,
};
use crate::test_env_guard::TestEnvGuard;
use cas_types::{Agent, AgentRole, TaskRisk, WorkTarget};
use std::path::{Path, PathBuf};

pub const PROJECT: &str = "cas-no-code-fixture";

pub const WORKER: &str = "nocode-worker";

pub const LANE: &str = "factory/nocode-worker";

/// Another task's delivery, named by its task id as factory commits are.
pub const OTHER: &str = "fix(cas-a0b1): another task's delivery";

pub const PROOF: &str = "https://example.test/deploys/month";

pub fn git_command(repo: &Path, args: &[&str]) -> crate::bounded_process::Command {
    let mut command = crate::bounded_process::Command::new("git");
    command.args(args)
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "CAS Test")
        .env("GIT_AUTHOR_EMAIL", "cas@example.test")
        .env("GIT_COMMITTER_NAME", "CAS Test")
        .env("GIT_COMMITTER_EMAIL", "cas@example.test")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null");
    command
}

pub fn git(repo: &Path, args: &[&str]) -> String {
    let output = git_command(repo, args).output().unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

pub struct Fixture {
    pub dir: tempfile::TempDir,
    pub _origin: tempfile::TempDir,
    pub worker: CasService,
    pub supervisor: CasService,
    /// The worker lane's tip: another task's unmerged delivery.
    pub foreign_tip: String,
}

impl Fixture {
    pub fn cas_dir(&self) -> PathBuf {
        self.dir.path().join(".cas")
    }

    pub fn task(&self, id: &str) -> Task {
        open_task_store(&self.cas_dir()).unwrap().get(id).unwrap()
    }

    pub fn put(&self, task: &Task) {
        let store = open_task_store(&self.cas_dir()).unwrap();
        if store.get(&task.id).is_ok() {
            store.update(task).unwrap();
        } else {
            store.add(task).unwrap();
        }
    }

    pub fn artifact(&self, task_id: &str) -> PathBuf {
        let path = self
            .dir
            .path()
            .join("durable-artifacts")
            .join(task_id)
            .join("receipt.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "deploy receipt\n").unwrap();
        path
    }
}

pub async fn call(service: &CasService, request: serde_json::Value) -> String {
    let request = serde_json::from_value(request).unwrap();
    service
        .task(Parameters(request))
        .await
        .unwrap()
        .content
        .into_iter()
        .filter_map(|content| match content {
            rmcp::model::ContentBlock::Text(text) => Some(text.text),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A repository whose `target` is on origin and whose worker lane ends in
/// another task's delivery, pushed but not merged; the worker works in a
/// linked worktree on that lane, as a factory worker does.
pub fn fixture(env: &mut TestEnvGuard, target: &str) -> Fixture {
    let origin = tempfile::tempdir().unwrap();
    git(origin.path(), &["init", "-q", "--bare"]);
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join(".gitignore"), ".cas/\ndurable-artifacts/\n").unwrap();
    git(repo, &["add", ".gitignore"]);
    git(repo, &["commit", "-q", "-m", "seed"]);
    git(repo, &["remote", "add", "origin", origin.path().to_str().unwrap()]);
    git(repo, &["push", "-q", "origin", "main"]);
    if target != "main" {
        git(repo, &["checkout", "-q", "-b", target]);
        git(repo, &["push", "-q", "origin", target]);
    }
    git(repo, &["checkout", "-q", "-b", LANE, target]);
    std::fs::write(repo.join("other.rs"), "pub fn other() {}\n").unwrap();
    git(repo, &["add", "other.rs"]);
    git(repo, &["commit", "-q", "-m", OTHER]);
    let foreign_tip = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["push", "-q", "origin", LANE]);
    git(repo, &["checkout", "-q", "main"]);

    let cas_dir = repo.join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    env.set("CAS_ROOT", &cas_dir);
    env.set("CAS_FACTORY_MODE", "1");
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    std::fs::write(
        cas_dir.join("config.toml"),
        format!(
            "[project]\ncanonical_id=\"{PROJECT}\"\n[factory]\nartifacts_root={:?}\n[verification]\nadvisory_only=false\nenabled=false\n[qa]\nmode='per_task'\n",
            repo.join("durable-artifacts").display().to_string()
        ),
    )
    .unwrap();
    open_store(&cas_dir).unwrap().init().unwrap();
    open_rule_store(&cas_dir).unwrap().init().unwrap();
    open_skill_store(&cas_dir).unwrap().init().unwrap();
    open_worktree_store(&cas_dir).unwrap().init().unwrap();
    open_task_store(&cas_dir).unwrap().init().unwrap();
    let worker_path = cas_dir.join("worktrees").join(WORKER);
    std::fs::create_dir_all(worker_path.parent().unwrap()).unwrap();
    git(repo, &["worktree", "add", "-q", worker_path.to_str().unwrap(), LANE]);
    std::fs::create_dir_all(worker_path.join(".cas")).unwrap();
    std::fs::write(
        worker_path.join(".cas/config.toml"),
        format!("[project]\ncanonical_id=\"{PROJECT}\"\n"),
    )
    .unwrap();
    let agents = open_agent_store(&cas_dir).unwrap();
    agents.init().unwrap();
    agents
        .register(&Agent::new_with_role(
            "nocode-worker-session".into(),
            WORKER.into(),
            AgentRole::Worker,
        ))
        .unwrap();
    agents
        .register(&Agent::new_with_role(
            "nocode-supervisor-session".into(),
            "supervisor".into(),
            AgentRole::Supervisor,
        ))
        .unwrap();
    let worker = CasCore::with_daemon(cas_dir.clone(), None, None);
    worker.set_agent_id_for_testing("nocode-worker-session".into());
    let supervisor = CasCore::with_daemon(cas_dir, None, None);
    supervisor.set_agent_id_for_testing("nocode-supervisor-session".into());
    Fixture {
        dir,
        _origin: origin,
        worker: CasService::new(worker, #[cfg(feature = "mcp-proxy")] None),
        supervisor: CasService::new(supervisor, #[cfg(feature = "mcp-proxy")] None),
        foreign_tip,
    }
}

pub fn assigned(id: &str, task_type: TaskType, target: &str) -> Task {
    let mut task = Task::new(id.into(), format!("no-code {id}"));
    task.task_type = task_type;
    task.status = TaskStatus::InProgress;
    task.assignee = Some(WORKER.into());
    task.risk = vec![TaskRisk::None];
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: format!("project:{PROJECT}"),
        target_branch: target.into(),
    });
    task
}

pub fn claim(f: &Fixture, id: &str) {
    open_agent_store(&f.cas_dir())
        .unwrap()
        .try_claim(id, "nocode-worker-session", 1800, Some("assigned"))
        .unwrap();
}

pub fn issue_delivery(f: &Fixture, id: &str, target: &str) -> (PathBuf, String) {
    let checkout = f.cas_dir().join("worktrees").join(WORKER);
    let lane = format!("{LANE}-{id}");
    git(&checkout, &["checkout", "-q", "-b", &lane, target]);
    let mut task = assigned(id, TaskType::Bug, target);
    task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: task.deliverables.work_target.clone().unwrap(),
        assignee: WORKER.into(), branch: lane.clone(),
        base_sha: git(&checkout, &["rev-parse", "HEAD"]),
    });
    f.put(&task);
    claim(f, id);
    let agents = open_agent_store(&f.cas_dir()).unwrap();
    let mut agent = agents.get("nocode-worker-session").unwrap();
    agent.metadata.insert("clone_path".into(), checkout.display().to_string());
    agents.update(&agent).unwrap();
    (checkout, lane)
}

/// The task closed on its proof and nothing of the lane was attributed to it.
pub fn assert_closed_without_lane(f: &Fixture, id: &str, response: &str) {
    let task = f.task(id);
    assert_eq!(task.status, TaskStatus::Closed, "{response}");
    assert!(
        !response.lines().any(crate::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff) && !response.contains("DELIVERY BRANCH UNRESOLVED"),
        "{response}"
    );
    assert_ne!(
        task.deliverables.factory_branch_anchor.as_deref(),
        Some(f.foreign_tip.as_str()),
        "another task's delivery must never become this task's anchor"
    );
    assert!(
        task.deliverables.parked_branch.is_none(),
        "{:?}",
        task.deliverables.parked_branch
    );
}

/// GH #1167: put an unnamed commit under the worker lane's foreign tip, the
/// way a lane carries a sync or an untagged commit from an earlier task. Under
/// cas-2387 that commit might be this task's work, so the worker's own close
/// keeps the delivery gates; the supervisor's review paths decide it.
pub fn bury_unnamed_lane_commit(f: &mut Fixture) {
    let worker_path = f.cas_dir().join("worktrees").join(WORKER);
    git(&worker_path, &["reset", "-q", "--hard", "HEAD~1"]);
    std::fs::write(worker_path.join("shared.txt"), "shared fixture\n").unwrap();
    git(&worker_path, &["add", "shared.txt"]);
    git(&worker_path, &["commit", "-q", "-m", "sync shared fixtures"]);
    std::fs::write(worker_path.join("other.rs"), "pub fn other() {}\n").unwrap();
    git(&worker_path, &["add", "other.rs"]);
    git(&worker_path, &["commit", "-q", "-m", OTHER]);
    f.foreign_tip = git(&worker_path, &["rev-parse", "HEAD"]);
    git(&worker_path, &["push", "-q", "-f", "origin", LANE]);
}

pub fn no_code_spike(id: &str, target: &str) -> Task {
    let mut spike = assigned(id, TaskType::Spike, target);
    spike.execution_note = Some("no-code".into());
    spike.external_ref = Some("art-c203".into());
    spike
}

/// What an operations task looks like after its first close parked it
/// (cas-3507): no execution_note, no commit of its own, a parked task branch
/// that was never pushed, and the conflict preflight flag that came with it.
pub fn parked_ops_task(id: &str) -> Task {
    let mut task = assigned(id, TaskType::Task, "main");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.parked_branch = Some(format!("{LANE}-{id}"));
    task.deliverables.merge_conflicted = true;
    task
}

pub const PR: &str = "https://github.com/example/cloud/pull/149";
