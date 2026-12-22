//! cas-0a21: compare-and-swap the target ref for transactional delivery merge.
//!
//! `worktree_merge` checked `receipt.target_sha` against the live target tip in
//! preflight, then authorized and ran the Git merge with nothing holding the
//! target ref in between. A concurrent commit landing on the target in that
//! window was silently accepted: the post-merge gate only asserted that the
//! receipt commit was an *ancestor* of the new tip, which stays true precisely
//! because the merge swept the drifted commits in. CAS then projected
//! Merged -> CloseReady -> Delivered even though the merge's first parent was
//! not the reviewed `target_sha`.
//!
//! These regressions drive the real production path (`factory
//! action=worktree_merge`) and inject drift deterministically:
//!
//!  * before merge  — a plain commit on the target after receipt approval;
//!  * during merge  — a real `post-checkout` git hook, which fires inside
//!    `merge_preserving_worktree` between `checkout(parent)` and
//!    `merge_branch(..)`, i.e. exactly the preflight->merge window. Using a
//!    genuine git hook keeps the race deterministic without compiling any
//!    test-only injection seam into production code.

use std::path::{Path, PathBuf};
use std::process::Command;

use cas::mcp::{CasCore, CasService};
use cas::store::{init_cas_dir, open_agent_store, open_task_store};
use cas::types::{
    Agent, AgentRole, AgentType, Task, TaskDepth, TaskStatus, TaskType, WorkTarget,
    WorkerCompletionReceiptInput,
};
use cas_mcp::types::{CoordinationRequest, TaskRequest, VerificationRequest};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::ContentBlock;
use tempfile::TempDir;

use crate::test_env_guard::TestEnvGuard;

#[path = "fixtures/ci_check_run.rs"]
mod ci_check_run;

#[path = "fixtures/merge_outcome.rs"]
mod merge_outcome;

// =============================================================================
// Fixtures (deliberately self-contained: cas-0a21 must not couple to the
// shared worktree_surface_test helpers while cas-59c0 is editing that file)
// =============================================================================

fn run_git(args: &[&str], dir: &Path) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn git_stdout(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct GitRepo {
    _temp: TempDir,
    root: PathBuf,
}

impl GitRepo {
    fn new() -> Self {
        let temp = TempDir::new().expect("TempDir");
        let root = temp.path().to_path_buf();
        run_git(&["init", "-b", "main"], &root);
        run_git(&["config", "user.email", "test@test.com"], &root);
        run_git(&["config", "user.name", "Test"], &root);
        std::fs::write(root.join("README.md"), "test").unwrap();
        run_git(&["add", "."], &root);
        run_git(&["commit", "-m", "init"], &root);
        Self { _temp: temp, root }
    }

    fn add_worktree(&self, path: &Path, branch: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        run_git(
            &["worktree", "add", "-b", branch, path.to_str().unwrap()],
            &self.root,
        );
    }

    /// Install a `post-checkout` hook that lands exactly one commit on
    /// `branch`, simulating a concurrent actor.
    ///
    /// cas-4702: `merge_preserving_worktree` no longer checks the target out
    /// in the shared checkout (that flipped the operator's HEAD — GH #68); it
    /// creates an ephemeral detached worktree instead. `git worktree add`
    /// still fires `post-checkout`, so this hook still lands inside the
    /// preflight -> merge window on the real production path. It advances the
    /// branch ref with plumbing rather than committing on HEAD, so it drifts
    /// the target from wherever it happens to run.
    fn arm_post_checkout_drift(&self, marker: &str, branch: &str) {
        let hooks = self.root.join(".git").join("hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        let hook = hooks.join("post-checkout");
        // The marker lives under .git/ so firing the hook never dirties any
        // work tree the merge is about to operate on.
        cas::test_paths::warm_stub(
            &hook,
            &format!(
                "#!/bin/sh\n\
                 set -e\n\
                 marker=\"$(git rev-parse --git-common-dir)/{marker}\"\n\
                 [ -e \"$marker\" ] && exit 0\n\
                 : > \"$marker\"\n\
                 tip=\"$(git rev-parse refs/heads/{branch})\"\n\
                 tree=\"$(git rev-parse refs/heads/{branch}^{{tree}})\"\n\
                 new=\"$(git -c user.email=drift@test.com -c user.name=Drift \\\n\
                     commit-tree \"$tree\" -p \"$tip\" -m 'concurrent target commit')\"\n\
                 git update-ref refs/heads/{branch} \"$new\" \"$tip\"\n\
                 exit 0\n"
            ),
        );
    }
}

fn coord_req(action: &str) -> CoordinationRequest {
    serde_json::from_value(serde_json::json!({ "action": action })).expect("CoordinationRequest")
}

fn task_req(value: serde_json::Value) -> TaskRequest {
    serde_json::from_value(value).expect("TaskRequest")
}

fn verification_req(value: serde_json::Value) -> VerificationRequest {
    serde_json::from_value(value).expect("VerificationRequest")
}

fn get_text(result: &rmcp::model::CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|c| match c {
            ContentBlock::Text(t) => Some(t.text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn register_delivery_agent(
    cas_root: &Path,
    id: &str,
    name: &str,
    role: AgentRole,
    factory_session: &str,
) {
    let agent_store = open_agent_store(cas_root).expect("agent store");
    let mut agent = Agent::new(id.to_string(), name.to_string());
    agent.agent_type = if role == AgentRole::Worker {
        AgentType::Worker
    } else {
        AgentType::Primary
    };
    agent.role = role;
    if role == AgentRole::Supervisor {
        agent.machine_id = Some(Agent::get_or_generate_machine_id());
    }
    agent.factory_session = Some(factory_session.to_string());
    agent.heartbeat();
    agent_store.register(&agent).expect("register agent");
}

fn delivery_service(cas_root: &Path, agent_id: &str) -> CasService {
    let core = CasCore::with_daemon(cas_root.to_path_buf(), None, None);
    core.set_agent_id_for_testing(agent_id.to_string());
    CasService::new(core, None)
}

/// One fully-armed transactional delivery: repo + worktree + task + approved
/// receipt, parked at AwaitingMerge and ready for `worktree_merge`.
struct DeliveryFixture {
    repo: GitRepo,
    cas_root: PathBuf,
    task_id: String,
    supervisor_id: String,
    receipt: WorkerCompletionReceiptInput,
}

async fn arm_delivery(slug: &str, repo_host: &str, env: &mut TestEnvGuard) -> DeliveryFixture {
    arm_delivery_with_selector(
        slug,
        repo_host,
        env,
        &format!("project:github.com/org/{repo_host}"),
        false,
        false,
    )
    .await
}

async fn arm_delivery_with_selector(
    slug: &str,
    repo_host: &str,
    env: &mut TestEnvGuard,
    repo_selector: &str,
    fast_lane: bool,
    candidate_ci: bool,
) -> DeliveryFixture {
    let (repo, cas_root, supervisor_id) = delivery_repo(slug, repo_host, env, repo_selector, fast_lane);
    if candidate_ci {
        // The real worker and candidate workflows (cas-46b9 split them).
        std::fs::create_dir_all(repo.root.join(".github/workflows")).unwrap();
        for (workflow, text) in [
            (".github/workflows/lane.yml", include_str!("../../.github/workflows/lane.yml")),
            (".github/workflows/candidate.yml", include_str!("../../.github/workflows/candidate.yml")),
        ] {
            std::fs::write(repo.root.join(workflow), text).unwrap();
            run_git(&["add", workflow], &repo.root);
        }
        run_git(&["commit", "-m", "install factory CI"], &repo.root);
    }
    let (task_id, receipt) = park_delivery(
        &repo, &cas_root, &supervisor_id, slug, repo_selector, "main", "delivered.txt", fast_lane,
    ).await;
    DeliveryFixture {
        repo,
        cas_root,
        task_id,
        supervisor_id,
        receipt,
    }
}

/// A hermetic GitHub-shaped repository with CAS and a live supervisor.
fn delivery_repo(
    slug: &str,
    repo_host: &str,
    env: &mut TestEnvGuard,
    repo_selector: &str,
    fast_lane: bool,
) -> (GitRepo, PathBuf, String) {
    let repo = GitRepo::new();
    run_git(
        &[
            "remote",
            "add",
            "origin",
            &format!("git@github.com:org/{repo_host}.git"),
        ],
        &repo.root,
    );
    // The candidate gate must confirm publication. Keep Git hermetic while
    // the pinned project identity and GH double still address the intended repo.
    let origin = repo.root.join(".git/test-origin.git");
    run_git(&["init", "-q", "--bare", origin.to_str().unwrap()], &repo.root);
    run_git(&["config", &format!("url.{}.insteadOf", origin.display()),
        &format!("git@github.com:org/{repo_host}.git")], &repo.root);
    let cas_root = init_cas_dir(&repo.root).expect("init CAS");
    // Keep deliberate CI doubles (notably the red-override regression).
    // Other target-CAS fixtures need explicit successful code validation.
    if std::env::var_os(cas::github_issue_attach::GH_BIN_ENV)
        .is_none_or(|binary| !Path::new(&binary).is_file())
    {
        env.set(cas::github_issue_attach::GH_BIN_ENV, ci_check_run::green_ci(&cas_root));
    }
    let artifact_root = cas_root.join("durable-artifacts");
    std::fs::write(
        cas_root.join("config.toml"),
        format!(
            "{}[worktrees]\nenabled = false\n\n[factory]\nartifacts_root = {:?}\n{}",
            if repo_selector.starts_with("project:") {
                format!("[project]\ncanonical_id = \"github.com/org/{repo_host}\"\n")
            } else {
                String::new()
            },
            artifact_root.display().to_string(),
            if fast_lane {
                "[fast_lane]\nenabled=true\npaths=['delivered.txt']\nmerge_checks=['Fast Validation']\n"
            } else {
                ""
            },
        ),
    )
    .expect("write config");

    let supervisor_id = format!("{slug}-supervisor-session");
    register_delivery_agent(
        &cas_root,
        &supervisor_id,
        &format!("{slug}-supervisor"),
        AgentRole::Supervisor,
        &format!("{slug}-factory"),
    );
    (repo, cas_root, supervisor_id)
}

/// Park one worker's `file` commit for `target` and approve its pre-merge
/// review, leaving it ready for `worktree_merge`.
#[allow(clippy::too_many_arguments)]
async fn park_delivery(
    repo: &GitRepo,
    cas_root: &Path,
    supervisor_id: &str,
    worker: &str,
    repo_selector: &str,
    target: &str,
    file: &str,
    fast_lane: bool,
) -> (String, WorkerCompletionReceiptInput) {
    let cas_root = cas_root.to_path_buf();
    let supervisor_id = supervisor_id.to_string();
    let artifact_root = cas_root.join("durable-artifacts");
    let factory_session = open_agent_store(&cas_root).unwrap().get(&supervisor_id).unwrap()
        .factory_session.expect("supervisor factory session");
    let worker_id = format!("{worker}-worker-session");
    register_delivery_agent(
        &cas_root,
        &worker_id,
        worker,
        AgentRole::Worker,
        &factory_session,
    );

    let worker_path = cas_root.join("worktrees").join(worker);
    std::fs::create_dir_all(worker_path.parent().unwrap()).unwrap();
    run_git(
        &["worktree", "add", "-b", &format!("factory/{worker}"), worker_path.to_str().unwrap(), target],
        &repo.root,
    );
    std::fs::write(worker_path.join(file), "worker change\n").unwrap();
    run_git(&["add", file], &worker_path);
    run_git(&["commit", "-m", "worker delivery commit"], &worker_path);
    // cas-ffa990b8: a file only the lane's own history holds. The task moves
    // it (split-move), or the lane's sync merge loses it (lane-loss).
    let lane_loss = worker.ends_with("lane-loss");
    if lane_loss || worker.ends_with("split-move") {
        std::fs::write(worker_path.join("split.txt"), "split out body\n").unwrap();
        run_git(&["add", "split.txt"], &worker_path);
        run_git(&["commit", "-m", "split the body out"], &worker_path);
        if !lane_loss {
            run_git(&["rm", "split.txt"], &worker_path);
            std::fs::write(worker_path.join("moved.txt"), "pub(crate) fn moved() {}\n").unwrap();
            run_git(&["add", "moved.txt"], &worker_path);
            run_git(&["commit", "-m", "move the split file"], &worker_path);
        }
        run_git(&["commit", "--allow-empty", "-m", "target advances"], &repo.root);
        run_git(&["merge", "--no-ff", "--no-commit", target], &worker_path);
        if lane_loss { run_git(&["rm", "-f", "split.txt"], &worker_path); }
        run_git(&["commit", "-m", "sync the target"], &worker_path);
    }

    let task_store = open_task_store(&cas_root).expect("task store");
    let mut task = Task::new(
        format!("cas-{worker}-target-cas"),
        "Transactional delivery target CAS".to_string(),
    );
    task.task_type = if fast_lane { TaskType::Bug } else { TaskType::Task };
    task.status = TaskStatus::InProgress;
    task.depth = TaskDepth::Deep;
    task.assignee = Some(worker.to_string());
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: repo_selector.to_string(),
        target_branch: target.to_string(),
    });
    task_store.add(&task).expect("add task");
    let artifact = artifact_root.join(&task.id).join("proof.json");
    std::fs::create_dir_all(artifact.parent().unwrap()).expect("create durable artifact directory");
    std::fs::write(&artifact, "transactional delivery proof\n").expect("write durable artifact");
    assert!(matches!(
        open_agent_store(&cas_root)
            .expect("agent store")
            .try_claim(
                &task.id,
                &worker_id,
                600,
                Some("transactional delivery target CAS"),
            )
            .expect("claim delivery task"),
        cas::types::ClaimResult::Success(_)
    ));

    let receipt = WorkerCompletionReceiptInput {
        task_id: task.id.clone(),
        worker_agent_id: worker_id.clone(),
        repo_selector: repo_selector.to_string(),
        source_branch: format!("factory/{worker}"),
        commit_sha: git_stdout(&repo.root, &["rev-parse", &format!("factory/{worker}")]),
        merge_base_sha: git_stdout(
            &repo.root,
            &["merge-base", &format!("factory/{worker}"), target],
        ),
        target_branch: target.to_string(),
        target_sha: git_stdout(&repo.root, &["rev-parse", target]),
        proof_reference: format!("proof:{worker}"),
        scope_summary: "transactional delivery target CAS".to_string(),
        artifact_path: Some(artifact.display().to_string()),
    };

    run_git(&["push", "origin", target, &receipt.source_branch], &repo.root);
    let worker_service = delivery_service(&cas_root, &worker_id);
    let close = worker_service.task(Parameters(task_req(serde_json::json!({
        "action": "close", "id": task.id, "reason": "worker handoff",
    })))).await.expect("park pushed delivery");
    assert_eq!(task_store.get(&task.id).unwrap().status, TaskStatus::AwaitingMerge, "{}", get_text(&close));
    assert!(!cas_git_is_ancestor(&repo.root, &receipt.source_branch, target));
    assert!(open_agent_store(&cas_root).unwrap().get_lease(&task.id).unwrap().is_none());
    let supervisor_service = delivery_service(&cas_root, &supervisor_id);
    let mut merge = coord_req("worktree_merge");
    merge.id = Some(receipt.source_branch.clone());
    merge.task_id = Some(task.id.clone());
    merge.allow_trunk = Some(true);
    merge.cleanup = Some(false);
    let result = supervisor_service.factory(Parameters(merge)).await;
    let dispatch = cas_store::get_latest_verification_dispatch(&cas_root, &task.id)
        .expect("dispatch lookup").unwrap_or_else(|| panic!("candidate dispatch: {result:?}"));
    supervisor_service.verification(Parameters(verification_req(serde_json::json!({
        "action": "add", "task_id": task.id, "status": "approved",
        "summary": "delivery proof approved", "confidence": 1.0, "dispatch_id": dispatch.id,
    })))).await.expect("verification add");

    (task.id, receipt)
}

async fn run_merge(fixture: &DeliveryFixture) -> String {
    run_merge_for(fixture, &fixture.task_id, &fixture.receipt.source_branch).await
}

async fn run_merge_for(fixture: &DeliveryFixture, task: &str, branch: &str) -> String {
    let supervisor_service = delivery_service(&fixture.cas_root, &fixture.supervisor_id);
    let mut merge = coord_req("worktree_merge");
    merge.id = Some(branch.into());
    merge.task_id = Some(task.into());
    merge.allow_trunk = Some(true);
    merge.cleanup = Some(false);
    match supervisor_service.factory(Parameters(merge)).await {
        Ok(result) => get_text(&result),
        Err(error) => format!("MCP_ERROR: {error}"),
    }
}

/// Nothing owns main: an open, cut and frozen release train holds only its own
/// lane, so an ordinary approved delivery still lands on trunk.
#[tokio::test]
async fn open_frozen_release_train_does_not_block_trunk_delivery() {
    let mut env = TestEnvGuard::temp_home();
    let fixture = arm_delivery("train-guard", "train-guard", &mut env).await;
    env.set_current_dir(&fixture.repo.root);
    let tasks = open_task_store(&fixture.cas_root).unwrap();
    let mut train = Task::new("cas-train".into(), "Release train vNEXT".into());
    train.task_type = TaskType::Epic;
    train.labels = vec![
        "release-train".into(),
        format!("release-train-frozen:1:{}", fixture.receipt.target_sha),
    ];
    train.branch = Some("epic/train".into());
    train.deliverables.work_target = Some(WorkTarget {
        repo_selector: fixture.receipt.repo_selector.clone(),
        target_branch: "main".into(),
    });
    let mut cut = train.clone();
    cut.id = "cas-cut".into();
    cut.branch = Some("epic/cut-train".into());
    cut.labels.push("release-train-cut".into());
    tasks.add(&cut).unwrap();
    tasks.add(&train).unwrap();
    let merged = run_merge(&fixture).await;
    assert!(cas_git_is_ancestor(&fixture.repo.root, &fixture.receipt.commit_sha, "main"),
        "open, cut and frozen trains must not hold trunk: {merged}");
}

fn delivery_state(fixture: &DeliveryFixture) -> TaskStatus {
    open_task_store(&fixture.cas_root).unwrap().get(&fixture.task_id).unwrap().status
}

fn assert_no_delivery_projection(fixture: &DeliveryFixture, state: TaskStatus) {
    assert_ne!(state, TaskStatus::Closed);
    assert!(open_task_store(&fixture.cas_root).unwrap().get(&fixture.task_id).unwrap()
        .deliverables.green_merge_commit.is_none());
}

#[tokio::test]
async fn cas8d38_worktree_merge_records_observed_work_target_delivery() {
    // cas-bebc scopes worktree_merge to the caller's CAS_FACTORY_SESSION; the
    // test must not inherit the session of the shell that runs it (cas-31a3).
    let mut env = TestEnvGuard::temp_home();
    for shape in ["ahead", "equal", "behind", "diverged", "tracked", "disjoint", "untracked", "ignored"] {
    let repo = GitRepo::new();
    let codemap = ".claude/CODEMAP.md";
    if shape == "behind" {
        std::fs::create_dir(repo.root.join(".claude")).unwrap();
        std::fs::write(repo.root.join(codemap), "old navigation\n").unwrap();
        run_git(&["add", codemap], &repo.root);
        run_git(&["commit", "-m", "navigation base"], &repo.root);
    }
    run_git(&["branch", "integration"], &repo.root);
    run_git(
        &["remote", "add", "origin", "git@github.com:org/cas8d38-observed.git"],
        &repo.root,
    );
    let remote = TempDir::new().unwrap();
    ci_check_run::local_ssh_origin(&repo.root, remote.path(), &["main", "integration"]);
    let cas_root = init_cas_dir(&repo.root).expect("init CAS");
    env.set(cas::github_issue_attach::GH_BIN_ENV, ci_check_run::green_ci(&cas_root));
    std::fs::write(cas_root.join("config.toml"), "[worktrees]\nenabled = false\n")
        .expect("write config");
    let supervisor_id = "cas8d38-supervisor-session";
    register_delivery_agent(
        &cas_root,
        supervisor_id,
        "cas8d38-supervisor",
        AgentRole::Supervisor,
        "cas8d38-factory",
    );
    register_delivery_agent(
        &cas_root,
        "cas8d38-worker-session",
        "cas8d38-worker",
        AgentRole::Worker,
        "cas8d38-factory",
    );
    let worker_path = cas_root.join("worktrees").join("cas8d38-worker");
    repo.add_worktree(&worker_path, "factory/cas8d38-worker");
    std::fs::write(worker_path.join("delivered.txt"), "observed merge\n").unwrap();
    run_git(&["add", "delivered.txt"], &worker_path);
    run_git(&["commit", "-m", "observed delivery"], &worker_path);
    run_git(&["push", "origin", "factory/cas8d38-worker"], &worker_path);

    let task_store = open_task_store(&cas_root).unwrap();
    let mut task = Task::new("cas-cas8d38-observed".to_string(), "Observed merge correction".to_string());
    task.task_type = TaskType::Task;
    task.status = TaskStatus::AwaitingMerge;
    task.depth = TaskDepth::Light;
    task.assignee = Some("cas8d38-worker".to_string());
    task.deliverables.factory_branch_anchor = Some(git_stdout(&worker_path, &["rev-parse", "HEAD"]));
    task.deliverables.parked_branch = Some("factory/cas8d38-worker".into());
    task.risk = vec![cas::types::TaskRisk::Platform];
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: "remote:github.com/org/cas8d38-observed".to_string(),
        target_branch: "integration".to_string(),
    });
    task_store.add(&task).unwrap();

    // GH #2209: refused release work on the local train must not ride out
    // with the worker's independent delivery. Equal/behind remain supported.
    let mut unpublished = Vec::new();
    if matches!(shape, "ahead" | "diverged") {
        run_git(&["switch", "integration"], &repo.root);
        for path in ["release.md", "release-note.md"] {
            std::fs::write(repo.root.join(path), "unpublished release work\n").unwrap();
            run_git(&["add", path], &repo.root);
            run_git(&["commit", "-m", "release preparation retained after refused cut"], &repo.root);
            unpublished.push(git_stdout(&repo.root, &["rev-parse", "HEAD"]));
        }
        run_git(&["switch", "main"], &repo.root);
    }
    let incoming = "remote-only-file.txt";
    let operator_contents = "unsaved operator work\n";
    // cas-43d5b: files the operator holds where origin's progress ("README.md",
    // the incoming file) or the delivery itself ("delivered.txt") also writes.
    let held: &[&str] = match shape {
        "tracked" => &["README.md"],
        "untracked" | "ignored" => &["delivered.txt", incoming],
        _ => &[],
    };
    if !matches!(shape, "ahead" | "equal") {
        run_git(&["switch", "-c", "remote-progress", "origin/integration"], &repo.root);
        std::fs::write(repo.root.join(incoming), "published target progress\n").unwrap();
        run_git(&["add", incoming], &repo.root);
        if shape == "tracked" {
            std::fs::write(repo.root.join("README.md"), "published edit\n").unwrap();
            run_git(&["add", "README.md"], &repo.root);
        }
        run_git(&["commit", "-m", "published target progress"], &repo.root);
        if shape == "behind" {
            std::fs::write(repo.root.join(codemap), "new navigation\n").unwrap();
            run_git(&["commit", "-am", "refresh navigation"], &repo.root);
        }
        run_git(&["push", "origin", "HEAD:refs/heads/integration"], &repo.root);
        run_git(&["switch", "integration"], &repo.root);
        if shape == "behind" {
            run_git(&["update-index", "--skip-worktree", codemap], &repo.root);
            std::fs::write(repo.root.join(codemap), "old navigation\n").unwrap();
            filetime::set_file_mtime(&repo.root.join(codemap), filetime::FileTime::from_unix_time(1_000_000_000, 0)).unwrap();
            std::fs::write(repo.root.join("unrelated-untracked.txt"), operator_contents).unwrap();
        }
        if shape == "ignored" {
            std::fs::write(repo.root.join(".git/info/exclude"), format!("{incoming}\ndelivered.txt\n")).unwrap();
        }
        // GH #2866: an edit the incoming range never touches must not block.
        for path in held.iter().copied().chain((shape == "disjoint").then_some("README.md")) {
            std::fs::write(repo.root.join(path), operator_contents).unwrap();
        }
    }
    let local_before = git_stdout(&repo.root, &["rev-parse", "integration"]);
    let remote_before = git_stdout(remote.path(), &["rev-parse", "refs/heads/integration"]);
    let source_before = git_stdout(&repo.root, &["rev-parse", "factory/cas8d38-worker"]);
    let service = delivery_service(&cas_root, supervisor_id);
    let mut merge = coord_req("worktree_merge");
    merge.id = Some("factory/cas8d38-worker".to_string());
    merge.task_id = Some(task.id.clone());
    merge.cleanup = Some(false);
    let merged = service.factory(Parameters(merge)).await;
    let output = match &merged { Ok(result) => get_text(result), Err(error) => error.to_string() };
    if matches!(shape, "ahead" | "diverged") {
        assert!(output.contains("[G-110]"), "{shape}: {output}");
        if shape == "ahead" {
            for commit in unpublished.iter().chain([&local_before, &remote_before]) {
                assert!(output.contains(commit), "missing commit identity {commit}: {output}");
            }
        }
        assert_eq!(git_stdout(&repo.root, &["rev-parse", "integration"]), local_before);
        assert_eq!(git_stdout(remote.path(), &["rev-parse", "refs/heads/integration"]), remote_before);
        assert_eq!(git_stdout(&repo.root, &["rev-parse", "factory/cas8d38-worker"]), source_before);
        assert!(cas_store::get_latest_worker_delivery(&cas_root, &task.id).unwrap().is_none());
        continue;
    }
    assert!(cas_git_is_ancestor(&repo.root, &source_before, "integration"), "{output}");
    assert!(cas_git_is_ancestor(&repo.root, &remote_before, "integration"), "{output}");
    assert_eq!(git_stdout(&repo.root, &["rev-parse", "integration"]),
        git_stdout(remote.path(), &["rev-parse", "refs/heads/integration"]), "{output}");
    if !held.is_empty() {
        for path in held {
            assert!(output.contains(path), "{shape}: {output}");
            assert_eq!(std::fs::read_to_string(repo.root.join(path)).unwrap(), operator_contents, "{shape}");
        }
        assert_eq!(git_stdout(&repo.root, &["diff", "--name-only", "HEAD"]), held.join("\n"),
            "{shape}: the rest of the checkout follows the merge");
        assert_eq!(git_stdout(&repo.root, &["diff", "--cached", "--name-only"]), "", "{shape}");
    }
    if shape == "disjoint" {
        assert_eq!(std::fs::read_to_string(repo.root.join("README.md")).unwrap(), operator_contents);
    }
    if shape == "behind" {
        assert_eq!(
            git_stdout(&repo.root, &["hash-object", codemap]),
            git_stdout(&repo.root, &["rev-parse", &format!("{remote_before}:{codemap}")]),
        );
        assert_eq!(std::fs::read_to_string(repo.root.join("unrelated-untracked.txt")).unwrap(), operator_contents);
    }
    assert!(cas_store::get_latest_worker_delivery(&cas_root, &task.id)
        .unwrap()
        .is_none(), "observation must not fabricate a worker receipt");

    let corrected = service
        .task(Parameters(task_req(serde_json::json!({
            "action": "update",
            "id": task.id,
            "risk": "none",
            "proof_scope_fix": true,
            "reason": "Platform risk was declared in error after the observed integration merge."
        }))))
        .await
        .expect("supervisor correction");
    assert_ne!(corrected.is_error, Some(true));
    assert_eq!(task_store.get(&task.id).unwrap().risk, [cas::types::TaskRisk::None]);
    }
}

/// cas-eda0: a parked delivery that `worktree_merge` lands with green CI is
/// closed by Cassy using its pre-merge approval: no worker re-close, the parked
/// close reason and the merge SHA are recorded, and the worker hears once.
/// A rejected verdict prevents publication, as does pending or red CI even after
/// approval and with a legacy override. A merge without check runs still starts
/// the close and records its unconfirmed CI.
#[tokio::test]
async fn cassy_closes_green_merged_delivery_on_approval_cas_eda0() {
    premerge_record_then_merge(&[
        // The worker cannot close while its candidate is still under review.
        ("worker-blocked", "success", Some("approved"), true),
        ("green-approved", "success", Some("approved"), true),
        ("green-rejected", "success", Some("rejected"), false),
        ("advisory-no-checks", "no-checks", Some("approved"), true),
        ("pending-docs", "pending", Some("approved"), false),
        ("red-approved", "failure", Some("approved"), false),
        ("fresh-branch", "success", Some("approved"), true),
    ])
    .await;
}

/// cas-62c3: accepting an exact late verdict must never silently discard it
/// on the next real worktree_merge, including explicit timeout recovery.
#[tokio::test]
async fn late_accepted_premerge_verdict_is_reused_cas_62c3() {
    premerge_record_then_merge(&[
        ("late-approved", "success", Some("approved"), true),
        ("late-timedout-approved", "success", Some("approved"), true),
        ("late-moved-target", "success", Some("approved"), true),
        ("late-child", "success", Some("approved"), true),
        ("late-child-moved-target", "success", Some("approved"), true),
        (
            "late-child-target-changed",
            "success",
            Some("approved"),
            false,
        ),
        ("late-child-superseded", "success", Some("approved"), false),
        ("late-child-changed", "success", Some("approved"), false),
        ("late-child-capability-expired", "success", Some("approved"), false),
    ])
    .await;
}

async fn premerge_record_then_merge(rows: &[(&str, &str, Option<&str>, bool)]) {
    for &(row, conclusion, verdict, closes) in rows {
        let mut env = TestEnvGuard::temp_home();
        let repo = GitRepo::new();
        let slug = format!("eda0-{row}");
        run_git(
            &["remote", "add", "origin", &format!("git@github.com:org/{slug}.git")],
            &repo.root,
        );
        // cas-3937: a local-only target must be confirmed by an origin that
        // answers and lacks the branch. The GitHub URL stays for CI; Git
        // reaches it as an empty bare repository.
        let origin_dir = TempDir::new_in(cas::test_paths::runtime_fixture_parent()).unwrap();
        run_git(&["init", "-q", "--bare", origin_dir.path().to_str().unwrap()], &repo.root);
        run_git(
            &[
                "config",
                &format!("url.{}.insteadOf", origin_dir.path().display()),
                &format!("git@github.com:org/{slug}.git"),
            ],
            &repo.root,
        );
        let cas_root = init_cas_dir(&repo.root).expect("init CAS");
        let gh = if conclusion == "pending" {
            let path = cas_root.join("pending-ci-gh");
            cas::test_paths::warm_stub(
                &path,
                "#!/bin/sh\nif [ \"$1 $2\" = 'repo view' ]; then printf '{\"nameWithOwner\":\"org/cas\"}\\n'; exit 0; fi\nif [ \"$1 $2\" = 'api graphql' ]; then printf '%s\\n' '{\"data\":{\"repository\":{\"mergeQueue\":null}}}'; exit 0; fi\nprintf '{\"check_runs\":[{\"name\":\"Scoped Validation (factory/PR)\",\"status\":\"in_progress\",\"conclusion\":null}]}\\n'\n",
            );
            path
        } else {
            ci_check_run::ci_concluded(&cas_root, conclusion)
        };
        env.set(cas::github_issue_attach::GH_BIN_ENV, &gh);
        // cas-3fc8: the insteadOf rewrite also changes `git remote get-url`,
        // so pin the project identity the fixture means.
        std::fs::write(
            cas_root.join("config.toml"),
            // Per-task QA: these rows follow one delivery's own dispatch and verdict.
            format!("[project]\ncanonical_id = \"github.com/org/{slug}\"\n[worktrees]\nenabled = false\n[qa]\nmode = \"per_task\"\n"),
        )
        .expect("write config");
        let worker = slug.clone();
        let worker_id = format!("{slug}-worker-session");
        let supervisor_id = format!("{slug}-supervisor-session");
        let session = format!("{slug}-factory");
        register_delivery_agent(&cas_root, &worker_id, &worker, AgentRole::Worker, &session);
        register_delivery_agent(
            &cas_root,
            &supervisor_id,
            &format!("{slug}-supervisor"),
            AgentRole::Supervisor,
            &session,
        );
        let worker_path = cas_root.join("worktrees").join(&worker);
        repo.add_worktree(&worker_path, &format!("factory/{worker}"));
        let delivered_path = if conclusion == "pending" { "docs/delivery.md" } else { "delivered.txt" };
        let task_store = open_task_store(&cas_root).unwrap();
        let mut task = Task::new(format!("cas-eda0-{row}"), "Parked delivery".to_string());
        task.task_type = TaskType::Task;
        task.status = TaskStatus::InProgress;
        task.depth = TaskDepth::Deep;
        task.assignee = Some(worker.clone());
        task.risk = vec![cas::types::TaskRisk::None];
        if row == "fresh-branch" {
            task.status = TaskStatus::Open;
            // Managed linked checkouts share the factory's CAS identity/store.
            std::os::unix::fs::symlink(&cas_root, worker_path.join(".cas")).unwrap();
            std::fs::write(repo.root.join(".git/info/exclude"), ".cas\n").unwrap();
            task.deliverables.work_target = Some(WorkTarget {
                repo_selector: format!("project:github.com/org/{slug}"),
                target_branch: "main".into(),
            });
            let agents = open_agent_store(&cas_root).unwrap();
            let mut registration = agents.get(&worker_id).unwrap();
            registration.metadata.insert("clone_path".into(), worker_path.display().to_string());
            agents.update(&registration).unwrap();
        }
        task_store.add(&task).unwrap();

        if row == "fresh-branch" {
            env.set("CAS_AGENT_ROLE", "worker");
            delivery_service(&cas_root, &worker_id).task(Parameters(task_req(serde_json::json!({
                "action": "start", "id": task.id,
            })))).await.expect("record the original delivery branch through real start");
        }
        if row.ends_with("moved-target") {
            std::fs::write(
                worker_path.join("sibling.txt"),
                "already reviewed sibling\n",
            )
            .unwrap();
            run_git(&["add", "sibling.txt"], &worker_path);
            run_git(
                &["commit", "-m", "sibling already carried by source"],
                &worker_path,
            );
        }
        std::fs::create_dir_all(worker_path.join("docs")).unwrap();
        std::fs::write(worker_path.join(delivered_path), "parked delivery\n").unwrap();
        run_git(&["add", delivered_path], &worker_path);
        let subject = if row == "fresh-branch" {
            format!("{}: parked delivery", task.id)
        } else {
            "parked delivery".to_string()
        };
        run_git(&["commit", "-m", &subject], &worker_path);

        let mut delivery_branch = format!("factory/{worker}");
        if row != "fresh-branch" {
            run_git(&["push", "origin", &delivery_branch], &worker_path);
        }
        if row == "fresh-branch" {
            let original = task_store.get(&task.id).unwrap();
            let original_tip = git_stdout(&worker_path, &["rev-parse", "HEAD"]);
            assert_eq!(original.deliverables.factory_branch_start.as_ref().unwrap().branch, delivery_branch);
            run_git(&["push", "origin", &delivery_branch], &worker_path);
            delivery_branch = format!("factory/{worker}-{}-reviewed", task.id);
            run_git(&["switch", "-c", &delivery_branch, &original_tip], &worker_path);
            std::fs::write(worker_path.join(delivered_path), "fresh branch delivery\n").unwrap();
            run_git(&["add", delivered_path], &worker_path);
            run_git(&["commit", "-m", &format!("{}: fresh delivery", task.id)], &worker_path);
            run_git(&["push", "origin", &delivery_branch], &worker_path);
            let rebind = || task_req(serde_json::json!({
                "action": "rebind_branch", "id": task.id, "branch": delivery_branch,
                "reason": "Supervisor reviewed replacement branch after fresh-base recovery",
            }));
            let worker_denial = delivery_service(&cas_root, &worker_id)
                .task(Parameters(rebind())).await.expect_err("workers cannot approve their own rebind");

            assert_eq!(task_store.get(&task.id).unwrap().deliverables.factory_branch_start,
                original.deliverables.factory_branch_start);
            env.set("CAS_AGENT_ROLE", "supervisor");
            let supervisor = delivery_service(&cas_root, &supervisor_id);
            // A live review protects the delivery until its review cycle is retired.
            let mut blocked = original.clone();
            blocked.status = TaskStatus::Blocked;
            blocked.deliverables.parked_branch = Some(format!("factory/{worker}"));
            blocked.deliverables.factory_branch_anchor = Some(original_tip.clone());
            task_store.update(&blocked).unwrap();
            let review = cas_store::create_verification_dispatch(
                &cas_root, &task.id, &worker_id, &supervisor_id,
                chrono::Utc::now() + chrono::Duration::minutes(10),
            ).unwrap();
            let blocked_snapshot = serde_json::to_value(task_store.get(&task.id).unwrap()).unwrap();
            let refused = supervisor.task(Parameters(rebind())).await
                .expect_err("a delivery under live review must be declined before rebinding");
            assert_eq!(refused.code, rmcp::model::ErrorCode::INVALID_PARAMS);
            assert_eq!(serde_json::to_value(task_store.get(&task.id).unwrap()).unwrap(), blocked_snapshot,
                "refusing a parked delivery must not mutate its recorded evidence");
            cas_store::timeout_verification_dispatch(&cas_root, &task.id, review.deadline_at).unwrap();
            let mut parked = task_store.get(&task.id).unwrap();
            parked.deliverables.parked_close_reason = Some("Proof for the original delivery".into());
            task_store.update(&parked).unwrap();
            let refused = supervisor.task(Parameters(rebind())).await
                .expect_err("a recorded park still owns the branch after review times out");
            assert_eq!(refused.code, rmcp::model::ErrorCode::INVALID_PARAMS);
            supervisor.task(Parameters(task_req(serde_json::json!({
                "action": "request_changes", "id": task.id, "reason": "Correct the original delivery",
            })))).await.expect("decline the original park and its review");
            assert_eq!(task_store.get(&task.id).unwrap().status, TaskStatus::Open);
            supervisor.task(Parameters(task_req(serde_json::json!({
                "action": "update", "id": task.id, "status": "blocked", "reason": "Awaiting branch approval",
            })))).await.expect("hold the corrective delivery pending rebind");
            let held = task_store.get(&task.id).unwrap();
            assert_eq!(held.status, TaskStatus::Blocked);
            assert!(held.deliverables.parked_branch.is_none());
            assert_eq!(held.deliverables.parked_close_reason, parked.deliverables.parked_close_reason);
            assert_eq!(cas_store::get_verification_dispatch(&cas_root, &review.id).unwrap().state,
                cas::types::VerificationDispatchState::Invalidated);
            run_git(&["commit", "--allow-empty", "-m", "cas-dead: foreign task work"], &worker_path);
            let refused = supervisor.task(Parameters(rebind())).await.expect_err("foreign work cannot be hidden by a new base");

            run_git(&["reset", "--hard", "HEAD^"], &worker_path);
            supervisor.task(Parameters(rebind())).await.expect("supervisor rebinds the unparked hold");
            let rebound = task_store.get(&task.id).unwrap();
            let start = rebound.deliverables.factory_branch_start.as_ref().unwrap();
            assert_eq!(start.branch, delivery_branch);
            assert_eq!(start.base_sha, git_stdout(&repo.root, &["rev-parse", "main"]));
            assert_eq!(rebound.status, TaskStatus::Blocked);
            assert_eq!(rebound.assignee, original.assignee);
            assert_eq!(rebound.deliverables.work_target, original.deliverables.work_target);
            assert!(rebound.deliverables.declined_factory_anchors().contains(&original_tip));
            assert!(rebound.notes.contains(&original_tip), "old checkpoint tip must remain auditable");
            supervisor.task(Parameters(rebind())).await.expect("same binding is idempotent");
            assert_eq!(task_store.get(&task.id).unwrap().notes, rebound.notes);
            env.set("CAS_AGENT_ROLE", "worker");
            delivery_service(&cas_root, &worker_id).task(Parameters(task_req(serde_json::json!({
                "action": "start", "id": task.id,
            })))).await.expect("resume on the approved branch");
        }

        // The worker's own close parks the delivery and keeps its reason.
        let parked_reason = format!("PASS: delivered.txt for {row}");
        env.set("CAS_AGENT_ROLE", "worker");
        let park = get_text(
            &delivery_service(&cas_root, &worker_id)
                .task(Parameters(task_req(serde_json::json!({
                    "action": "close", "id": task.id, "reason": parked_reason,
                }))))
                .await
                .expect("worker close"),
        );
        let parked = task_store.get(&task.id).unwrap();
        assert_eq!(parked.status, TaskStatus::AwaitingMerge, "{row}: {park}");
        if row == "fresh-branch" {
            assert!(park.contains("MERGE REQUIRED"), "{park}");
            assert_eq!(parked.deliverables.parked_branch.as_deref(), Some(delivery_branch.as_str()));
            assert_eq!(parked.deliverables.factory_branch_anchor.as_deref(),
                Some(git_stdout(&worker_path, &["rev-parse", "HEAD"]).as_str()));
        }

        env.set("CAS_AGENT_ROLE", "supervisor");
        let supervisor = delivery_service(&cas_root, &supervisor_id);
        let mut merge = coord_req("worktree_merge");
        merge.id = Some(delivery_branch.clone());
        merge.task_id = Some(task.id.clone());
        merge.allow_trunk = Some(true);
        merge.cleanup = Some(false);
        if conclusion == "failure" {
            // Legacy clients still send these; red CI is never waived.
            merge.supervisor_override = Some(true);
            merge.reason = Some("red run reviewed".to_string());
        }
        let target_before = git_stdout(&repo.root, &["rev-parse", "main"]);
        let held = supervisor.factory(Parameters(merge.clone())).await
            .expect_err("the candidate must be reviewed before publication, even with a CI override");

        assert_eq!(git_stdout(&repo.root, &["rev-parse", "main"]), target_before);
        assert!(!cas_git_is_ancestor(&repo.root, &delivery_branch, "main"));
        let dispatch = cas_store::get_latest_verification_dispatch(&cas_root, &task.id)
            .unwrap().expect("pre-merge dispatch");
        let proof = dispatch.repository.as_ref().expect("candidate repository proof");
        assert_ne!(proof.head_commit, target_before, "{row}: review the candidate tree");
        assert!(cas_git_is_ancestor(&repo.root, &delivery_branch, &proof.head_commit));
        assert_ne!(task_store.get(&task.id).unwrap().status, TaskStatus::Closed);
        if row == "green-approved" {
            // cas-6a8b/cas-e051: the owner receives one typed handoff
            // before publication, independently of any later COMMITTED reply.
            assert_eq!(dispatch.owner_agent_id, supervisor_id);
            assert_eq!(dispatch.requester_agent_id, supervisor_id);
            let handoffs: Vec<_> = cas::store::open_prompt_queue_store(&cas_root)
                .unwrap()
                .peek_all(50)
                .unwrap()
                .into_iter()
                .filter(|prompt| prompt.source == format!("verification-dispatch:{}", dispatch.id))
                .collect();
            assert_eq!(handoffs.len(), 1, "{row}: background dispatch {} must reach its owner before expiry", dispatch.id);
            let handoff = &handoffs[0];
            assert_eq!(handoff.target, format!("{slug}-supervisor"), "the handoff addresses the bound supervisor, not a role alias");
            assert_eq!(handoff.origin, Some(cas_store::QueueOrigin::Daemon));
            assert_eq!(handoff.priority, cas_store::NotificationPriority::High);
            assert!(handoff.created_at < dispatch.deadline_at);
            assert!(chrono::Utc::now() < dispatch.deadline_at);
            // pin: the daemon's wake parser requires this typed XML envelope and its dispatch identity.
            assert!(handoff.prompt.contains(&format!("<cas-verification-dispatch dispatch_id=\"{}\"", dispatch.id)), "{}", handoff.prompt);
            // pin: the wake parser must route the dispatch to its bound supervisor owner.
            assert!(handoff.prompt.contains(&format!("owner=\"{supervisor_id}\"")), "{}", handoff.prompt);
            // pin: the wake parser revalidates the typed dispatch's exact deadline.
            assert!(handoff.prompt.contains(&format!("deadline=\"{}\"", dispatch.deadline_at.to_rfc3339())), "{}", handoff.prompt);
        }
        if row == "worker-blocked" {
            // The removed post-merge worker relay is now a pre-merge hold.
            // A worker retry cannot manufacture approval or publish the lane.
            env.set("CAS_AGENT_ROLE", "worker");
            let retry = delivery_service(&cas_root, &worker_id).task(Parameters(task_req(serde_json::json!({
                "action": "close", "id": task.id, "reason": parked_reason,
            })))).await;
            assert_ne!(task_store.get(&task.id).unwrap().status, TaskStatus::Closed, "{retry:?}");
            assert_eq!(git_stdout(&repo.root, &["rev-parse", "main"]), target_before);
            env.set("CAS_AGENT_ROLE", "supervisor");
        }
        if row.ends_with("moved-target") {
            let source = git_stdout(&repo.root, &["rev-parse", &delivery_branch]);
            let tree = git_stdout(
                &repo.root,
                &["rev-parse", &format!("{}^{{tree}}", proof.head_commit)],
            );
            let sibling = git_stdout(&repo.root, &["rev-parse", &format!("{delivery_branch}^1")]);
            run_git(
                &[
                    "merge",
                    "--no-ff",
                    &sibling,
                    "-m",
                    "queued sibling landing while review runs",
                ],
                &repo.root,
            );
            run_git(&["push", "origin", "main"], &repo.root);
            assert_ne!(
                git_stdout(&repo.root, &["rev-parse", "origin/main"]),
                target_before
            );
            assert_eq!(
                git_stdout(&repo.root, &["rev-parse", &delivery_branch]),
                source
            );
            let recomputed = git_stdout(
                &repo.root,
                &[
                    "merge-tree",
                    "--write-tree",
                    "origin/main",
                    &delivery_branch,
                ],
            );
            assert_eq!(
                recomputed.lines().next(),
                Some(tree.as_str()),
                "moved target keeps the reviewed candidate tree"
            );
        }
        let late_child = if row.starts_with("late-child") {
            let child_id = format!("{slug}-verifier-session");
            let mut child = Agent::new(child_id.clone(), "task-verifier".into());
            child.agent_type = AgentType::SubAgent;
            child.role = AgentRole::Standard;
            child.parent_id = Some(supervisor_id.clone());
            child.factory_session = Some(session.clone());
            child.heartbeat();
            cas_store::issue_server_verifier_handoff(
                &cas_root,
                &task.id,
                &dispatch.id,
                &supervisor_id,
                "late-verifier-tool",
            )
            .unwrap();
            cas_store::bind_server_verifier_handoff_and_register_child(
                &cas_root,
                &supervisor_id,
                &child,
            )
            .unwrap();
            Some(child_id)
        } else {
            None
        };
        if row.starts_with("late-") {
            // Advance the dispatch's clock, never sleep through a deadline.
            let now = chrono::Utc::now();
            let conn = rusqlite::Connection::open(cas_root.join("cas.db")).unwrap();
            conn.execute(
                "UPDATE verification_dispatches SET requested_at=?2,deadline_at=?3 WHERE id=?1",
                rusqlite::params![
                    dispatch.id,
                    (now - chrono::Duration::minutes(12)).to_rfc3339(),
                    (now - chrono::Duration::minutes(2)).to_rfc3339()
                ],
            )
            .unwrap();
            if row.starts_with("late-child") {
                // Move the existing credential's clock by the same 12 minutes:
                // its actual issuance TTL, not a fabricated expiry, must permit late work.
                let issued_expiry: String = conn.query_row(
                    "SELECT expires_at FROM verification_capabilities WHERE dispatch_id=?1",
                    [&dispatch.id], |record| record.get(0),
                ).unwrap();
                let expires_at = if row == "late-child-capability-expired" {
                    now - chrono::Duration::minutes(2)
                } else {
                    chrono::DateTime::parse_from_rfc3339(&issued_expiry).unwrap()
                        .with_timezone(&chrono::Utc) - chrono::Duration::minutes(12)
                };
                conn.execute(
                    "UPDATE verification_capabilities SET issued_at=?2,bound_at=?2,expires_at=?3 WHERE dispatch_id=?1",
                    rusqlite::params![dispatch.id, (now - chrono::Duration::minutes(12)).to_rfc3339(), expires_at.to_rfc3339()],
                ).unwrap();
            }
            drop(conn);
            if row == "late-timedout-approved" || row.starts_with("late-child") {
                let expired = cas_store::timeout_verification_dispatch(&cas_root, &task.id, now)
                    .unwrap()
                    .unwrap();
                assert_eq!(expired.id, dispatch.id);
            }
        }
        if row == "late-child-superseded" {
            cas_store::invalidate_verification_dispatch_for_new_cycle(&cas_root, &task.id).unwrap();
            let next = cas_store::create_verification_dispatch_bound(
                &cas_root,
                &task.id,
                &supervisor_id,
                &supervisor_id,
                &cas::types::VerificationProofBoundary::task_at(proof.clone()),
                chrono::Utc::now() + chrono::Duration::minutes(10),
                false,
            )
            .unwrap();
            assert_ne!(next.id, dispatch.id);
        }
        if row == "late-child-target-changed" {
            std::fs::write(
                repo.root.join("README.md"),
                "unrelated target change during review\n",
            )
            .unwrap();
            run_git(
                &[
                    "commit",
                    "-am",
                    "unrelated target tree changed during review",
                ],
                &repo.root,
            );
            run_git(&["push", "origin", "main"], &repo.root);
        }
        if row == "late-child-changed" {
            std::fs::write(worker_path.join(delivered_path), "changed after review\n").unwrap();
            run_git(
                &["commit", "-am", "changed candidate after verifier started"],
                &worker_path,
            );
        }
        let verdict = verdict.expect("every publication needs a candidate verdict");
        let request = verification_req(serde_json::json!({
            "action": "add", "task_id": task.id, "status": verdict,
            "summary": format!("{verdict} {row}"), "confidence": 1.0,
            "coverage": r#"{"task goal":"findings"}"#,
            "dispatch_id": dispatch.id,
        }));
        let result = if let Some(child_id) = late_child {
            delivery_service(&cas_root, &child_id)
                .verification(Parameters(request))
                .await
        } else {
            supervisor.verification(Parameters(request)).await
        };
        if matches!(
            row,
            "late-child-superseded" | "late-child-changed" | "late-child-target-changed" | "late-child-capability-expired"
        ) {
            let refused =
                result.expect_err("late authority must refuse changed candidates or expired credentials");
            assert!(
                refused.message.contains("superseded") || refused.message.contains("changed")
                    || (row == "late-child-capability-expired"),
                "{row}: {refused}"
            );
            assert!(
                cas_store::get_verification_for_dispatch(&cas_root, &dispatch.id)
                    .unwrap()
                    .is_none()
            );
            if row == "late-child-superseded" {
                assert_ne!(
                    cas_store::get_latest_verification_dispatch(&cas_root, &task.id)
                        .unwrap()
                        .unwrap()
                        .id,
                    dispatch.id
                );
            }
            continue;
        }
        let recorded = get_text(&result.expect("an exact bound late verdict must be accepted"));
        if row.starts_with("late-") {
            let resolved = cas_store::get_latest_verification_dispatch(&cas_root, &task.id)
                .unwrap()
                .unwrap();
            let accepted = cas_store::get_verification_for_dispatch(&cas_root, &dispatch.id)
                .unwrap()
                .unwrap();
            assert_eq!(
                resolved.id, dispatch.id,
                "record keeps the reviewed dispatch"
            );
            assert_eq!(
                resolved.state,
                cas::types::VerificationDispatchState::Resolved
            );
            assert!(
                accepted.created_at > resolved.deadline_at,
                "the record actually crossed the deadline"
            );
            assert!(recorded.contains("approved"), "{recorded}");
        }
        assert_ne!(task_store.get(&task.id).unwrap().status, TaskStatus::Closed,
            "approval alone cannot close an unpublished delivery: {row}: {recorded}");
        if verdict == "rejected" {
            let denied = supervisor.factory(Parameters(merge)).await.expect_err("rejection holds publication");
            assert!(denied.message.contains(&dispatch.id), "{denied}");
            assert_eq!(git_stdout(&repo.root, &["rev-parse", "main"]), target_before);
            assert!(!cas_git_is_ancestor(&repo.root, &delivery_branch, "main"));
            let declined = task_store.get(&task.id).unwrap();
            // Candidate rejection holds this unpublished delivery; the
            // supervisor explicitly returns it for repair (cas-e051).
            assert_eq!(declined.status, TaskStatus::AwaitingMerge, "{row}: {recorded}");
            assert_eq!(declined.assignee.as_deref(), Some(worker.as_str()));
            assert!(declined.deliverables.green_merge_commit.is_none());
            assert_eq!(cas_store::get_verification_for_dispatch(&cas_root, &dispatch.id).unwrap().unwrap().status,
                cas::types::VerificationStatus::Rejected);
            assert_eq!(cas_store::get_latest_verification_dispatch(&cas_root, &task.id).unwrap().unwrap().id,
                dispatch.id, "retries cannot create a post-merge approval");
            let findings_reason = format!("rejected {row}");
            supervisor.task(Parameters(task_req(serde_json::json!({
                "action": "request_changes", "id": task.id, "reason": findings_reason,
            })))).await.expect("supervisor returns the rejected candidate for repair");
            let returned = task_store.get(&task.id).unwrap();
            assert_eq!(returned.status, TaskStatus::Open);
            assert_eq!(returned.assignee.as_deref(), Some(worker.as_str()));
            assert!(returned.notes.contains(&findings_reason));
            // The pre-merge verdict wakes its supervisor; worker findings
            // were emitted by the retired post-merge rejection relay.
            let supervisor_name = format!("{slug}-supervisor");
            let notices = cas::store::open_prompt_queue_store(&cas_root).unwrap().peek_all(50).unwrap()
                .into_iter().filter(|prompt| prompt.target == supervisor_name
                    && prompt.summary.as_deref() == Some("premerge_verification")
                    && prompt.prompt.contains(&dispatch.id)).count();
            assert_eq!(notices, 1, "one supervisor verdict handoff");
            continue;
        }
        if matches!(conclusion, "failure" | "pending") {
            supervisor.factory(Parameters(merge)).await.expect_err("pending or red lane CI holds publication");
            assert_eq!(git_stdout(&repo.root, &["rev-parse", "main"]), target_before);
            assert!(!cas_git_is_ancestor(&repo.root, &delivery_branch, "main"));
            let held = task_store.get(&task.id).unwrap();
            assert_eq!(held.status, TaskStatus::AwaitingMerge, "{row}");
            assert!(held.deliverables.green_merge_commit.is_none());
            continue;
        }
        let merged = if row == "green-approved" {
            // A close slower than the post-commit grace, deterministically.
            env.set("CAS_TEST_POST_MERGE_DELAY_MS", "300");
            // cas-3937: under the real response budget with no post-commit
            // grace, the published merge answers COMMITTED with its merge
            // and push state, and the close after it finishes in the
            // background, recording its result on the task.
            let response = supervisor
                .factory_with_budget_for_testing(merge, std::time::Duration::from_secs(50),
                    std::time::Duration::ZERO)
                .await.expect("merge");
            let (answer, receipt) = merge_outcome::completed(&cas_root, &task.id, response).await;
            let receipt = receipt.expect("held close returns a continuation receipt");
            assert_eq!(receipt["mutation_outcome"], "COMMITTED");
            assert_eq!(receipt["task_status"], "closed");
            assert!(receipt["merge_close_outcome"].as_str().is_some_and(|outcome| !outcome.is_empty()));
            get_text(&answer)
        } else {
            get_text(&supervisor.factory(Parameters(merge)).await.expect("merge"))
        };
        let merge_sha = git_stdout(&repo.root, &["rev-parse", "main"]);
        let after_merge = task_store.get(&task.id).unwrap();
        assert_eq!(after_merge.status == TaskStatus::Closed, closes, "{row}: {merged}");
        let admission = match conclusion {
            "success" => "green",
            _ => "advisory",
        };
        let stored = serde_json::to_value(&after_merge.deliverables).unwrap();
        assert_eq!(stored["merge_ci_admission"], admission, "{row}: {merged}");
        let roundtrip: cas::types::TaskDeliverables = serde_json::from_value(stored).unwrap();
        assert_eq!(serde_json::to_value(roundtrip).unwrap()["merge_ci_admission"], admission);
        let shown = get_text(&supervisor.task(Parameters(task_req(serde_json::json!({
            "action": "show", "id": task.id,
        })))).await.expect("show merged task"));
        assert!(shown.contains(&format!("CI admission: {admission}")), "{row}: {shown}");

        if admission == "advisory" {
            assert!(after_merge.notes.contains("CI unconfirmed"), "{row}: {merged}");
        }
        assert_eq!(after_merge.deliverables.green_merge_commit.as_deref(), Some(merge_sha.as_str()), "{row}: {merged}");
        let after_dispatch = cas_store::get_latest_verification_dispatch(&cas_root, &task.id).unwrap().unwrap();
        assert_eq!(after_dispatch.id, dispatch.id, "publication reuses the pre-merge verdict");
        assert_eq!(after_dispatch.repository, dispatch.repository, "publication cannot replace the reviewed proof");
        if closes {
            assert_eq!(after_merge.close_reason.as_deref(), Some(parked_reason.as_str()));
            assert_eq!(after_merge.assignee.as_deref(), Some(worker.as_str()), "{row}: attributed to the assignee");
        }

        let worker_prompts: Vec<String> = cas::store::open_prompt_queue_store(&cas_root)
            .unwrap()
            .peek_all(50)
            .unwrap()
            .into_iter()
            .filter(|prompt| prompt.target == worker)
            .map(|prompt| prompt.prompt)
            .collect();
        let expected = usize::from(closes);
        assert_eq!(
            worker_prompts.iter().filter(|p| p.contains("Cassy merged it")).count(),
            expected,
            "{row}: the worker hears exactly once, only when Cassy closed: {worker_prompts:?}"
        );
        assert!(
            !worker_prompts.iter().any(|p| p.contains("Retry task close")),
            "{row}: Cassy closes or reopens; the worker never re-closes: {worker_prompts:?}"
        );
        if closes && admission == "advisory" {
            assert!(worker_prompts.iter().any(|p| p.contains("CI advisory (unconfirmed)")), "{worker_prompts:?}");
            assert!(!worker_prompts.iter().any(|p| p.contains("with green CI")), "{worker_prompts:?}");
        }
    }
}

// =============================================================================
// Regressions
// =============================================================================

#[tokio::test]
async fn transactional_merge_retry_reuses_receipt_while_git_push_waits() {
    use std::time::Duration;

    let mut env = TestEnvGuard::temp_home();
    let fixture = arm_delivery("slowgit", "slow-git", &mut env).await;
    let repo = &fixture.repo.root;
    let _dir = env.enter_dir(repo);
    let git_dir = repo.join(".git");
    let remote = git_dir.join("test-origin.git");
    let before = git_stdout(&remote, &["rev-parse", "main"]);
    let entered = git_dir.join("push-entered");
    let release = git_dir.join("push-release");
    cas::test_paths::warm_stub(&git_dir.join("hooks/pre-push"), &format!(
        r#"#!/bin/sh
printf '%s\n' "$PWD" >> '{}'
attempt=0
while [ "$attempt" -lt 300 ]; do
    test ! -f '{}' || exit 0
    attempt=$((attempt + 1))
    sleep 0.05
done
exit 1
"#,
        entered.display(), release.display(),
    ));
    let request = {
        let mut merge = coord_req("worktree_merge");
        merge.id = Some(fixture.receipt.source_branch.clone());
        merge.task_id = Some(fixture.task_id.clone());
        merge.allow_trunk = Some(true);
        merge.cleanup = Some(false);
        merge
    };
    let supervisor = delivery_service(&fixture.cas_root, &fixture.supervisor_id);
    let answer = supervisor.factory_with_budget_for_testing(
        request.clone(), Duration::from_secs(1), Duration::ZERO,
    ).await;
    let entered_push = tokio::time::timeout(Duration::from_secs(10), async {
        while !entered.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await;
    let retrying_supervisor = delivery_service(&fixture.cas_root, &fixture.supervisor_id);
    let replay = retrying_supervisor.factory_with_budget_for_testing(
        request, Duration::from_secs(1), Duration::ZERO,
    ).await;
    let held = git_stdout(&remote, &["rev-parse", "main"]);
    let canonical = cas::worktree::GitOperations::new(repo.clone()).canonical_repo_key().unwrap();
    let peer_lock = cas::worktree::target_lock::try_lock_delivery_target(&fixture.cas_root, &canonical, "main").unwrap();
    std::fs::write(release, []).unwrap();

    entered_push.expect("the held Git helper must be on the real publication path");
    assert_eq!(held, before);
    assert!(peer_lock.is_none(), "a peer could overlap the publication transaction");
    let answer = answer.unwrap();
    let pending = answer.structured_content.as_ref().unwrap();
    let replay = replay.unwrap().structured_content.unwrap();
    assert_eq!(pending["mutation_outcome"], "IN_PROGRESS");
    assert_eq!(pending["receipt_id"], replay["receipt_id"]);
    assert_eq!(pending["receipt_path"], replay["receipt_path"]);
    assert_eq!(replay["mutation_outcome"], "IN_PROGRESS");
    let (_, receipt) = merge_outcome::completed(&fixture.cas_root, &fixture.task_id, answer).await;
    let receipt = receipt.unwrap();
    let merged = git_stdout(&remote, &["rev-parse", "main"]);
    assert_eq!(receipt["mutation_outcome"], "COMMITTED");
    assert!(receipt["commit"].as_str().unwrap().contains(&merged));
    assert_eq!(git_stdout(&remote, &["rev-parse", "main^1"]), before);
    assert!(cas_git_is_ancestor(repo, &fixture.receipt.commit_sha, &merged));
    assert_eq!(std::fs::read_to_string(entered).unwrap().lines().count(), 1);
    let receipts = std::fs::read_dir(fixture.cas_root.join("merge-receipts")).unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|extension| extension == "json"))
        .count();
    assert_eq!(receipts, 1);
}

/// While the daemon's merge of a delivery holds the target lock, a retry of
/// that delivery on an advanced target answers at once, naming the holder,
/// without regenerating its candidate first.
#[tokio::test]
async fn merge_retry_answers_at_once_while_the_same_delivery_holds_the_target_lock() {
    use cas::worktree::target_lock::{LockHolder, TargetLockWait, lock_delivery_target_for};
    use std::time::{Duration, Instant};

    let mut env = TestEnvGuard::temp_home();
    let fixture = arm_delivery("lockheld", "lock-held", &mut env).await;
    let repo = &fixture.repo.root;
    let _dir = env.enter_dir(repo);
    let remote = repo.join(".git/test-origin.git");
    let regenerated = repo.join(".git/regeneration-ran");
    std::fs::create_dir_all(repo.join("scripts")).unwrap();
    std::fs::write(repo.join("scripts/regenerate-generated-artifacts.sh"),
        format!("touch '{}'\nsleep 30\n", regenerated.display())).unwrap();
    run_git(&["add", "scripts"], repo);
    run_git(&["commit", "-m", "target advances with a slow regeneration"], repo);
    run_git(&["push", "origin", "main"], repo);
    let before = git_stdout(&remote, &["rev-parse", "main"]);
    let canonical = cas::worktree::GitOperations::new(repo.clone()).canonical_repo_key().unwrap();
    let daemon = LockHolder {
        pid: std::process::id(),
        task_id: Some(fixture.task_id.clone()),
        source: "daemon post-approval merge".into(),
        candidate: Some("ec4ae4d3ed".into()),
        acquired_at: "2026-12-08T20:44:00-05:00".into(),
    };
    let TargetLockWait::Acquired(held) = lock_delivery_target_for(
        &fixture.cas_root, &canonical, "main", &daemon, Duration::ZERO, |_, _| {},
    ).unwrap() else { panic!("the daemon's merge must take the free target lock") };
    let lock_file = format!("{}.lock", held.key());

    let mut merge = coord_req("worktree_merge");
    merge.id = Some(fixture.receipt.source_branch.clone());
    merge.task_id = Some(fixture.task_id.clone());
    merge.allow_trunk = Some(true);
    merge.cleanup = Some(false);
    let started = Instant::now();
    let answer = delivery_service(&fixture.cas_root, &fixture.supervisor_id)
        .factory_with_budget_for_testing(merge, Duration::from_secs(60), Duration::ZERO).await;
    let elapsed = started.elapsed();
    drop(held);

    let refusal = answer.expect_err("a merge already owned by the daemon is refused, not replayed");
    let data = refusal.data.as_ref().unwrap();
    assert_eq!(data["reason"], "delivery_merge_in_progress", "{refusal:?}");
    assert_eq!(data["holder"]["candidate"], "ec4ae4d3ed");
    assert!(data["lock_path"].as_str().unwrap().ends_with(&lock_file), "{refusal:?}");
    assert!(elapsed < Duration::from_secs(20), "the retry waited {elapsed:?} behind the lock");
    assert!(!regenerated.exists(), "the retry regenerated its candidate before answering");
    assert_eq!(git_stdout(&remote, &["rev-parse", "main"]), before, "the refused retry merged nothing");
}

/// The same target serializes publication, but a second delivery can land
/// while the first delivery's terminal close is still outstanding.
#[tokio::test]
async fn transactional_delivery_slow_close_reports_commit_and_close_outcome() {
    use cas::worktree::target_lock::try_lock_delivery_target;
    use std::time::Duration;

    let mut env = TestEnvGuard::temp_home();
    let fixture = arm_delivery("slowclose", "slow-close", &mut env).await;
    let repo = &fixture.repo.root;
    let _dir = env.enter_dir(repo);
    let remote = repo.join(".git/test-origin.git");
    let canonical = cas::worktree::GitOperations::new(repo.clone()).canonical_repo_key().unwrap();

    // Hold the real per-task terminal write independently of the target lock.
    let close_path = fixture.cas_root.join("locks").join(format!("task-close-{}.lock", fixture.task_id));
    std::fs::create_dir_all(close_path.parent().unwrap()).unwrap();
    let held_close = std::fs::OpenOptions::new().write(true).create(true).truncate(false)
        .open(close_path).unwrap();
    fs2::FileExt::lock_exclusive(&held_close).unwrap();

    let supervisor = delivery_service(&fixture.cas_root, &fixture.supervisor_id);
    let mut merge = coord_req("worktree_merge");
    merge.id = Some(fixture.receipt.source_branch.clone());
    merge.task_id = Some(fixture.task_id.clone());
    merge.allow_trunk = Some(true);
    merge.cleanup = Some(false);
    let response = supervisor.factory_with_budget_for_testing(merge.clone(), Duration::from_secs(30), Duration::ZERO)
        .await.expect("transactional merge");
    let published = response.structured_content.as_ref().expect("held close returns a continuation receipt");
    assert_eq!(published["mutation_outcome"], "COMMITTED");
    let merged = git_stdout(&remote, &["rev-parse", "main"]);
    assert_eq!(git_stdout(&remote, &["rev-parse", "main^1"]), fixture.receipt.target_sha);
    assert_eq!(git_stdout(&remote, &["rev-parse", "main^2"]), fixture.receipt.commit_sha);

    let tasks = open_task_store(&fixture.cas_root).unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while tasks.get(&fixture.task_id).unwrap().deliverables.green_merge_commit.as_deref() != Some(merged.as_str()) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("Cassy started closing the published delivery");
    assert_eq!(tasks.get(&fixture.task_id).unwrap().status, TaskStatus::AwaitingMerge);
    assert!(try_lock_delivery_target(&fixture.cas_root, &canonical, "main").unwrap().is_some(),
        "the published delivery still holds the target during close");

    let replay = supervisor.factory_with_budget_for_testing(merge.clone(), Duration::from_secs(30), Duration::ZERO)
        .await.unwrap().structured_content.unwrap();
    assert_eq!(replay["receipt_id"], published["receipt_id"]);
    assert_eq!(replay["mutation_outcome"], "COMMITTED");
    let mut retry = merge.clone();
    retry.reason = Some("retry the published delivery".into());
    let refusal = supervisor.factory_with_budget_for_testing(retry, Duration::from_secs(20), Duration::ZERO)
        .await.expect_err("a different MCP payload cannot re-enter this delivery");
    assert_eq!(refusal.data.unwrap()["reason"], "delivery_merge_in_progress");

    let (peer_id, peer) = park_delivery(&fixture.repo, &fixture.cas_root, &fixture.supervisor_id,
        "secondwriter", &fixture.receipt.repo_selector, "main", "peer.txt", false).await;
    merge.id = Some(peer.source_branch);
    merge.task_id = Some(peer_id.clone());
    let peer_answer = supervisor.factory(Parameters(merge)).await.expect("independent merge");
    assert_eq!(peer_answer.is_error, Some(false), "{}", get_text(&peer_answer));
    assert_eq!(git_stdout(&remote, &["rev-parse", "main^1"]), merged);
    assert_eq!(git_stdout(&remote, &["rev-parse", "main^2"]), peer.commit_sha);
    assert_eq!(tasks.get(&peer_id).unwrap().status, TaskStatus::Closed);
    assert_eq!(tasks.get(&fixture.task_id).unwrap().status, TaskStatus::AwaitingMerge);
    drop(held_close);

    let (answer, receipt) = merge_outcome::completed(&fixture.cas_root, &fixture.task_id, response).await;
    let receipt = receipt.unwrap();
    assert_eq!(receipt["mutation_outcome"], "COMMITTED");
    assert_eq!(receipt["task_status"], "closed");
    assert!(receipt["merge_close_outcome"].as_str().is_some_and(|outcome| !outcome.is_empty()));
    assert!(receipt["commit"].as_str().unwrap().contains(&merged));
    assert_eq!(tasks.get(&fixture.task_id).unwrap().status, TaskStatus::Closed);
    assert_eq!(git_stdout(&remote, &["rev-list", "--first-parent", "--count",
        &format!("{}..main", fixture.receipt.target_sha)]), "2");
    assert_eq!(answer.is_error, Some(false));
}

/// cas-6a57: in a debug build the poll frame of an `async fn` holds a slot for
/// every child future it constructs, so a merge that closes its delivery
/// nested 1.79 MB of frames, overflowed tokio's 2 MiB worker and aborted
/// `cas serve` after the merge had landed. Measure the real path's high-water
/// mark on a worker with room to spare, so a regression reports its size
/// instead of aborting the test binary.
#[cfg(target_os = "linux")]
#[test]
fn supervisor_merge_through_close_stays_under_stack_budget_cas_6a57() {
    /// Half of tokio's default worker stack. Measured on this fixture in a
    /// dev-profile build: 2028440 bytes before the frames moved to the heap,
    /// 782200 after. The headroom covers frames that vary with the operator's
    /// config and environment.
    const STACK_BUDGET: usize = 1024 * 1024;
    const WORKER_STACK: usize = 8 * 1024 * 1024;
    const PAINTED: usize = 7 * 1024 * 1024;
    const PAINT: u64 = 0x5afe_57ac_6a57_5afe;

    /// Fill the unused stack below this frame; returns its bounds.
    #[inline(never)]
    fn paint_stack() -> (usize, usize) {
        let marker = 0u8;
        let top = std::hint::black_box(&marker) as *const u8 as usize & !7;
        let low = top - PAINTED;
        for at in (low..top - 64 * 1024).step_by(8) {
            // SAFETY: the range lies inside this thread's 8 MiB mapping, below
            // every live frame, and only the paint below reads it back.
            unsafe { (at as *mut u64).write_volatile(PAINT) };
        }
        (low, top)
    }

    /// Bytes below `top` that any frame has written since `paint_stack`.
    fn stack_high_water((low, top): (usize, usize)) -> usize {
        let mut at = low;
        // SAFETY: as in `paint_stack`; `at` stays below the caller's frames.
        while at < top && unsafe { (at as *const u64).read_volatile() } == PAINT {
            at += 8;
        }
        top - at
    }

    let mut env = TestEnvGuard::temp_home();
    let repo = GitRepo::new();
    let slug = "stack-budget";
    let remote = format!("git@github.com:org/{slug}.git");
    run_git(&["remote", "add", "origin", &remote], &repo.root);
    let origin = TempDir::new_in(cas::test_paths::runtime_fixture_parent()).unwrap();
    run_git(&["init", "-q", "--bare", origin.path().to_str().unwrap()], &repo.root);
    run_git(&["config", &format!("url.{}.insteadOf", origin.path().display()), &remote], &repo.root);
    let cas_root = init_cas_dir(&repo.root).expect("init CAS");
    env.set(cas::github_issue_attach::GH_BIN_ENV, ci_check_run::ci_concluded(&cas_root, "success"));
    std::fs::write(
        cas_root.join("config.toml"),
        format!("[project]\ncanonical_id = \"github.com/org/{slug}\"\n[worktrees]\nenabled = false\n[verification]\nenabled = true\n"),
    )
    .expect("write config");
    let worker_id = format!("{slug}-worker-session");
    let supervisor_id = format!("{slug}-supervisor-session");
    let session = format!("{slug}-factory");
    register_delivery_agent(&cas_root, &worker_id, slug, AgentRole::Worker, &session);
    register_delivery_agent(&cas_root, &supervisor_id, &format!("{slug}-supervisor"), AgentRole::Supervisor, &session);
    let worker_path = cas_root.join("worktrees").join(slug);
    repo.add_worktree(&worker_path, &format!("factory/{slug}"));
    std::fs::write(worker_path.join("delivered.txt"), "parked delivery\n").unwrap();
    run_git(&["add", "delivered.txt"], &worker_path);
    run_git(&["commit", "-m", "parked delivery"], &worker_path);
    run_git(&["push", "origin", &format!("factory/{slug}")], &worker_path);
    let task_store = open_task_store(&cas_root).unwrap();
    let mut task = Task::new("cas-stack-budget".to_string(), "Parked delivery".to_string());
    task.task_type = TaskType::Task;
    task.status = TaskStatus::InProgress;
    task.depth = TaskDepth::Deep;
    task.assignee = Some(slug.to_string());
    task.risk = vec![cas::types::TaskRisk::None];
    task_store.add(&task).unwrap();

    // One worker keeps every poll of the merge on the painted stack.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_stack_size(WORKER_STACK)
        .enable_all()
        .build()
        .unwrap();
    env.set("CAS_AGENT_ROLE", "worker");
    runtime
        .block_on(delivery_service(&cas_root, &worker_id).task(Parameters(task_req(serde_json::json!({
            "action": "close", "id": task.id, "reason": "PASS: delivered.txt",
        })))))
        .expect("worker close");
    assert_eq!(task_store.get(&task.id).unwrap().status, TaskStatus::AwaitingMerge);

    env.set("CAS_AGENT_ROLE", "supervisor");
    let supervisor = delivery_service(&cas_root, &supervisor_id);
    let mut merge = coord_req("worktree_merge");
    merge.id = Some(format!("factory/{slug}"));
    merge.task_id = Some(task.id.clone());
    merge.allow_trunk = Some(true);
    merge.cleanup = Some(false);
    // cas-c744: candidate review is a separate phase; keep the painted
    // measurement on the approved publication through ordinary close.
    let held = runtime.block_on(supervisor.factory(Parameters(merge.clone())))
        .expect_err("prepare the pre-merge candidate");

    assert!(!cas_git_is_ancestor(&repo.root, &format!("factory/{slug}"), "main"));
    let dispatch = cas_store::get_latest_verification_dispatch(&cas_root, &task.id).unwrap().unwrap();
    runtime.block_on(supervisor.verification(Parameters(verification_req(serde_json::json!({
        "action": "add", "task_id": task.id, "status": "approved",
        "summary": "stack fixture candidate approved before publication", "dispatch_id": dispatch.id,
    }))))).expect("pre-merge approval");
    let (reply, high_water) = runtime
        .block_on(runtime.spawn(async move {
            let painted = paint_stack();
            let reply = supervisor.factory(Parameters(merge)).await;
            (reply, stack_high_water(painted))
        }))
        .unwrap();

    let reply = get_text(&reply.expect("merge replies"));
    assert!(
        cas_git_is_ancestor(&repo.root, &format!("factory/{slug}"), "main"),
        "the delivery landed: {reply}"
    );
    assert!(reply.contains(&format!("Cassy closed task {}", task.id)), "the reply names the close: {reply}");
    assert_eq!(task_store.get(&task.id).unwrap().status, TaskStatus::Closed);
    assert_eq!(cas_store::get_latest_verification_dispatch(&cas_root, &task.id).unwrap().unwrap().id,
        dispatch.id, "the measured close reuses the candidate verdict");
    assert!(
        high_water < STACK_BUDGET,
        "merge through close used {high_water} stack bytes, budget {STACK_BUDGET}"
    );
}

#[tokio::test]
async fn red_ci_worktree_merge_refuses_supervisor_override_cas_9587() {
    let home = TempDir::new().expect("temp HOME");
    let fake_bin = TempDir::new().expect("fake gh dir");
    let gh = fake_bin.path().join("gh");
    cas::test_paths::warm_stub(&gh, "#!/bin/sh\nif [ \"$1 $2 $3\" = 'repo view org/red-ci-override' ]; then printf '%s\\n' '{\"nameWithOwner\":\"Richards-LLC/cassy\"}'; exit 0; fi\nif [ \"$1 $2\" = 'api graphql' ]; then printf '%s\\n' '{\"data\":{\"repository\":{\"mergeQueue\":null}}}'; exit 0; fi\ncase \"$4\" in repos/Richards-LLC/cassy/commits/*/check-runs) ;; *) echo 'HTTP 422: No commit found for SHA' >&2; exit 1 ;; esac\ncat <<'JSON'\n{\"check_runs\":[{\"name\":\"Fast Validation\",\"status\":\"completed\",\"conclusion\":\"failure\",\"html_url\":\"https://github.com/org/repo/actions/runs/4150\"}]}\nJSON\n");
    let mut env = TestEnvGuard::new();
    env.set("HOME", home.path());
    // cas-9790: select the fake through Cassy's `CAS_GH_BIN` seam; process
    // PATH stays untouched (factory_mcp_ops_test PATH-isolation lint).
    env.set(cas::github_issue_attach::GH_BIN_ENV, &gh);
    let fixture = arm_delivery("redcioverride", "red-ci-override", &mut env).await;
    // cas-28c8: origin maps to a renamed canonical repo; upstream/default must
    // not select CI. The fake refuses every noncanonical endpoint.
    run_git(&["remote", "add", "upstream", "https://github.com/codingagentsystem/cas.git"], &fixture.repo.root);
    env.set("GH_REPO", "codingagentsystem/cas");
    let supervisor_service = delivery_service(&fixture.cas_root, &fixture.supervisor_id);
    let mut merge = coord_req("worktree_merge");
    merge.id = Some(fixture.receipt.source_branch.clone());
    merge.task_id = Some(fixture.task_id.clone());
    merge.allow_trunk = Some(true);
    merge.cleanup = Some(false);
    merge.supervisor_override = Some(true);
    merge.reason = Some("Delivery reviewed after runner failure".into());

    let refusal = supervisor_service.factory(Parameters(merge)).await.unwrap_err();
    assert_eq!(refusal.code, rmcp::model::ErrorCode::INVALID_PARAMS);
    assert!(refusal.message.contains("[G-108]"), "{refusal}");
    let endpoint = format!("repos/Richards-LLC/cassy/commits/{}/check-runs", fixture.receipt.commit_sha);
    assert!(refusal.message.contains(&endpoint), "{refusal}");
    assert!(
        refusal.message.contains("https://github.com/org/repo/actions/runs/4150"),
        "{refusal}"
    );
    for target in ["main", "origin/main"] {
        assert_eq!(
            git_stdout(&fixture.repo.root, &["rev-parse", target]),
            fixture.receipt.target_sha
        );
    }
    assert_eq!(delivery_state(&fixture), TaskStatus::AwaitingMerge);
    let overrides = cas_store::quality_interventions_since(
        &fixture.cas_root,
        cas_store::InterventionKind::OverrideMerge,
        chrono::Utc::now() - chrono::Duration::minutes(5),
    )
    .unwrap();
    assert!(overrides.is_empty(), "{overrides:?}");
}

/// cas-d1eb: refusing red CI must withdraw merge intent without consuming
/// the approved receipt, so the supervisor can leave it parked or retry it.
#[tokio::test]
async fn red_ci_refusal_restores_awaiting_merge_cas_d1eb() {
    let home = TempDir::new().expect("temp HOME");
    let fake_bin = TempDir::new().expect("fake gh dir");
    let gh = fake_bin.path().join("gh");
    cas::test_paths::warm_stub(
        &gh,
        "#!/bin/sh\nif [ \"$1 $2\" = 'repo view' ]; then printf '{\"nameWithOwner\":\"%s\"}\\n' \"$3\"; exit 0; fi\ncat <<'JSON'\n{\"check_runs\":[{\"name\":\"Fast Validation\",\"status\":\"completed\",\"conclusion\":\"failure\"}]}\nJSON\n",
    );
    let mut env = TestEnvGuard::new();
    env.set("HOME", home.path());
    env.set(cas::github_issue_attach::GH_BIN_ENV, &gh);
    let fixture = arm_delivery("redciretry", "red-ci-retry", &mut env).await;
    let dispatch = cas_store::get_latest_verification_dispatch(&fixture.cas_root, &fixture.task_id).unwrap().unwrap();
    let refusal = run_merge(&fixture).await;
    assert!(cas::gates::codes_in(&refusal).contains(&"G-108"), "{refusal}");
    assert_eq!(git_stdout(&fixture.repo.root, &["rev-parse", "main"]), fixture.receipt.target_sha);
    assert_eq!(delivery_state(&fixture), TaskStatus::AwaitingMerge);
    assert_eq!(cas_store::get_latest_verification_dispatch(&fixture.cas_root, &fixture.task_id).unwrap().unwrap().id, dispatch.id);
    assert_no_delivery_projection(&fixture, delivery_state(&fixture));
}

#[tokio::test]
async fn delivery_merge_refuses_target_drift_before_merge_as_recoverable_tip_changed() {
    let home = TempDir::new().expect("temp HOME");
    let mut env = TestEnvGuard::new();
    env.set("HOME", home.path());
    for locally_merged in [true, false] {
    let fixture = arm_delivery("driftbefore", "drift-before", &mut env).await;

    // A retry can already contain the delivery locally without having
    // published it. Reconciliation must not publish unrelated train work.
    if locally_merged {
        run_git(&["push", "origin", "main"], &fixture.repo.root);
        run_git(&["merge", "--no-ff", &fixture.receipt.source_branch, "-m", "local delivery awaiting publication"], &fixture.repo.root);
    }
    let origin = fixture.repo.root.join(".git/test-origin.git");
    let remote_before = locally_merged.then(|| git_stdout(&origin, &["rev-parse", "refs/heads/main"]));
    // A concurrent actor commits on the reviewed target after approval.
    std::fs::write(fixture.repo.root.join("concurrent.txt"), "concurrent\n").unwrap();
    run_git(&["add", "concurrent.txt"], &fixture.repo.root);
    run_git(
        &["commit", "-m", "concurrent target commit"],
        &fixture.repo.root,
    );
    let drifted = git_stdout(&fixture.repo.root, &["rev-parse", "main"]);
    assert_ne!(drifted, fixture.receipt.target_sha);

    let _env = env.enter_dir(&fixture.repo.root);
    let output = run_merge(&fixture).await;

    if locally_merged {
        assert_eq!(git_stdout(&fixture.repo.root, &["rev-parse", "main"]), drifted);
        assert_eq!(git_stdout(&origin, &["rev-parse", "refs/heads/main"]), remote_before.unwrap());
        assert_no_delivery_projection(&fixture, delivery_state(&fixture));
        continue;
    }
    let state = delivery_state(&fixture);
    assert_eq!(
        state,
        TaskStatus::AwaitingMerge,
        "target drift must be typed TipChanged, not a generic stale failure:\n{output}"
    );
    assert_no_delivery_projection(&fixture, state);
    assert_eq!(
        git_stdout(&fixture.repo.root, &["rev-parse", "main"]),
        drifted,
        "a refused delivery must not touch the target ref"
    );
    }
}

/// The real cas-0a21 race: drift lands *between* preflight and the merge, via
/// a genuine `post-checkout` hook. Ancestry alone cannot catch this — the
/// merge sweeps the drifted commit in, so `receipt.commit_sha` IS an ancestor
/// of the new tip. Only a first-parent (topology-rooted) check rejects it.
#[tokio::test]
async fn delivery_merge_refuses_target_drift_injected_between_preflight_and_merge() {
    let home = TempDir::new().expect("temp HOME");
    let mut env = TestEnvGuard::new();
    env.set("HOME", home.path());
    let fixture = arm_delivery("driftduring", "drift-during", &mut env).await;

    let reviewed = fixture.receipt.target_sha.clone();
    assert_eq!(
        git_stdout(&fixture.repo.root, &["rev-parse", "main"]),
        reviewed
    );
    // cas-4702 / GH #68: the supervisor's shared checkout sits on its own
    // branch, never on the delivery target — that is precisely why the merge
    // must run in an ephemeral worktree. Park HEAD off `main` before arming
    // the drift so the production venue is the one under test.
    run_git(
        &["checkout", "-q", "-b", "supervisor-parking"],
        &fixture.repo.root,
    );
    fixture.repo.arm_post_checkout_drift("cas0a21drift", "main");

    let _env = env.enter_dir(&fixture.repo.root);
    let output = run_merge(&fixture).await;

    // The hook must actually have fired, or this regression proves nothing.
    let final_tip = git_stdout(&fixture.repo.root, &["rev-parse", "main"]);
    assert_ne!(
        final_tip, reviewed,
        "post-checkout drift hook never fired; the race was not exercised:\n{output}"
    );

    let state = delivery_state(&fixture);
    assert_eq!(
        state,
        TaskStatus::AwaitingMerge,
        "drift between preflight and merge must fail typed TipChanged:\n{output}"
    );
    assert_no_delivery_projection(&fixture, state);

    // The target must be left exactly at the concurrent actor's commit: our
    // merge is rolled back, their work is preserved.
    assert_eq!(
        git_stdout(&fixture.repo.root, &["rev-parse", "main"]),
        git_stdout(&fixture.repo.root, &["rev-parse", "main^{commit}"]),
        "target tip must resolve to a commit"
    );
    let parents = git_stdout(
        &fixture.repo.root,
        &["rev-list", "--parents", "-n", "1", "main"],
    );
    assert_eq!(
        parents.split_whitespace().count(),
        2,
        "the false merge commit must be rolled off the target, leaving the \
         concurrent single-parent commit: {parents}"
    );
    assert!(
        !cas_git_is_ancestor(&fixture.repo.root, &fixture.receipt.commit_sha, "main"),
        "a refused delivery must not leave the receipt commit merged into the target"
    );
    assert_eq!(
        git_stdout(&fixture.repo.root, &["rev-parse", "main~1"]),
        reviewed,
        "the concurrent commit must remain rooted at the reviewed target"
    );
}

/// Serialization must be keyed on repository + target ref, so unrelated
/// deliveries never contend or leak state across repos.
#[tokio::test]
async fn concurrent_deliveries_in_independent_repositories_remain_independent() {
    let home = TempDir::new().expect("temp HOME");
    let mut env = TestEnvGuard::new();
    env.set("HOME", home.path());

    let first = arm_delivery("indepone", "independent-one", &mut env).await;
    let second = arm_delivery("indeptwo", "independent-two", &mut env).await;

    // Drift only the FIRST repository's target.
    std::fs::write(first.repo.root.join("concurrent.txt"), "concurrent\n").unwrap();
    run_git(&["add", "concurrent.txt"], &first.repo.root);
    run_git(
        &["commit", "-m", "concurrent target commit"],
        &first.repo.root,
    );

    let mut env = env.enter_dir(&first.repo.root);
    let first_output = run_merge(&first).await;
    let _env = env.enter_dir(&second.repo.root);
    let second_output = run_merge(&second).await;

    assert_eq!(
        delivery_state(&first),
        TaskStatus::AwaitingMerge,
        "drifted repository must fail:\n{first_output}"
    );
    // The undrifted repository is completely unaffected by the neighbour's
    // failure: it merges and its topology is rooted at its reviewed target.
    let second_state = delivery_state(&second);
    assert!(
        matches!(
            second_state,
            TaskStatus::Closed
        ),
        "an independent repository must not be blocked or failed by another \
         repository's target drift, got {second_state}:\n{second_output}"
    );
    assert_eq!(
        git_stdout(&second.repo.root, &["rev-parse", "main~1"]),
        second.receipt.target_sha,
        "the successful merge must be rooted at its own reviewed target"
    );
}

fn cas_git_is_ancestor(repo: &Path, ancestor: &str, descendant: &str) -> bool {
    Command::new("git")
        .args(["merge-base", "--is-ancestor", ancestor, descendant])
        .current_dir(repo)
        .status()
        .expect("git merge-base")
        .success()
}

/// A retry pass asks the machine's shared check-runs answer whether CI is still
/// running (cas-ce88). Each step of the fixture below changes what CI says, so
/// every pass starts from an empty cache.
async fn retry_pending_on_fresh_ci(home: &std::path::Path, root: &std::path::Path, session: &str) {
    let _ = std::fs::remove_dir_all(home.join(".cas/gh-cache"));
    cas::factory_ci_retry::retry_pending(root, session).await.unwrap();
}

/// Drive real admission, persistence and daemon retry with a Git/SQLite fixture.
#[tokio::test]
async fn pending_ci_merge_retry_is_bound_to_parked_sha() {
    for outcome in ["green", "red", "infra", "docker", "dockerstop", "ambiguous", "ambiguousworkflow", "incomplete", "basic", "bearer", "token", "moved", "no-checks", "expired", "green-held", "cancelled", "green-after-cancelled-rerun", "green-after-gh-failure", "green-bad-neighbor", "green-split-move", "green-lane-loss", "missing-supervisor", "green-after-supervisor-restart", "green-after-supervisor-handoff", "unknown", "unvalidated", "missing-commit", "fast-lane-green", "source-unreachable-on-green"] {
        let home = TempDir::new().unwrap();
        let fake_bin = TempDir::new().unwrap();
        let gh = fake_bin.path().join("gh");
        let response = fake_bin.path().join("ci.json");
        std::fs::write(&response, r#"{"check_runs":[{"name":"Fast Validation","status":"in_progress","conclusion":null}]}"#).unwrap();
        cas::test_paths::warm_stub(&gh, r#"#!/bin/sh
if [ "$1 $2" = 'repo view' ]; then printf '{"nameWithOwner":"%s"}\n' "$3"; exit 0; fi
if [ "$1 $2" = 'api graphql' ]; then printf '%s\n' '{"data":{"repository":{"mergeQueue":null}}}'; exit 0; fi
if [ "$3" = POST ]; then printf '%s\n' "$4" >> "$CAS_CI_RETRY_TEST_RESPONSE.reruns"; exit 0; fi
if [ "$1 $2" = 'run view' ]; then exit 0; fi
case "$4" in
  */actions/workflows) cat "$CAS_CI_RETRY_TEST_RESPONSE.registry"; exit $? ;;
  */actions/runs?head_sha=*) cat "$CAS_CI_RETRY_TEST_RESPONSE.bound.${4##*=}"; exit $? ;;
  */actions/runs) cat "$CAS_CI_RETRY_TEST_RESPONSE.list"; exit $? ;;
  */commits/*/check-runs) ref=${4%/check-runs}; file="$CAS_CI_RETRY_TEST_RESPONSE.${ref##*/}"
    if [ -f "$file" ]; then cat "$file"; exit 0; fi ;;
  */jobs) ref=${4%/jobs}; cat "$CAS_CI_RETRY_TEST_RESPONSE.jobs.${ref##*/}"; exit $? ;;
  */actions/runs/[0-9]*) cat "$CAS_CI_RETRY_TEST_RESPONSE.run.${4##*/}"; exit $? ;;
  */annotations) cat "$CAS_CI_RETRY_TEST_RESPONSE.annotations"; exit $? ;;
esac
if [ "$(cat "$CAS_CI_RETRY_TEST_RESPONSE")" = gh-failure ]; then exit 1; fi
if [ "$(cat "$CAS_CI_RETRY_TEST_RESPONSE")" = gh-timeout ]; then exec sleep 5; fi
if [ "$(cat "$CAS_CI_RETRY_TEST_RESPONSE")" = missing-commit ]; then echo 'HTTP 422: no commit found' >&2; exit 1; fi
cat "$CAS_CI_RETRY_TEST_RESPONSE"
"#);
        let mut env = TestEnvGuard::new();
        env.set("HOME", home.path());
        env.set(cas::github_issue_attach::GH_BIN_ENV, &gh);
        env.set("CAS_CI_RETRY_TEST_RESPONSE", &response);
        let slug = format!("pendingretry{outcome}");
        let fast_lane = outcome == "fast-lane-green";
        let candidate_ci = matches!(outcome, "green-after-cancelled-rerun" | "moved");
        let fixture = arm_delivery_with_selector(&slug, &slug, &mut env,
            &format!("project:github.com/org/{slug}"), fast_lane, candidate_ci).await;
        run_git(&["push", "origin", "--all"], &fixture.repo.root);
        use serde_json::json;
        let write = |suffix: &str, value: serde_json::Value| {
            std::fs::write(response.with_extension(format!("json.{suffix}")), value.to_string()).unwrap();
        };
        let repo = format!("org/{slug}");
        let run_data = |id: usize, branch: &str, sha: &str| json!({
            "id":id, "workflow_id":41, "name":"CI", "event":"push", "path":".github/workflows/checks.yml",
            "repository":{"full_name":repo}, "head_repository":{"full_name":repo},
            "head_branch":branch, "head_sha":sha, "run_attempt":1, "status":"in_progress", "conclusion":null,
            "html_url":format!("https://github.com/{repo}/actions/runs/{id}")
        });
        let auth = match outcome {
            "basic" => Some("Basic fixture-abc"),
            "bearer" => Some("Bearer fixture-xyz"),
            "token" => Some("token fixture-123"),
            "dockerstop" => Some("token = fixture-secret"),
            _ => None,
        };
        let unrelated = [(97, "pull_request", "Fork tests"), (98, "push", "Deploy validation"),
            (99, "workflow_dispatch", "Manual tests")];
        let pending = |id, receipt: &WorkerCompletionReceiptInput| {
            let run = |id| run_data(id, &receipt.source_branch, &receipt.commit_sha);
            let mut delivery = run(id);
            if auth.is_some() { delivery["run_attempt"] = 2.into(); }
            let mut runs = vec![delivery];
            if id == 77 {
                for (other, event, _) in unrelated {
                    let mut sibling = run(other);
                    sibling["event"] = event.into();
                    if other == 97 { sibling["head_repository"]["full_name"] = "fork/project".into(); }
                    if other == 98 { sibling["workflow_id"] = 42.into(); sibling["path"] = ".github/workflows/deploy.yml".into(); }
                    runs.push(sibling);
                }
            }
            if matches!(outcome, "ambiguous" | "ambiguousworkflow") {
                let mut second = run(96);
                if outcome == "ambiguousworkflow" { second["workflow_id"] = 43.into(); }
                runs.push(second);
            }
            let total = runs.len() + usize::from(outcome == "incomplete");
            write(&format!("bound.{}", receipt.commit_sha), json!({"total_count":total, "workflow_runs":runs}));
        };
        let grouped = matches!(outcome, "infra" | "docker");
        let incident = auth.is_some() || grouped || matches!(outcome, "ambiguous" | "ambiguousworkflow" | "incomplete");
        if incident || outcome == "expired" {
            env.set("CAS_TEST_GH_BUDGET", "1");
            write("registry", json!({"total_count":3, "workflows":[
                {"name":"CI","id":43}, {"name":"Deploy","id":42}, {"name":"CI","id":41}
            ]}));
            pending(77, &fixture.receipt);
        }
        let refusal = run_merge(&fixture).await;
        assert_eq!(delivery_state(&fixture), TaskStatus::AwaitingMerge);
        let request = fixture.cas_root.join("merge-ci-retries").join(format!("{}.json", fixture.task_id));
        assert!(request.exists(), "pending CI refusal must survive a daemon restart: {refusal}");
        // cas-7a05: the machine reason an automatic merge reads to hold quietly.
        assert!(refusal.contains("ci_pending_retry_armed"), "{outcome}: {refusal}");
        let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&request).unwrap()).unwrap();
        assert_eq!(saved["sha"],fixture.receipt.commit_sha);
        assert_eq!(saved["ci_sha"],fixture.receipt.commit_sha);
        let mut session = format!("{slug}-factory");
        let mut supervisor_name = format!("{slug}-supervisor");
        // A different factory cannot consume the intent; genuinely pending
        // CI retains it without a supervisor notice.
        cas::factory_ci_retry::retry_pending(&fixture.cas_root, "other-factory").await.unwrap();
        cas::factory_ci_retry::retry_pending(&fixture.cas_root, &session).await.unwrap();
        assert!(request.exists());
        assert_eq!(git_stdout(&fixture.repo.root, &["rev-parse", "main"]), fixture.receipt.target_sha);
        if incident {
            // #2941: three deliveries lose their service containers. The third
            // replacement also has a real frontend test failure.
            use cas::factory_ci_retry::{CiStatus, FailureRelay, Retry, failure_relay, is_armed};
            use cas_factory_runtime::factory::daemon::runtime::ci_watch::{REQUIRED_PR_LANE_CHECK, tests::relay_failed_run};
            let root = &fixture.cas_root;
            let first: Retry = serde_json::from_value(saved).unwrap();
            let mut requests = vec![first.clone()];
            for worker in ["second", "third"].into_iter().filter(|_| grouped) {
                let (task, receipt) = park_delivery(&fixture.repo, root, &fixture.supervisor_id, worker,
                    &format!("project:github.com/org/{slug}"), "main", &format!("{worker}.txt"), false).await;
                pending(77 + requests.len(), &receipt);
                let result = run_merge_for(&fixture, &task, &receipt.source_branch).await;
                assert!(result.contains("ci_pending_retry_armed"), "{result}");
                let record = request.with_file_name(format!("{task}.json"));
                requests.push(serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap());
            }
            let cached = cas_runtime::gh_budget::stored_check_runs(&repo, &first.sha).unwrap();
            assert_eq!(serde_json::from_slice::<serde_json::Value>(&cached).unwrap()["check_runs"][0]["status"], "in_progress");
            let workflow = |index: usize, attempt: Option<usize>| {
                let r = &requests[index];
                let mut data = run_data(77 + index, &r.branch, &r.sha);
                data["status"] = "completed".into();
                data["conclusion"] = "failure".into();
                if let Some(attempt) = attempt { data["run_attempt"] = attempt.into(); }
                else { data.as_object_mut().unwrap().remove("run_attempt"); }
                data
            };
            let timeout = "Service container health probe timed out";
            let registry = "authentication required - incorrect username or password";
            let (message, cause) = match outcome {
                "docker" | "dockerstop" => (format!(
                    r#"Error: Error response from daemon: Head "https://fixture-user:fixture-pass@registry.invalid/v2/": unauthorized: {registry}"#
                ), registry),
                "infra" | "basic" => (format!("Error: {timeout}"), timeout),
                "bearer" => (format!("eRrOr response from daemon: {timeout}"), timeout),
                _ => (timeout.to_string(), timeout),
            };
            let fail = |index: usize, attempt: usize| {
                let sha = &requests[index].sha;
                let run = 77 + index;
                let suffix = auth.unwrap_or(if index == 0 { r#"DOCKER_PASSWORD = "fixture-secret a""# } else { "token = fixture-secret" });
                let first_line = if attempt == 3 { timeout } else { &message };
                write("annotations", json!([{"annotation_level":"failure",
                    "message":format!("\n  {first_line} {suffix} https://fixture-user:fixture-pass@registry.invalid GH_TOKEN=fixture-secret\nsecond-line")}]));
                write(&format!("run.{run}"), workflow(index, Some(attempt)));
                let mut checks = Vec::new();
                let mut jobs = Vec::new();
                // Run 78 skips dependent tests, then loses only the journey once the backend passes.
                let setup = "Initialize containers";
                let mut results = if index == 1 && attempt != 1 {
                    vec![("backend tests 1/2", setup, "success"), ("backend tests 2/2", setup, "success"),
                        ("Proto financed-order browser journey", setup, "failure")]
                } else if index == 1 {
                    vec![("Prepare services", setup, "failure"), ("backend tests", setup, "skipped")]
                } else {
                    vec![(REQUIRED_PR_LANE_CHECK, setup, "failure"), ("backend tests 2/2", setup, "failure")]
                };
                if index == 2 && attempt == 2 {
                    results.push(("frontend tests", "Run tests <bad> ghp_fixture", "failure"));
                }
                for (n, (name, step, conclusion)) in results.into_iter().enumerate() {
                    let id = run * 100 + attempt * 10 + n;
                    let url = format!("https://github.com/{repo}/actions/runs/{run}/job/{id}");
                    checks.push(json!({"name":name, "id":id, "html_url":url, "status":"completed", "conclusion":conclusion}));
                    let steps = if attempt == 3 { json!([]) } else { json!([{"name":step, "conclusion":conclusion}]) };
                    jobs.push(json!({"name":name, "head_sha":sha, "run_id":run, "run_attempt":attempt, "html_url":url,
                        "conclusion":conclusion, "steps":steps}));
                }
                if index == 0 {
                    // None of these same-SHA setup failures authorizes a rerun.
                    for (id, _, name) in unrelated {
                        let url = format!("https://github.com/{repo}/actions/runs/{id}/job/{id}01");
                        checks.push(json!({"name":name, "id":id * 100 + 1, "html_url":url, "status":"completed", "conclusion":"failure"}));
                        write(&format!("jobs.{id}"), json!({"total_count":1, "jobs":[{"name":name, "head_sha":sha,
                            "run_id":id, "run_attempt":1, "html_url":url, "conclusion":"failure",
                            "steps":[{"name":"Set up job", "conclusion":"failure"}]}]}));
                    }
                }
                write(sha, json!({"total_count":checks.len(), "check_runs":checks}));
                write(&format!("jobs.{run}"), json!({"total_count":jobs.len(), "jobs":jobs}));
            };
            let queue = cas::store::open_prompt_queue_store(root).unwrap();
            let relay = |index: usize, attempt: Option<usize>, owner: bool| {
                write("list", json!({"workflow_runs":[workflow(index, attempt)]}));
                relay_failed_run(root, if owner { &session } else { "other-factory" }, &requests[index])
            };
            let tasks = open_task_store(root).unwrap();
            let state = |index: usize| tasks.get(&requests[index].task).unwrap().status;
            let notices = || queue.peek_all(100).unwrap().into_iter().filter(|p|
                p.source.starts_with("lifecycle-wake:ci-") || p.source.starts_with("lifecycle-wake:merge-ci-retry:")).collect::<Vec<_>>();
            let reruns = response.with_extension("json.reruns");
            let safe = |s: &str| !["fixture-", "registry.invalid", "unauthorized:", "second-line"]
                .iter().any(|part| s.contains(part));
            if auth.is_some() {
                assert_eq!(first.delivery.as_ref().unwrap().attempt, 2);
                fail(0, 2);
                relay(0, Some(2), false).await;
                assert!(is_armed(root, &first.task) && notices().is_empty());
                relay(0, Some(2), true).await;
                assert!(!is_armed(root, &first.task) && !reruns.exists());
                assert_eq!(state(0), TaskStatus::AwaitingMerge);
                let rows = notices();
                assert_eq!(rows.len(), 1);
                assert!(rows[0].source.starts_with("lifecycle-wake:ci-infra-stop:"));
                assert!(safe(&rows[0].prompt) && rows[0].prompt.contains(cause));
                let reasons = cas_store::delivery_reasons_for_task(root, &first.task).unwrap();
                let details = reasons.iter().filter_map(|row| row.detail.as_deref());
                assert!(details.clone().all(safe) && details.into_iter().any(|line| line.contains(cause)));
                continue;
            }
            if !grouped {
                assert!(first.delivery.is_none());
                fail(0, 1);
                relay(0, Some(1), true).await;
                assert!(!reruns.exists() && !is_armed(root, &first.task));
                assert!(notices().iter().any(|row| row.source.starts_with("lifecycle-wake:ci-red-run:")));
                continue;
            }
            for i in 0..3 {
                fail(i, 1);
                if i == 0 {
                    let before = queue.peek_all(100).unwrap().len();
                    let mut other = first.delivery.clone().unwrap();
                    other.workflow_id = 42;
                    for task in [None, Some(first.task.as_str())] {
                        assert_eq!(failure_relay(root, task, Some(&other), &first.sha, &first.branch), FailureRelay::Report);
                    }
                    for busy in [false, true] {
                        let _lock = busy.then(|| {
                            let file = std::fs::File::open(request.with_file_name("runner.lock")).unwrap();
                            fs2::FileExt::lock_exclusive(&file).unwrap();
                            file
                        });
                        relay(i, Some(1), busy).await;
                        assert_eq!(state(i), TaskStatus::AwaitingMerge);
                        assert_eq!(queue.peek_all(100).unwrap().len(), before);
                        assert!(is_armed(root, &first.task) && !reruns.exists());
                    }
                }
                relay(i, Some(1), true).await;
                assert_eq!(state(i), TaskStatus::AwaitingMerge);
                assert!(requests.iter().all(|r| is_armed(root, &r.task)));
                let rows = notices();
                assert_eq!(rows.len(), usize::from(i > 0), "{rows:?}");
                if let Some(row) = rows.first() {
                    assert!(row.source.starts_with("lifecycle-wake:ci-infra-outage:"));
                    assert_eq!(row.target, "supervisor");
                    assert!(cas_factory_ops::prompt_revalidation::parse_blocker_envelope(&row.prompt).is_none());
                    assert!(row.prompt.contains("Initialize containers") && row.prompt.contains(cause));
                    assert!(safe(&row.prompt));
                }
            }
            for i in 0..3 {
                fail(i, 2);
                if i == 2 {
                    relay(i, Some(2), false).await;
                    assert_eq!(state(i), TaskStatus::AwaitingMerge);
                    assert_eq!(notices().len(), 1);
                }
                relay(i, Some(2), true).await;
                assert_eq!(state(i), if i == 2 { TaskStatus::Open } else { TaskStatus::AwaitingMerge });
            }
            let repairs: Vec<_> = queue.peek_all(100).unwrap().into_iter()
                .filter(|p| p.source == "pr-lane-failed").map(|p| p.target).collect();
            assert_eq!(repairs, ["third"]);
            assert!(requests.iter().all(|r| !is_armed(root, &r.task)));
            let posts = std::fs::read_to_string(reruns).unwrap();
            assert_eq!(posts.lines().collect::<Vec<_>>(), (77..80).map(|id|
                format!("repos/org/{slug}/actions/runs/{id}/rerun-failed-jobs")).collect::<Vec<_>>());
            let rows = notices();
            assert_eq!(rows.len(), 2, "{rows:?}");
            let red = rows.iter().find(|r| r.source.starts_with("lifecycle-wake:ci-red-run:")).unwrap();
            assert_eq!(red.source, format!("lifecycle-wake:ci-red-run:{}:{}", requests[2].branch, requests[2].sha));
            assert!(red.prompt.contains("Run tests") && !red.prompt.contains("<bad>") && !red.prompt.contains("ghp_fixture"));
            for (i, r) in requests.iter().enumerate() {
                let reasons = cas_store::delivery_reasons_for_task(root, &r.task).unwrap();
                assert_eq!(reasons.iter().any(|row| row.reason == "ci_red"), i == 2);
                let details = reasons.iter().filter_map(|row| row.detail.as_deref());
                assert!(details.clone().all(safe));
                if i < 2 { assert!(details.into_iter().any(|line| line.contains(cause))); }
            }
            // Without the setup step the unfamiliar message proves nothing.
            fail(1, 3);
            assert!(matches!(cas::factory_build_routing::Application.ci_status(root, &requests[1]), CiStatus::Red { .. }));
            // Missing metadata must not match attempt one. A later attempt
            // can also fail before the retry reads it.
            relay(0, None, true).await;
            relay(1, Some(3), true).await;
            let mut observed = requests[1].delivery.clone().unwrap();
            observed.attempt = 2;
            let decision = |run: &cas::factory_ci_retry::DeliveryRun, branch: &str| failure_relay(root, None, Some(run), &requests[1].sha, branch);
            assert_eq!(decision(&observed, &first.branch), FailureRelay::Report);
            observed.repo = "org/other".into();
            assert_eq!(decision(&observed, &requests[1].branch), FailureRelay::Report);
            assert_eq!(notices().len(), 4);
            continue;
        }
        if outcome == "expired" {
            let mut old = saved.clone();
            old["armed_at"] = serde_json::json!("2000-01-01T00:00:00Z");
            std::fs::write(&request, serde_json::to_vec(&old).unwrap()).unwrap();
            assert_eq!(cas::factory_ci_retry::failure_relay(
                &fixture.cas_root, Some(&fixture.task_id), Some(&serde_json::from_value(saved["delivery"].clone()).unwrap()),
                &fixture.receipt.commit_sha, &fixture.receipt.source_branch,
            ), cas::factory_ci_retry::FailureRelay::Report);
        }
        if outcome == "missing-supervisor" {
            let mut orphan = saved.clone();
            orphan["supervisor"] = serde_json::json!("deleted-supervisor");
            std::fs::write(&request, serde_json::to_vec(&orphan).unwrap()).unwrap();
        }
        if outcome == "green-bad-neighbor" {
            std::fs::write(request.with_file_name("broken.json"), "not json").unwrap();
        }
        let held_dispatch = if outcome == "green-held" {
            Some(cas_store::create_verification_dispatch_bound(
                &fixture.cas_root, &fixture.task_id, &fixture.supervisor_id,
                &fixture.supervisor_id, &cas_types::VerificationProofBoundary::task(),
                chrono::Utc::now() + chrono::Duration::minutes(10), false,
            ).unwrap())
        } else { None };
        std::fs::write(&response, format!(r#"{{"check_runs":[{{"name":"Fast Validation","status":"completed","conclusion":"{}"}}]}}"#,
            if outcome == "red" { "failure" } else { "success" })).unwrap();
        if matches!(outcome, "green-after-supervisor-restart" | "green-after-supervisor-handoff") {
            let agents = open_agent_store(&fixture.cas_root).unwrap();
            let successor_id = format!("{slug}-supervisor-session-2");
            let successor_session = format!("{session}-2");
            if outcome == "green-after-supervisor-handoff" {
                agents.unregister(&fixture.supervisor_id).unwrap();
                supervisor_name = format!("{supervisor_name}-2");
            }
            register_delivery_agent(&fixture.cas_root, &successor_id, &supervisor_name,
                AgentRole::Supervisor, &successor_session);
            retry_pending_on_fresh_ci(home.path(), &fixture.cas_root, &session).await;
            assert!(request.exists(), "the retired factory must not consume its successor's retry");
            if outcome == "green-after-supervisor-handoff" {
                retry_pending_on_fresh_ci(home.path(), &fixture.cas_root, &successor_session).await;
                assert!(request.exists(), "a foreign supervisor without a handoff must skip the retry");
                assert_eq!(git_stdout(&fixture.repo.root, &["rev-parse", "main"]), fixture.receipt.target_sha);
                let successor = agents.get(&successor_id).unwrap();
                assert!(cas_store::SqliteAgentStore::open(&fixture.cas_root).unwrap()
                    .claim_supervisor_handoffs(&successor).unwrap().iter()
                    .any(|handoff| handoff.agent_id == fixture.supervisor_id));

                let foreign_root = home.path().join("foreign-project/.cas");
                let retries = foreign_root.join("merge-ci-retries");
                std::fs::create_dir_all(&retries).unwrap();
                let copied = retries.join(request.file_name().unwrap());
                std::fs::copy(&request, &copied).unwrap();
                register_delivery_agent(&foreign_root, &successor_id, &supervisor_name,
                    AgentRole::Supervisor, &successor_session);
                retry_pending_on_fresh_ci(home.path(), &foreign_root, &successor_session).await;
                assert!(copied.exists(), "a different project's store must not adopt the retry");
            }
            session = successor_session;
        }
        if fast_lane {
            std::fs::write(&response, r#"{"check_runs":[{"name":"Fast Validation","status":"completed","conclusion":"success"},{"name":"Deferred Tests","status":"in_progress","conclusion":null}]}"#).unwrap();
        }
        if outcome == "source-unreachable-on-green" {
            let origin = fixture.repo.root.join(".git/test-origin.git");
            std::fs::rename(&origin, origin.with_extension("offline")).unwrap();
        }
        if outcome == "no-checks" { std::fs::write(&response, r#"{"check_runs":[]}"#).unwrap(); }
        if outcome == "unknown" { std::fs::write(&response, "{}").unwrap(); }
        if outcome == "unvalidated" {
            std::fs::write(&response, r#"{"check_runs":[{"name":"Docs Lint","status":"completed","conclusion":"success"}]}"#).unwrap();
        }
        if outcome == "missing-commit" { std::fs::write(&response, "missing-commit").unwrap(); }
        if outcome == "green-after-gh-failure" {
            // GH #1899: a gh api error or timeout is no CI answer. The armed
            // intent survives without a notice and lands on the later green.
            let green = std::fs::read(&response).unwrap();
            for failure in ["gh-timeout", "gh-failure"] {
                std::fs::write(&response, failure).unwrap();
                retry_pending_on_fresh_ci(home.path(), &fixture.cas_root, &session).await;
                assert!(request.exists(), "{failure}: armed retry must survive a gh lookup failure");
            }
            let queue = cas::store::open_prompt_queue_store(&fixture.cas_root).unwrap();
            assert!(!queue.peek_all(100).unwrap().iter().any(|p| p.source.starts_with("lifecycle-wake:merge-ci-retry:")),
                "a gh lookup failure must not stop the retry or page the supervisor");
            std::fs::write(&response, green).unwrap();
        }
        let origin = fixture.repo.root.join(".git/test-origin.git");
        let candidate = format!("refs/heads/factory/candidate/{slug}/{}", fixture.receipt.commit_sha);
        if outcome.contains("cancelled") || candidate_ci {
            // A cancelled worker run waits for isolated replacement CI.
            let green = std::fs::read(&response).unwrap();
            let worker_check = if candidate_ci { "Scoped Validation (fast)" } else { "Fast Validation" };
            let cancelled = |run: u32, check: u32| format!(r#"{{"id":{check},"name":"{worker_check}","status":"completed","conclusion":"cancelled","html_url":"https://github.com/org/repo/actions/runs/{run}/job/{check}"}}"#);
            std::fs::write(&response, format!(r#"{{"check_runs":[{}]}}"#, cancelled(77, 11))).unwrap();
            for poll in ["replacement requested", "original cancellation still the latest"] {
                retry_pending_on_fresh_ci(home.path(), &fixture.cas_root, &session).await;
                assert!(request.exists(), "{poll}: the armed retry survives");
                if candidate_ci {
                    assert_eq!(git_stdout(&origin, &["rev-parse", &candidate]), fixture.receipt.commit_sha);
                    assert_eq!(git_stdout(&origin, &["rev-parse", &format!("refs/heads/{}", fixture.receipt.source_branch)]), fixture.receipt.commit_sha);
                }
            }
            let reruns = std::fs::read_to_string(response.with_extension("json.reruns")).unwrap_or_default();
            assert_eq!(reruns.lines().count(), usize::from(!candidate_ci));
            if outcome == "cancelled" {
                std::fs::write(&response, format!(r#"{{"check_runs":[{},{}]}}"#, cancelled(78, 12), cancelled(77, 11))).unwrap();
            } else if outcome != "moved" {
                std::fs::write(&response, green).unwrap();
            }
        }
        let per_task = format!("refs/heads/factory/candidate/{slug}-task/{}", fixture.receipt.commit_sha);
        if candidate_ci && outcome != "moved" {
            run_git(&["push", "origin", &format!("{}:{per_task}", fixture.receipt.commit_sha)], &fixture.repo.root);
        }
        if outcome == "expired" {
            std::fs::write(&response, r#"{"check_runs":[{"name":"Fast Validation","status":"in_progress","conclusion":null}]}"#).unwrap();
        }
        if outcome == "moved" {
            let worker = fixture.cas_root.join("worktrees").join(&slug);
            std::fs::write(worker.join("new-work.txt"), "unreviewed work").unwrap();
            run_git(&["add", "new-work.txt"], &worker);
            run_git(&["commit", "-m", "new worker tip"], &worker);
            run_git(&["push", "origin", &fixture.receipt.source_branch], &worker);
            assert_eq!(git_stdout(&origin, &["rev-parse", &candidate]), fixture.receipt.commit_sha);
        }
        retry_pending_on_fresh_ci(home.path(), &fixture.cas_root, &session).await;
        retry_pending_on_fresh_ci(home.path(), &fixture.cas_root, &session).await;
        assert!(!request.exists(), "{outcome}: settled intent is consumed once");
        if candidate_ci && outcome != "moved" {
            assert_eq!(git_stdout(&origin, &["for-each-ref", &candidate]), "");
            assert_eq!(git_stdout(&origin, &["for-each-ref", &per_task]), "");
        }
        // pin: retry notices share the CI watcher's durable lifecycle wake namespace.
        let notices: Vec<_> = cas::store::open_prompt_queue_store(&fixture.cas_root).unwrap()
            .peek_all(100).unwrap().into_iter().filter(|p| p.source.starts_with("lifecycle-wake:ci-red-run:") || p.source.starts_with("lifecycle-wake:merge-ci-retry:")).collect();
        if (outcome.starts_with("green") || fast_lane) && held_dispatch.is_none() {
            assert!(cas_git_is_ancestor(&fixture.repo.root, &fixture.receipt.commit_sha, "main"),
                "{outcome}: {notices:?}");
            assert!(cas_git_is_ancestor(&fixture.repo.root, &fixture.receipt.commit_sha, "refs/remotes/origin/main"),
                "{outcome}: the armed tip must be published");
            assert!(notices.is_empty(), "green retries must not wake a model: {notices:?}");
            // cas-ffa990b8: a split-then-moved delivery closes itself; a close
            // the content gate refuses reaches the supervisor once, with its reason.
            if matches!(outcome, "green-split-move" | "green-lane-loss") {
                let held: Vec<_> = cas::store::open_prompt_queue_store(&fixture.cas_root).unwrap().peek_all(100).unwrap()
                    .into_iter().filter(|row| row.prompt.contains("post_merge_close_recovery")).collect();
                if outcome == "green-split-move" {
                    let task = open_task_store(&fixture.cas_root).unwrap().get(&fixture.task_id).unwrap();
                    assert_eq!(task.status, TaskStatus::Closed, "{held:?}\n{}", task.notes);
                    assert!(held.is_empty(), "{held:?}");
                } else {
                    assert_eq!(delivery_state(&fixture), TaskStatus::AwaitingMerge);
                    assert_eq!(held.len(), 1, "{held:?}");
                    assert_eq!(held[0].target, supervisor_name);
                    assert!(held[0].prompt.contains("Dropped path(s): split.txt"), "{held:?}");
                }
            }
            // cas-5d8d8: landing is delivered quietly to its owning supervisor,
            // including a replay after merge committed but before intent cleanup.
            let landed = git_stdout(&fixture.repo.root, &["rev-parse", "main"]);
            let queue = cas::store::open_prompt_queue_store(&fixture.cas_root).unwrap();
            for replay in [false, true] {
                if replay {
                    std::fs::write(&request, serde_json::to_vec(&saved).unwrap()).unwrap();
                    retry_pending_on_fresh_ci(home.path(), &fixture.cas_root, &session).await;
                    assert!(!request.exists(), "{outcome}: landed replay retained retry");
                    let task = open_task_store(&fixture.cas_root).unwrap().get(&fixture.task_id).unwrap();
                    assert_eq!(task.deliverables.merge_ci_admission, Some(cas_types::MergeCiAdmission::Green),
                        "{outcome}: replay must preserve the original green admission");
                }
                let receipts: Vec<_> = queue.peek_all(100).unwrap().into_iter()
                    .filter(|row| row.source.starts_with("merge-ci-retry-landed:")).collect();
                assert_eq!(receipts.len(), 1, "{outcome}, replay={replay}: {receipts:?}");
                let receipt = &receipts[0];
                assert_eq!(receipt.target, supervisor_name);
                assert_eq!(receipt.factory_session.as_deref(), Some(session.as_str()));
                assert!(receipt.prompt.starts_with(cas_store::QUIET_MESSAGE_MARKER));
                for value in [&fixture.task_id, &landed, &fixture.receipt.target_branch] {
                    assert!(receipt.prompt.contains(value), "missing receipt value {value}: {receipt:?}");
                }
            }
        } else {
            assert_eq!(git_stdout(&fixture.repo.root, &["rev-parse", "main"]), fixture.receipt.target_sha);
            assert_eq!(notices.len(), 1, "{outcome}: stopped lanes each send one notice");
            assert_eq!(notices[0].factory_session.as_deref(), Some(session.as_str()));
            if let Some(dispatch) = held_dispatch {
                // cas-c744: a new pending review holds publication, rather
                // than allowing the old post-merge close-held scenario.
                // pin: this stop notice identifies review admission, not a red CI result.
                assert!(notices[0].prompt.contains("PRE-MERGE VERIFICATION"), "{notices:?}");
                assert_eq!(cas_store::get_latest_verification_dispatch(&fixture.cas_root, &fixture.task_id).unwrap().unwrap().id,
                    dispatch.id, "automatic retry cannot replace the pending review");
                let task = open_task_store(&fixture.cas_root).unwrap().get(&fixture.task_id).unwrap();
                assert_eq!(task.status, TaskStatus::AwaitingMerge);
                assert!(task.deliverables.green_merge_commit.is_none());
            }
        }
    }
}

/// GH #2833: a push into a branch cancels the gate run on its main-bound PR.
/// Merges into that branch, parked or not, queue while the run is in flight, land back-to-back
/// once it finishes, and a supervisor override with a reason lands at once.
#[tokio::test]
async fn merges_queue_behind_in_flight_gate_run_gh2833() {
    let home = TempDir::new().unwrap();
    let fake_bin = TempDir::new().unwrap();
    let gh = fake_bin.path().join("gh");
    let green = fake_bin.path().join("green");
    std::fs::write(&green, "all\n").unwrap();
    cas::test_paths::warm_stub(&gh, r##"#!/bin/sh
if [ "$1 $2" = 'repo view' ]; then printf '{"nameWithOwner":"%s"}\n' "$3"; exit 0; fi
if [ "$1 $2" = 'api graphql' ]; then printf '%s\n' '{"data":{"repository":{"mergeQueue":null}}}'; exit 0; fi
if [ "$1 $2 $5 $6" = 'pr list --head epic/gate' ]; then
  printf '[{"url":"https://github.com/org/gatehold/pull/7","headRefOid":"%s"}]\n' "$(git ls-remote origin refs/heads/epic/gate | cut -f1)"
  exit 0
fi
if [ "$1 $2" = 'pr list' ]; then echo '[]'; exit 0; fi
sha=$(printf '%s' "$4" | sed -n 's#.*/commits/\([0-9a-f]*\)/check-runs$#\1#p')
if [ -n "$sha" ] && ! grep -qx -e all -e "$sha" "$CAS_GATE_HOLD_GREEN"; then
  printf '%s\n' '{"check_runs":[{"name":"Fast Validation","status":"in_progress","conclusion":null}]}'
else
  printf '%s\n' '{"check_runs":[{"name":"Fast Validation","status":"completed","conclusion":"success"}]}'
fi
"##);
    let mut env = TestEnvGuard::new();
    env.set("HOME", home.path());
    env.set(cas::github_issue_attach::GH_BIN_ENV, &gh);
    env.set("CAS_GATE_HOLD_GREEN", &green);
    let selector = "project:github.com/org/gatehold";
    let (repo, cas_root, supervisor_id) = delivery_repo("gatehold", "gatehold", &mut env, selector, false);
    run_git(&["branch", "epic/gate"], &repo.root);
    run_git(&["push", "origin", "main", "epic/gate"], &repo.root);
    let mut deliveries = Vec::new();
    for worker in ["gateone", "gatetwo", "gatethree"] {
        deliveries.push(park_delivery(
            &repo, &cas_root, &supervisor_id, worker, selector, "epic/gate", &format!("{worker}.txt"), false,
        ).await);
    }
    let unparked_path = cas_root.join("worktrees").join("gatefour");
    run_git(&["worktree", "add", "-b", "factory/gatefour", unparked_path.to_str().unwrap(), "epic/gate"], &repo.root);
    std::fs::write(unparked_path.join("gatefour.txt"), "unparked change\n").unwrap();
    run_git(&["add", "gatefour.txt"], &unparked_path);
    run_git(&["commit", "-m", "unparked delivery commit"], &unparked_path);
    run_git(&["push", "origin", "factory/gatefour"], &repo.root);
    register_delivery_agent(&cas_root, "gatefour-worker-session", "gatefour", AgentRole::Worker, "gatehold-factory");
    let mut unparked = Task::new("cas-gatefour-unparked".into(), "Unparked delivery".into());
    unparked.status = TaskStatus::InProgress;
    unparked.depth = TaskDepth::Light;
    unparked.assignee = Some("gatefour".into());
    unparked.deliverables.work_target = Some(WorkTarget {
        repo_selector: selector.into(),
        target_branch: "epic/gate".into(),
    });
    open_task_store(&cas_root).unwrap().add(&unparked).unwrap();
    let mut queue: Vec<(String, String, String)> = deliveries[..2].iter()
        .map(|(task_id, receipt)| (task_id.clone(), receipt.source_branch.clone(), receipt.commit_sha.clone()))
        .collect();
    queue.push((unparked.id.clone(), "factory/gatefour".into(), git_stdout(&repo.root, &["rev-parse", "factory/gatefour"])));

    let origin = repo.root.join(".git/test-origin.git");
    let origin_tip = || git_stdout(&origin, &["rev-parse", "refs/heads/epic/gate"]);
    let head = origin_tip();
    let sources: String = deliveries.iter().map(|(_, receipt)| format!("{}\n", receipt.commit_sha))
        .chain(std::iter::once(format!("{}\n", queue[2].2)))
        .collect();
    std::fs::write(&green, &sources).unwrap();
    let merge = |task_id: &str, source: &str| {
        let mut merge = coord_req("worktree_merge");
        merge.id = Some(source.to_string());
        merge.task_id = Some(task_id.to_string());
        merge.cleanup = Some(false);
        merge
    };
    let session = "gatehold-factory";
    let retry = |task_id: &str| cas_root.join("merge-ci-retries").join(format!("{task_id}.json"));

    for (task_id, branch, _) in &queue {
        let queued = delivery_service(&cas_root, &supervisor_id)
            .factory(Parameters(merge(task_id, branch))).await.unwrap_err();
        assert!(cas::gates::codes_in(&queued.message).contains(&"G-178"), "{queued:?}");
        assert_eq!(queued.data.as_ref().and_then(|data| data["reason"].as_str()), Some("gate_hold_queued"), "{queued:?}");
        let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(retry(task_id)).unwrap()).unwrap();
        assert_eq!(saved["gate_hold"], head);
    }
    cas::factory_ci_retry::retry_pending(&cas_root, session).await.unwrap();
    assert_eq!(origin_tip(), head, "nothing pushes while the gate run is in flight");
    assert!(queue.iter().all(|(task_id, _, _)| retry(task_id).exists()));
    let mut unauthorized = merge(&queue[2].0, &queue[2].1);
    unauthorized.supervisor_override = Some(true);
    unauthorized.reason = Some("worker wants to ship now".into());
    let refused = delivery_service(&cas_root, "gatefour-worker-session")
        .factory(Parameters(unauthorized)).await.unwrap_err();
    assert!(cas::gates::codes_in(&refused.message).contains(&"G-178"), "{refused:?}");
    assert_eq!(origin_tip(), head, "a worker's override must not cancel the gate run");

    std::fs::write(&green, format!("{sources}{head}\n")).unwrap();
    cas::factory_ci_retry::retry_pending(&cas_root, session).await.unwrap();
    for (task_id, _, sha) in &queue {
        assert!(!retry(task_id).exists(), "{task_id} must land in the released batch");
        assert!(cas_git_is_ancestor(&origin, sha, &origin_tip()), "{task_id} must be published");
    }

    let (task_id, receipt) = &deliveries[2];
    let mut forced = merge(task_id, &receipt.source_branch);
    forced.supervisor_override = Some(true);
    forced.reason = Some("hotfix must ship before this run ends".into());
    let landed = delivery_service(&cas_root, &supervisor_id).factory(Parameters(forced)).await
        .unwrap_or_else(|error| panic!("override must merge now: {error:?}"));
    let text = get_text(&landed);
    assert!(cas::gates::override_codes_in(&text).contains(&"G-178"), "{text}");
    assert!(cas_git_is_ancestor(&origin, &receipt.commit_sha, &origin_tip()), "{text}");
}

/// cas-b046: dead-PID `preparing` merge receipts self-heal across both
/// `worktree_merge` admission (uncommitted -> single-call recovery; already
/// landed -> reconcile as COMMITTED without re-merging) and the daemon's
/// `retry_pending` sweep, while live-PID / locked receipts stay untouched.
#[tokio::test]
async fn dead_pid_preparing_merge_receipt_reconciles_uncommitted_and_landed_without_touching_live_cas_b046() {
    use fs2::FileExt;
    use sha2::{Digest, Sha256};
    use std::time::Duration;

    let seed_preparing_receipt = |cas_root: &Path,
                                  req: &CoordinationRequest,
                                  receipt_id: &str,
                                  pid: u32,
                                  starttime: Option<u64>| {
        let arguments = serde_json::to_value(req)
            .ok()
            .and_then(|value| value.as_object().cloned());
        let fingerprint = Sha256::digest(serde_json::to_vec(&arguments.as_ref()).unwrap());
        let dir = cas_root.join("merge-receipts");
        std::fs::create_dir_all(&dir).unwrap();
        let active = dir.join(format!("{fingerprint:x}.active"));
        let receipt = dir.join(format!("{receipt_id}.json"));
        let mut body = serde_json::json!({
            "receipt_id": receipt_id,
            "task_id": req.task_id,
            "source": req.id,
            "process_id": pid,
            "state": "preparing",
            "mutation_outcome": "IN_PROGRESS",
        });
        if let Some(st) = starttime {
            body["process_starttime"] = st.into();
        }
        std::fs::write(&receipt, serde_json::to_vec_pretty(&body).unwrap()).unwrap();
        std::fs::write(&active, serde_json::to_vec(&receipt_id).unwrap()).unwrap();
        (active, receipt)
    };
    let merge_req = |fixture: &DeliveryFixture| {
        let mut merge = coord_req("worktree_merge");
        merge.id = Some(fixture.receipt.source_branch.clone());
        merge.task_id = Some(fixture.task_id.clone());
        merge.allow_trunk = Some(true);
        merge.cleanup = Some(false);
        merge
    };

    // (a) Uncommitted dead-PID preparing receipt -> single-call worktree_merge recovery.
    {
        let mut env = TestEnvGuard::temp_home();
        let fixture = arm_delivery("deaduncommit", "dead-uncommit", &mut env).await;
        let _dir = env.enter_dir(&fixture.repo.root);
        let remote = fixture.repo.root.join(".git/test-origin.git");
        run_git(&["push", "origin", "--all"], &fixture.repo.root);
        let request = merge_req(&fixture);
        let dead_id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
        let (active, old_receipt) =
            seed_preparing_receipt(&fixture.cas_root, &request, dead_id, u32::MAX, None);

        let supervisor = delivery_service(&fixture.cas_root, &fixture.supervisor_id);
        let answer = supervisor
            .factory_with_budget_for_testing(request, Duration::from_secs(60), Duration::ZERO)
            .await
            .expect("single-call recovery should succeed without a two-retry wedge");
        assert_ne!(answer.is_error, Some(true), "{}", get_text(&answer));
        let (final_result, receipt) =
            merge_outcome::completed(&fixture.cas_root, &fixture.task_id, answer).await;
        let final_text = get_text(&final_result);
        assert!(
            !final_text.contains("UNKNOWN: merge interrupted"),
            "caller must not be wedged behind UNKNOWN replay: {final_text}"
        );
        let origin_tip = git_stdout(&remote, &["rev-parse", "refs/heads/main"]);
        assert!(
            cas_git_is_ancestor(&fixture.repo.root, &fixture.receipt.commit_sha, &origin_tip),
            "single worktree_merge call must land the uncommitted delivery on origin/main"
        );
        let old: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&old_receipt).unwrap()).unwrap();
        assert_eq!(old["state"], "interrupted");
        assert_eq!(old["mutation_outcome"], "UNKNOWN");
        let active_id: String = serde_json::from_slice(&std::fs::read(&active).unwrap()).unwrap();
        assert_ne!(active_id, dead_id, "stale .active pointer must be replaced by the new receipt");
        if let Some(receipt) = receipt {
            assert_eq!(receipt["mutation_outcome"], "COMMITTED");
        }
    }

    // (b) Already-landed dead-PID preparing receipt -> reconciles as COMMITTED without re-merging.
    {
        let mut env = TestEnvGuard::temp_home();
        let fixture = arm_delivery("deadlanded", "dead-landed", &mut env).await;
        let _dir = env.enter_dir(&fixture.repo.root);
        let remote = fixture.repo.root.join(".git/test-origin.git");
        run_git(&["push", "origin", "--all"], &fixture.repo.root);
        // Simulate old handler pushing the merge commit right before exiting.
        run_git(
            &[
                "merge",
                "--no-ff",
                "-m",
                "prior handler landed delivery before exit",
                &fixture.receipt.source_branch,
            ],
            &fixture.repo.root,
        );
        run_git(&["push", "origin", "main"], &fixture.repo.root);
        let landed_tip = git_stdout(&remote, &["rev-parse", "refs/heads/main"]);
        let request = merge_req(&fixture);
        let dead_id = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
        let (active, old_receipt) =
            seed_preparing_receipt(&fixture.cas_root, &request, dead_id, u32::MAX, None);

        let supervisor = delivery_service(&fixture.cas_root, &fixture.supervisor_id);
        let answer = supervisor
            .factory_with_budget_for_testing(request, Duration::from_secs(60), Duration::ZERO)
            .await
            .expect("already-landed dead receipt must reconcile as landed");
        let structured = answer
            .structured_content
            .as_ref()
            .expect("structured merge answer");
        assert_eq!(structured["mutation_outcome"], "COMMITTED", "{structured}");
        assert_eq!(structured["state"], "completed", "{structured}");
        assert_eq!(structured["receipt_id"], dead_id, "{structured}");
        assert!(
            structured["commit"]
                .as_str()
                .is_some_and(|text| text.contains(&landed_tip)),
            "reconciled answer must name landed target tip: {structured}"
        );
        assert_eq!(
            git_stdout(&remote, &["rev-parse", "refs/heads/main"]),
            landed_tip,
            "reconciliation must not re-merge or create a new target commit"
        );
        assert!(!active.exists(), "stale .active pointer must be cleared");
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&old_receipt).unwrap()).unwrap();
        assert_eq!(saved["state"], "completed");
        assert_eq!(saved["mutation_outcome"], "COMMITTED");
        let receipt_count = std::fs::read_dir(fixture.cas_root.join("merge-receipts"))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
            .count();
        assert_eq!(receipt_count, 1, "reconciling as landed must not spawn a second receipt");
    }

    // (c) Live-PID negative control (both daemon sweep and worktree_merge) +
    //     daemon sweep clearing dead-PID receipt and firing an armed green retry.
    {
        let mut env = TestEnvGuard::temp_home();
        let fixture = arm_delivery("livectrl", "live-ctrl", &mut env).await;
        let _dir = env.enter_dir(&fixture.repo.root);
        let remote = fixture.repo.root.join(".git/test-origin.git");
        run_git(&["push", "origin", "--all"], &fixture.repo.root);
        let before = git_stdout(&remote, &["rev-parse", "refs/heads/main"]);
        let request = merge_req(&fixture);
        let live_id = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
        let current_pid = std::process::id();
        let current_st = cas_runtime::process_liveness::read_pid_starttime(current_pid);
        let (active, receipt_path) =
            seed_preparing_receipt(&fixture.cas_root, &request, live_id, current_pid, current_st);
        let running_lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(active.with_extension("running"))
            .unwrap();
        running_lock.lock_exclusive().unwrap();

        let session = "livectrl-factory";
        // Negative control 1: daemon sweep must leave live/locked receipt completely untouched.
        cas::factory_ci_retry::retry_pending(&fixture.cas_root, session)
            .await
            .unwrap();
        assert!(active.exists(), "live .active pointer must remain untouched");
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&receipt_path).unwrap()).unwrap();
        assert_eq!(saved["state"], "preparing");
        assert_eq!(saved["mutation_outcome"], "IN_PROGRESS");
        assert!(
            !cas::store::open_prompt_queue_store(&fixture.cas_root)
                .unwrap()
                .peek_all(20)
                .unwrap()
                .iter()
                .any(|row| row.source.starts_with("lifecycle-wake:merge-receipt-interrupted:")),
            "live receipt must not emit any interrupted notice"
        );

        // Negative control 2: worktree_merge must replay IN_PROGRESS without interrupting or merging.
        let supervisor = delivery_service(&fixture.cas_root, &fixture.supervisor_id);
        let replay = supervisor
            .factory_with_budget_for_testing(request.clone(), Duration::from_secs(60), Duration::ZERO)
            .await
            .expect("live receipt replay");
        let structured = replay.structured_content.as_ref().unwrap();
        assert_eq!(structured["mutation_outcome"], "IN_PROGRESS", "{structured}");
        assert_eq!(structured["state"], "preparing", "{structured}");
        assert_eq!(structured["receipt_id"], live_id, "{structured}");
        assert_eq!(
            git_stdout(&remote, &["rev-parse", "refs/heads/main"]),
            before,
            "live receipt must prevent duplicate merge"
        );

        // Now simulate the old handler exiting while a pending CI retry is armed:
        // daemon sweep marks the dead receipt interrupted, clears .active, and
        // immediately fires the armed retry in the same retry_pending call.
        drop(running_lock);
        let (_, _) = seed_preparing_receipt(&fixture.cas_root, &request, live_id, u32::MAX, None);
        let retry = cas::factory_ci_retry::Retry {
            task: fixture.task_id.clone(),
            worktree: fixture.receipt.source_branch.clone(),
            branch: fixture.receipt.source_branch.clone(),
            sha: fixture.receipt.commit_sha.clone(),
            ci_sha: fixture.receipt.commit_sha.clone(),
            target: "main".into(),
            repo: fixture.repo.root.clone(),
            supervisor: fixture.supervisor_id.clone(),
            session: session.into(),
            force: false,
            allow_trunk: true,
            cleanup: Some(false),
            armed_at: Some(chrono::Utc::now()),
            delivery: None, ci_rerun: Vec::new(),
            fast_lane: false,
            gate_hold: None,
            unparked: None,
        };
        cas::factory_ci_retry::arm(&fixture.cas_root, &retry).unwrap();
        cas::factory_ci_retry::retry_pending(&fixture.cas_root, session)
            .await
            .unwrap();
        assert!(!active.exists(), "daemon sweep must remove stale .active");
        let after_dead: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&receipt_path).unwrap()).unwrap();
        assert_eq!(after_dead["state"], "interrupted");
        assert_eq!(after_dead["mutation_outcome"], "UNKNOWN");
        let after_tip = git_stdout(&remote, &["rev-parse", "refs/heads/main"]);
        assert!(
            cas_git_is_ancestor(&fixture.repo.root, &fixture.receipt.commit_sha, &after_tip),
            "armed retry must fire and land in the same retry_pending pass"
        );
        assert!(
            !cas::store::open_prompt_queue_store(&fixture.cas_root)
                .unwrap()
                .peek_all(20)
                .unwrap()
                .iter()
                .any(|row| row.source.starts_with("lifecycle-wake:merge-receipt-interrupted:")),
            "armed retry handling the recovery must not emit a redundant interrupted notice"
        );
    }

    // (d) Cross-repo declared work_target (no manual binding) + unresolvable work_target fail-closed:
    //     1. Daemon sweep resolves Repo B via DeliveryWakeHooks::repo_context and reconciles an
    //        already-landed cross-repo delivery as COMMITTED instead of misclassifying MissingCommit
    //        on Repo A as Uncommitted.
    //     2. worktree_merge fails closed to interrupted/UNKNOWN (without starting a new merge) when
    //        resolve_repo_context fails for a declared work_target.
    {
        use cas_store::KnownRepoStore;

        let mut env = TestEnvGuard::temp_home();
        let (repo_a, cas_a, sup_a) = delivery_repo(
            "crossa",
            "cross-repo-a",
            &mut env,
            "project:github.com/org/cross-repo-a",
            false,
        );
        run_git(&["push", "origin", "main"], &repo_a.root);

        // Separate registered Repo B with its own hermetic bare origin; no manual binding row.
        let repo_b = GitRepo::new();
        run_git(
            &["remote", "add", "origin", "git@github.com:org/cross-repo-b.git"],
            &repo_b.root,
        );
        let origin_b = repo_b.root.join(".git/test-origin.git");
        run_git(&["init", "-q", "--bare", origin_b.to_str().unwrap()], &repo_b.root);
        run_git(
            &[
                "config",
                &format!("url.{}.insteadOf", origin_b.display()),
                "git@github.com:org/cross-repo-b.git",
            ],
            &repo_b.root,
        );
        run_git(&["push", "origin", "main"], &repo_b.root);
        run_git(&["checkout", "-b", "factory/crossb-worker", "main"], &repo_b.root);
        std::fs::write(repo_b.root.join("cross-b.txt"), "landed on repo B\n").unwrap();
        run_git(&["add", "."], &repo_b.root);
        run_git(&["commit", "-m", "repo B delivery"], &repo_b.root);
        let repo_b_delivery_sha = git_stdout(&repo_b.root, &["rev-parse", "HEAD"]);
        run_git(&["checkout", "main"], &repo_b.root);
        run_git(
            &["merge", "--no-ff", "-m", "land on repo B", "factory/crossb-worker"],
            &repo_b.root,
        );
        run_git(&["push", "origin", "main"], &repo_b.root);
        let repo_b_origin_tip = git_stdout(&origin_b, &["rev-parse", "refs/heads/main"]);
        let cas_b = init_cas_dir(&repo_b.root).unwrap();
        std::fs::write(
            cas_b.join("config.toml"),
            "[project]\ncanonical_id = \"github.com/org/cross-repo-b\"\n",
        )
        .unwrap();

        let home_cas = PathBuf::from(std::env::var_os("HOME").unwrap()).join(".cas");
        let known = cas_store::SqliteKnownRepoStore::open(&home_cas).unwrap();
        known.init().unwrap();
        known.upsert(&repo_b.root).unwrap();

        let tasks_a = open_task_store(&cas_a).unwrap();
        let mut cross_task = Task::new("cas-cross-landed".into(), "Cross-repo landed delivery".into());
        cross_task.status = TaskStatus::AwaitingMerge;
        cross_task.assignee = Some("crossb-worker".into());
        cross_task.deliverables.factory_branch_anchor = Some(repo_b_delivery_sha);
        cross_task.deliverables.work_target = Some(WorkTarget {
            repo_selector: "project:github.com/org/cross-repo-b".into(),
            target_branch: "main".into(),
        });
        tasks_a.add(&cross_task).unwrap();

        let mut cross_req = coord_req("worktree_merge");
        cross_req.id = Some("factory/crossb-worker".into());
        cross_req.task_id = Some(cross_task.id.clone());
        cross_req.allow_trunk = Some(true);
        let cross_dead_id = "dddddddd-dddd-4ddd-8ddd-dddddddddddd";
        let (cross_active, cross_receipt) =
            seed_preparing_receipt(&cas_a, &cross_req, cross_dead_id, u32::MAX, None);

        cas::factory_ci_retry::retry_pending(&cas_a, "crossa-factory")
            .await
            .unwrap();
        assert!(!cross_active.exists(), "stale cross-repo .active pointer must be cleared");
        let cross_after: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&cross_receipt).unwrap()).unwrap();
        assert_eq!(cross_after["state"], "completed", "{cross_after}");
        assert_eq!(cross_after["mutation_outcome"], "COMMITTED", "{cross_after}");
        assert!(
            cross_after["commit"]
                .as_str()
                .is_some_and(|text| text.contains(&repo_b_origin_tip)),
            "cross-repo sweep must verify Repo B target tip: {cross_after}"
        );
        assert!(
            !cas::store::open_prompt_queue_store(&cas_a)
                .unwrap()
                .peek_all(20)
                .unwrap()
                .iter()
                .any(|row| row.source == format!("lifecycle-wake:merge-receipt-interrupted:{cross_dead_id}")),
            "already-landed cross-repo delivery must not emit an interrupted notice"
        );

        // Unresolvable declared work_target in worktree_merge must fail closed to interrupted/UNKNOWN
        // instead of falling back to Repo A and starting a new merge.
        let mut stale_task = Task::new("cas-unresolvable-wt".into(), "Unresolvable work target".into());
        stale_task.status = TaskStatus::AwaitingMerge;
        stale_task.assignee = Some("stale-worker".into());
        stale_task.deliverables.factory_branch_anchor = Some("e".repeat(40));
        stale_task.deliverables.work_target = Some(WorkTarget {
            repo_selector: "project:github.com/org/does-not-exist-cas-b046".into(),
            target_branch: "main".into(),
        });
        tasks_a.add(&stale_task).unwrap();

        let mut stale_req = coord_req("worktree_merge");
        stale_req.id = Some("factory/stale-worker".into());
        stale_req.task_id = Some(stale_task.id.clone());
        stale_req.allow_trunk = Some(true);
        let stale_dead_id = "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee";
        let (stale_active, stale_receipt) =
            seed_preparing_receipt(&cas_a, &stale_req, stale_dead_id, u32::MAX, None);
        let receipts_before = std::fs::read_dir(cas_a.join("merge-receipts"))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
            .count();

        let _dir = env.enter_dir(&repo_a.root);
        let supervisor = delivery_service(&cas_a, &sup_a);
        let replay = supervisor
            .factory_with_budget_for_testing(stale_req, Duration::from_secs(60), Duration::ZERO)
            .await
            .expect("unresolvable work_target dead receipt must fail closed with interrupted replay");
        let structured = replay.structured_content.as_ref().unwrap();
        assert_eq!(structured["state"], "interrupted", "{structured}");
        assert_eq!(structured["mutation_outcome"], "UNKNOWN", "{structured}");
        assert_eq!(structured["receipt_id"], stale_dead_id, "{structured}");
        assert!(!stale_active.exists(), "stale .active pointer must be cleared on fail-closed Unknown");
        let stale_after: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&stale_receipt).unwrap()).unwrap();
        assert_eq!(stale_after["state"], "interrupted");
        assert_eq!(stale_after["mutation_outcome"], "UNKNOWN");
        let receipts_after = std::fs::read_dir(cas_a.join("merge-receipts"))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
            .count();
        assert_eq!(
            receipts_after, receipts_before,
            "fail-closed Unknown must not start a fresh merge receipt"
        );
    }
}
