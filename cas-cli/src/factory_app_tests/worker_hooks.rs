// Drives `cas_factory_runtime::factory::daemon::runtime::teams::worker_hooks` through hosts only this application installs.

use crate::ui::factory::daemon::runtime::teams::worker_hooks::tests::*;
use crate::ui::factory::daemon::runtime::teams::worker_hooks::*;
use crate::ui::factory::daemon::runtime::queue_and_events::subdir_test_hooks::subdir_hooks;
use crate::ui::factory::daemon::runtime::teams::TeamsManager;

#[test]
fn worker_pre_push_hook_routes_registered_supervisor_to_worker_publication() {
    use cas_store::{EventStore, SqliteEventStore};
    use cas_types::{Agent, AgentRole, EventType};

    if std::env::var_os("CAS_TEST_PUSH_REFUSAL_HOOK_CHILD").is_some() {
        subdir_hooks().execute_worker_hook("WorkerPushRejected").unwrap();
        std::process::exit(0);
    }
    let _home = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_repo_tmp, worker_tmp, remote_tmp, cas_root) = make_parked_delivery_push_fixture();
    let repo = worker_tmp.path().join("worker");
    let remote = remote_tmp.path().join("origin.git");
    let agents = crate::store::open_agent_store(cas_root.path()).unwrap();
    let events = SqliteEventStore::open(cas_root.path()).unwrap();
    let register = |name: &str, role| {
        let mut agent = Agent::new(format!("{name}-session"), name.into());
        agent.role = role;
        agents.register(&agent).unwrap();
        agent
    };
    let supervisor = register("proof-supervisor", AgentRole::Supervisor);
    let foreign_worker = register("foreign-worker", AgentRole::Worker);
    let owner = register("w", AgentRole::Worker);
    let bin = worker_tmp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let exe = std::env::current_exe().unwrap().to_string_lossy().replace('\'', "'\"'\"'");
    crate::test_paths::warm_stub(&bin.join("cas"), &format!(
        "#!/bin/sh\nif [ \"$1 $2\" = \"hook WorkerPushRejected\" ]; then\nCAS_TEST_PUSH_REFUSAL_HOOK_CHILD=1 exec '{exe}' --exact factory_app_tests::worker_hooks::worker_pre_push_hook_routes_registered_supervisor_to_worker_publication --nocapture\nfi\nexit 0\n"
    ));
    let path = std::env::join_paths(
        std::iter::once(bin)
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())),
    )
    .unwrap();
    let git = |dir: &std::path::Path, args: &[&str]| {
        let mut command = crate::bounded_process::Command::new("git");
        command
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null");
        command
    };
    let branch = "factory/w-cas-a0a0";
    assert!(git(&repo, &["branch", "-m", branch]).status().unwrap().success());
    assert!(git(&repo, &["status", "--porcelain"]).output().unwrap().stdout.is_empty());
    let push = |agent: &Agent, role_hint| {
        git(&repo, &["push", "origin", branch])
            .env("CAS_AGENT_NAME", &agent.name)
            .env("CAS_SESSION_ID", &agent.id)
            .env("CAS_AGENT_ROLE", role_hint)
            .env_remove("CAS_FACTORY_SESSION")
            .env("CAS_ROOT", cas_root.path())
            .env("PATH", &path)
            .output()
            .unwrap()
    };
    let remote_tip = || {
        git(&remote, &["rev-parse", "--verify", "-q", &format!("refs/heads/{branch}")])
            .output()
            .unwrap()
    };
    for caller in [&supervisor, &foreign_worker] {
        let refusal = push(caller, "supervisor");
        assert!(!refusal.status.success(), "{}", caller.name);
        assert!(String::from_utf8_lossy(&refusal.stderr).contains("[H-40]"));
        assert!(!remote_tip().status.success());
    }
    let blocked = events.list_by_type(EventType::WorkerPushBlocked, 10).unwrap();
    assert_eq!(blocked.len(), 1);
    assert_eq!(blocked[0].session_id.as_deref(), Some(foreign_worker.id.as_str()));

    let published = push(&owner, "worker");
    assert!(published.status.success(), "{}", String::from_utf8_lossy(&published.stderr));
    let local_tip = git(&repo, &["rev-parse", "HEAD"]).output().unwrap();
    assert_eq!(remote_tip().stdout, local_tip.stdout);
}

/// cas-ddde / GH #1894: ef33's checkpoint existed on origin before the
/// supervisor requested a rebase. Exercise Git, the installed hook and
/// the compiled CLI handler; a pushed commit-time anchor alone is not a park.
#[test]
fn worker_pre_push_hook_distinguishes_checkpoint_from_parked_cas_ddde() {
    if std::env::var_os("CAS_TEST_CHECKPOINT_HOOK_CHILD").is_some() {
        let result = subdir_hooks().execute_worker_hook("WorkerCheckpointPush");
        if let Err(error) = &result { eprintln!("{error:#}"); }
        std::process::exit(if result.is_ok() { 0 } else { 1 });
    }
    let _home = crate::test_env_guard::TestEnvGuard::temp_home();
    for (case, status, reviewed, foreign_owner, bound, stale_lease, allow) in [
        ("ef33 checkpoint", cas_types::TaskStatus::InProgress, 0, false, true, false, true),
        ("parked", cas_types::TaskStatus::AwaitingMerge, 0, false, true, false, false),
        ("reviewed in progress", cas_types::TaskStatus::InProgress, 1, false, true, false, false),
        ("submitted receipt", cas_types::TaskStatus::InProgress, 2, false, true, false, false),
        ("bound QA review", cas_types::TaskStatus::InProgress, 3, false, true, false, false),
        ("unrelated start", cas_types::TaskStatus::InProgress, 4, false, true, false, false),
        ("foreign task owner", cas_types::TaskStatus::InProgress, 0, true, true, false, false),
        ("missing start binding", cas_types::TaskStatus::InProgress, 0, false, false, false, false),
        ("stale lease", cas_types::TaskStatus::InProgress, 0, false, true, true, false),
        ("legacy review", cas_types::TaskStatus::InProgress, 6, false, true, false, false),
        ("timed out", cas_types::TaskStatus::InProgress, 7, false, true, false, true),
        ("renewed review", cas_types::TaskStatus::InProgress, 8, false, true, false, false),
        // cas-c730 / GH #1912: a parked delivery returned on a merge conflict, then restarted.
        ("conflict-returned delivery", cas_types::TaskStatus::AwaitingMerge, 5, false, true, false, false),
    ] {
        let (_repo_tmp, worker_tmp, remote_tmp, cas_root) = make_parked_delivery_push_fixture();
        let repo = worker_tmp.path().join("worker");
        let remote = remote_tmp.path().join("origin.git");
        let git = |dir: &std::path::Path, args: &[&str]| {
            let output = crate::bounded_process::Command::new("git").args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_SYSTEM", "/dev/null")
                .current_dir(dir).output().unwrap();
            assert!(output.status.success(), "{case}: git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
            String::from_utf8(output.stdout).unwrap().trim().to_string()
        };
        let branch = if case == "parked" { "factory/w-cas-ef33-diag" } else { "factory/w-cas-ef33" };
        git(&repo, &["branch", "-m", branch]);
        let checkpoint = git(&repo, &["rev-parse", "HEAD"]);
        let base = git(&repo, &["rev-parse", "HEAD^"]);
        let store = crate::store::open_task_store(cas_root.path()).unwrap();
        let mut task = cas_types::Task::new("cas-ef33".into(), "Checkpoint repair".into());
        task.status = status;
        task.assignee = Some(if foreign_owner { "other" } else { "w" }.into());
        task.deliverables.parked_branch = Some(branch.into());
        task.deliverables.factory_branch_anchor = Some(checkpoint.clone());
        if bound {
            task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
                assignee: task.assignee.clone().unwrap(), branch: branch.into(), base_sha: if reviewed == 4 { git(&repo, &["rev-parse", "origin/main"]) } else { base.clone() },
                work_target: cas_types::WorkTarget { repo_selector: "project:fixture".into(), target_branch: "main".into() },
            });
        }
        if reviewed == 1 { task.deliverables.review_envelope = Some("reviewed".into()); }
        task.pending_verification = reviewed == 6;
        store.add(&task).unwrap();
        if reviewed == 7 || reviewed == 8 {
            let root = cas_root.path();
            let now = chrono::Utc::now();
            cas_store::create_verification_dispatch(root, &task.id, "w", "sup", now).unwrap();
            cas_store::timeout_verification_dispatch(root, &task.id, now).unwrap().unwrap();
            if reviewed == 7 {
                // A timeout written by an older installation left its flag behind.
                task.pending_verification = true;
                store.update(&task).unwrap();
            } else {
                // A replacement is protected even if the separate flag write failed.
                cas_store::create_verification_dispatch(root, &task.id, "w", "sup", now + chrono::Duration::minutes(10)).unwrap();
            }
        }
        if reviewed == 2 || reviewed == 5 {
            let receipt = cas_store::build_worker_completion_receipt(&cas_types::WorkerCompletionReceiptInput {
                task_id: task.id.clone(), worker_agent_id: "w".into(), repo_selector: "project:fixture".into(),
                source_branch: branch.into(), commit_sha: checkpoint.clone(), merge_base_sha: base.clone(),
                target_branch: "main".into(), target_sha: git(&repo, &["rev-parse", "origin/main"]),
                proof_reference: "fixture".into(), scope_summary: "ef33 checkpoint".into(), artifact_path: None,
            }, "w", chrono::Utc::now());
            let state = if reviewed == 5 { cas_types::WorkerDeliveryState::AwaitingMerge } else { cas_types::WorkerDeliveryState::AwaitingVerification };
            cas_store::create_worker_delivery(cas_root.path(), &receipt, state, "w").unwrap();
        }
        if reviewed == 5 {
            cas_store::request_changes_for_parked_delivery(cas_root.path(), &task.id, "sup", "merge_conflicted").unwrap();
            let mut returned = store.get(&task.id).unwrap();
            assert_eq!(returned.status, cas_types::TaskStatus::Open);
            returned.status = cas_types::TaskStatus::InProgress;
            store.update(&returned).unwrap();
        }
        if reviewed == 3 {
            cas_store::open_qa_pass(cas_root.path(), &cas_store::NewQaPass {
                task_id: &task.id, implementer_agent_id: "w", branch, bound_head: &checkpoint,
                deadline_at: chrono::Utc::now() + chrono::Duration::hours(1), max_rounds: 3,
            }, chrono::Utc::now()).unwrap();
        }
        // Publish a per-task checkpoint, then bring in tonight's main sync.
        let bin = worker_tmp.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let exe = std::env::current_exe().unwrap().to_string_lossy().replace('\'', "'\"'\"'");
        crate::test_paths::warm_stub(&bin.join("cas"), &format!(
            "#!/bin/sh\nif [ \"$1 $2\" = \"hook WorkerCheckpointPush\" ]; then\nCAS_TEST_CHECKPOINT_HOOK_CHILD=1 exec '{exe}' --exact factory_app_tests::worker_hooks::worker_pre_push_hook_distinguishes_checkpoint_from_parked_cas_ddde --nocapture\nfi\nexit 0\n"
        ));
        let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()))).unwrap();
        let push = |args: &[&str]| crate::bounded_process::Command::new("git").args(args)
            .env("CAS_AGENT_NAME", "w").env("CAS_ROOT", cas_root.path()).env("PATH", &path)
            .env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env_remove("CAS_SESSION_ID").env_remove("CAS_FACTORY_SESSION")
            .current_dir(&repo).output().unwrap();
        assert!(push(&["push", "-q", "origin", branch]).status.success());
        // Only an unbound diagnostic branch may be deleted. Task-bound
        // checkpoints and parked/reviewed delivery refs keep their anchor.
        assert!(!push(&["push", "origin", "--delete", branch]).status.success());
        if case == "ef33 checkpoint" {
            let diagnostic = "factory/w-cas-ef33-diag";
            git(&repo, &["switch", "-c", diagnostic]);
            assert!(push(&["push", "origin", diagnostic]).status.success());
            let deleted = push(&["push", "origin", "--delete", diagnostic]);
            assert!(deleted.status.success(), "{}", String::from_utf8_lossy(&deleted.stderr));
            git(&repo, &["switch", branch]);
        }
        git(&repo, &["rebase", "-q", "origin/main"]);
        let rewritten = git(&repo, &["rev-parse", "HEAD"]);
        assert_ne!(checkpoint, rewritten);
        let lease = format!("--force-with-lease=refs/heads/{branch}:{}", if stale_lease { &base } else { &checkpoint });
        let result = push(&["push", &lease, "origin", branch]);
        assert_eq!(result.status.success(), allow, "{case}: {}", String::from_utf8_lossy(&result.stderr));
        assert_eq!(git(&remote, &["rev-parse", &format!("refs/heads/{branch}")]), if allow { rewritten } else { checkpoint });
    }
}

/// cas-c08d: the last release worker was refused committing on and
/// pushing its release/v<version> branch. Through Git, the installed H-39/H-40 hooks and
/// the compiled CLI handler: only the worker assigned the release cut may
/// use the one release branch release.sh recorded.
#[test]
fn worker_hooks_admit_only_the_release_cut_workers_recorded_branch_cas_c08d() {
    if std::env::var_os("CAS_TEST_RELEASE_CUT_HOOK_CHILD").is_some() {
        let result = subdir_hooks().execute_worker_hook("WorkerReleaseCut");
        if let Err(error) = &result { eprintln!("{error:#}"); }
        std::process::exit(if result.is_ok() { 0 } else { 1 });
    }
    let _home = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_repo_tmp, worker_tmp, remote_tmp, cas_root) = make_parked_delivery_push_fixture();
    let repo = worker_tmp.path().join("worker");
    let remote = remote_tmp.path().join("origin.git");
    let store = crate::store::open_task_store(cas_root.path()).unwrap();
    for (id, assignee, labels) in [("cas-c0de", "w", vec!["release-cut".to_string()]), ("cas-c0df", "x", vec![])] {
        let mut task = cas_types::Task::new(id.into(), "fixture".into());
        task.status = cas_types::TaskStatus::InProgress;
        task.assignee = Some(assignee.into());
        task.labels = labels;
        store.add(&task).unwrap();
    }
    let bin = worker_tmp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let exe = std::env::current_exe().unwrap().to_string_lossy().replace('\'', "'\"'\"'");
    crate::test_paths::warm_stub(&bin.join("cas"), &format!(
        "#!/bin/sh\nif [ \"$1 $2\" = \"hook WorkerReleaseCut\" ]; then\nCAS_TEST_RELEASE_CUT_HOOK_CHILD=1 exec '{exe}' --exact factory_app_tests::worker_hooks::worker_hooks_admit_only_the_release_cut_workers_recorded_branch_cas_c08d --nocapture\nfi\nexit 0\n"
    ));
    let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()))).unwrap();
    let git = |worker: &str, args: &[&str]| crate::bounded_process::Command::new("git").args(args)
        .env("CAS_AGENT_NAME", worker).env("CAS_ROOT", cas_root.path()).env("PATH", &path)
        .env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env_remove("CAS_SESSION_ID").env_remove("CAS_FACTORY_SESSION")
        .current_dir(&repo).output().unwrap();
    let record = git("w", &["rev-parse", "--path-format=absolute", "--git-path", "cas/release-branch"]);
    let record = std::path::PathBuf::from(String::from_utf8(record.stdout).unwrap().trim());
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    let release_branch = "release/v9.99.0";
    std::fs::write(&record, format!("{release_branch}\n")).unwrap();
    let hooks_dir =
        TeamsManager::run_git_path(&repo, &["rev-parse", "--git-path", "hooks"]).unwrap();
    let hook_path = hooks_dir.join("pre-commit");
    let stale_guard = format!(
        "#!/bin/sh\n# {}\n[ \"$(git symbolic-ref --short HEAD)\" = \"factory/$CAS_AGENT_NAME\" ]\n",
        TeamsManager::GUARD_MARKER
    );
    std::fs::write(&hook_path, &stale_guard).unwrap();
    TeamsManager::install_worker_pre_commit_hook(&repo).unwrap();
    assert!(
        git("w", &["switch", "-q", "-C", release_branch, "origin/main"])
            .status
            .success()
    );
    let commit = git("w", &["commit", "-q", "--allow-empty", "-m", "standalone guard"]);
    assert!(commit.status.success(), "{}", String::from_utf8_lossy(&commit.stderr));

    TeamsManager::write_guard_alongside(
        &hooks_dir,
        &hook_path,
        "#!/bin/sh\ntouch project-hook-ran\n",
    )
    .unwrap();
    std::fs::write(hooks_dir.join("pre-commit-cas-guard"), stale_guard).unwrap();
    TeamsManager::install_worker_pre_commit_hook(&repo).unwrap();
    for (case, worker, branch, allow) in [
        ("another worker", "x", release_branch, false),
        ("unrecorded release branch", "w", "release/v9.99.1", false),
        ("release-cut worker", "w", release_branch, true),
    ] {
        assert!(git(worker, &["switch", "-q", "-C", branch, "origin/main"]).status.success(), "{case}");
        std::fs::write(repo.join("release.txt"), case).unwrap();
        assert!(git(worker, &["add", "release.txt"]).status.success(), "{case}");
        let commit = git(worker, &["commit", "-q", "-m", case]);
        assert_eq!(commit.status.success(), allow, "{case}: {}", String::from_utf8_lossy(&commit.stderr));
        let push = git(worker, &["push", "-q", "origin", &format!("HEAD:refs/heads/{branch}")]);
        assert_eq!(push.status.success(), allow, "{case}: {}", String::from_utf8_lossy(&push.stderr));
        let published = crate::bounded_process::Command::new("git").args(["rev-parse", "--verify", "-q", &format!("refs/heads/{branch}")])
            .current_dir(&remote).output().unwrap();
        assert_eq!(published.status.success(), allow, "{case}");
    }
    assert!(repo.join("project-hook-ran").is_file());
    // The admitted release branch still cannot graft HEAD onto main.
    assert!(!git("w", &["push", "-q", "origin", "HEAD:refs/heads/main"]).status.success());
}
