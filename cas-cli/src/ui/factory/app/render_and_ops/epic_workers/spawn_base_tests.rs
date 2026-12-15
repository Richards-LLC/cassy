use super::spawn_base::{
    checkout_ref_for_spawn_base, ensure_local_spawn_parent, epic_base_refresh_refusal, full_sha,
    prefer_fresher_base_ref, ref_exists, short_sha, stale_legacy_slug_notice, stale_spawn_base_notice,
    worker_base_for_spawn, worker_base_mismatch_notice,
};
use super::*;
use crate::test_env_guard::TestEnvGuard;
use rmcp::handler::server::wrapper::Parameters;
use crate::bounded_process::Command;
use tempfile::TempDir;

#[tokio::test]
async fn replacement_spawn_checks_structured_target_before_queueing_gh2137() {
    use cas_store::SpawnQueueStore;
    use cas_types::{Agent, AgentRole, Dependency, DependencyType, Task, TaskStatus, TaskType, WorkTarget};
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_BUILD_GUARD", "off");
    env.set("CAS_AGENT_ROLE", "supervisor");
    let temp = TempDir::new().unwrap();
    let repo = temp.path();
    init_repo(repo);
    let git = |args: &[&str]| {
        let output = Command::new("git").args(args).current_dir(repo).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    };
    git(&["branch", "epic/parked-old"]);
    git(&["switch", "-c", "develop"]);
    commit_file(repo, "develop-only", "current develop history");
    git(&["update-ref", "refs/remotes/origin/develop", "HEAD"]);
    let develop = head_sha(repo, "develop");
    let root = crate::store::init_cas_dir(repo).unwrap();
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id = \"gh2137\"\n").unwrap();
    std::fs::write(repo.join(".git/info/exclude"), ".cas\n").unwrap();
    let tasks = open_task_store_cached(&root).unwrap();
    let mut epic = Task::new("cas-gh2137-epic".into(), "Inherited lane".into());
    epic.task_type = TaskType::Epic;
    epic.branch = Some("epic/parked-old".into());
    epic.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:gh2137".into(), target_branch: "main".into(),
    });
    tasks.add(&epic).unwrap();
    let mut task = Task::new("cas-gh2137".into(), "Replacement assignment".into());
    task.assignee = Some("retired-worker".into());
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:gh2137".into(), target_branch: "epic/parked-old".into(),
    });
    tasks.add(&task).unwrap();
    tasks.add_dependency(&Dependency::new(task.id.clone(), epic.id, DependencyType::ParentChild)).unwrap();
    let core = crate::mcp::CasCore::with_daemon(root.clone(), None, None);
    core.set_agent_id_for_testing("gh2137-supervisor".into());
    let agents = open_agent_store(&root).unwrap();
    agents.register(&Agent::new_with_role("gh2137-supervisor".into(), "supervisor".into(), AgentRole::Supervisor)).unwrap();
    #[cfg(feature = "mcp-proxy")]
    let service = crate::mcp::tools::CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = crate::mcp::tools::CasService::new(core);
    let ctx = crate::ops::fleet::FleetContext::operator("gh2137-session");
    let request = |branch: &str| serde_json::from_value(serde_json::json!({
        "action":"spawn_workers", "count":1, "cli":"grok", "isolate":true,
        "task_id":task.id, "worker_names":"replacement", "branch":branch,
        "spawn_brief":"Use the previously parked epic lane after reviewing the assignment.",
    })).unwrap();
    let queue = crate::store::open_spawn_queue_store(&root).unwrap();
    let before = serde_json::to_value(tasks.get(&task.id).unwrap()).unwrap();
    for branch in ["develop", "origin/develop"] {
        let error = service.factory_spawn_workers_in(&ctx, request(branch)).await
            .expect_err("conflicting structured launch target must refuse before enqueue");
        assert_eq!(error.code, rmcp::model::ErrorCode::INVALID_PARAMS);
        let data = error.data.unwrap();
        assert_eq!(data["code"], "spawn_target_mismatch");
        assert_eq!(data["task_id"], task.id);
        assert_eq!(data["requested_branch"], branch);
        assert_eq!(data["effective_target"], "epic/parked-old");
        assert!(queue.peek(10).unwrap().is_empty());
        assert_eq!(serde_json::to_value(tasks.get(&task.id).unwrap()).unwrap(), before);
        assert!(!root.join("worktrees/replacement").exists());
    }
    // Persist the correction through the supported operation. Brief prose
    // still mentions the old lane and cannot override the structured target.
    let supervisor = crate::mcp::CasCore::with_daemon(root.clone(), None, None);
    supervisor.set_agent_id_for_testing("gh2137-supervisor".into());
    supervisor.cas_task_update_with_target(
        serde_json::from_value(serde_json::json!({"id":task.id})).unwrap(),
        None, Some("develop"), false, None, None,
    ).await.unwrap();
    assert!(tasks.get(&task.id).unwrap().deliverables.work_target_pinned);
    service.factory_spawn_workers_in(&ctx, request("origin/develop")).await.unwrap();
    let queued = queue.peek(10).unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].task_id.as_deref(), Some(task.id.as_str()));
    let target = task_epic_base(&root, repo, &task.id);
    assert_eq!(resolve_spawn_base(&target, Some("epic/parked-old"), "main").0, "develop");
    let checkout = root.join("worktrees/replacement");
    std::fs::create_dir_all(checkout.parent().unwrap()).unwrap();
    crate::worktree::GitOperations::new(repo.to_path_buf())
        .create_worktree(&checkout, "factory/replacement", Some("origin/develop")).unwrap();
    let mut worker = Agent::new_with_role("gh2137-worker".into(), "replacement".into(), AgentRole::Worker);
    worker.metadata.insert("clone_path".into(), checkout.display().to_string());
    agents.register(&worker).unwrap();
    assert!(assign_task_to_new_worker(&root, &task.id, &worker.name));
    env.set("CAS_AGENT_ROLE", "worker");
    let worker_core = crate::mcp::CasCore::with_daemon(root.clone(), None, None);
    worker_core.set_agent_id_for_testing(worker.id);
    let start = || Parameters(crate::mcp::tools::IdRequest { id: task.id.clone() });
    worker_core.cas_task_start(start()).await.unwrap();
    let started = tasks.get(&task.id).unwrap();
    assert_eq!(started.status, TaskStatus::InProgress);
    assert_eq!(started.deliverables.factory_branch_start.as_ref().unwrap().base_sha, develop);

    let output = Command::new("git").args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.test",
        "commit", "--allow-empty", "-m", "cas-foreign: unrelated work"]).current_dir(&checkout).output().unwrap();
    assert!(output.status.success());
    let foreign_tip = head_sha(&checkout, "HEAD");
    let mut resumed = started;
    resumed.status = TaskStatus::Open;
    tasks.update(&resumed).unwrap();
    let error = worker_core.cas_task_start(start()).await.expect_err("foreign commits remain protected");
    assert_eq!(error.code, rmcp::model::ErrorCode::INVALID_PARAMS);
    assert!(error.message.contains("[G-10]"), "{error}");
    assert_eq!(head_sha(&checkout, "HEAD"), foreign_tip);
    assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::Open);
}

#[test]
fn cas_bfa1_spawn_batch_advances_local_base_once() {
    let temp = TempDir::new().unwrap();
    let origin = temp.path().join("origin");
    std::fs::create_dir(&origin).unwrap();
    init_repo(&origin);
    let old = head_sha(&origin, "main");
    commit_file(&origin, "new-base", "current origin");
    let expected = head_sha(&origin, "main");
    let repo = temp.path().join("repo");
    assert!(Command::new("git")
        .args(["clone", "-q", origin.to_str().unwrap(), repo.to_str().unwrap()])
        .status().unwrap().success());
    assert!(Command::new("git").args(["branch", "epic/batch", &old])
        .current_dir(&repo).status().unwrap().success());
    assert!(Command::new("git").args(["branch", "epic/batch", "main"])
        .current_dir(&origin).status().unwrap().success());
    let notices = (0..8).filter_map(|_| prefer_fresher_base_ref(&repo, "epic/batch").1).count();
    assert_eq!(head_sha(&repo, "epic/batch"), expected, "spawn must advance the stale local merge-back ref");
    assert_eq!(notices, 1, "one stale tip must not produce eight identical refresh notices");
}

/// Base-selection fixtures exercise real provisioning without depending on
/// the host's free disk. Disk-floor refusal has its own spawn-isolation test.
pub(super) fn without_spawn_disk_floor(repo: &std::path::Path) {
    let cas_dir = repo.join(".cas");
    let mut config = crate::config::Config::load(&cas_dir).unwrap();
    config.factory.get_or_insert_with(Default::default).spawn_min_free_gib = 0;
    std::fs::create_dir_all(&cas_dir).unwrap();
    config.save(&cas_dir).unwrap();
}

fn init_repo(dir: &std::path::Path) {
    Command::new("git")
        .args(["init", "-b", "main"])
        .current_dir(dir)
        .output()
        .expect("git init");
    Command::new("git")
        .args(["config", "user.email", "test@cas.test"])
        .current_dir(dir)
        .output()
        .unwrap();
    Command::new("git")
        .args(["config", "user.name", "Cassy Test"])
        .current_dir(dir)
        .output()
        .unwrap();
    std::fs::write(dir.join("README.md"), "# test").unwrap();
    Command::new("git")
        .args(["add", "."])
        .current_dir(dir)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "initial"])
        .current_dir(dir)
        .output()
        .expect("git commit");
}

/// cas-7587 (GH #122) fixtures: two epics with real branches, plus a task
/// store where a child task hangs off the *second* epic.
pub(super) fn commit_file(repo: &std::path::Path, name: &str, body: &str) {
    std::fs::write(repo.join(name), body).unwrap();
    Command::new("git")
        .args(["add", name])
        .current_dir(repo)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", name])
        .current_dir(repo)
        .output()
        .unwrap();
}

fn branch_at(repo: &std::path::Path, branch: &str, start: &str) {
    Command::new("git")
        .args(["branch", branch, start])
        .current_dir(repo)
        .output()
        .unwrap();
}

fn add_origin(repo: &std::path::Path, url: &str) {
    Command::new("git")
        .args(["remote", "add", "origin", url])
        .current_dir(repo)
        .output()
        .expect("git remote add origin");
}

fn seed_epic(cas_dir: &std::path::Path, epic_id: &str, title: &str, branch: Option<&str>) {
    let store = crate::store::open_task_store_cached(cas_dir).unwrap();
    let mut epic = cas_types::Task::new(epic_id.to_string(), title.to_string());
    epic.task_type = cas_types::TaskType::Epic;
    epic.branch = branch.map(str::to_string);
    store.add(&epic).unwrap();
}

fn seed_child(cas_dir: &std::path::Path, task_id: &str, epic_id: &str) {
    let store = crate::store::open_task_store_cached(cas_dir).unwrap();
    let child = cas_types::Task::new(task_id.to_string(), format!("child {task_id}"));
    store.add(&child).unwrap();
    store
        .add_dependency(&cas_types::Dependency {
            from_id: task_id.to_string(),
            to_id: epic_id.to_string(),
            dep_type: cas_types::DependencyType::ParentChild,
            created_at: chrono::Utc::now(),
            created_by: None,
        })
        .unwrap();
}

/// cas-3228: exercise the actual create and child-inheritance path before
/// resolving the worker spawn base. The title is deliberately long so a
/// title-only branch recomputation cannot accidentally pass this check.
#[tokio::test]
async fn epic_create_child_target_and_spawn_base_round_trip_cas_3228() {
    let _env = TestEnvGuard::temp_home();
    crate::store::known_repos::ensure_host_schema().expect("initialize host registry");
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let cas_dir = repo.join(".cas");
    std::fs::create_dir(&cas_dir).unwrap();
    std::fs::write(
        cas_dir.join("config.toml"),
        "[project]\ncanonical_id = \"cas-3228-roundtrip\"\n",
    )
    .unwrap();
    init_repo(&repo);

    let core = crate::mcp::CasCore::with_daemon(cas_dir.clone(), None, None);
    let request = |title: &str, task_type: &str, epic: Option<String>| {
        crate::mcp::tools::TaskCreateRequest {
            title: title.to_string(),
            description: Some("round-trip spawn authority".to_string()),
            priority: 2,
            task_type: task_type.to_string(),
        risk: Some("none".to_string()),
        door: None,
        review_dispatch_id: None,
        proof_targets: None,
        supervisor_override: None,
        reason: None,
            labels: None,
            notes: None,
            blocked_by: None,
            design: None,
            acceptance_criteria: None,
            external_ref: None,
            assignee: None,
            demo_statement: None,
            execution_note: None,
            epic,
            depth: None,
        }
    };
    core.cas_task_create(Parameters(request(
        "A deliberately long epic title whose slug must be truncated before the id suffix",
        "epic",
        None,
    )))
    .await
    .expect("create long-title epic");

    let store = core.open_task_store().unwrap();
    let epic = store
        .list(None)
        .unwrap()
        .into_iter()
        .find(|task| task.task_type == cas_types::TaskType::Epic)
        .expect("created epic");
    let branch = epic.branch.clone().expect("created branch");
    assert_eq!(
        branch,
        crate::mcp::tools::epic_branch_name(&epic.title, &epic.id)
    );
    assert!(branch.ends_with(&format!("-{}", epic.id)));
    assert_eq!(
        epic.deliverables
            .work_target
            .as_ref()
            .map(|target| target.target_branch.as_str()),
        Some(branch.as_str()),
        "epic create must persist the canonical branch as WorkTarget"
    );

    core.cas_task_create(Parameters(request(
        "child inherits canonical epic lane",
        "task",
        Some(epic.id.clone()),
    )))
    .await
    .expect("create child under epic");
    let child = store
        .list(None)
        .unwrap()
        .into_iter()
        .find(|task| task.title == "child inherits canonical epic lane")
        .expect("created child");
    assert_eq!(
        child
            .deliverables
            .work_target
            .as_ref()
            .expect("child WorkTarget")
            .target_branch,
        branch
    );

    let task_base = task_epic_base(&cas_dir, &repo, &child.id);
    let (spawn_base, source) =
        resolve_spawn_base(&task_base, Some("epic/stale-focus"), "main");
    assert_eq!(spawn_base, branch);
    assert!(matches!(
        source,
        SpawnBaseSource::TaskEpic { .. } | SpawnBaseSource::WorkTarget { .. }
    ));
}

/// GH #670: a task's durable WorkTarget selector may resolve to a sibling
/// checkout. The worker worktree must be cut from that checkout, where its
/// target-only branch exists, rather than from the session repository.
#[test]
fn cross_repo_spawn_resolves_target_only_branch_and_worktree_repo_cas_052a() {
    TestEnvGuard::run_with_temp_home(|_| {
        crate::store::known_repos::ensure_host_schema().unwrap();

        let tmp = TempDir::new_in(crate::test_paths::runtime_fixture_parent()).unwrap();
        let session_repo = tmp.path().join("session-repo");
        let target_repo = tmp.path().join("target-repo");
        std::fs::create_dir(&session_repo).unwrap();
        std::fs::create_dir(&target_repo).unwrap();
        init_repo(&session_repo);
        init_repo(&target_repo);
        let session_cas = crate::store::init_cas_dir(&session_repo).unwrap();
        let _target_cas = crate::store::init_cas_dir(&target_repo).unwrap();
        add_origin(&session_repo, "https://github.com/example/session.git");
        add_origin(&target_repo, "https://github.com/example/target.git");
        branch_at(&target_repo, "cursor/target-only", "main");
        Command::new("git")
            .args(["checkout", "-q", "cursor/target-only"])
            .current_dir(&target_repo)
            .output()
            .unwrap();
        commit_file(&target_repo, "target-only.txt", "target");
        Command::new("git")
            .args(["checkout", "-q", "main"])
            .current_dir(&target_repo)
            .output()
            .unwrap();
        crate::store::known_repos::register_repo_strict(&target_repo).unwrap();

        let target = SpawnWorkTarget {
            task_id: "cas-target-only".into(),
            repo_selector: "remote:github.com/example/target".into(),
            target_branch: "cursor/target-only".into(),
            owner: WorkTargetOwner::Task,
        };
        let target_root = resolve_spawn_worktree_repo(
            &session_cas,
            &session_repo,
            Some(&target),
        )
        .expect("target selector must resolve in the sibling checkout");
        assert_eq!(target_root, target_repo);

        let worker_path = target_root.join(".cas/worktrees/cross-repo-worker");
        without_spawn_disk_floor(&target_repo);
        WorkerSpawnPrep {
            worker_name: "cross-repo-worker".into(),
            worktree_info: Some(WorktreePrep {
                worktree_path: worker_path.clone(),
                branch_name: "factory/cross-repo-worker".into(),
                parent_branch: target.target_branch.clone(),
                base_ref: None,
                repo_root: target_root,
                cas_dir: session_cas.clone(),
            }),
            warnings: Vec::new(),
            base_provenance: None,
        }
        .run()
        .expect("target repository should provision the worker worktree");
        assert!(worker_path.join("target-only.txt").is_file());
        assert!(worker_path.join(".git").is_file());
        assert_eq!(
            crate::bounded_process::Command::new("git")
                .args(["-C", worker_path.to_str().unwrap(), "branch", "--show-current"])
                .output()
                .unwrap()
                .stdout,
            b"factory/cross-repo-worker\n"
        );

        let mut manager = WorktreeManager::new(
            &session_repo,
            WorktreeConfig {
                enabled: true,
                base_path: session_repo
                    .join(".cas/worktrees")
                    .to_string_lossy()
                    .to_string(),
                branch_prefix: "factory/".into(),
                auto_merge: false,
                cleanup_on_close: false,
                promote_entries_on_merge: false,
            },
        )
        .unwrap();
        manager.register_worktree(
            "cross-repo-worker",
            Worktree::new(
                Worktree::generate_id(),
                "factory/cross-repo-worker".into(),
                target.target_branch,
                worker_path.clone(),
            ),
        );
        manager
            .remove_worker("cross-repo-worker", false)
            .expect("manager should clean up the target-repository worktree");
        assert!(!worker_path.exists());
    });
}

/// GH #670: a target selector that resolves to a real sibling repository
/// must still fail with an explicit cross-repo message when its branch is
/// absent there (and the session repo does not have it either).
#[test]
fn cross_repo_spawn_missing_target_branch_has_explicit_failure_cas_052a() {
    TestEnvGuard::run_with_temp_home(|_| {
        crate::store::known_repos::ensure_host_schema().unwrap();
        let tmp = TempDir::new_in(crate::test_paths::runtime_fixture_parent()).unwrap();
        let session_repo = tmp.path().join("session-repo");
        let target_repo = tmp.path().join("target-repo");
        std::fs::create_dir(&session_repo).unwrap();
        std::fs::create_dir(&target_repo).unwrap();
        init_repo(&session_repo);
        init_repo(&target_repo);
        let session_cas = crate::store::init_cas_dir(&session_repo).unwrap();
        let _target_cas = crate::store::init_cas_dir(&target_repo).unwrap();
        add_origin(&target_repo, "https://github.com/example/target-missing.git");
        crate::store::known_repos::register_repo_strict(&target_repo).unwrap();

        let target = SpawnWorkTarget {
            task_id: "cas-target-missing".into(),
            repo_selector: "remote:github.com/example/target-missing".into(),
            target_branch: "cursor/exists-nowhere".into(),
            owner: WorkTargetOwner::Task,
        };
        let error = resolve_spawn_worktree_repo(
            &session_cas,
            &session_repo,
            Some(&target),
        )
        .expect_err("missing target branch must fail before git worktree add");
        let text = error.to_string();
        assert!(
            text.starts_with("cross-repo spawn: target_repo "),
            "{text}"
        );
        assert!(text.contains(target_repo.to_str().unwrap()), "{text}");
        assert!(text.contains("cursor/exists-nowhere"), "{text}");
        assert!(!text.contains("Refusing to create worktree branch"), "{text}");
    });
}

#[test]
fn cross_repo_spawn_receipt_names_target_repository_cas_052a() {
    let target_repo = std::path::Path::new("/workspace/target-repo");
    let prep = WorkerSpawnPrep {
        worker_name: "receipt-worker".into(),
        worktree_info: Some(WorktreePrep {
            worktree_path: target_repo.join(".cas/worktrees/receipt-worker"),
            branch_name: "factory/receipt-worker".into(),
            parent_branch: "main".into(),
            base_ref: None,
            repo_root: target_repo.to_path_buf(),
            cas_dir: std::path::PathBuf::from("/workspace/session/.cas"),
        }),
        warnings: Vec::new(),
        base_provenance: None,
    };
    let receipt = spawn_provision_receipt(&prep);
    assert!(receipt.contains("Worktree repository: /workspace/target-repo"), "{receipt}");
    assert!(receipt.contains("Spawn base: 'main'"), "{receipt}");
    assert!(receipt.contains("merge-back parent 'main'"), "{receipt}");
}

#[test]
fn target_seed_receipt_names_provenance_age_and_skipped_crates() {
    use crate::ui::factory::app::TargetSeedStats;

    let result = WorkerSpawnResult {
        worker_name: "receipt-worker".into(),
        cwd: std::path::PathBuf::from("/workspace/target-repo"),
        cas_root: None,
        worktree: None,
        worktree_created: false,
        target_seed: Some(TargetSeedStats {
            snapshot: "target-old".into(),
            source_commit: "abc123".into(),
            age_secs: 86_400,
            skipped_crates: vec!["cas-pty".into()],
            files: 2,
            bytes: 42,
        }),
        target_seed_warning: Some("refresh".into()),
    };
    let receipt = target_seed_receipt(&result).expect("target seed receipt");
    assert!(receipt.contains("snapshot='target-old'"), "{receipt}");
    assert!(receipt.contains("source_commit='abc123'"), "{receipt}");
    assert!(receipt.contains("age_secs=86400"), "{receipt}");
    assert!(receipt.contains("skipped_crates='cas-pty'"), "{receipt}");
}

/// GH #122 repro, end to end: focus pinned to epic A, spawn requested with
/// a task belonging to epic B. Pre-fix the worktree was cut from epic A's
/// branch; it must now be cut from epic B's, and the resulting worktree
/// must actually contain epic B's commit.
#[test]
fn spawn_with_task_id_cuts_from_the_tasks_epic_not_the_pinned_focus_cas_7587() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    let cas_dir = crate::store::init_cas_dir(&repo).unwrap();

    // epic A: focused, and deliberately behind — the wrong base.
    Command::new("git")
        .args(["checkout", "-q", "-b", "epic/alpha"])
        .current_dir(&repo)
        .output()
        .unwrap();
    commit_file(&repo, "alpha-only.txt", "alpha");
    // epic B: owns the task being spawned for.
    Command::new("git")
        .args(["checkout", "-q", "main"])
        .current_dir(&repo)
        .output()
        .unwrap();
    Command::new("git")
        .args(["checkout", "-q", "-b", "epic/bravo"])
        .current_dir(&repo)
        .output()
        .unwrap();
    commit_file(&repo, "bravo-only.txt", "bravo");
    Command::new("git")
        .args(["checkout", "-q", "main"])
        .current_dir(&repo)
        .output()
        .unwrap();

    seed_epic(&cas_dir, "cas-alpha", "Alpha epic", Some("epic/alpha"));
    seed_epic(&cas_dir, "cas-bravo", "Bravo epic", Some("epic/bravo"));
    seed_child(&cas_dir, "cas-child", "cas-bravo");

    let task_base = task_epic_base(&cas_dir, &repo, "cas-child");
    let task_epic = task_base
        .epic()
        .expect("child task must resolve to its parent epic");
    assert_eq!(task_epic.epic_id, "cas-bravo");
    assert_eq!(task_epic.branch, "epic/bravo");
    assert!(task_epic.branch_exists);

    let (base, source) = resolve_spawn_base(&task_base, Some("epic/alpha"), "main");
    assert_eq!(
        base, "epic/bravo",
        "GH #122: the task's epic branch must win over the pinned focus"
    );
    assert_eq!(
        source,
        SpawnBaseSource::TaskEpic {
            task_id: "cas-child".to_string(),
            epic_id: "cas-bravo".to_string(),
        }
    );

    // The mismatch must be named explicitly in spawn output.
    assert!(base_diverges_from_focus(&base, &source, Some("epic/alpha")));
    let provenance = spawn_base_provenance_notice(&base, &source, Some("epic/alpha"));
    assert!(provenance.contains("epic/bravo"), "{provenance}");
    assert!(provenance.contains("cas-bravo"), "{provenance}");
    assert!(provenance.contains("cas-child"), "{provenance}");
    assert!(provenance.contains("epic/alpha"), "{provenance}");
    assert!(provenance.contains("differs"), "{provenance}");

    // And the worktree really lands on epic B's history.
    let worktree_root = repo.join(".cas").join("worktrees");
    let worker_path = worktree_root.join("bravo-worker");
    without_spawn_disk_floor(&repo);
    WorkerSpawnPrep {
        worker_name: "bravo-worker".to_string(),
        worktree_info: Some(WorktreePrep {
            worktree_path: worker_path.clone(),
            branch_name: "factory/bravo-worker".to_string(),
            parent_branch: base,
            base_ref: None,
            repo_root: repo.clone(),
            cas_dir: cas_dir.clone(),
        }),
        warnings: Vec::new(),
        base_provenance: Some(provenance),
    }
    .run()
    .unwrap();
    assert!(
        worker_path.join("bravo-only.txt").is_file(),
        "worker must start with its own epic's commits"
    );
    assert!(
        !worker_path.join("alpha-only.txt").exists(),
        "worker must NOT be cut from the unrelated focused epic (GH #122)"
    );
}

#[test]
fn task_epic_base_exposes_declared_target_branch_cas_3afc() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    let cas_dir = crate::store::init_cas_dir(&repo).unwrap();
    branch_at(&repo, "staging", "main");
    branch_at(&repo, "epic/staging-target", "staging");

    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    let mut epic = cas_types::Task::new("cas-staging".into(), "Staging epic".into());
    epic.task_type = cas_types::TaskType::Epic;
    epic.branch = Some("epic/staging-target".into());
    epic.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:test".into(),
        target_branch: "staging".into(),
    });
    store.add(&epic).unwrap();

    let base = task_epic_base(&cas_dir, &repo, "cas-staging");
    assert_eq!(base.target_branch(), Some("staging"));
    assert_eq!(
        resolve_spawn_base(&base, None, base.target_branch().unwrap()).0,
        "epic/staging-target",
        "a live epic branch must retain its child integration history"
    );
}

/// GH #625: a legacy child may already have the repository default in its
/// WorkTarget even though that value merely repeated the parent epic's
/// default. Spawn must treat it as implicit epic scope and cut from the
/// live integration branch; a distinct task lane remains authoritative.
#[test]
fn child_default_work_target_uses_live_epic_branch_cas_d22d() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    let cas_dir = crate::store::init_cas_dir(&repo).unwrap();
    branch_at(&repo, "epic/live-delivery", "main");

    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    let mut epic = cas_types::Task::new("cas-d22d-epic".into(), "delivery epic".into());
    epic.task_type = cas_types::TaskType::Epic;
    epic.branch = Some("epic/live-delivery".into());
    epic.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:test".into(),
        target_branch: "main".into(),
    });
    store.add(&epic).unwrap();

    let mut child = cas_types::Task::new("cas-d22d-child".into(), "default child".into());
    child.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:test".into(),
        target_branch: "main".into(),
    });
    store.add(&child).unwrap();
    store
        .add_dependency(&cas_types::Dependency {
            from_id: child.id.clone(),
            to_id: epic.id.clone(),
            dep_type: cas_types::DependencyType::ParentChild,
            created_at: chrono::Utc::now(),
            created_by: None,
        })
        .unwrap();

    let task_base = task_epic_base(&cas_dir, &repo, &child.id);
    assert!(
        task_base
            .work_target()
            .is_some_and(|target| matches!(target.owner, WorkTargetOwner::Epic { .. })),
        "the duplicate default target must not remain task authority"
    );
    let (base, source) = resolve_spawn_base(&task_base, Some("epic/unrelated"), "main");
    assert_eq!(base, "epic/live-delivery");
    assert!(matches!(source, SpawnBaseSource::TaskEpic { .. }));
    let receipt = spawn_base_provenance_notice(&base, &source, Some("epic/unrelated"));
    assert!(receipt.contains("epic/live-delivery"), "{receipt}");
    assert!(receipt.contains("cas-d22d-epic"), "{receipt}");
}

#[test]
fn child_explicit_work_target_still_wins_over_live_epic_branch_cas_d22d() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    let cas_dir = crate::store::init_cas_dir(&repo).unwrap();
    branch_at(&repo, "epic/live-delivery", "main");
    branch_at(&repo, "release/operator-selected", "main");

    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    let mut epic =
        cas_types::Task::new("cas-d22d-explicit-epic".into(), "delivery epic".into());
    epic.task_type = cas_types::TaskType::Epic;
    epic.branch = Some("epic/live-delivery".into());
    epic.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:test".into(),
        target_branch: "main".into(),
    });
    store.add(&epic).unwrap();

    let mut child = cas_types::Task::new(
        "cas-d22d-explicit-child".into(),
        "explicit child lane".into(),
    );
    child.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:test".into(),
        target_branch: "release/operator-selected".into(),
    });
    store.add(&child).unwrap();
    store
        .add_dependency(&cas_types::Dependency {
            from_id: child.id.clone(),
            to_id: epic.id,
            dep_type: cas_types::DependencyType::ParentChild,
            created_at: chrono::Utc::now(),
            created_by: None,
        })
        .unwrap();

    let task_base = task_epic_base(&cas_dir, &repo, &child.id);
    let (base, source) = resolve_spawn_base(&task_base, Some("epic/unrelated"), "main");
    assert_eq!(base, "release/operator-selected");
    assert!(matches!(
        source,
        SpawnBaseSource::WorkTarget {
            owner: WorkTargetOwner::Task,
            ..
        }
    ));
}

#[test]
fn epic_work_target_bases_spawn_on_declared_branch_when_epic_branch_is_missing_cas_7a87() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    let cas_dir = crate::store::init_cas_dir(&repo).unwrap();
    branch_at(&repo, "staging", "main");

    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    let mut epic = cas_types::Task::new("cas-missing-epic".into(), "missing branch".into());
    epic.task_type = cas_types::TaskType::Epic;
    epic.branch = Some("epic/not-created".into());
    epic.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:test".into(),
        target_branch: "staging".into(),
    });
    store.add(&epic).unwrap();

    let base = task_epic_base(&cas_dir, &repo, "cas-missing-epic");
    assert!(!base.epic().unwrap().branch_exists);
    let (branch, source) = resolve_spawn_base(&base, Some("epic/unrelated"), "main");
    assert_eq!(branch, "staging");
    assert!(matches!(
        source,
        SpawnBaseSource::WorkTarget {
            owner: WorkTargetOwner::Epic { .. },
            ..
        }
    ));
}

/// GH #433: an older title-derived branch may still exist even though the
/// epic was subsequently given the authoritative WorkTarget that MCP can
/// maintain. An unrecorded slug is not a spawn authority.
#[test]
fn epic_work_target_ignores_an_unrecorded_legacy_title_slug_cas_0f97() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    let cas_dir = crate::store::init_cas_dir(&repo).unwrap();
    let legacy_slug = "epic/shockwave-migrate-ai-stack-home-onto-the-new-4tb-e";
    let declared_target = "epic/shockwave-4tb-migration";
    branch_at(&repo, legacy_slug, "main");
    branch_at(&repo, declared_target, "main");

    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    let mut epic = cas_types::Task::new(
        "cas-shockwave".into(),
        "Shockwave migrate AI stack home onto the new 4TB E".into(),
    );
    epic.task_type = cas_types::TaskType::Epic;
    epic.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:test".into(),
        target_branch: declared_target.into(),
    });
    store.add(&epic).unwrap();
    seed_child(&cas_dir, "cas-shockwave-child", "cas-shockwave");

    let task_base = task_epic_base(&cas_dir, &repo, "cas-shockwave-child");
    let task_epic = task_base.epic().unwrap();
    assert!(task_epic.branch.is_empty());
    assert!(!task_epic.branch_exists);
    assert!(!task_epic.branch_is_title_slug_fallback);

    let (base, source) = resolve_spawn_base(&task_base, Some("epic/unrelated"), "main");
    assert_eq!(base, declared_target, "the declared WorkTarget must win");
    assert!(matches!(
        source,
        SpawnBaseSource::WorkTarget {
            owner: WorkTargetOwner::Epic { .. },
            ..
        }
    ));
    assert!(stale_legacy_slug_notice(task_base.epic(), &base, &source).is_none());
}

#[test]
fn taskless_spawn_keeps_pinned_focus_then_trunk_cas_7587() {
    assert_eq!(
        resolve_spawn_base(&TaskBase::Unresolved, Some("epic/alpha"), "main"),
        ("epic/alpha".to_string(), SpawnBaseSource::PinnedFocus),
        "taskless spawns must keep the pre-fix focus-based behavior"
    );
    assert_eq!(
        resolve_spawn_base(&TaskBase::Unresolved, None, "main"),
        ("main".to_string(), SpawnBaseSource::Trunk)
    );
    assert!(!base_diverges_from_focus(
        "epic/alpha",
        &SpawnBaseSource::PinnedFocus,
        Some("epic/alpha")
    ));
}

/// GH #746: an epic explicitly targeted at staging still owns a separate
/// coordination branch cut from staging. A taskless spawn under the
/// focused epic must use that live epic tip, not the WorkTarget's parent
/// branch (and never the project's default main branch).
#[test]
fn focused_staging_epic_taskless_spawn_uses_epic_tip_cas_ad05() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);

    Command::new("git")
        .args(["checkout", "-q", "-b", "staging"])
        .current_dir(&repo)
        .output()
        .unwrap();
    commit_file(&repo, "staging-only.txt", "staging baseline");
    Command::new("git")
        .args(["checkout", "-q", "-b", "epic/staging-based"])
        .current_dir(&repo)
        .output()
        .unwrap();
    commit_file(&repo, "epic-only.txt", "focused epic change");
    Command::new("git")
        .args(["checkout", "-q", "main"])
        .current_dir(&repo)
        .output()
        .unwrap();

    let cas_dir = crate::store::init_cas_dir(&repo).unwrap();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    let mut epic = cas_types::Task::new("cas-ad05-epic".into(), "Staging epic".into());
    epic.task_type = cas_types::TaskType::Epic;
    epic.branch = Some("epic/staging-based".into());
    epic.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:test".into(),
        target_branch: "staging".into(),
    });
    store.add(&epic).unwrap();

    let data = crate::ui::factory::director::DirectorData::load_fast(&cas_dir).unwrap();
    let state = crate::ui::factory::app::EpicState::Active {
        epic_id: epic.id.clone(),
        epic_title: epic.title.clone(),
    };
    let focused_branch = crate::ui::factory::app::epic_branch_for_state(&data, &state)
        .expect("focused epic must resolve a branch");
    assert_eq!(
        focused_branch, "epic/staging-based",
        "focus resolution must preserve the live epic branch over its staging parent"
    );

    let (base, source) = resolve_spawn_base(
        &TaskBase::Unresolved,
        Some(&focused_branch),
        "main",
    );
    assert_eq!(base, "epic/staging-based");
    assert!(matches!(source, SpawnBaseSource::PinnedFocus));
}

#[test]
fn task_epic_without_a_resolvable_branch_keeps_focus_for_pure_resolution_cas_7587() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    let cas_dir = crate::store::init_cas_dir(&repo).unwrap();
    branch_at(&repo, "epic/alpha", "main");

    seed_epic(
        &cas_dir,
        "cas-ghost",
        "Ghost epic",
        Some("epic/never-created"),
    );
    seed_child(&cas_dir, "cas-orphan", "cas-ghost");

    let task_base = task_epic_base(&cas_dir, &repo, "cas-orphan");
    let task_epic = task_base.epic().unwrap();
    assert_eq!(task_epic.branch, "epic/never-created");
    assert!(
        !task_epic.branch_exists,
        "a branch that does not exist must be reported as such, not silently used"
    );
    assert_eq!(
        resolve_spawn_base(&task_base, Some("epic/alpha"), "main"),
        ("epic/alpha".to_string(), SpawnBaseSource::PinnedFocus),
        "pure base resolution retains focus; prepare_worker_spawn rejects this missing authority"
    );
}

#[test]
fn spawning_for_an_epic_task_uses_that_epics_own_branch_cas_7587() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    let cas_dir = crate::store::init_cas_dir(&repo).unwrap();
    branch_at(&repo, "epic/bravo", "main");

    seed_epic(&cas_dir, "cas-bravo", "Bravo epic", Some("epic/bravo"));

    let task_base = task_epic_base(&cas_dir, &repo, "cas-bravo");
    let task_epic = task_base.epic().unwrap();
    assert_eq!(task_epic.epic_id, "cas-bravo");
    assert_eq!(task_epic.branch, "epic/bravo");
    assert!(task_epic.branch_exists);
    assert_eq!(
        resolve_spawn_base(&task_base, Some("epic/alpha"), "main").0,
        "epic/bravo"
    );
}

#[test]
fn legacy_epic_without_persisted_branch_does_not_reconstruct_title_slug_cas_7587() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    let cas_dir = crate::store::init_cas_dir(&repo).unwrap();
    branch_at(&repo, "epic/legacy-burn-down", "main");

    seed_epic(&cas_dir, "cas-legacy", "Legacy burn down", None);
    seed_child(&cas_dir, "cas-legacy-child", "cas-legacy");

    let task_base = task_epic_base(&cas_dir, &repo, "cas-legacy-child");
    let task_epic = task_base.epic().unwrap();
    assert!(task_epic.branch.is_empty());
    assert!(!task_epic.branch_exists);
    assert_eq!(
        resolve_spawn_base(&task_base, Some("epic/focus"), "main"),
        ("epic/focus".to_string(), SpawnBaseSource::PinnedFocus),
        "a legacy title slug must not become a synthetic spawn authority"
    );
}

#[test]
fn unknown_task_id_never_breaks_the_spawn_cas_7587() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    let cas_dir = crate::store::init_cas_dir(&repo).unwrap();

    let task_base = task_epic_base(&cas_dir, &repo, "cas-does-not-exist");
    assert_eq!(
        task_base,
        TaskBase::Unresolved,
        "an unknown task must stay Unresolved — only a *known* task with no epic \
             may redirect the base to trunk (cas-d897)"
    );
    assert_eq!(
        resolve_spawn_base(&task_base, Some("epic/alpha"), "main"),
        ("epic/alpha".to_string(), SpawnBaseSource::PinnedFocus)
    );
}

/// cas-d897 (GH #146) repro: focus pinned to an epic branch, spawn requested
/// for a task that belongs to NO epic. Pre-fix the worktree was cut from the
/// pinned focus (71 commits behind trunk in the reported incident); it must
/// now be cut from trunk, and the override must be stated out loud.
#[test]
fn epic_less_task_bases_on_trunk_not_the_pinned_focus_cas_d897() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    let cas_dir = crate::store::init_cas_dir(&repo).unwrap();

    // A pinned focus epic that is deliberately behind main.
    branch_at(&repo, "epic/alpha", "main");
    commit_file(&repo, "main-only.txt", "main moved on");

    // A standalone task with no parent epic at all.
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    store
        .add(&cas_types::Task::new(
            "cas-loner".to_string(),
            "standalone task".to_string(),
        ))
        .unwrap();

    let task_base = task_epic_base(&cas_dir, &repo, "cas-loner");
    assert_eq!(
        task_base,
        TaskBase::NoEpic {
            task_id: "cas-loner".to_string(),
            work_target: None,
        },
        "a task with no parent epic must be reported as such, not as 'could not resolve'"
    );

    let (base, source) = resolve_spawn_base(&task_base, Some("epic/alpha"), "main");
    assert_eq!(
        base, "main",
        "GH #146: an epic-less task must base on trunk, never the pinned focus"
    );
    assert_eq!(
        source,
        SpawnBaseSource::TaskWithoutEpic {
            task_id: "cas-loner".to_string()
        }
    );

    // The override of the operator's focus must be surfaced, not silent.
    assert!(base_diverges_from_focus(&base, &source, Some("epic/alpha")));
    let provenance = spawn_base_provenance_notice(&base, &source, Some("epic/alpha"));
    assert!(provenance.contains("cas-loner"), "{provenance}");
    assert!(provenance.contains("epic/alpha"), "{provenance}");
    assert!(provenance.contains("no epic"), "{provenance}");

    // And the worktree really lands on trunk's history, not the stale focus.
    let worker_path = repo.join(".cas").join("worktrees").join("loner-worker");
    // Force the fixture to start with a refusing floor regardless of host disk.
    std::fs::write(
        cas_dir.join("config.toml"),
        format!("[factory]\nspawn_min_free_gib = {}\n", u32::MAX),
    )
    .unwrap();
    without_spawn_disk_floor(&repo);
    WorkerSpawnPrep {
        worker_name: "loner-worker".to_string(),
        worktree_info: Some(WorktreePrep {
            worktree_path: worker_path.clone(),
            branch_name: "factory/loner-worker".to_string(),
            parent_branch: base,
            base_ref: None,
            repo_root: repo.clone(),
            cas_dir: cas_dir.clone(),
        }),
        warnings: Vec::new(),
        base_provenance: Some(provenance),
    }
    .run()
    .unwrap();
    assert!(
        worker_path.join("main-only.txt").is_file(),
        "epic-less worker must start from trunk's tip (GH #146)"
    );
}

/// Cassy #413: an explicit task WorkTarget is the same delivery authority
/// that `worktree_merge` uses. A worker must therefore start on that
/// branch, not on ambient trunk or the supervisor's focused epic.
#[test]
fn standalone_task_work_target_bases_spawn_on_declared_branch_cas_7a87() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    let cas_dir = crate::store::init_cas_dir(&repo).unwrap();
    branch_at(&repo, "staging", "main");

    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    let mut task = cas_types::Task::new("cas-targeted".into(), "staging fix".into());
    task.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:test".into(),
        target_branch: "staging".into(),
    });
    store.add(&task).unwrap();

    let task_base = task_epic_base(&cas_dir, &repo, "cas-targeted");
    let (base, source) = resolve_spawn_base(&task_base, Some("epic/unrelated"), "main");
    assert_eq!(
        base, "staging",
        "Cassy #413: a task WorkTarget must outrank trunk and pinned focus"
    );
    let receipt = spawn_base_provenance_notice(&base, &source, Some("epic/unrelated"));
    assert!(receipt.contains("WorkTarget"), "{receipt}");
    assert!(receipt.contains("staging"), "{receipt}");
}

#[test]
fn origin_only_spawn_base_is_fetched_and_materialized_gh_1034() {
    let tmp = TempDir::new().unwrap();
    let origin = tmp.path().join("origin");
    std::fs::create_dir(&origin).unwrap();
    init_repo(&origin);
    let repo = tmp.path().join("repo");
    assert!(Command::new("git")
        .args(["clone", "-q", origin.to_str().unwrap(), repo.to_str().unwrap()])
        .status()
        .unwrap()
        .success());

    assert!(Command::new("git")
        .args(["checkout", "-q", "-b", "epic/magic-links-followups"])
        .current_dir(&origin)
        .status()
        .unwrap()
        .success());
    commit_file(&origin, "epic-only.txt", "remote epic tip");
    let branch = "epic/magic-links-followups";
    assert!(full_sha(&repo, branch).is_none());
    assert!(full_sha(&repo, &format!("origin/{branch}")).is_none());

    let notice = ensure_local_spawn_parent(&repo, branch)
        .expect("origin-only branch should provision")
        .expect("materialization notice");
    assert!(notice.contains("SPAWN BASE MATERIALIZED"), "{notice}");
    assert_eq!(full_sha(&repo, branch), full_sha(&repo, &format!("origin/{branch}")));
    let (base_ref, _, _) = checkout_ref_for_spawn_base(&repo, branch, &SpawnBaseSource::PinnedFocus).unwrap();
    let worker_path = tmp.path().join("worker");
    crate::worktree::GitOperations::new(repo.clone())
        .create_worktree(&worker_path, "factory/magic-worker", base_ref.as_deref().or(Some(branch)))
        .expect("worker worktree should use the fetched commit");
    assert_eq!(head_sha(&worker_path, "HEAD"), head_sha(&origin, branch));
}

#[test]
fn spawn_parent_creation_failure_escapes_synced_branch_labels_cas_b010() {
    let tmp = TempDir::new().unwrap();
    let origin = tmp.path().join("origin");
    std::fs::create_dir(&origin).unwrap();
    init_repo(&origin);
    let branch = "epic/collision\u{85}/child";
    let git = |repo: &std::path::Path, args: &[&str]| {
        let output = Command::new("git").args(args).current_dir(repo).output().unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
    };
    git(&origin, &["branch", branch]);
    let repo = tmp.path().join("repo");
    git(tmp.path(), &["clone", "-q", origin.to_str().unwrap(), repo.to_str().unwrap()]);
    // A local prefix blocks materialization of the fetched child ref.
    git(&repo, &["branch", "epic/collision\u{85}"]);
    let error = ensure_local_spawn_parent(&repo, branch).unwrap_err();

    assert!(error.contains("epic/collision\\u{85}/child"), "{error:?}");
    assert!(error.contains("origin/epic/collision\\u{85}/child"), "{error:?}");
    assert!(!error.contains('\u{85}'), "raw C1 leaked through labels or Git cause: {error:?}");
    assert!(full_sha(&repo, &format!("refs/heads/{branch}")).is_none());
}

#[test]
fn absent_spawn_base_still_refuses_without_writing_local_branch_gh_1034() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    let missing_ref = "epic/missing";
    let error = ensure_local_spawn_parent(&repo, missing_ref).unwrap_err();
    let remedy: Vec<_> = error.lines().last().unwrap().split_whitespace().collect();
    assert_eq!(remedy, ["git", "fetch", "origin", missing_ref]);
    assert!(full_sha(&repo, missing_ref).is_none());
    let mut failures = Vec::new();
    for branch in ["epic/{a,b}", "epic/a!e", "epic/$(touch${IFS}SUBSTITUTED)", "epic/a b", "epic/a'quote", "epic/control\u{85}label"] {
        let error = ensure_local_spawn_parent(&repo, branch).unwrap_err();
        if branch.chars().any(char::is_control) {
            // pin: no shell command may be printed for a control-bearing ref.
            if !error.contains("contains control characters") || !error.contains("\\u{85}")
                || error.lines().any(|line| line.starts_with("git "))
                || error.contains('`') || error.chars().any(|c| c.is_control() && c != '\n')
            {
                failures.push(format!("unsafe control-ref advice: {error:?}"));
            }
            continue;
        }
        let standalone = error.lines().find(|line| line.starts_with("git fetch "));
        if standalone.is_none() {
            failures.push(format!("fetch remedy is not a standalone line: {error}"));
        }
        let command = standalone.or_else(|| error.split('`').nth(1)).unwrap();
        let output = super::spawn_readiness_tests::run_bash_remedy(
            &repo, command, "git() { printf '%s\\0' \"$@\"; }");
        let args = output.stdout.split(|byte| *byte == 0).filter(|arg| !arg.is_empty()).collect::<Vec<_>>();
        if !output.status.success() || args != [b"fetch".as_slice(), b"origin".as_slice(), branch.as_bytes()] {
            failures.push(format!("bash altered fetch arguments for {branch:?}: {output:?}"));
        }
    }
    assert!(!repo.join("SUBSTITUTED").exists(), "remedy executed branch substitution");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// cas-d897 (GH #146) part (b): the chosen base's local ref was stale while
/// `origin/`'s copy of the same branch was ahead. The spawn must cut from
/// the fresher commit and name both SHAs.
#[test]
fn stale_local_base_ref_loses_to_a_fresher_origin_ref_cas_d897() {
    let tmp = TempDir::new().unwrap();
    let origin = tmp.path().join("origin");
    std::fs::create_dir(&origin).unwrap();
    init_repo(&origin);
    commit_file(&origin, "remote-only.txt", "landed on origin");

    let repo = tmp.path().join("repo");
    Command::new("git")
        .args([
            "clone",
            "-q",
            origin.to_str().unwrap(),
            repo.to_str().unwrap(),
        ])
        .output()
        .expect("git clone");
    Command::new("git")
        .args(["config", "user.email", "test@cas.test"])
        .current_dir(&repo)
        .output()
        .unwrap();
    Command::new("git")
        .args(["config", "user.name", "Cassy Test"])
        .current_dir(&repo)
        .output()
        .unwrap();
    // Rewind the LOCAL main to the first commit; origin/main keeps the tip.
    Command::new("git")
        .args(["reset", "--hard", "-q", "HEAD~1"])
        .current_dir(&repo)
        .output()
        .unwrap();

    let local_sha = short_sha(&repo, "main");
    let remote_sha = short_sha(&repo, "origin/main");
    assert_ne!(local_sha, remote_sha, "fixture must be stale-local");

    let (base_ref, notice) = prefer_fresher_base_ref(&repo, "main");
    let base_ref = base_ref.expect("origin's fresher tip must win over the stale local ref");
    assert_eq!(
        short_sha(&repo, &base_ref),
        remote_sha,
        "the worktree must be cut from origin's tip, not the stale local ref"
    );
    assert_eq!(short_sha(&repo, "main"), local_sha, "spawn selection must not move the operator's trunk");
    let notice = notice.expect("a base swapped for origin's tip must be reported");
    assert!(notice.contains(&local_sha), "{notice}");
    assert!(notice.contains(&remote_sha), "{notice}");
    assert!(notice.contains("origin/main"), "{notice}");
    assert_eq!(
        stale_spawn_base_notice(&repo, &base_ref, "main"),
        None,
        "the stale-base warning must inspect the effective origin checkout, not the old local parent"
    );

    // End to end: the worker's files come from origin's tip while the
    // recorded parent branch stays the local, mergeable branch name.
    let worker_path = repo.join(".cas").join("worktrees").join("fresh-worker");
    without_spawn_disk_floor(&repo);
    WorkerSpawnPrep {
        worker_name: "fresh-worker".to_string(),
        worktree_info: Some(WorktreePrep {
            worktree_path: worker_path.clone(),
            branch_name: "factory/fresh-worker".to_string(),
            parent_branch: "main".to_string(),
            base_ref: Some(base_ref),
            repo_root: repo.clone(),
            cas_dir: repo.join(".cas"),
        }),
        warnings: vec![notice],
        base_provenance: None,
    }
    .run()
    .unwrap();
    assert!(
        worker_path.join("remote-only.txt").is_file(),
        "GH #146: the worker must contain the commit that only origin's ref had"
    );
}

/// Cassy #413: WorkTarget spawns must use the freshly fetched remote tip
/// even when both local and cached tracking refs are stale. cas-307e:
/// narrowing origin's fetch mapping to main must not strand staging at A.
#[test]
fn work_target_checkout_uses_fetched_origin_tip_when_local_branch_is_stale_cas_7a87() {
    let tmp = TempDir::new().unwrap();
    let origin = tmp.path().join("origin");
    std::fs::create_dir(&origin).unwrap();
    init_repo(&origin);
    Command::new("git")
        .args(["checkout", "-q", "-b", "staging"])
        .current_dir(&origin)
        .output()
        .unwrap();
    Command::new("git")
        .args(["checkout", "-q", "main"])
        .current_dir(&origin)
        .output()
        .unwrap();

    let repo = tmp.path().join("repo");
    Command::new("git")
        .args([
            "clone",
            "-q",
            origin.to_str().unwrap(),
            repo.to_str().unwrap(),
        ])
        .output()
        .expect("git clone");
    Command::new("git")
        .args(["branch", "staging", "main"])
        .current_dir(&repo)
        .output()
        .unwrap();
    let local_sha = short_sha(&repo, "staging");
    assert_eq!(short_sha(&repo, "origin/staging"), local_sha);
    assert!(Command::new("git")
        .args(["config", "remote.origin.fetch", "+refs/heads/main:refs/remotes/origin/main"])
        .current_dir(&repo).status().unwrap().success());
    assert!(Command::new("git").args(["checkout", "-q", "staging"])
        .current_dir(&origin).status().unwrap().success());
    commit_file(&origin, "regression.txt", "only on staging");
    let remote_sha = short_sha(&origin, "staging");
    assert_ne!(
        local_sha, remote_sha,
        "fixture must have a stale local staging ref"
    );

    let source = SpawnBaseSource::WorkTarget {
        task_id: "cas-targeted".into(),
        owner: WorkTargetOwner::Task,
    };
    let (base_ref, notice, checkout_ref) =
        checkout_ref_for_spawn_base(&repo, "staging", &source).unwrap();
    assert_eq!(short_sha(&repo, "FETCH_HEAD"), remote_sha);
    assert_eq!(short_sha(&repo, "origin/staging"), remote_sha,
        "a successful spawn fetch must refresh the branch outside the configured fetch mapping");
    let base_ref = base_ref.expect("WorkTarget must check out an immutable fetched tip");
    assert_eq!(checkout_ref, "origin/staging");
    assert_eq!(short_sha(&repo, &base_ref), remote_sha);
    assert!(
        notice
            .expect("stale local branch must be disclosed")
            .contains(&local_sha)
    );

    let worker_path = repo.join(".cas/worktrees/targeted-worker");
    without_spawn_disk_floor(&repo);
    WorkerSpawnPrep {
        worker_name: "targeted-worker".into(),
        worktree_info: Some(WorktreePrep {
            worktree_path: worker_path.clone(),
            branch_name: "factory/targeted-worker".into(),
            parent_branch: "staging".into(),
            base_ref: Some(base_ref),
            repo_root: repo.clone(),
            cas_dir: repo.join(".cas"),
        }),
        warnings: Vec::new(),
        base_provenance: None,
    }
    .run()
    .expect("worker worktree should cut from fetched WorkTarget");
    assert!(
        worker_path.join("regression.txt").exists(),
        "the worker must include the target-only regression"
    );
}

/// A local ref that is *ahead* of (or level with) origin is not stale:
/// no override, no noise.
#[test]
fn base_ahead_of_origin_is_left_alone_cas_d897() {
    let tmp = TempDir::new().unwrap();
    let origin = tmp.path().join("origin");
    std::fs::create_dir(&origin).unwrap();
    init_repo(&origin);

    let repo = tmp.path().join("repo");
    Command::new("git")
        .args([
            "clone",
            "-q",
            origin.to_str().unwrap(),
            repo.to_str().unwrap(),
        ])
        .output()
        .expect("git clone");
    Command::new("git")
        .args(["config", "user.email", "test@cas.test"])
        .current_dir(&repo)
        .output()
        .unwrap();
    Command::new("git")
        .args(["config", "user.name", "Cassy Test"])
        .current_dir(&repo)
        .output()
        .unwrap();

    assert_eq!(
        prefer_fresher_base_ref(&repo, "main"),
        (None, None),
        "identical local/remote tips must not manufacture a swap or a warning"
    );

    commit_file(&repo, "local-only.txt", "not pushed yet");
    assert_eq!(
        prefer_fresher_base_ref(&repo, "main"),
        (None, None),
        "a local ref ahead of origin is the fresher one and must be kept"
    );
}

/// cas-02ae: a diverged integration branch must refuse the real spawn
/// before a worker can test obsolete code, preserving both histories.
#[test]
fn diverged_base_refuses_spawn_with_both_shas_cas_02ae() {
    let tmp = TempDir::new().unwrap();
    let origin = tmp.path().join("origin");
    std::fs::create_dir(&origin).unwrap();
    init_repo(&origin);
    commit_file(&origin, "remote-only.txt", "origin side");

    let repo = tmp.path().join("repo");
    Command::new("git")
        .args([
            "clone",
            "-q",
            origin.to_str().unwrap(),
            repo.to_str().unwrap(),
        ])
        .output()
        .expect("git clone");
    Command::new("git")
        .args(["config", "user.email", "test@cas.test"])
        .current_dir(&repo)
        .output()
        .unwrap();
    Command::new("git")
        .args(["config", "user.name", "Cassy Test"])
        .current_dir(&repo)
        .output()
        .unwrap();
    Command::new("git")
        .args(["reset", "--hard", "-q", "HEAD~1"])
        .current_dir(&repo)
        .output()
        .unwrap();
    commit_file(&repo, "local-only.txt", "local side");

    let local_sha = short_sha(&repo, "main");
    let remote_sha = short_sha(&repo, "origin/main");
    let cas_dir = crate::store::init_cas_dir(&repo).unwrap();
    std::fs::write(cas_dir.join("config.toml"), "[project]\ncanonical_id = \"test\"\n").unwrap();
    let mut task = cas_types::Task::new("cas-diverged".into(), "Diverged staging".into());
    task.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:test".into(),
        target_branch: "main".into(),
    });
    open_task_store_cached(&cas_dir).unwrap().add(&task).unwrap();
    let error = super::spawn_readiness_tests::prepare_existing_task(&repo, &cas_dir, &task.id)
        .err().expect("a diverged base must refuse worker creation").to_string();
    assert!(error.contains(&local_sha), "{error}");
    assert!(error.contains(&remote_sha), "{error}");
    assert!(error.contains("DIVERGED"), "{error}");
    assert!(error.contains("local-only") && error.contains("remote-only"), "{error}");
    assert_eq!(short_sha(&repo, "main"), local_sha);
    assert_eq!(short_sha(&repo, "origin/main"), remote_sha);
    assert!(!repo.join(".cas/worktrees/legacy-path-worker").exists());
    assert!(!ref_exists(&repo, "factory/legacy-path-worker"));
    let amended = Command::new("git").current_dir(&repo).args([
        "-c", "commit.gpgsign=false", "-c", "user.name=Cassy", "-c", "user.email=cassy@localhost",
        "commit", "--amend", "--reset-author", "-qm", "chore(cassy): reconcile managed project files",
    ]).output().unwrap();
    assert!(amended.status.success());
    let repair_tip = short_sha(&repo, "main");
    let error = super::spawn_readiness_tests::prepare_existing_task(&repo, &cas_dir, &task.id)
        .err().expect("repair-only divergence still refuses").to_string();

    assert_eq!(short_sha(&repo, "main"), repair_tip);
    assert!(!ref_exists(&repo, "factory/legacy-path-worker"));
    commit_file(&repo, "human-work.txt", "unpublished project work");
    let error = super::spawn_readiness_tests::prepare_existing_task(&repo, &cas_dir, &task.id)
        .err().expect("mixed divergence still refuses").to_string();
}

#[test]
fn configured_origin_fetch_failure_refuses_unmanaged_spawn_cas_02ae() {
    super::spawn_readiness_tests::with_fixture(|f| {
        let mut task = cas_types::Task::new("cas-offline".into(), "Offline integration".into());
        task.deliverables.work_target = Some(cas_types::WorkTarget {
            repo_selector: "project:bfa1-round2".into(),
            target_branch: "main".into(),
        });
        open_task_store_cached(&f.root).unwrap().add(&task).unwrap();
        // cas-cd99: reachable origin lacks this local-only branch; the
        // operator needs publication guidance, not an access repair.
        super::spawn_readiness_tests::git(&f.repo, &["branch", "feature/unpublished"]);
        task.deliverables.work_target.as_mut().unwrap().target_branch = "feature/unpublished".into();
        open_task_store_cached(&f.root).unwrap().update(&task).unwrap();
        let error = super::spawn_readiness_tests::prepare_existing_task(&f.repo, &f.root, &task.id)
            .err().expect("unpublished branch must name the publication requirement").to_string();
        assert!(error.contains("origin/feature/unpublished"));

        assert_eq!(full_sha(&f.repo, "feature/unpublished").as_deref(), Some(f.old.as_str()));
        assert!(!ref_exists(&f.repo, "factory/legacy-path-worker"));
        assert!(!f.repo.join(".cas/worktrees/legacy-path-worker").exists());
        task.deliverables.work_target.as_mut().unwrap().target_branch = "main".into();
        open_task_store_cached(&f.root).unwrap().update(&task).unwrap();
        f.offline();
        let error = super::spawn_readiness_tests::prepare_existing_task(&f.repo, &f.root, &task.id)
            .err().expect("cached equal refs cannot prove a configured origin is current").to_string();

        assert!(error.contains(&f.old), "{error}");

        assert_eq!(full_sha(&f.repo, "main").as_deref(), Some(f.old.as_str()));
        assert_eq!(full_sha(&f.repo, "origin/main").as_deref(), Some(f.old.as_str()));
        assert!(!ref_exists(&f.repo, "factory/legacy-path-worker"));
        assert!(!f.repo.join(".cas/worktrees/legacy-path-worker").exists());
    });
}

/// No `origin/<base>` at all (fresh local-only repo): nothing to compare,
/// so nothing to change and nothing to warn about.
#[test]
fn missing_origin_counterpart_is_not_staleness_cas_d897() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    assert_eq!(prefer_fresher_base_ref(&repo, "main"), (None, None));
    let (_, notice, _) = checkout_ref_for_spawn_base(&repo, "main", &SpawnBaseSource::Trunk).unwrap();
    assert!(notice.unwrap().contains("LOCAL-ONLY"));

    // cas-cd99: an origin-less repo can retain a tracking ref from a
    // previous fetch. The notice must name that actual checkout source.
    let local = full_sha(&repo, "main").unwrap();
    commit_file(&repo, "cached-only.txt", "cached origin content");
    let cached = full_sha(&repo, "main").unwrap();
    super::spawn_readiness_tests::git(&repo, &["update-ref", "refs/remotes/origin/main", &cached]);
    super::spawn_readiness_tests::git(&repo, &["reset", "--hard", &local]);
    let (base_ref, notice, checkout_ref) = checkout_ref_for_spawn_base(&repo, "main", &SpawnBaseSource::Trunk).unwrap();
    assert_eq!(base_ref.as_deref(), Some(cached.as_str()));
    assert_eq!(checkout_ref, "origin/main");
    let notice = notice.unwrap();
    assert!(notice.contains("LOCAL-ONLY") && notice.contains("origin/main"), "{notice}");
    assert!(notice.contains(&cached), "{notice}");
    assert_eq!(full_sha(&repo, "main").as_deref(), Some(local.as_str()));
}

#[test]
fn dynamic_worker_spawn_base_uses_epic_or_trunk_not_current_head() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);

    Command::new("git")
        .args(["branch", "epic/current", "main"])
        .current_dir(&repo)
        .output()
        .unwrap();
    Command::new("git")
        .args(["checkout", "-q", "-b", "feature/supervisor-head"])
        .current_dir(&repo)
        .output()
        .unwrap();

    let config = WorktreeConfig {
        enabled: true,
        base_path: repo
            .join(".cas")
            .join("worktrees")
            .to_string_lossy()
            .to_string(),
        branch_prefix: "factory/".to_string(),
        auto_merge: false,
        cleanup_on_close: false,
        promote_entries_on_merge: false,
    };
    let manager = WorktreeManager::new(&repo, config).unwrap();
    assert_eq!(
        manager.git().current_branch().unwrap(),
        "feature/supervisor-head"
    );

    assert_eq!(
        worker_base_for_spawn(Some("epic/current"), &manager),
        "epic/current",
        "dynamic isolated workers should branch from the active epic branch"
    );
    assert_eq!(
        worker_base_for_spawn(None, &manager),
        "main",
        "without an active epic, dynamic isolated workers should branch from trunk, not supervisor HEAD"
    );
}

#[test]
fn daemon_started_before_nested_git_init_rechecks_repo_context_per_spawn() {
    let tmp = TempDir::new().unwrap();
    let parent = tmp.path().canonicalize().unwrap().join("parent");
    std::fs::create_dir(&parent).unwrap();
    init_repo(&parent);
    let project = parent.join("new-project");
    std::fs::create_dir(&project).unwrap();

    let manager = WorktreeManager::new(
        &project,
        WorktreeConfig {
            enabled: true,
            base_path: project.join(".cas/worktrees").to_string_lossy().to_string(),
            branch_prefix: "factory/".to_string(),
            auto_merge: false,
            cleanup_on_close: false,
            promote_entries_on_merge: false,
        },
    )
    .unwrap();
    assert_eq!(manager.repo_root(), parent.as_path());

    // Simulate `git init` after daemon construction. The next spawn must
    // not silently keep using the ancestor root cached at startup.
    init_repo(&project);
    let error = validate_live_spawn_repo_root(manager.repo_root(), &project)
        .expect_err("changed repository context must fail this spawn loudly");
    drop(error);
    // A session started without worktrees can provision isolation after
    // git init, without switching the shared checkout for each worker.
    let cas_dir = crate::store::init_cas_dir(&project).unwrap();
    let context = WorkerSpawnContext {
        worker_name: "late-isolation".into(), spawn_type: "named".into(),
        isolate: true, task_id: None, project_path: project.clone(), cas_dir,
        worktree_repo_root: None, worktree_root: None, epic_branch: None,
        current_epic_id: None, factory_session: None,
    };
    let prep = context.resolve().unwrap();
    assert_eq!(prep.worktree_info.as_ref().unwrap().repo_root, project);
    without_spawn_disk_floor(&project);
    let result = prep.run().unwrap();
    assert_ne!(result.cwd, project);
    crate::factory_isolation::verify_worker_worktree_binding("late-isolation", &result.cwd, None).unwrap();
}

#[test]
fn isolated_worker_spawn_contains_non_trunk_epic_tip() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);

    Command::new("git")
        .args(["checkout", "-q", "-b", "epic/stacked"])
        .current_dir(&repo)
        .output()
        .unwrap();
    std::fs::write(repo.join("stacked.txt"), "required epic content").unwrap();
    Command::new("git")
        .args(["add", "stacked.txt"])
        .current_dir(&repo)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "stacked epic tip"])
        .current_dir(&repo)
        .output()
        .unwrap();
    let epic_tip = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&repo)
        .output()
        .unwrap();
    let epic_tip = String::from_utf8(epic_tip.stdout).unwrap();
    Command::new("git")
        .args(["checkout", "-q", "main"])
        .current_dir(&repo)
        .output()
        .unwrap();

    let worktree_root = repo.join(".cas").join("worktrees");
    let manager = WorktreeManager::new(
        &repo,
        WorktreeConfig {
            enabled: true,
            base_path: worktree_root.to_string_lossy().to_string(),
            branch_prefix: "factory/".to_string(),
            auto_merge: false,
            cleanup_on_close: false,
            promote_entries_on_merge: false,
        },
    )
    .unwrap();
    let worker_base = worker_base_for_spawn(Some("epic/stacked"), &manager);
    assert!(worker_base_mismatch_notice(manager.repo_root(), &worker_base, "epic/stacked").is_none());

    let worker_path = worktree_root.join("stacked-worker");
    without_spawn_disk_floor(&repo);
    let result = WorkerSpawnPrep {
        worker_name: "stacked-worker".to_string(),
        worktree_info: Some(WorktreePrep {
            worktree_path: worker_path.clone(),
            branch_name: "factory/stacked-worker".to_string(),
            parent_branch: worker_base,
            base_ref: None,
            repo_root: repo.clone(),
            cas_dir: repo.join(".cas"),
        }),
        warnings: Vec::new(),
        base_provenance: None,
    }
    .run()
    .unwrap();

    let contains_epic_tip = Command::new("git")
        .args(["merge-base", "--is-ancestor", epic_tip.trim(), "HEAD"])
        .current_dir(result.cwd)
        .status()
        .unwrap();
    assert!(contains_epic_tip.success());
    assert!(worker_path.join("stacked.txt").is_file());
}

#[test]
fn worker_base_mismatch_is_loud_when_trunk_misses_epic_tip() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    Command::new("git")
        .args(["checkout", "-q", "-b", "epic/ahead"])
        .current_dir(&repo)
        .output()
        .unwrap();
    std::fs::write(repo.join("epic-only.txt"), "epic").unwrap();
    Command::new("git")
        .args(["add", "epic-only.txt"])
        .current_dir(&repo)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "epic only"])
        .current_dir(&repo)
        .output()
        .unwrap();

    let manager = WorktreeManager::new(
        &repo,
        WorktreeConfig {
            enabled: true,
            base_path: repo.join(".cas/worktrees").to_string_lossy().to_string(),
            branch_prefix: "factory/".to_string(),
            auto_merge: false,
            cleanup_on_close: false,
            promote_entries_on_merge: false,
        },
    )
    .unwrap();
    let notice = worker_base_mismatch_notice(manager.repo_root(), "main", "epic/ahead").unwrap();

    assert!(notice.contains("epic/ahead"));
}


#[test]
fn cancelled_spawn_preserves_a_reused_worktree() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);

    let mut manager = WorktreeManager::new(
        &repo,
        WorktreeConfig {
            enabled: true,
            base_path: repo
                .join(".cas")
                .join("worktrees")
                .to_string_lossy()
                .to_string(),
            branch_prefix: "factory/".to_string(),
            auto_merge: false,
            cleanup_on_close: false,
            promote_entries_on_merge: false,
        },
    )
    .unwrap();
    let worktree = manager.create_for_worker("reused-worker").unwrap();
    let worktree_path = worktree.path.clone();
    let branch = worktree.branch.clone();
    let mut result = WorkerSpawnResult {
        worker_name: "reused-worker".to_string(),
        cwd: worktree_path.clone(),
        cas_root: None,
        worktree: Some(worktree),
        worktree_created: false,
        target_seed: None,
        target_seed_warning: None,
    };

    assert!(
        !cleanup_cancelled_spawn_worktree_with_manager(Some(&mut manager), &mut result)
            .unwrap()
    );
    assert!(
        result.worktree.is_some(),
        "the reused worktree receipt must remain available to the caller"
    );
    assert!(
        worktree_path.exists(),
        "cancelling a spawn must preserve a reused worker's directory"
    );
    assert!(
        manager.git().branch_exists(&branch).unwrap(),
        "cancelling a spawn must preserve a reused worker's branch"
    );
}

#[test]
fn cancelled_spawn_without_a_worktree_receipt_is_a_no_op() {
    let mut result = WorkerSpawnResult {
        worker_name: "receiptless-worker".to_string(),
        cwd: std::path::PathBuf::from("/unused"),
        cas_root: None,
        worktree: None,
        worktree_created: true,
        target_seed: None,
        target_seed_warning: None,
    };

    assert!(
        !cleanup_cancelled_spawn_worktree_with_manager(None, &mut result).unwrap(),
        "a missing worktree receipt leaves nothing to clean up"
    );
}

#[test]
fn cancelled_created_worktree_without_manager_returns_an_error() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);

    let mut manager = WorktreeManager::new(
        &repo,
        WorktreeConfig {
            enabled: true,
            base_path: repo
                .join(".cas")
                .join("worktrees")
                .to_string_lossy()
                .to_string(),
            branch_prefix: "factory/".to_string(),
            auto_merge: false,
            cleanup_on_close: false,
            promote_entries_on_merge: false,
        },
    )
    .unwrap();
    let worktree = manager.create_for_worker("managerless-worker").unwrap();
    let worktree_path = worktree.path.clone();
    let mut result = WorkerSpawnResult {
        worker_name: "managerless-worker".to_string(),
        cwd: worktree_path.clone(),
        cas_root: None,
        worktree: Some(worktree),
        worktree_created: true,
        target_seed: None,
        target_seed_warning: None,
    };

    let error = cleanup_cancelled_spawn_worktree_with_manager(None, &mut result)
        .expect_err("a created worktree requires a manager for cleanup");

    assert!(
        worktree_path.exists(),
        "the error path must not delete the worktree behind the caller's back"
    );
}

// -----------------------------------------------------------------------
// cas-ecf7 (GH #118): stale spawn base detection
// -----------------------------------------------------------------------

fn commit(repo: &std::path::Path, file: &str, message: &str) {
    std::fs::write(repo.join(file), message).unwrap();
    Command::new("git")
        .args(["add", "."])
        .current_dir(repo)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", message])
        .current_dir(repo)
        .output()
        .unwrap();
}

fn head_sha(repo: &std::path::Path, reference: &str) -> String {
    let out = Command::new("git")
        .args(["rev-parse", reference])
        .current_dir(repo)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The reported incident, reproduced end to end on the provisioning path:
/// a focused epic branch cut from trunk before a release merge, trunk then
/// advanced, and three spawns produced worktrees 25 commits in the past
/// with nothing said about it.
#[test]
fn spawn_base_behind_trunk_is_reported_at_provisioning_time() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);

    // Epic branch cut here...
    Command::new("git")
        .args(["branch", "epic/burn-down", "main"])
        .current_dir(&repo)
        .output()
        .unwrap();
    // ...trunk then moves on (release merge + version bump).
    commit(&repo, "release.txt", "release v2.44.0");
    commit(&repo, "bump.txt", "version bump");

    let notice = stale_spawn_base_notice(&repo, "epic/burn-down", "main")
        .expect("a base two commits behind trunk must produce a notice");

    assert!(
        notice.contains("epic/burn-down"),
        "notice must name the stale base: {notice}"
    );

    assert!(
        !notice.contains("force=true"),
        "a spawn-time warning must not recommend destructively syncing workers it just made: {notice}"
    );
}

#[test]
fn cas_83f6_epic_base_refresh_uses_fresher_remote_parent_before_cutting_worker() {
    let tmp = TempDir::new().unwrap();
    let origin = tmp.path().join("origin");
    std::fs::create_dir(&origin).unwrap();
    init_repo(&origin);
    Command::new("git")
        .args(["branch", "epic/behind", "main"])
        .current_dir(&origin)
        .output()
        .unwrap();

    let repo = tmp.path().join("repo");
    Command::new("git")
        .args([
            "clone",
            "-q",
            origin.to_str().unwrap(),
            repo.to_str().unwrap(),
        ])
        .output()
        .expect("git clone");
    Command::new("git")
        .args(["config", "user.email", "test@cas.test"])
        .current_dir(&repo)
        .output()
        .unwrap();
    Command::new("git")
        .args(["config", "user.name", "Cassy Test"])
        .current_dir(&repo)
        .output()
        .unwrap();
    Command::new("git")
        .args(["branch", "epic/behind", "origin/epic/behind"])
        .current_dir(&repo)
        .output()
        .unwrap();

    commit(&origin, "parent-advance.txt", "parent advanced upstream");
    std::fs::create_dir_all(origin.join(".claude/workflows")).unwrap();
    commit(
        &origin,
        ".claude/workflows/current-support-playbook.md",
        "current support playbook",
    );
    let parent_tip = head_sha(&origin, "main");

    let notice = super::spawn_readiness_tests::prepare_recorded_lane(&repo, "epic/behind", "main")
        .expect("clean ancestry must be safe to fast-forward")
        .expect("the stale epic base must be refreshed");

    assert!(
        notice.contains("via 'origin/main'"),
        "the fetched parent must be the refresh source: {notice}"
    );

    assert_eq!(head_sha(&repo, "epic/behind"), parent_tip);
    assert_eq!(
        head_sha(&origin, "epic/behind"),
        parent_tip,
        "the refreshed epic ref must be published before worker provisioning"
    );
    assert_eq!(
        stale_spawn_base_notice(&repo, "epic/behind", "main"),
        None,
        "a refreshed epic base must no longer emit the stale-base warning"
    );

    let worker_path = repo.join(".cas/worktrees/refreshed-worker");
    without_spawn_disk_floor(&repo);
    WorkerSpawnPrep {
        worker_name: "refreshed-worker".to_string(),
        worktree_info: Some(WorktreePrep {
            worktree_path: worker_path.clone(),
            branch_name: "factory/refreshed-worker".to_string(),
            parent_branch: "epic/behind".to_string(),
            base_ref: None,
            repo_root: repo.clone(),
            cas_dir: repo.join(".cas"),
        }),
        warnings: Vec::new(),
        base_provenance: None,
    }
    .run()
    .expect("worker provisioning after the refresh");
    assert!(
        worker_path.join("parent-advance.txt").exists(),
        "the spawned worktree must include the parent branch advance"
    );
    assert_eq!(
        std::fs::read_to_string(
            worker_path.join(".claude/workflows/current-support-playbook.md"),
        )
        .unwrap(),
        "current support playbook",
        "a no-code worker must receive the current playbook from the refreshed parent"
    );
}

/// cas-93e8: spawn-time epic refresh must not promote a worker or operator
/// commit that exists only on the local parent branch. Origin is the
/// shared parent authority whenever that remote-tracking ref exists.
#[test]
fn epic_base_refresh_refuses_local_parent_ahead_of_origin_cas_93e8() {
    let tmp = TempDir::new().unwrap();
    let origin = tmp.path().join("origin");
    std::fs::create_dir(&origin).unwrap();
    init_repo(&origin);
    Command::new("git")
        .args(["branch", "epic/behind", "main"])
        .current_dir(&origin)
        .output()
        .unwrap();

    let repo = tmp.path().join("repo");
    Command::new("git")
        .args([
            "clone",
            "-q",
            origin.to_str().unwrap(),
            repo.to_str().unwrap(),
        ])
        .output()
        .expect("git clone");
    Command::new("git")
        .args(["config", "user.email", "test@cas.test"])
        .current_dir(&repo)
        .output()
        .unwrap();
    Command::new("git")
        .args(["config", "user.name", "Cassy Test"])
        .current_dir(&repo)
        .output()
        .unwrap();
    Command::new("git")
        .args(["branch", "epic/behind", "origin/epic/behind"])
        .current_dir(&repo)
        .output()
        .unwrap();

    let remote_parent_tip = head_sha(&origin, "main");
    commit(&repo, "operator-only.txt", "unpublished local parent work");
    let local_parent_tip = head_sha(&repo, "main");
    let epic_tip = head_sha(&repo, "epic/behind");
    assert_ne!(local_parent_tip, remote_parent_tip);

    let error = super::spawn_readiness_tests::prepare_recorded_lane(&repo, "epic/behind", "main")
        .expect_err("an unpublished local parent must refuse epic refresh");

    assert_eq!(head_sha(&repo, "epic/behind"), epic_tip);
    assert_eq!(head_sha(&origin, "epic/behind"), epic_tip);
}

#[test]
fn epic_base_refresh_without_origin_keeps_local_tip_and_cuts_worker_from_it() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    Command::new("git")
        .args(["branch", "epic/behind", "main"])
        .current_dir(&repo)
        .output()
        .unwrap();

    commit(&repo, "parent-advance.txt", "parent advanced locally");
    let parent_tip = head_sha(&repo, "main");

    let notice = super::spawn_readiness_tests::prepare_recorded_lane(&repo, "epic/behind", "main")
        .expect("a remote-less checkout can still refresh its local epic base")
        .expect("the local refresh must be reported");
    assert!(notice.contains("EPIC BASE FAST-FORWARDED (LOCAL):"), "{notice}");
    assert!(notice.contains("epic/behind"), "{notice}");
    assert!(notice.contains("main"), "{notice}");
    assert!(notice.contains("unpublished"), "{notice}");
    assert!(notice.contains("SPAWN BASE BEHIND: 'epic/behind' is 1 commit(s) behind main"), "{notice}");
    assert_eq!(head_sha(&repo, "epic/behind"), parent_tip);

    let worker_path = repo.join(".cas/worktrees/local-only-refreshed-worker");
    without_spawn_disk_floor(&repo);
    WorkerSpawnPrep {
        worker_name: "local-only-refreshed-worker".to_string(),
        worktree_info: Some(WorktreePrep {
            worktree_path: worker_path.clone(),
            branch_name: "factory/local-only-refreshed-worker".to_string(),
            parent_branch: "epic/behind".to_string(),
            base_ref: None,
            repo_root: repo.clone(),
            cas_dir: repo.join(".cas"),
        }),
        warnings: Vec::new(),
        base_provenance: None,
    }
    .run()
    .expect("worker provisioning must use the retained local refresh");
    assert!(
        worker_path.join("parent-advance.txt").exists(),
        "the worker must be cut from the refreshed local tip, not the stale base"
    );
}

#[test]
fn epic_base_refresh_realigns_a_linked_checkout_before_spawn() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    branch_at(&repo, "epic/behind", "main");

    let sibling = tmp.path().join("supervisor-merge");
    let added = Command::new("git")
        .args([
            "worktree",
            "add",
            "-q",
            sibling.to_str().unwrap(),
            "epic/behind",
        ])
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(
        added.status.success(),
        "{}",
        String::from_utf8_lossy(&added.stderr)
    );

    commit(&repo, "parent-advance.txt", "parent advanced locally");
    let parent_tip = head_sha(&repo, "main");
    let notice = super::spawn_readiness_tests::prepare_recorded_lane(&repo, "epic/behind", "main")
        .unwrap()
        .unwrap();

    assert!(notice.contains("EPIC BASE FAST-FORWARDED (LOCAL):"), "{notice}");
    assert_eq!(head_sha(&sibling, "HEAD"), parent_tip);
    assert!(sibling.join("parent-advance.txt").is_file());
    let status = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(&sibling)
        .output()
        .unwrap();
    assert!(status.status.success());
    assert!(status.stdout.is_empty(), "linked checkout was left dirty");
}

#[test]
fn work_target_spawn_uses_unpublished_refreshed_epic_tip_after_push_rejection_cas_5504() {

    let tmp = TempDir::new().unwrap();
    let origin = tmp.path().join("origin");
    std::fs::create_dir(&origin).unwrap();
    init_repo(&origin);
    Command::new("git")
        .args(["branch", "epic/behind", "main"])
        .current_dir(&origin)
        .output()
        .unwrap();
    let reject_hook = origin.join(".git/hooks/pre-receive");
    crate::test_paths::warm_stub(
        &reject_hook,
        "#!/bin/sh\necho push rejected by test hook >&2\nexit 1\n",
    );

    let repo = tmp.path().join("repo");
    Command::new("git")
        .args([
            "clone",
            "-q",
            origin.to_str().unwrap(),
            repo.to_str().unwrap(),
        ])
        .output()
        .expect("git clone");
    Command::new("git")
        .args(["config", "user.email", "test@cas.test"])
        .current_dir(&repo)
        .output()
        .unwrap();
    Command::new("git")
        .args(["config", "user.name", "Cassy Test"])
        .current_dir(&repo)
        .output()
        .unwrap();
    Command::new("git")
        .args(["branch", "epic/behind", "origin/epic/behind"])
        .current_dir(&repo)
        .output()
        .unwrap();

    let remote_epic_tip = head_sha(&origin, "epic/behind");
    commit(&origin, "parent-advance.txt", "parent advanced upstream");
    let parent_tip = head_sha(&origin, "main");

    let notice = super::spawn_readiness_tests::prepare_recorded_lane(&repo, "epic/behind", "main")
        .expect("a rejected publish must retain the safe local refresh")
        .expect("the unpublished refresh must be reported");
    assert!(notice.contains("UNPUBLISHED"), "{notice}");
    assert!(notice.contains("epic/behind"), "{notice}");
    assert!(notice.contains("main"), "{notice}");
    assert!(notice.contains("push rejected by test hook"), "{notice}");
    assert_eq!(head_sha(&repo, "epic/behind"), parent_tip);
    assert_eq!(
        head_sha(&origin, "epic/behind"),
        remote_epic_tip,
        "a rejected publication must leave only the remote ref stale"
    );

    let source = SpawnBaseSource::WorkTarget {
        task_id: "cas-5504".into(),
        owner: WorkTargetOwner::Task,
    };
    let (base_ref, freshness_notice, checkout_ref) =
        checkout_ref_for_spawn_base(&repo, "epic/behind", &source).unwrap();
    let base_ref = base_ref.expect("WorkTarget spawn must pin its checkout commit");
    assert_eq!(
        base_ref, parent_tip,
        "the fresh unpublished local tip must win"
    );
    assert_eq!(checkout_ref, "epic/behind", "origin/epic/behind is stale");
    assert!(
        freshness_notice.is_none(),
        "the preceding unpublished-refresh notice is the applicable disclosure: {freshness_notice:?}"
    );

    let worker_path = repo.join(".cas/worktrees/push-rejected-refreshed-worker");
    without_spawn_disk_floor(&repo);
    WorkerSpawnPrep {
        worker_name: "push-rejected-refreshed-worker".to_string(),
        worktree_info: Some(WorktreePrep {
            worktree_path: worker_path.clone(),
            branch_name: "factory/push-rejected-refreshed-worker".to_string(),
            parent_branch: "epic/behind".to_string(),
            base_ref: Some(base_ref),
            repo_root: repo.clone(),
            cas_dir: repo.join(".cas"),
        }),
        warnings: Vec::new(),
        base_provenance: None,
    }
    .run()
    .expect("worker provisioning must use the retained local refresh");
    assert!(
        worker_path.join("parent-advance.txt").exists(),
        "the worker must be cut from the refreshed local tip after a push rejection"
    );
}

/// GH #434 / spawn request 1191: a task-level WorkTarget can name an
/// outer epic branch directly. The resolved source is WorkTarget rather
/// than TaskEpic, so the outer epic must be found by its branch and
/// refreshed before cutting the worker.
#[test]
fn cas_b6f5_work_target_base_refreshes_outer_epic_and_pushes_before_cut() {
    let tmp = TempDir::new().unwrap();
    let origin = tmp.path().join("origin");
    std::fs::create_dir(&origin).unwrap();
    init_repo(&origin);
    Command::new("git")
        .args(["branch", "epic/outer", "main"])
        .current_dir(&origin)
        .output()
        .unwrap();

    let repo = tmp.path().join("repo");
    Command::new("git")
        .args([
            "clone",
            "-q",
            origin.to_str().unwrap(),
            repo.to_str().unwrap(),
        ])
        .output()
        .expect("git clone");
    Command::new("git")
        .args(["config", "user.email", "test@cas.test"])
        .current_dir(&repo)
        .output()
        .unwrap();
    Command::new("git")
        .args(["config", "user.name", "Cassy Test"])
        .current_dir(&repo)
        .output()
        .unwrap();
    Command::new("git")
        .args(["branch", "epic/outer", "origin/epic/outer"])
        .current_dir(&repo)
        .output()
        .unwrap();

    commit(&origin, "parent-advance.txt", "parent advanced upstream");
    let parent_tip = head_sha(&origin, "main");

    let cas_dir = crate::store::init_cas_dir(&repo).unwrap();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    let mut outer_epic = cas_types::Task::new("cas-outer".into(), "outer epic".into());
    outer_epic.task_type = cas_types::TaskType::Epic;
    outer_epic.branch = Some("epic/outer".into());
    outer_epic.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:test".into(),
        target_branch: "main".into(),
    });
    store.add(&outer_epic).unwrap();
    let mut child = cas_types::Task::new("cas-child".into(), "targeted child".into());
    child.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:test".into(),
        target_branch: "epic/outer".into(),
    });
    store.add(&child).unwrap();

    let task_base = task_epic_base(&cas_dir, &repo, "cas-child");
    let (base, source) = resolve_spawn_base(&task_base, None, "main");
    assert_eq!(base, "epic/outer");
    assert!(matches!(source, SpawnBaseSource::WorkTarget { .. }));
    std::fs::write(cas_dir.join("config.toml"), "[project]\ncanonical_id = \"test\"\n").unwrap();
    let prepared = super::spawn_readiness_tests::prepare_existing_task(&repo, &cas_dir, "cas-child")
        .expect("the strictly-behind outer epic must prepare through production");
    assert_eq!(prepared.worktree_info.as_ref().unwrap().parent_branch, "epic/outer");
    let notice = prepared.warnings.join("\n");

    assert_eq!(head_sha(&repo, "epic/outer"), parent_tip);
    assert_eq!(
        head_sha(&origin, "epic/outer"),
        parent_tip,
        "the remote epic ref must be refreshed before worker provisioning"
    );
    assert_eq!(
        stale_spawn_base_notice(&repo, "epic/outer", "main"),
        None,
        "a refreshed WorkTarget base must not emit the stale-base warning"
    );

    let worker_path = repo.join(".cas/worktrees/refreshed-outer-worker");
    without_spawn_disk_floor(&repo);
    WorkerSpawnPrep {
        worker_name: "refreshed-outer-worker".to_string(),
        worktree_info: Some(WorktreePrep {
            worktree_path: worker_path.clone(),
            branch_name: "factory/refreshed-outer-worker".to_string(),
            parent_branch: "epic/outer".to_string(),
            base_ref: None,
            repo_root: repo.clone(),
            cas_dir,
        }),
        warnings: Vec::new(),
        base_provenance: None,
    }
    .run()
    .expect("worker must be cut from the refreshed outer epic");
    assert!(
        worker_path.join("parent-advance.txt").is_file(),
        "the worker must start on the refreshed parent tip, not the stale epic tip"
    );
}

fn assert_conflicting_spawn_refs(refusal: &str, epic: &str) {
    let refs: Vec<_> = refusal.split('\'').skip(1).step_by(2).collect();
    assert!(refs.contains(&epic), "{refusal}");
    assert!(
        refs.iter().any(|reference| matches!(
            *reference,
            "main" | "origin/main" | "refs/remotes/origin/main"
        )),
        "{refusal}"
    );
}

#[test]
fn diverged_epic_base_refuses_refresh_without_moving_the_epic_ref() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);

    Command::new("git")
        .args(["checkout", "-q", "-b", "epic/diverged"])
        .current_dir(&repo)
        .output()
        .unwrap();
    // cas-7b3d1: a clean divergence is cut as-is; only a conflict refuses.
    commit(&repo, "shared.txt", "epic-only work");
    let epic_tip = head_sha(&repo, "epic/diverged");
    Command::new("git")
        .args(["checkout", "-q", "main"])
        .current_dir(&repo)
        .output()
        .unwrap();
    commit(&repo, "shared.txt", "parent-only work");

    let error = super::spawn_readiness_tests::prepare_recorded_lane(&repo, "epic/diverged", "main")
        .expect_err("conflicting epic/parent history cannot be fast-forwarded");

    let refusal = epic_base_refresh_refusal(&error);

    assert_conflicting_spawn_refs(&refusal, "epic/diverged");

    assert_eq!(
        head_sha(&repo, "epic/diverged"),
        epic_tip,
        "non-fast-forward parent histories must not overwrite epic work"
    );
    assert!(
        stale_spawn_base_notice(&repo, "epic/diverged", "main").is_some(),
        "the divergence remains explicitly diagnosable to the spawning caller"
    );
    let amended = Command::new("git").current_dir(&repo).args([
        "-c", "commit.gpgsign=false", "-c", "user.name=Cassy", "-c", "user.email=cassy@localhost",
        "commit", "--amend", "--reset-author", "-qm", "chore(cassy): reconcile managed project files",
    ]).output().unwrap();
    assert!(amended.status.success());
    let parent_tip = head_sha(&repo, "main");
    let error = super::spawn_readiness_tests::prepare_existing_task(&repo, &repo.join(".cas"), "cas-legacy-child")
        .err().expect("repair-only parent divergence still refuses").to_string();

    assert_eq!(head_sha(&repo, "epic/diverged"), epic_tip);
    assert_eq!(head_sha(&repo, "main"), parent_tip);

    // A published repair can be ahead of the local parent after rebase
    // merging. The real lane check chooses its remote-tracking parent.
    for args in [
        vec!["update-ref", "refs/remotes/origin/main", parent_tip.as_str()],
        vec!["reset", "--hard", "-q", "HEAD~1"],
    ] {
        assert!(Command::new("git").current_dir(&repo).args(args).status().unwrap().success());
    }
    let error = super::spawn_readiness_tests::prepare_existing_task(&repo, &repo.join(".cas"), "cas-legacy-child")
        .err().expect("remote-parent repair divergence still refuses").to_string();
    let cause = error.split("Cause:").nth(1).expect("Cassy-authored repair needs attribution");
    assert!(!cause.contains("local-only"), "published repair was mislabelled: {error}");
    assert!(cause.contains("not on") && cause.contains("epic/diverged"), "cause must identify the compared ref: {error}");
    assert_eq!(head_sha(&repo, "epic/diverged"), epic_tip);
    assert_eq!(head_sha(&repo, "origin/main"), parent_tip);
}

/// GH #584 / cas-a075: the production spawn-preparation seam must stop
/// before `WorkerSpawnPrep` can cut a no-code worker from a diverged epic.
#[test]
fn no_code_spawn_refuses_diverged_epic_before_worktree_cut_cas_a075() {
    for offline in [false, true] {
        super::spawn_readiness_tests::with_fixture(|fixture| {
            let tasks = open_task_store_cached(&fixture.root).unwrap();
            super::spawn_readiness_tests::git(
                &fixture.repo,
                &["branch", "-m", "epic/round2", "epic/diverged-support"],
            );
            let mut epic = tasks.get("cas-round2-epic").unwrap();
            epic.branch = Some("epic/diverged-support".into());
            tasks.update(&epic).unwrap();
            let mut child = tasks.get("cas-round2-child").unwrap();
            child.execution_note = Some("no-code".into());
            tasks.update(&child).unwrap();
            super::spawn_readiness_tests::git(
                &fixture.repo,
                &["checkout", "epic/diverged-support"],
            );
            super::spawn_readiness_tests::commit(&fixture.repo, "epic-only");
            // cas-7b3d1: only a conflicting divergence still refuses.
            std::fs::write(fixture.repo.join("initial"), "epic side").unwrap();
            super::spawn_readiness_tests::git(&fixture.repo, &["commit", "-am", "epic edit"]);
            let tip = super::spawn_readiness_tests::git(
                &fixture.repo,
                &["rev-parse", "epic/diverged-support"],
            );
            // A published lane remains protected even with no recorded
            // delivery: another clone can already depend on its graph.
            super::spawn_readiness_tests::git(&fixture.repo, &["push", "origin", "epic/diverged-support"]);
            super::spawn_readiness_tests::git(&fixture.repo, &["checkout", "main"]);
            std::fs::write(fixture.repo.join("initial"), "parent side").unwrap();
            super::spawn_readiness_tests::git(&fixture.repo, &["commit", "-am", "parent edit"]);
            fixture.advance_parent();
            if offline {
                fixture.offline();
            }
            let error = fixture
                .prepare()
                .err()
                .expect("diverged no-code epic must refuse")
                .to_string();

            assert_conflicting_spawn_refs(&error, "epic/diverged-support");
            assert_eq!(
                super::spawn_readiness_tests::git(
                    &fixture.repo,
                    &["rev-parse", "epic/diverged-support"]
                ),
                tip
            );
            assert!(!fixture.repo.join(".cas/worktrees/round2-worker").exists());
        });
    }
}

/// The base can also be stale against its OWN remote — the live checkout is
/// current, but the local branch the worktree is cut from was never
/// fast-forwarded after a fetch.
#[test]
fn spawn_base_behind_its_remote_tracking_branch_is_reported() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);

    let stale_local = head_sha(&repo, "HEAD");
    commit(&repo, "fetched.txt", "landed upstream");
    let fetched = head_sha(&repo, "HEAD");

    // origin/main knows about the newer commit; local main does not.
    Command::new("git")
        .args(["update-ref", "refs/remotes/origin/main", &fetched])
        .current_dir(&repo)
        .output()
        .unwrap();
    Command::new("git")
        .args(["update-ref", "refs/heads/main", &stale_local])
        .current_dir(&repo)
        .output()
        .unwrap();

    let notice = stale_spawn_base_notice(&repo, "main", "main")
        .expect("a base behind its own remote must produce a notice");
}

/// No warning when the base is current — the notice has to stay rare enough
/// to be worth reading.
#[test]
fn current_spawn_base_produces_no_notice() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    commit(&repo, "work.txt", "more work");
    Command::new("git")
        .args(["branch", "epic/fresh", "main"])
        .current_dir(&repo)
        .output()
        .unwrap();
    Command::new("git")
        .args([
            "update-ref",
            "refs/remotes/origin/main",
            &head_sha(&repo, "main"),
        ])
        .current_dir(&repo)
        .output()
        .unwrap();

    assert_eq!(
        stale_spawn_base_notice(&repo, "epic/fresh", "main"),
        None,
        "a base that already contains trunk and the remote must not warn"
    );
    assert_eq!(
        stale_spawn_base_notice(&repo, "main", "main"),
        None,
        "trunk level with its remote must not warn"
    );
}

/// cas-3afc (GH #299): a staging-based epic is legitimately ahead of an
/// older main after promotions. The declared target is already contained
/// in the epic, so main's unrelated history must not manufacture a stale
/// worker-base warning.
#[test]
fn staging_epic_superset_does_not_warn_against_unrelated_main_cas_3afc() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);

    Command::new("git")
        .args(["checkout", "-q", "-b", "staging"])
        .current_dir(&repo)
        .output()
        .unwrap();
    commit(&repo, "promoted.txt", "promotion already on staging");
    Command::new("git")
        .args(["checkout", "-q", "-b", "epic/staging-based"])
        .current_dir(&repo)
        .output()
        .unwrap();
    commit(&repo, "epic-only.txt", "epic addition");

    assert_eq!(
        stale_spawn_base_notice(&repo, "epic/staging-based", "staging"),
        None,
        "a base that already contains its declared target must stay silent"
    );

    // The factory must never consult the default `main` for this spawn;
    // only the epic's declared staging target is authoritative.
}

/// Missing comparison refs (no remote configured, trunk absent) are not
/// evidence of staleness — a fresh local-only repo must spawn silently.
#[test]
fn absent_comparison_refs_do_not_manufacture_a_warning() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    Command::new("git")
        .args(["branch", "epic/solo", "main"])
        .current_dir(&repo)
        .output()
        .unwrap();

    assert_eq!(
        stale_spawn_base_notice(&repo, "epic/solo", "trunk-that-does-not-exist"),
        None,
        "an unresolvable trunk ref must not be reported as staleness"
    );
}

/// A worker branched from a stale base really does end up missing the newer
/// commits — this is what the warning is protecting against, asserted on
/// the real `git worktree add` path rather than on the message text.
#[test]
fn worktree_cut_from_stale_base_lacks_trunk_commits() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    Command::new("git")
        .args(["branch", "epic/behind", "main"])
        .current_dir(&repo)
        .output()
        .unwrap();
    commit(&repo, "release.txt", "release only on trunk");

    let worktree_root = repo.join(".cas").join("worktrees");
    let worker_path = worktree_root.join("late-worker");
    without_spawn_disk_floor(&repo);
    WorkerSpawnPrep {
        worker_name: "late-worker".to_string(),
        worktree_info: Some(WorktreePrep {
            worktree_path: worker_path.clone(),
            branch_name: "factory/late-worker".to_string(),
            parent_branch: "epic/behind".to_string(),
            base_ref: None,
            repo_root: repo.clone(),
            cas_dir: repo.join(".cas"),
        }),
        warnings: Vec::new(),
        base_provenance: None,
    }
    .run()
    .expect("worktree creation from the stale base should still succeed");

    assert!(
        !worker_path.join("release.txt").exists(),
        "worker cut from a stale base must be missing trunk's newer commit — \
             this is exactly the silent failure the spawn warning exists to announce"
    );
    assert!(
        stale_spawn_base_notice(&repo, "epic/behind", "main").is_some(),
        "and provisioning must have had a warning to report for it"
    );
}
