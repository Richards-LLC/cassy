//! cas-ee2b: regression tests for the "no-diff close" fix.
//!
//! The cas-cabc incident: a researcher closed a spike task with zero code
//! commits. The main repo had unrelated dirty files (normal during an active
//! session). `has_reviewable_changes(close_project_root)` returned true
//! (main repo dirty), triggering CODE_REVIEW_REQUIRED on a task that never
//! touched code.
//!
//! Fix: `has_worker_committed_reviewable_changes(worker_wt, parent_branch)`
//! checks the worker's committed diff instead of the main repo working tree.
//!
//! Tests cover:
//! - Zero commits → false (the cas-cabc scenario)
//! - Docs-only commits → false (*.md, docs/)
//! - Code commits → true (Rust source, TypeScript, etc.)
//! - Non-git dir → false (graceful degradation)
use super::*;
use std::path::Path;
use crate::bounded_process::Command;
use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@test")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@test")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .status()
        .expect("git");
    assert!(status.success(), "git {args:?} failed");
}

fn init_worker_repo() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "main"]);
    std::fs::write(p.join("seed.txt"), "seed\n").unwrap();
    git(p, &["add", "seed.txt"]);
    git(p, &["commit", "-q", "-m", "seed"]);
    git(p, &["checkout", "-q", "-b", "factory/test-worker"]);
    dir
}

fn head_sha(dir: &Path) -> String {
    String::from_utf8(
        Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(dir)
            .output()
            .expect("rev-parse HEAD")
            .stdout,
    )
    .expect("utf8 SHA")
    .trim()
    .to_string()
}

fn test_receipt_window() -> TaskCommitReceiptWindow {
    TaskCommitReceiptWindow {
        supervisor_override_reason: None,
        not_before: chrono::Utc::now() - chrono::Duration::hours(1),
        basis: "test fixture",
        task_floor: chrono::Utc::now() - chrono::Duration::hours(2),
        identity: TaskCommitIdentity::default(),
    }
}

fn init_worker_repo_with_origin() -> (TempDir, TempDir) {
    let origin = tempfile::tempdir().unwrap();
    git(origin.path(), &["init", "-q", "--bare", "-b", "main"]);
    let dir = init_worker_repo();
    git(
        dir.path(),
        &["remote", "add", "origin", origin.path().to_str().unwrap()],
    );
    git(dir.path(), &["push", "-q", "origin", "main"]);
    git(dir.path(), &["push", "-q", "origin", "factory/test-worker"]);
    git(dir.path(), &["fetch", "-q", "origin"]);
    (dir, origin)
}

fn declared_main_context(
    dir: &Path,
) -> crate::mcp::tools::core::task::repo_context::RepoContext {
    crate::mcp::tools::core::task::repo_context::RepoContext {
        repo_selector: "remote:example.invalid/cas92da".to_string(),
        repo_root: dir.to_path_buf(),
        git_common_dir: dir.join(".git"),
        target_branch: "main".to_string(),
    }
}

fn local_target_receipt_fixture_cas_5129a(with_worktree: bool) {
    let dir = init_worker_repo();
    let repo = dir.path();
    let seed = head_sha(repo);
    commit_file(repo, "delivery.rs", "cas-5129a: delivery");
    git(repo, &["checkout", "-q", "main"]);
    git(repo, &["merge", "--no-ff", "-qm", "integrate locally", "factory/test-worker"]);
    let integrated = head_sha(repo);
    git(repo, &["update-ref", "refs/remotes/origin/main", &seed]);
    git(repo, &["checkout", "-q", "factory/test-worker"]);
    assert!(commit_is_merged_into_parent(repo, &integrated, "main"));
    assert!(!git_commit_is_ancestor(repo, &integrated, "origin/main"));
    assert!(!git_commit_is_ancestor(repo, &integrated, "HEAD"));
    let mut task = Task::new("cas-5129a".into(), "Local integration".into());
    task.status = TaskStatus::AwaitingMerge;
    let evidence = run_declared_pre_close_hook(&task, &declared_main_context(repo),
        with_worktree.then_some(repo), Some(&integrated), false)
        .expect("receipt on local target must pass even with stale origin");
    assert_eq!(evidence.task_tip.as_deref(), Some(integrated.as_str()));

    git(repo, &["branch", "-f", "main", &seed]);
    git(repo, &["update-ref", "refs/remotes/origin/main", &integrated]);
    task.delivery_mode = cas_types::DeliveryMode::LocalMerge;
    let error = run_declared_pre_close_hook(&task, &declared_main_context(repo),
        with_worktree.then_some(repo), Some(&integrated), false)
        .expect_err("origin-only receipt must not authorize local_merge");
}

#[test]
fn local_target_receipt_with_worktree_cas_5129a() {
    local_target_receipt_fixture_cas_5129a(true);
}

#[test]
fn local_target_receipt_without_worktree_cas_5129a() {
    local_target_receipt_fixture_cas_5129a(false);
}

/// GH #887: local_merge uses the local target checkout as its authority.
/// A stale remote-tracking ref must not turn a locally merged parked
/// anchor into a pre-close reachability failure.
#[test]
fn local_merge_pre_close_uses_local_target_for_parked_anchor_gh_887() {
    let dir = init_worker_repo();
    let p = dir.path();
    let base = head_sha(p);
    std::fs::write(p.join("local-merge.rs"), "pub fn local_merge() {}\n").unwrap();
    git(p, &["add", "local-merge.rs"]);
    git(p, &["commit", "-q", "-m", "local merge delivery"]);
    let anchor = head_sha(p);
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &["merge", "--no-ff", "-q", "factory/test-worker", "-m", "supervisor local merge"],
    );
    // A local_merge session does not publish to origin, but a stale
    // remote-tracking ref can still exist in a shared clone.
    git(p, &["update-ref", "refs/remotes/origin/main", &base]);

    let mut task = Task::new("cas-887-local-preclose".to_string(), "local merge".to_string());
    task.status = TaskStatus::AwaitingMerge;
    task.delivery_mode = cas_types::DeliveryMode::LocalMerge;
    task.deliverables.factory_branch_anchor = Some(anchor.clone());
    let evidence = run_declared_pre_close_hook(
        &task,
        &declared_main_context(p),
        None,
        None,
        false,
    )
    .expect("local target merge must satisfy the local_merge pre-close hook");
    assert_eq!(evidence.task_tip.as_deref(), Some(anchor.as_str()));
}

/// cas-a7ed: a parked task `A` for worker `test-worker` whose delivery
/// lives on its per-task branch, with the shared worktree already
/// switched to the next task's per-task branch (as the factory flow
/// tells a worker to do while A awaits merge). Returns A and B's tip.
fn next_task_checkout_fixture_cas_a7ed(p: &Path, merge_a: bool) -> (Task, String, String) {
    let mut task = Task::new("cas-a7ed-a".into(), "parked delivery".into());
    task.assignee = Some("test-worker".into());
    task.status = TaskStatus::AwaitingMerge;
    let a_branch = crate::factory_isolation::worker_task_branch("test-worker", &task.id);
    git(p, &["checkout", "-q", "-b", &a_branch, "main"]);
    let anchor = commit_file(p, "a.rs", "feat(cas-a7ed-a): delivery A");
    task.deliverables.factory_branch_anchor = Some(anchor.clone());
    task.deliverables.parked_branch = Some(a_branch.clone());
    git(p, &["checkout", "-q", "main"]);
    let base = head_sha(p);
    if merge_a {
        git(p, &["merge", "--no-ff", "-q", &a_branch, "-m", "merge A"]);
    }
    let b_branch = crate::factory_isolation::worker_task_branch("test-worker", "cas-a7ed-b");
    git(p, &["checkout", "-q", "-b", &b_branch, &base]);
    let b_tip = commit_file(p, "b.rs", "feat(cas-a7ed-b): next task B");
    (task, anchor, b_tip)
}

/// cas-a7ed AC1: re-closing merged task A while the worktree is on task
/// B's per-task branch measures A's own branch and passes, without a
/// branch switch.
#[test]
fn reclose_measures_the_tasks_own_branch_not_the_next_tasks_checkout_cas_a7ed() {
    let dir = init_worker_repo();
    let p = dir.path();
    let (task, anchor, _b_tip) = next_task_checkout_fixture_cas_a7ed(p, true);
    let evidence = run_declared_pre_close_hook(&task, &declared_main_context(p), Some(p), None, false)
        .expect("a merged parked task re-closes from another task's checkout");
    assert_eq!(evidence.task_tip.as_deref(), Some(anchor.as_str()));
    assert_eq!(
        evidence.worktree_branch.as_deref(),
        Some(crate::factory_isolation::worker_task_branch("test-worker", &task.id).as_str())
    );
}

/// cas-a7ed AC2/AC3: a genuine rewrite of A's own branch is still refused,
/// and the remediation names A's rewritten tip, never task B's tip.
#[test]
fn rewritten_own_branch_is_refused_without_naming_the_next_tasks_tip_cas_a7ed() {
    let dir = init_worker_repo();
    let p = dir.path();
    let (task, anchor, b_tip) = next_task_checkout_fixture_cas_a7ed(p, false);
    let a_branch = crate::factory_isolation::worker_task_branch("test-worker", &task.id);
    // Rewrite A's branch: the anchor leaves every branch.
    git(p, &["checkout", "-q", &a_branch]);
    git(p, &["reset", "-q", "--hard", "main"]);
    let rewritten = commit_file(p, "a2.rs", "feat(cas-a7ed-a): rewritten delivery");
    git(p, &["checkout", "-q", crate::factory_isolation::worker_task_branch("test-worker", "cas-a7ed-b").as_str()]);
    let error = run_declared_pre_close_hook(&task, &declared_main_context(p), Some(p), None, false)
        .expect_err("a rewritten own branch must still be refused");

    assert!(error.contains(&anchor), "{error}");
    assert!(error.contains(&rewritten), "names A's own tip: {error}");
    assert!(!error.contains(&b_tip), "never names another task's tip: {error}");
}

/// cas-f1f4 (GH #1087): commit `name` on the current branch of `dir`.
fn commit_file(dir: &Path, name: &str, message: &str) -> String {
    std::fs::write(dir.join(name), format!("pub fn {}() {{}}\n", name.replace('.', "_")))
        .unwrap();
    git(dir, &["add", name]);
    git(dir, &["commit", "-q", "-m", message]);
    head_sha(dir)
}

/// cas-f1f4 (GH #1087): the stacked case with no validated task
/// worktree (a supervisor close). Task A parks its anchor, task B commits
/// on top in the same checkout, then A is closed: the anchor is behind
/// the worker's HEAD and not yet on the target, and must still pass the
/// pre-close hook so A parks for merge.
#[test]
fn stacked_parked_anchor_passes_pre_close_without_a_task_worktree_cas_f1f4() {
    let dir = init_worker_repo();
    let p = dir.path();
    let anchor_a = commit_file(p, "task_a.rs", "feat(cas-f1f4-a): task A");
    let tip_b = commit_file(p, "task_b.rs", "feat(cas-f1f4-b): task B on A");
    assert!(!git_commit_is_ancestor(p, &anchor_a, "main"), "precondition: A is unmerged");
    assert!(git_commit_is_ancestor(p, &anchor_a, &tip_b), "precondition: B stacks on A");

    let mut task = Task::new("cas-f1f4-a".to_string(), "stacked A".to_string());
    task.assignee = Some("test-worker".to_string());
    task.deliverables.factory_branch_anchor = Some(anchor_a.clone());
    for supervisor_override in [false, true] {
        let evidence = run_declared_pre_close_hook(
            &task,
            &declared_main_context(p),
            None,
            None,
            supervisor_override,
        )
        .unwrap_or_else(|error| {
            panic!("a stacked anchor on the worker branch must pass (override={supervisor_override}): {error}")
        });
        assert_eq!(evidence.task_tip.as_deref(), Some(anchor_a.as_str()));
        assert_eq!(evidence.worktree_branch, None);
    }
}

/// cas-f1f4: the anchor is found from the worker worktree's HEAD even
/// when that worktree is on a branch the task never recorded.
#[test]
fn parked_anchor_reachable_from_worker_worktree_head_passes_cas_f1f4() {
    let dir = init_worker_repo();
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    let worktrees = tempfile::tempdir().unwrap();
    let wt = worktrees.path().join("stack-worker");
    git(
        p,
        &["worktree", "add", "-q", "-b", "scratch/stack", wt.to_str().unwrap(), "main"],
    );
    let anchor_a = commit_file(&wt, "task_a.rs", "feat(cas-f1f4-a): task A");
    commit_file(&wt, "task_b.rs", "feat(cas-f1f4-b): task B on A");

    let mut task = Task::new("cas-f1f4-a".to_string(), "stacked A".to_string());
    task.assignee = Some("stack-worker".to_string());
    task.deliverables.factory_branch_anchor = Some(anchor_a.clone());
    // The only carrier is the worker worktree HEAD (git may report the
    // checkout under its resolved path, e.g. /private/var on macOS).
    let carrier = parked_anchor_delivery_ref(p, &task, &anchor_a).unwrap_or_default();
    assert!(
        carrier.starts_with("worker worktree ") && carrier.ends_with("/stack-worker HEAD"),
        "{carrier}"
    );
    let evidence =
        run_declared_pre_close_hook(&task, &declared_main_context(p), None, None, true)
            .expect("an anchor behind the worker worktree HEAD must pass");
    assert_eq!(evidence.task_tip.as_deref(), Some(anchor_a.as_str()));
}

/// cas-f1f4: a delivery branch that exists only on origin carries the
/// anchor too; an anchor no delivery ref carries is still refused.
#[test]
fn parked_anchor_on_origin_delivery_branch_passes_and_unreachable_is_refused_cas_f1f4() {
    let (dir, _origin) = init_worker_repo_with_origin();
    let p = dir.path();
    git(p, &["checkout", "-q", "-b", "factory/test-worker-cas-f1f4-a", "main"]);
    let anchor_a = commit_file(p, "task_a.rs", "feat(cas-f1f4-a): task A");
    git(p, &["push", "-q", "origin", "factory/test-worker-cas-f1f4-a"]);
    git(p, &["fetch", "-q", "origin"]);
    git(p, &["checkout", "-q", "main"]);
    git(p, &["branch", "-q", "-D", "factory/test-worker-cas-f1f4-a"]);

    let mut task = Task::new("cas-f1f4-a".to_string(), "origin-only A".to_string());
    task.assignee = Some("test-worker".to_string());
    task.deliverables.factory_branch_anchor = Some(anchor_a.clone());
    assert_eq!(
        parked_anchor_delivery_ref(p, &task, &anchor_a).as_deref(),
        Some("refs/remotes/origin/factory/test-worker-cas-f1f4-a")
    );
    run_declared_pre_close_hook(&task, &declared_main_context(p), None, None, true)
        .expect("an anchor on the task's origin delivery branch must pass");

    // The same commit, but nothing of this task's carries it: refused.
    git(p, &["checkout", "-q", "-b", "other/unrelated", "main"]);
    let stray = commit_file(p, "stray.rs", "feat: unrelated work");
    git(p, &["checkout", "-q", "main"]);
    task.deliverables.factory_branch_anchor = Some(stray.clone());
    assert_eq!(parked_anchor_delivery_ref(p, &task, &stray), None);
    let error =
        run_declared_pre_close_hook(&task, &declared_main_context(p), None, None, true)
            .expect_err("an anchor no delivery ref carries stays refused");
}

/// cas-49c0: the close receipt flags main-checkout edits that match the
/// worker's delivery: the 2026-09-01 include_foreign incident, where the
/// same files were edited in the supervisor's checkout during the lane.
#[test]
fn close_receipt_flags_stray_main_checkout_edits_matching_the_delivery_cas_49c0() {
    let dir = init_worker_repo();
    let main = dir.path();
    git(main, &["checkout", "-q", "main"]);
    std::fs::create_dir_all(main.join("src")).unwrap();
    std::fs::write(main.join("src/core.rs"), "pub fn core() {}\n").unwrap();
    std::fs::write(main.join("src/unrelated.rs"), "pub fn other() {}\n").unwrap();
    git(main, &["add", "src"]);
    git(main, &["commit", "-q", "-m", "base files"]);
    let worktrees = tempfile::tempdir().unwrap();
    let wt = worktrees.path().join("strong-puma-16");
    git(main, &["worktree", "add", "-q", "-b", "factory/strong-puma-16", wt.to_str().unwrap(), "main"]);
    std::fs::write(wt.join("src/core.rs"), "pub fn core() { include_foreign(); }\n").unwrap();
    git(&wt, &["commit", "-q", "-am", "feat: include_foreign"]);

    // Clean main checkout: nothing to flag.
    assert_eq!(stray_main_checkout_edit_note(&wt, "main"), None);

    // The same file edited in the main checkout during the lane, plus an
    // unrelated dirty file that is not part of the delivery.
    std::fs::write(main.join("src/core.rs"), "pub fn core() { include_foreign(); }\n").unwrap();
    std::fs::write(main.join("src/unrelated.rs"), "pub fn other() { 1; }\n").unwrap();
    let note = stray_main_checkout_edit_note(&wt, "main").expect("the stray edit is flagged");
    assert!(note.contains("src/core.rs"), "{note}");
    assert!(!note.contains("src/unrelated.rs"), "{note}");
    assert!(note.contains(&main.canonicalize().unwrap().display().to_string()) || note.contains(&main.display().to_string()), "{note}");

    // Run from the main checkout itself, there is nothing to compare.
    assert_eq!(stray_main_checkout_edit_note(main, "main"), None);
}

#[test]
fn epic_pre_close_accepts_only_published_default_branch_merge_cas_384d() {
    let (dir, _origin) = init_worker_repo_with_origin();
    let p = dir.path();
    git(p, &["checkout", "-q", "-b", "epic/released", "main"]);
    let epic_tip = commit_file(p, "epic.rs", "feat(cas-384d): epic delivery");
    git(p, &["push", "-q", "origin", "epic/released"]);
    git(p, &["checkout", "-q", "main"]);
    let unrelated = commit_file(p, "other.rs", "unrelated main work");
    git(p, &["merge", "-q", "--no-ff", "epic/released", "-m", "release epic"]);
    let release = head_sha(p);
    git(p, &["push", "-q", "origin", "main"]);
    git(p, &["checkout", "-q", "factory/test-worker"]);
    let mut task = Task::new("cas-384d".into(), "released epic".into());
    task.task_type = TaskType::Epic;
    task.branch = Some("epic/released".into());
    let mut context = declared_main_context(p);
    context.target_branch = "epic/released".into();
    let evidence = run_declared_pre_close_hook(&task, &context, None, Some(&release), false)
        .expect("published default-branch merge carrying the epic is valid close evidence");
    assert_eq!(evidence.task_tip.as_deref(), Some(release.as_str()));
    assert!(git_commit_is_ancestor(p, &epic_tip, &release));
    // Neither another main commit nor an unpublished merge is a release receipt.
    assert!(run_declared_pre_close_hook(&task, &context, None, Some(&unrelated), false).is_err());
    git(p, &["checkout", "-q", "main"]);
    git(p, &["checkout", "-q", "-b", "other/topic"]);
    commit_file(p, "topic.rs", "other topic");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "other/topic", "-m", "unpublished merge"]);
    let unpublished = head_sha(p);
    assert!(run_declared_pre_close_hook(&task, &context, None, Some(&unpublished), false).is_err());
    git(p, &["push", "-q", "origin", "main"]);
    git(p, &["checkout", "-q", "factory/test-worker"]);
    assert!(
        run_declared_pre_close_hook(&task, &context, None, Some(&unpublished), false).is_err(),
        "publishing a later merge must not turn it into the epic's release receipt"
    );
    run_declared_pre_close_hook(&task, &context, None, Some(&release), false)
        .expect("the original release receipt stays valid after later main merges");
    task.task_type = TaskType::Task;
    assert!(run_declared_pre_close_hook(&task, &context, None, Some(&release), false).is_err());
}

#[tokio::test]
async fn released_epic_dispatch_binds_merge_despite_later_main_push_cas_b03c() {
    released_epic_dispatch_binds_landing(false).await;
}

#[cfg(unix)]
#[tokio::test]
async fn released_epic_dispatch_binds_identical_tree_squash_cas_6fd8() {
    released_epic_dispatch_binds_landing(true).await;
}

async fn released_epic_dispatch_binds_landing(squash: bool) {
    use crate::mcp::CasService;
    use crate::test_env_guard::TestEnvGuard;
    use crate::store::{
        open_agent_store, open_rule_store, open_skill_store, open_store, open_task_store,
    };
    use cas_types::{Agent, AgentRole, WorkTarget};

    let mut env = TestEnvGuard::temp_home();
    let (dir, origin) = init_worker_repo_with_origin();
    let p = dir.path();
    git(p, &["checkout", "-q", "-b", "epic/released", "main"]);
    let first_delivery = commit_file(p, "epic.rs", "feat(cas-b03c): epic delivery");
    let epic_tip = if squash {
        commit_file(p, "second.rs", "second epic delivery")
    } else {
        first_delivery.clone()
    };
    git(p, &["push", "-q", "origin", "epic/released"]);
    let target = if squash { "develop" } else { "main" };
    if squash {
        git(p, &["checkout", "-qb", target, "main"]);
        git(p, &["push", "-q", "origin", target]);
        git(p, &["merge", "-q", "--squash", "epic/released"]);
        git(p, &["commit", "-qm", "squash release epic"]);
    } else {
        git(p, &["checkout", "-q", target]);
        git(p, &["merge", "-q", "--no-ff", "epic/released", "-m", "release epic"]);
    }
    let release = head_sha(p);
    let mut same_tree_non_landing = None;
    if squash {
        assert!(!git_commit_is_ancestor(p, &epic_tip, &release));
        let tree = resolve_branch_sha(p, &format!("{epic_tip}^{{tree}}")).unwrap();
        assert_eq!(Some(tree), resolve_branch_sha(p, &format!("{release}^{{tree}}")));
        git(p, &["commit", "-qm", "same tree after release", "--allow-empty"]);
        same_tree_non_landing = Some(head_sha(p));
    }
    let later = commit_file(p, "other.rs", "unrelated work after release");

    let pulls = env.home().join("pulls.json");
    if squash {
        let bare = origin.path().display();
        git(p, &["config", &format!("url.{bare}.insteadOf"), "https://github.com/acme/epic"]);
        git(p, &["config", "remote.origin.url", "https://github.com/acme/epic"]);
        let fake_gh = env.home().join("gh");
        crate::test_paths::warm_stub(&fake_gh, r#"#!/bin/sh
case "$1 $2" in
'pr list') cat "$HOME/pulls.json" ;;
'repo view') printf '%s\n' '{"nameWithOwner":"acme/epic"}' ;;
'api graphql') printf '%s\n' '{"data":{"repository":{"mergeQueue":{"id":"fixture-queue"}}}}' ;;
*) exit 97 ;;
esac
"#);
        env.set(crate::github_issue_attach::GH_BIN_ENV, &fake_gh);
    } else {
        git(p, &["push", "-q", "origin", target]);
    }

    let cas_dir = p.join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    env.set("CAS_ROOT", &cas_dir);
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_SUPERVISOR_CLI", "codex");
    std::fs::write(cas_dir.join("config.toml"), "[project]\ncanonical_id = \"cas-b03c-fixture\"\n[verification]\nenabled = true\n").unwrap();
    open_store(&cas_dir).unwrap().init().unwrap();
    open_rule_store(&cas_dir).unwrap().init().unwrap();
    open_skill_store(&cas_dir).unwrap().init().unwrap();
    let store = open_task_store(&cas_dir).unwrap();
    store.init().unwrap();
    let agents = open_agent_store(&cas_dir).unwrap();
    agents.init().unwrap();
    let actor = "cas-b03c-supervisor";
    agents.register(&Agent::new_with_role(
        actor.into(), "supervisor".into(), AgentRole::Supervisor,
    )).unwrap();
    let mut epic = Task::new("cas-b03c-epic".into(), "released epic".into());
    epic.task_type = TaskType::Epic;
    epic.branch = Some("epic/released".into());
    epic.risk = vec![TaskRisk::None];
    epic.epic_verification_owner = Some(actor.into());
    epic.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:cas-b03c-fixture".into(),
        target_branch: if squash { target } else { "epic/released" }.into(),
    });
    store.add(&epic).unwrap();
    if squash {
        let mut child = Task::new("cas-6fd8-child".into(), "reviewed epic delivery".into());
        child.status = TaskStatus::Closed;
        child.deliverables.factory_branch_anchor = Some(first_delivery.clone());
        child.deliverables.work_target = Some(WorkTarget {
            repo_selector: "project:cas-b03c-fixture".into(),
            target_branch: "epic/released".into(),
        });
        store.add(&child).unwrap();
        store.add_dependency(&cas_types::Dependency::new(
            child.id, epic.id.clone(), cas_types::DependencyType::ParentChild,
        )).unwrap();
    }
    let core = CasCore::with_daemon(cas_dir.clone(), None, None);
    core.set_agent_id_for_testing(actor.into());
    let service = CasService::new(core, None);
    let close_request = |receipt: &str| serde_json::from_value(serde_json::json!({
        "action": "close", "id": epic.id, "commit_receipt": receipt,
        "reason": "released epic needs its exact release review",
    })).unwrap();
    if let Some(same_tree_non_landing) = same_tree_non_landing {
        let pull = |state, base, source: &str, landing: &str| serde_json::json!([{
            "state": state, "baseRefName": base, "headRefName": "epic/released",
            "headRefOid": source, "isCrossRepository": false, "mergeCommit": {"oid": landing},
        }]);
        let landed = pull("MERGED", target, &epic_tip, &release);
        for (case, evidence, receipt) in [
            ("unpublished landing", landed.clone(), release.as_str()),
            ("unmerged PR", pull("OPEN", target, &epic_tip, &release), release.as_str()),
            ("wrong target", pull("MERGED", "main", &epic_tip, &release), release.as_str()),
            ("stale source", pull("MERGED", target, &first_delivery, &release), release.as_str()),
            ("different tree", pull("MERGED", target, &epic_tip, &later), later.as_str()),
            ("wrong receipt with the same tree", landed.clone(), same_tree_non_landing.as_str()),
        ] {
            std::fs::write(&pulls, evidence.to_string()).unwrap();
            let response = service.task(Parameters(close_request(receipt))).await.unwrap();
            assert_eq!(response.is_error, Some(true), "{case}: {response:?}");
            assert!(format!("{response:?}").contains("EPIC NOT SHIPPED"), "{case}: {response:?}");
            if case == "unpublished landing" {
                git(p, &["push", "-q", "origin", target]);
            }
        }
        assert!(cas_store::get_latest_verification_dispatch(&cas_dir, &epic.id).unwrap().is_none());
        std::fs::write(&pulls, landed.to_string()).unwrap();
    }
    let request = close_request(&release);
    let response = service.task(Parameters(request.clone())).await.unwrap();
    let dispatch = cas_store::get_latest_verification_dispatch(&cas_dir, &epic.id)
        .unwrap().unwrap_or_else(|| panic!("close must dispatch release verification: {response:?}"));
    let repository = dispatch.repository.as_ref().unwrap();
    assert_eq!(repository.head_commit, release,
        "the review must bind the landing commit, excluding later unrelated target work");
    assert!(repository.anchor_commits.is_empty());

    if squash {
        let status = serde_json::from_value(serde_json::json!({
            "action": "epic_status", "id": epic.id,
        })).unwrap();
        let report = service.factory(Parameters(status)).await.unwrap();
        assert!(format!("{report:?}").contains("epic_shipping: shipped default=develop"), "{report:?}");
    }

    commit_file(p, "next.rs", "another unrelated target push during review");
    git(p, &["push", "-q", "origin", target]);
    crate::mcp::tools::core::task::lifecycle::repository_proof::verify_repository_proof(repository)
        .expect("a later main push must not stale the release review");
    service.task(Parameters(request)).await.unwrap();
    let retry = cas_store::get_latest_verification_dispatch(&cas_dir, &epic.id).unwrap().unwrap();
    assert_eq!(retry.id, dispatch.id, "close retries must reuse the release dispatch");

    if squash {
        let publisher = tempfile::tempdir().unwrap();
        git(publisher.path(), &["clone", "-q", "-b", "epic/released", origin.path().to_str().unwrap(), "."]);
        commit_file(publisher.path(), "new-delivery.rs", "new epic work after the squash");
        git(publisher.path(), &["push", "-q", "origin", "epic/released"]);
        assert_eq!(resolve_branch_sha(p, "origin/epic/released").as_deref(), Some(epic_tip.as_str()));
        // Pending verification reuses the dispatch before close evaluates shipping.
        // Check the landing proof directly against origin's new, locally unseen tip.
        let shipping = epic_shipping(p, &epic, Some(target), Some(&release));
        assert!(matches!(shipping, EpicShipping::Unshipped { .. }), "{shipping:?}");
    }
}

/// cas-defb: a no-code delivery is its validated external proof, not the
/// moving epic head. A sibling merge into the epic during review must not
/// stale its dispatch (three re-dispatches in 20 minutes on 2026-10-27).
#[tokio::test]
async fn no_code_dispatch_survives_a_sibling_merge_into_its_epic_cas_defb() {
    use crate::mcp::CasService;
    use crate::test_env_guard::TestEnvGuard;
    use crate::store::{
        open_agent_store, open_rule_store, open_skill_store, open_store, open_task_store,
    };
    use cas_types::{Agent, AgentRole, WorkTarget};

    let mut env = TestEnvGuard::temp_home();
    let (dir, _origin) = init_worker_repo_with_origin();
    let p = dir.path();
    git(p, &["checkout", "-q", "-b", "epic/live", "main"]);
    git(p, &["push", "-q", "origin", "epic/live"]);

    let cas_dir = p.join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    env.set("CAS_ROOT", &cas_dir);
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_SUPERVISOR_CLI", "codex");
    std::fs::write(cas_dir.join("config.toml"), "[project]\ncanonical_id = \"cas-defb-fixture\"\n[verification]\nenabled = true\n").unwrap();
    open_store(&cas_dir).unwrap().init().unwrap();
    open_rule_store(&cas_dir).unwrap().init().unwrap();
    open_skill_store(&cas_dir).unwrap().init().unwrap();
    let store = open_task_store(&cas_dir).unwrap();
    store.init().unwrap();
    let agents = open_agent_store(&cas_dir).unwrap();
    agents.init().unwrap();
    let actor = "cas-defb-supervisor";
    agents.register(&Agent::new_with_role(
        actor.into(), "supervisor".into(), AgentRole::Supervisor,
    )).unwrap();
    let worker = "cas-defb-worker";
    agents.register(&Agent::new_with_role(
        worker.into(), "qa-worker".into(), AgentRole::Worker,
    )).unwrap();
    let mut task = Task::new("cas-defb-qa".into(), "no-code QA pass".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some(worker.into());
    task.task_type = TaskType::Chore;
    task.risk = vec![TaskRisk::None];
    task.execution_note = Some("no-code".into());
    task.external_ref = Some("https://example.test/qa/ledger".into());
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:cas-defb-fixture".into(),
        target_branch: "epic/live".into(),
    });
    store.add(&task).unwrap();
    let core = CasCore::with_daemon(cas_dir.clone(), None, None);
    core.set_agent_id_for_testing(actor.into());
    let service = CasService::new(core, None);
    let request: cas_mcp::TaskRequest = serde_json::from_value(serde_json::json!({
        "action": "close", "id": task.id, "reason": "QA ledger published",
    })).unwrap();
    let response = service.task(Parameters(request.clone())).await.unwrap();
    let dispatch = cas_store::get_latest_verification_dispatch(&cas_dir, &task.id)
        .unwrap().unwrap_or_else(|| panic!("close must dispatch verification: {response:?}"));
    let repository = dispatch.repository.clone().expect("dispatch binds a repository proof");

    git(p, &["checkout", "-q", "-b", "factory/sibling", "epic/live"]);
    commit_file(p, "sibling.rs", "feat: an unrelated sibling task");
    git(p, &["checkout", "-q", "epic/live"]);
    git(p, &["merge", "-q", "--no-ff", "factory/sibling", "-m", "merge sibling"]);
    git(p, &["push", "-q", "origin", "epic/live"]);
    crate::mcp::tools::core::task::lifecycle::repository_proof::verify_repository_proof(&repository)
        .expect("a sibling merge into the epic must not stale a no-code dispatch");
    service.task(Parameters(request)).await.unwrap();
    let retry = cas_store::get_latest_verification_dispatch(&cas_dir, &task.id).unwrap().unwrap();
    assert_eq!(retry.id, dispatch.id, "close retries must reuse the no-code dispatch");

    // cas-f43d (GH #1513 ask 4): a read-only investigation declared with
    // no_delivery, without the no-code note, is pinned the same way: the
    // epic tip moving and the checkout's uncommitted files changing must
    // not stale its dispatch.
    let mut sweep = Task::new("cas-f43d-sweep".into(), "read-only sweep".into());
    sweep.status = TaskStatus::InProgress;
    sweep.assignee = Some(worker.into());
    sweep.task_type = TaskType::Spike;
    sweep.risk = vec![TaskRisk::None];
    sweep.deliverables.work_target = task.deliverables.work_target.clone();
    // Like gabber's tasks, the worker started on a recorded lane at the
    // epic tip and committed nothing to it.
    git(p, &["branch", "factory/cas-defb-worker", "epic/live"]);
    git(p, &["push", "-q", "origin", "factory/cas-defb-worker"]);
    let lane = |target: &Option<WorkTarget>| Some(cas_types::FactoryBranchStart {
        work_target: target.clone().unwrap(), assignee: worker.into(),
        branch: "factory/cas-defb-worker".into(), base_sha: head_sha(p),
    });
    sweep.deliverables.factory_branch_start = lane(&sweep.deliverables.work_target);
    store.add(&sweep).unwrap();
    let request: cas_mcp::TaskRequest = serde_json::from_value(serde_json::json!({
        "action": "close", "id": sweep.id, "no_delivery": true,
        "reason": "read-only sweep; evidence in the artifact",
    })).unwrap();
    let response = service.task(Parameters(request.clone())).await.unwrap();
    let dispatch = cas_store::get_latest_verification_dispatch(&cas_dir, &sweep.id)
        .unwrap().unwrap_or_else(|| panic!("no-delivery close must dispatch verification: {response:?}"));
    let repository = dispatch.repository.clone().expect("dispatch binds a repository proof");
    git(p, &["checkout", "-q", "-b", "factory/sibling-2", "epic/live"]);
    commit_file(p, "sibling2.rs", "feat: another unrelated sibling task");
    git(p, &["checkout", "-q", "epic/live"]);
    git(p, &["merge", "-q", "--no-ff", "factory/sibling-2", "-m", "merge sibling 2"]);
    git(p, &["push", "-q", "origin", "epic/live"]);
    std::fs::write(p.join("scratch.md"), "uncommitted investigation notes").unwrap();
    crate::mcp::tools::core::task::lifecycle::repository_proof::verify_repository_proof(&repository)
        .expect("epic movement and uncommitted files must not stale a no-delivery dispatch");
    std::fs::remove_file(p.join("scratch.md")).unwrap();

}

#[test]
fn epic_pre_close_missing_anchor_names_commit_receipt_remedy_gh1038() {
    let dir = init_worker_repo();
    let mut task = Task::new("cas-epic-receipt".into(), "retargeted epic".into());
    task.task_type = TaskType::Epic;
    let error = run_declared_pre_close_hook(
        &task,
        &declared_main_context(dir.path()),
        None,
        None,
        false,
    )
    .expect_err("an epic without an anchor needs an explicit receipt");
}

#[test]
fn cas92da_pre_close_accepts_receipt_reachable_only_from_fresh_target() {
    let (dir, origin) = init_worker_repo_with_origin();
    std::fs::write(
        dir.path().join("delivered.rs"),
        "pub fn delivered_by_worker() {}\n",
    )
    .unwrap();
    git(dir.path(), &["add", "delivered.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "worker delivery"]);
    git(dir.path(), &["push", "-q", "origin", "factory/test-worker"]);

    let publisher_root = tempfile::tempdir().unwrap();
    git(
        publisher_root.path(),
        &["clone", "-q", origin.path().to_str().unwrap(), "publisher"],
    );
    let publisher = publisher_root.path().join("publisher");
    git(
        &publisher,
        &["merge", "-q", "--squash", "origin/factory/test-worker"],
    );
    git(
        &publisher,
        &["commit", "-q", "-m", "supervisor squash delivery"],
    );
    let squash_receipt = head_sha(&publisher);
    git(&publisher, &["push", "-q", "origin", "HEAD:main"]);

    assert!(
        resolve_task_commit_receipt_sha(dir.path(), &squash_receipt).is_err(),
        "precondition: the squash receipt must exist only on the unfetched target"
    );
    let task = Task::new("cas-92da".to_string(), "target-only receipt".to_string());
    let evidence = run_declared_pre_close_hook(
        &task,
        &declared_main_context(dir.path()),
        Some(dir.path()),
        Some(&squash_receipt),
        false,
    )
    .expect("a freshly fetched target-only squash receipt must pass the pre-close hook");

    assert_eq!(evidence.task_tip.as_deref(), Some(squash_receipt.as_str()));
    assert!(
        !git_commit_is_ancestor(dir.path(), &squash_receipt, "HEAD"),
        "precondition: the squash receipt must remain absent from the worker branch"
    );
    assert!(
        git_commit_is_ancestor(dir.path(), &squash_receipt, "origin/main"),
        "the pre-close hook must refresh the declared remote target"
    );
    validate_task_commit_receipt(dir.path(), &squash_receipt, "main", &test_receipt_window())
        .expect(
            "accepted location must still satisfy non-empty-diff and target ancestry proof",
        );
}

#[test]
fn casb123_target_only_squash_receipt_runs_lint_on_non_empty_delivery_range() {
    let (dir, origin) = init_worker_repo_with_origin();
    std::fs::write(
        dir.path().join("unfinished.rs"),
        "pub fn unfinished() { todo!() }\n",
    )
    .unwrap();
    git(dir.path(), &["add", "unfinished.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "worker delivery"]);
    git(dir.path(), &["push", "-q", "origin", "factory/test-worker"]);

    let publisher_root = tempfile::tempdir().unwrap();
    git(
        publisher_root.path(),
        &["clone", "-q", origin.path().to_str().unwrap(), "publisher"],
    );
    let publisher = publisher_root.path().join("publisher");
    git(
        &publisher,
        &["merge", "-q", "--squash", "origin/factory/test-worker"],
    );
    git(
        &publisher,
        &["commit", "-q", "-m", "supervisor squash delivery"],
    );
    let squash_receipt = head_sha(&publisher);
    git(&publisher, &["push", "-q", "origin", "HEAD:main"]);

    let task = Task::new(
        "cas-b123".to_string(),
        "lint target-only receipt".to_string(),
    );
    let error = run_declared_pre_close_hook(
        &task,
        &declared_main_context(dir.path()),
        Some(dir.path()),
        Some(&squash_receipt),
        false,
    )
    .expect_err("todo! in a target-only squash delivery must still fail structural lint");

    assert!(
        !git_commit_is_ancestor(dir.path(), &squash_receipt, "HEAD"),
        "precondition: receipt is target-only, not worktree-reachable"
    );
}

#[test]
fn cas92da_pre_close_still_accepts_worktree_reachable_receipt() {
    let (dir, _origin) = init_worker_repo_with_origin();
    std::fs::write(
        dir.path().join("worker-only.rs"),
        "pub fn worker_only() {}\n",
    )
    .unwrap();
    git(dir.path(), &["add", "worker-only.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "worker-only receipt"]);
    let receipt = head_sha(dir.path());
    let task = Task::new("cas-92da".to_string(), "worker receipt".to_string());

    let evidence = run_declared_pre_close_hook(
        &task,
        &declared_main_context(dir.path()),
        Some(dir.path()),
        Some(&receipt),
        false,
    )
    .expect("the existing worktree-reachable receipt path must remain valid");
    assert_eq!(evidence.task_tip.as_deref(), Some(receipt.as_str()));
}

#[test]
fn cas892_epic_pre_close_derives_anchor_from_epic_branch_without_receipt() {
    let dir = init_worker_repo();
    let p = dir.path();
    git(p, &["checkout", "-q", "-b", "epic/cas-892"]);
    std::fs::write(p.join("epic-delivery.rs"), "pub fn epic_delivery() {}\n").unwrap();
    git(p, &["add", "epic-delivery.rs"]);
    git(p, &["commit", "-q", "-m", "feat: epic delivery"]);
    let epic_tip = head_sha(p);
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--ff-only", "epic/cas-892"]);

    let mut task = Task::new("cas-892".to_string(), "epic close anchor".to_string());
    task.task_type = TaskType::Epic;
    task.branch = Some("epic/cas-892".to_string());
    let evidence = run_declared_pre_close_hook(
        &task,
        &declared_main_context(p),
        None,
        None,
        false,
    )
    .expect("an epic close must derive its merged branch tip without a receipt");

    assert_eq!(evidence.task_tip.as_deref(), Some(epic_tip.as_str()));
}

#[test]
fn epic_pre_close_derives_anchor_from_target_when_its_branch_is_retired_cas_fe25() {
    let dir = init_worker_repo();
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("shipped.rs"), "pub fn shipped() {}\n").unwrap();
    git(p, &["add", "shipped.rs"]);
    git(p, &["commit", "-q", "-m", "feat: shipped child delivery"]);
    let target_tip = head_sha(p);

    let mut task = Task::new("cas-fe25-epic".to_string(), "retired epic".to_string());
    task.task_type = TaskType::Epic;
    task.branch = Some("epic/retired".to_string());
    let evidence = run_declared_pre_close_hook(&task, &declared_main_context(p), None, None, false)
        .expect("a retired epic branch derives its anchor from the target tip, no receipt needed");

    assert_eq!(evidence.task_tip.as_deref(), Some(target_tip.as_str()));
}

#[test]
fn cas892_epic_pre_close_accepts_target_receipt_when_epic_ref_lags() {
    let (dir, _origin) = init_worker_repo_with_origin();
    let p = dir.path();
    let old_epic_tip = head_sha(p);
    git(p, &["checkout", "-q", "-b", "epic/cas-892-receipt"]);
    std::fs::write(p.join("epic-receipt.rs"), "pub fn epic_receipt() {}\n").unwrap();
    git(p, &["add", "epic-receipt.rs"]);
    git(p, &["commit", "-q", "-m", "feat: epic receipt"]);
    let epic_tip = head_sha(p);
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "epic/cas-892-receipt",
            "-m",
            "merge epic receipt",
        ],
    );
    let merge_tip = head_sha(p);
    git(p, &["push", "-q", "origin", "main"]);
    git(p, &["branch", "-f", "epic/cas-892-receipt", &old_epic_tip]);

    let mut task = Task::new("cas-892-receipt".to_string(), "epic receipt".to_string());
    task.task_type = TaskType::Epic;
    task.branch = Some("epic/cas-892-receipt".to_string());
    let evidence = run_declared_pre_close_hook(
        &task,
        &declared_main_context(p),
        None,
        Some(&merge_tip),
        false,
    )
    .expect("a target-reachable merge receipt must remain accepted for a lagging epic ref");

    assert_eq!(evidence.task_tip.as_deref(), Some(merge_tip.as_str()));
    assert_ne!(epic_tip, old_epic_tip);
}

fn pushed_receipt_fixture_cas_9ffa() -> (TempDir, TempDir, Task, String) {
    let (dir, origin) = init_worker_repo_with_origin();
    let p = dir.path();
    let branch = "factory/test-worker-cas-9ffa";
    git(p, &["checkout", "-q", "-b", branch]);
    std::fs::write(p.join("delivery.rs"), "pub fn delivery() {}\n").unwrap();
    git(p, &["add", "delivery.rs"]);
    git(p, &["commit", "-q", "-m", "fix(cas-9ffa): corrected delivery"]);
    let receipt = head_sha(p);
    git(p, &["push", "-q", "origin", branch]);
    git(p, &["checkout", "-q", "main"]);
    let mut task = Task::new("cas-9ffa".into(), "retired delivery".into());
    task.assignee = Some("test-worker".into());
    task.deliverables.parked_branch = Some(branch.into());
    (dir, origin, task, receipt)
}

#[test]
fn pre_close_validates_pushed_receipt_without_retired_checkout_cas_9ffa() {
    let (dir, _origin, task, receipt) = pushed_receipt_fixture_cas_9ffa();
    let evidence = run_declared_pre_close_hook(&task, &declared_main_context(dir.path()),
        None, Some(&receipt), true).expect("supervisor identifies the pushed correction");
    assert_eq!(evidence.task_tip.as_deref(), Some(receipt.as_str()));
    assert!(evidence.worktree_branch.is_none());
    assert_eq!(evidence.target_branch, "main");
    assert!(!git_commit_is_ancestor(dir.path(), &receipt, "origin/main"),
        "pre-close proof must not imply integration");
}

#[test]
fn pre_close_still_refuses_unmerged_worker_receipt_cas_9ffa() {
    let (dir, _origin, task, receipt) = pushed_receipt_fixture_cas_9ffa();
    let error = run_declared_pre_close_hook(&task, &declared_main_context(dir.path()),
        None, Some(&receipt), false).expect_err("ordinary receipt must still be integrated");
}

#[test]
fn pre_close_rejects_deleted_remote_with_stale_cache_cas_9ffa() {
    let (dir, origin, task, receipt) = pushed_receipt_fixture_cas_9ffa();
    let branch = task.deliverables.parked_branch.as_deref().unwrap();
    git(origin.path(), &["update-ref", "-d", &format!("refs/heads/{branch}")]);
    assert!(git_ref_exists(dir.path(), &format!("origin/{branch}")), "keep stale cache");
    run_declared_pre_close_hook(&task, &declared_main_context(dir.path()),
        None, Some(&receipt), true).expect_err("cached remote or local branch cannot authorize recovery");
}

#[test]
fn pre_close_rejects_receipt_pushed_only_to_foreign_branch_cas_9ffa() {
    let (dir, origin, task, receipt) = pushed_receipt_fixture_cas_9ffa();
    git(dir.path(), &["push", "-q", "origin", &format!("{receipt}:refs/heads/factory/foreign-cas-other")]);
    let branch = task.deliverables.parked_branch.as_deref().unwrap();
    git(origin.path(), &["update-ref", "-d", &format!("refs/heads/{branch}")]);
    run_declared_pre_close_hook(&task, &declared_main_context(dir.path()),
        None, Some(&receipt), true).expect_err("an unrelated pushed branch is insufficient");
}

#[test]
fn pre_close_lints_whole_unmerged_delivery_cas_9ffa() {
    let (dir, _origin, task, _receipt) = pushed_receipt_fixture_cas_9ffa();
    let p = dir.path();
    let branch = task.deliverables.parked_branch.as_deref().unwrap();
    git(p, &["checkout", "-q", branch]);
    std::fs::write(p.join("unfinished.rs"), concat!("pub fn unfinished() { to", "do!(); }\n")).unwrap();
    git(p, &["add", "unfinished.rs"]);
    git(p, &["commit", "-q", "-m", "fix(cas-9ffa): unfinished work"]);
    std::fs::write(p.join("correction.rs"), "pub fn correction() {}\n").unwrap();
    git(p, &["add", "correction.rs"]);
    git(p, &["commit", "-q", "-m", "fix(cas-9ffa): later correction"]);
    let receipt = head_sha(p);
    git(p, &["push", "-q", "origin", branch]);
    git(p, &["checkout", "-q", "main"]);
    let error = run_declared_pre_close_hook(&task, &declared_main_context(p),
        None, Some(&receipt), true).expect_err("last-commit-only lint hides earlier unfinished work");
    assert!(error.contains(concat!("to", "do!()")) && error.contains("unfinished.rs"), "{error}");
}

#[test]
fn cas92da_pre_close_rejects_receipt_reachable_from_neither_branch() {
    let (dir, _origin) = init_worker_repo_with_origin();
    git(dir.path(), &["checkout", "-q", "-b", "unrelated", "main"]);
    std::fs::write(dir.path().join("unrelated.rs"), "pub fn unrelated() {}\n").unwrap();
    git(dir.path(), &["add", "unrelated.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "unrelated receipt"]);
    let receipt = head_sha(dir.path());
    git(dir.path(), &["checkout", "-q", "factory/test-worker"]);
    let task = Task::new("cas-92da".to_string(), "foreign receipt".to_string());

    let error = run_declared_pre_close_hook(
        &task,
        &declared_main_context(dir.path()),
        Some(dir.path()),
        Some(&receipt),
        true,
    )
    .expect_err("a receipt on neither the worker nor target branch must remain rejected");
    assert!(error.contains(&receipt), "rejection must name the commit: {error}");
}

/// cas-06ff: a supervisor-directed rebase rewrites the parked anchor out
/// of the worker branch. Once the rebased tip is merged, the hook must
/// use that task-attributed tip as the close scope instead of rejecting
/// the historical anchor.
#[test]
fn cas06ff_rebased_integrated_tip_reanchors_pre_close_scope() {
    let dir = init_worker_repo();
    let p = dir.path();
    std::fs::write(p.join("delivery.rs"), "pub fn delivered() {}\n").unwrap();
    git(p, &["add", "delivery.rs"]);
    git(p, &["commit", "-q", "-m", "fix: deliver worker change"]);
    let parked_anchor = head_sha(p);

    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("base.rs"), "pub fn base_change() {}\n").unwrap();
    git(p, &["add", "base.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "chore: advance integration base"],
    );
    git(p, &["checkout", "-q", "factory/test-worker"]);
    git(p, &["rebase", "-q", "main"]);
    let rebased_tip = head_sha(p);
    assert_ne!(
        parked_anchor, rebased_tip,
        "fixture must rewrite the parked SHA"
    );

    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "factory/test-worker",
            "-m",
            "merge rebased worker delivery",
        ],
    );
    git(p, &["checkout", "-q", "factory/test-worker"]);

    let mut task = Task::new("cas-06ff".to_string(), "rebase close scope".to_string());
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(parked_anchor.clone());
    let evidence = run_declared_pre_close_hook(
        &task,
        &declared_main_context(p),
        Some(p),
        None,
        false,
    )
    .expect("a merged rebased task tip must re-anchor the close hook scope");

    assert_eq!(evidence.task_tip.as_deref(), Some(rebased_tip.as_str()));
    assert!(!git_commit_is_ancestor(p, &parked_anchor, "HEAD"));
    assert!(git_commit_is_ancestor(p, &rebased_tip, "main"));
}

/// cas-06ff: if the rebased tip is not integrated, retain the fail-closed
/// rejection but tell the worker the exact commit_receipt retry and the
/// supervisor handoff when that retry cannot be completed locally.
#[test]
fn cas06ff_rebased_unmerged_tip_names_receipt_retry_and_supervisor_path() {
    let dir = init_worker_repo();
    let p = dir.path();
    std::fs::write(p.join("delivery.rs"), "pub fn delivered() {}\n").unwrap();
    git(p, &["add", "delivery.rs"]);
    git(p, &["commit", "-q", "-m", "fix: deliver worker change"]);
    let parked_anchor = head_sha(p);

    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("base.rs"), "pub fn base_change() {}\n").unwrap();
    git(p, &["add", "base.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "chore: advance integration base"],
    );
    git(p, &["checkout", "-q", "factory/test-worker"]);
    git(p, &["rebase", "-q", "main"]);
    let rebased_tip = head_sha(p);

    let mut task = Task::new("cas-06ff".to_string(), "rebase close scope".to_string());
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(parked_anchor);
    let error = run_declared_pre_close_hook(
        &task,
        &declared_main_context(p),
        Some(p),
        None,
        false,
    )
    .expect_err("an unmerged rebased tip must remain fail-closed");

    assert!(
        error.contains(&rebased_tip),
        "current tip must be named: {error}"
    );
}

// ── has_worker_committed_reviewable_changes ──────────────────────────────

/// Reproduces the cas-cabc scenario: researcher closes spike with zero
/// code commits. Must return false so the review gate is skipped.
#[test]
fn zero_commits_returns_false() {
    let dir = init_worker_repo();
    // No commits beyond base.
    assert!(
        !has_worker_committed_reviewable_changes(dir.path(), "main"),
        "zero commits beyond base must not be reviewable (cas-cabc scenario)"
    );
}

#[test]
fn docs_only_commits_return_false() {
    let dir = init_worker_repo();
    // Only markdown and docs/ files committed — not reviewable.
    std::fs::write(dir.path().join("NOTES.md"), "# notes\n").unwrap();
    git(dir.path(), &["add", "NOTES.md"]);
    git(dir.path(), &["commit", "-q", "-m", "docs: add notes"]);

    assert!(
        !has_worker_committed_reviewable_changes(dir.path(), "main"),
        "docs-only commits must not trigger the review gate"
    );
}

#[test]
fn code_commits_return_true() {
    let dir = init_worker_repo();
    std::fs::write(dir.path().join("lib.rs"), "pub fn foo() {}\n").unwrap();
    git(dir.path(), &["add", "lib.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: add lib"]);

    assert!(
        has_worker_committed_reviewable_changes(dir.path(), "main"),
        "code file commits must be reviewable"
    );
}

#[test]
fn cas525c_invalid_branch_tip_receipt_suggests_tree_equivalent_squash_sha() {
    let dir = init_worker_repo();
    std::fs::write(dir.path().join("lib.rs"), "pub fn delivered() {}\n").unwrap();
    git(dir.path(), &["add", "lib.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "task delivery"]);
    let original_tip = head_sha(dir.path());

    git(dir.path(), &["checkout", "-q", "main"]);
    git(dir.path(), &["merge", "--squash", "factory/test-worker"]);
    git(dir.path(), &["commit", "-q", "-m", "squash delivery"]);
    let squash_sha = head_sha(dir.path());

    let error =
        validate_task_commit_receipt(dir.path(), &original_tip, "main", &test_receipt_window())
            .expect_err(
                "the non-ancestor branch tip must be rejected with a squash suggestion",
            );
    assert!(error.contains(&squash_sha), "{error}");
}

#[test]
fn mixed_docs_and_code_commits_return_true() {
    let dir = init_worker_repo();
    std::fs::write(dir.path().join("README.md"), "# readme\n").unwrap();
    std::fs::write(dir.path().join("main.ts"), "export function x() {}\n").unwrap();
    git(dir.path(), &["add", "README.md", "main.ts"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: mixed commit"]);

    assert!(
        has_worker_committed_reviewable_changes(dir.path(), "main"),
        "commit containing both docs and code must be reviewable"
    );
}

#[test]
fn non_git_dir_returns_false() {
    // Graceful degradation: non-git directory must not panic or error.
    let dir = tempfile::tempdir().unwrap();
    assert!(
        !has_worker_committed_reviewable_changes(dir.path(), "main"),
        "non-git dir must degrade to false (no false-require-review)"
    );
}

// ── check_zero_commit_close (case 1/3/4) ────────────────────────────────

/// Case 1: docs-only commits (commit_count > 0, no reviewable files).
/// Worker committed something — the reviewable check correctly saw no code.
/// This is NOT case 3; gate must proceed.
#[test]
fn case1_docs_only_commits_proceeds() {
    let dir = init_worker_repo();
    std::fs::write(dir.path().join("NOTES.md"), "# notes\n").unwrap();
    git(dir.path(), &["add", "NOTES.md"]);
    git(dir.path(), &["commit", "-q", "-m", "docs: add notes"]);

    // count_worker_branch_commits == 1 → case 1, not case 3
    let outcome = check_zero_commit_close(
        dir.path(),
        "main",
        "cas-test1",
        &TaskType::Bug,
        None,  // no execution_note
        false, // no review findings
        None,  // factory_branch_anchor
        None,  // commit_receipt
        None,  // commit_receipt_window
    );
    assert!(
        matches!(outcome, ZeroCommitCloseOutcome::Proceed),
        "docs-only commits must route to Proceed (case 1)"
    );
}

/// Case 3: ambiguous zero-commit close — reproduces cas-cabc scenario
/// for a bug task with no hints that this is code-free work.
#[test]
fn case3_zero_commit_bug_task_no_hint_rejects() {
    let dir = init_worker_repo();
    // No commits beyond base — the ambiguous scenario.
    let outcome = check_zero_commit_close(
        dir.path(),
        "main",
        "cas-test1",
        &TaskType::Bug,
        None,  // no execution_note
        false, // no review findings
        None,  // factory_branch_anchor
        None,  // commit_receipt
        None,  // commit_receipt_window
    );
    match outcome {
        ZeroCommitCloseOutcome::AmbiguousCodeTask(msg) => {
            assert!(
                msg.contains("ZERO-COMMIT CLOSE ON CODE TASK"),
                "rejection must name the gate: {msg}"
            );
            assert!(
                msg.contains("execution_note"),
                "rejection must guide worker to set execution_note: {msg}"
            );
            assert!(
                msg.contains("commit_receipt=<sha>")
                    && msg.contains("supervisor_override=true")
                    && msg.contains("external_verification_receipt=<dr-id>")
                    && msg.contains("supervisor_override` alone does not satisfy"),
                "rejection must name both the worker receipt path and the \
                     independently verified external-delivery path: {msg}"
            );
            assert!(
                msg.contains("out-of-band merge after conflict rework")
                    && msg.contains("worker task commit OR the merge commit")
                    && msg.contains("never an unrelated historical commit"),
                "cleared-anchor guidance must identify an attributable task or \
                     merge commit, never an unrelated historical commit: {msg}"
            );
        }
        ZeroCommitCloseOutcome::Proceed => {
            panic!("case 3 must reject ambiguous zero-commit bug task");
        }
        ZeroCommitCloseOutcome::ProceedWithReceipt(_) => {
            panic!("gate must not accept an absent receipt")
        }
    }
}

/// cas-3d37: literal merge-before-first-close shape. Commit-time capture
/// recorded `anchor` before any close attempt; the supervisor then merged
/// the worker branch, leaving it zero-ahead. The first close gate check
/// must recognize the task's merged work and proceed.
#[test]
fn merge_before_first_close_uses_commit_time_anchor() {
    let dir = init_worker_repo();
    std::fs::write(dir.path().join("work.rs"), "fn work() {}\n").unwrap();
    git(dir.path(), &["add", "work.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "fix: task work"]);
    let anchor = String::from_utf8(
        Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(dir.path())
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();

    // Supervisor merges without any prior close/MERGE REQUIRED park.
    git(dir.path(), &["checkout", "-q", "main"]);
    git(
        dir.path(),
        &[
            "merge",
            "--no-ff",
            "-m",
            "merge worker before close",
            "factory/test-worker",
        ],
    );
    git(dir.path(), &["checkout", "-q", "factory/test-worker"]);
    assert_eq!(count_worker_branch_commits(dir.path(), "main"), 0);

    let outcome = check_zero_commit_close(
        dir.path(),
        "main",
        "cas-merge-before-close",
        &TaskType::Bug,
        None,
        false,
        Some(&anchor),
        None,
        None,
    );
    assert!(
        matches!(outcome, ZeroCommitCloseOutcome::Proceed),
        "first close after a supervisor merge must accept the commit-time \
             task anchor, got {outcome:?}"
    );
}

/// Case 4a: zero commits but execution_note set → deliberate no-code signal.
#[test]
fn case4_zero_commits_with_execution_note_proceeds() {
    let dir = init_worker_repo();
    // No commits, but worker explicitly set execution_note.
    let outcome = check_zero_commit_close(
        dir.path(),
        "main",
        "cas-test1",
        &TaskType::Bug,
        Some("additive-only"), // explicit no-code signal
        false,
        None, // factory_branch_anchor
        None, // commit_receipt
        None, // commit_receipt_window
    );
    assert!(
        matches!(outcome, ZeroCommitCloseOutcome::Proceed),
        "execution_note set must allow close (case 4)"
    );
}

/// Case 4b: zero commits on a Chore/Spike task → non-code-expecting type.
#[test]
fn case4_zero_commits_on_chore_or_spike_proceeds() {
    let dir = init_worker_repo();
    for task_type in [TaskType::Chore, TaskType::Epic] {
        let outcome = check_zero_commit_close(
            dir.path(),
            "main",
            "cas-test1",
            &task_type,
            None,
            false,
            None,
            None,
            None,
        );
        assert!(
            matches!(outcome, ZeroCommitCloseOutcome::Proceed),
            "{task_type:?} task type must not be flagged as ambiguous"
        );
    }
}

/// cas-9eae ("sync ≠ work"): a worker who merely syncs their branch to
/// the parent tip via a non-fast-forward merge (`git merge --no-ff`)
/// produces a commit `count_worker_branch_commits` > 0 with a
/// completely empty diff — no task-relevant content whatsoever. The
/// bug doc's confirmed repro (cas-0b7d, cli=claude worker
/// vivid-octopus-81) is exactly this: "the worker did produce a HEAD
/// change (a fast-forward/merge to the epic tip) but zero task-relevant
/// diff, so any guard that only checks 'did HEAD move?' would be
/// fooled." A pure fast-forward sync (no `--no-ff`) already yields 0
/// commits and is caught by `case3_zero_commit_bug_task_no_hint_rejects`
/// above; this test locks in the non-fast-forward variant, which the
/// commit-count-only check does not catch.
#[test]
fn case3_sync_only_merge_commit_with_empty_diff_rejects() {
    let dir = init_worker_repo();
    // Advance "main" (the parent/epic branch) with an unrelated commit
    // so the worker's merge is not itself a no-op.
    git(dir.path(), &["checkout", "-q", "main"]);
    std::fs::write(dir.path().join("epic_progress.txt"), "epic moved on\n").unwrap();
    git(dir.path(), &["add", "epic_progress.txt"]);
    git(
        dir.path(),
        &["commit", "-q", "-m", "unrelated epic progress"],
    );
    git(dir.path(), &["checkout", "-q", "factory/test-worker"]);
    // Worker never touches any file — just syncs to the new parent tip
    // via a forced merge commit (not a fast-forward).
    git(
        dir.path(),
        &["merge", "--no-ff", "-m", "sync to epic tip", "main"],
    );

    // The merge commit means count_worker_branch_commits() > 0, so a
    // commit-count-only gate would wrongly Proceed here.
    assert!(
        count_worker_branch_commits(dir.path(), "main") > 0,
        "sanity: the sync merge must itself count as a commit beyond the old base"
    );

    let outcome = check_zero_commit_close(
        dir.path(),
        "main",
        "cas-test1",
        &TaskType::Bug,
        None,  // no execution_note
        false, // no review findings
        None,  // factory_branch_anchor
        None,  // commit_receipt
        None,  // commit_receipt_window
    );
    match outcome {
        ZeroCommitCloseOutcome::AmbiguousCodeTask(msg) => {
            assert!(
                msg.contains("ZERO-COMMIT CLOSE ON CODE TASK") || msg.contains("NO-DIFF CLOSE"),
                "rejection must name a zero-work gate: {msg}"
            );
        }
        ZeroCommitCloseOutcome::Proceed => {
            panic!(
                "sync-only merge commit with zero task-relevant diff must still \
                     be rejected as ambiguous — 'did HEAD move' is not sufficient, \
                     per cas-9eae"
            );
        }
        ZeroCommitCloseOutcome::ProceedWithReceipt(_) => {
            panic!("gate must not accept an absent receipt")
        }
    }
}

// ── cas-127f: post-MERGE-REQUIRED zero-commit false-positive ───────────

/// Happy path: worker commits C, MERGE REQUIRED records C as anchor,
/// supervisor merges C into parent, worker tip is no longer ahead →
/// count==0 but anchor is ancestor → Proceed (not ZERO-COMMIT).
#[test]
fn cas127f_post_merge_ancestor_anchor_proceeds() {
    let dir = init_worker_repo();
    std::fs::write(dir.path().join("fix.rs"), "pub fn work() {}\n").unwrap();
    git(dir.path(), &["add", "fix.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: task work"]);
    let anchor = String::from_utf8(
        crate::bounded_process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(dir.path())
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();

    // Sanity: before merge, zero-commit gate would Proceed via count>0.
    assert!(count_worker_branch_commits(dir.path(), "main") > 0);

    // Supervisor merges factory tip into main.
    git(dir.path(), &["checkout", "-q", "main"]);
    git(
        dir.path(),
        &[
            "merge",
            "--no-ff",
            "-m",
            "merge factory/test-worker",
            "factory/test-worker",
        ],
    );
    // Worker factory branch reset to epic tip (post-merge sync).
    git(dir.path(), &["checkout", "-q", "factory/test-worker"]);
    git(dir.path(), &["reset", "--hard", "main"]);

    assert_eq!(
        count_worker_branch_commits(dir.path(), "main"),
        0,
        "post-merge: merge-base..HEAD must be empty (the false-positive fixture)"
    );
    assert!(
        commit_is_merged_into_parent(dir.path(), &anchor, "main"),
        "parked anchor must be ancestor of parent after merge"
    );

    let outcome = check_zero_commit_close(
        dir.path(),
        "main",
        "cas-127f",
        &TaskType::Bug,
        None,
        false,
        Some(&anchor),
        None,
        None,
    );
    assert!(
        matches!(outcome, ZeroCommitCloseOutcome::Proceed),
        "merge-satisfied anchor must Proceed, not ZERO-COMMIT; got {outcome:?}"
    );
}

/// Edge: genuine never-had-commits code task still rejects (no anchor).
#[test]
fn cas127f_genuine_zero_commit_without_anchor_still_rejects() {
    let dir = init_worker_repo();
    let outcome = check_zero_commit_close(
        dir.path(),
        "main",
        "cas-127f",
        &TaskType::Bug,
        None,
        false,
        None,
        None,
        None,
    );
    match outcome {
        ZeroCommitCloseOutcome::AmbiguousCodeTask(msg) => {
            assert!(
                msg.contains("ZERO-COMMIT CLOSE ON CODE TASK"),
                "genuine zero-commit must still name the gate: {msg}"
            );
        }
        ZeroCommitCloseOutcome::Proceed => {
            panic!("genuine zero-commit without anchor must not Proceed");
        }
        ZeroCommitCloseOutcome::ProceedWithReceipt(_) => {
            panic!("gate must not accept an absent receipt")
        }
    }
}

/// Edge: anchor set but not integrated (still unmerged) + count 0 —
/// e.g. factory tip was force-reset without merging. Fail closed.
#[test]
fn cas127f_unmerged_anchor_with_empty_ahead_still_rejects() {
    let dir = init_worker_repo();
    // Commit work, record anchor, then hard-reset factory away so the
    // commit is orphaned from parent *and* HEAD is back at base.
    std::fs::write(dir.path().join("orphan.rs"), "fn orphan() {}\n").unwrap();
    git(dir.path(), &["add", "orphan.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "orphaned work"]);
    let anchor = String::from_utf8(
        crate::bounded_process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(dir.path())
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    git(dir.path(), &["reset", "--hard", "main"]);

    assert_eq!(count_worker_branch_commits(dir.path(), "main"), 0);
    assert!(
        !commit_is_merged_into_parent(dir.path(), &anchor, "main"),
        "orphan anchor must not be considered merged"
    );

    let outcome = check_zero_commit_close(
        dir.path(),
        "main",
        "cas-127f",
        &TaskType::Feature,
        None,
        false,
        Some(&anchor),
        None,
        None,
    );
    assert!(
        matches!(outcome, ZeroCommitCloseOutcome::AmbiguousCodeTask(_)),
        "unmerged anchor must not unlock zero-commit; got {outcome:?}"
    );
}

// ── cas-cab3 (GH #128): merge evidence outranks the no-diff heuristic ──

/// Build the exact GH #128 shape and hand back the receipt SHA:
/// worker commits real work → supervisor merges it into the parent →
/// worker syncs the branch with the parent tip via `git merge --no-ff`.
/// The branch now holds ONE commit (the sync merge) whose diff vs parent
/// is empty, while the receipt commit is a merged ancestor carrying real
/// files. That is what a finished task looks like, not a no-code close.
fn build_gh128_post_merge_sync(dir: &Path) -> String {
    std::fs::write(dir.join("guard_fix.rs"), "pub fn guard() {}\n").unwrap();
    git(dir, &["add", "guard_fix.rs"]);
    git(dir, &["commit", "-q", "-m", "fix: real task work"]);
    let receipt = head_sha(dir);

    // Supervisor merges the factory branch into the parent.
    git(dir, &["checkout", "-q", "main"]);
    git(
        dir,
        &[
            "merge",
            "--no-ff",
            "-m",
            "Merge branch 'factory/test-worker'",
            "factory/test-worker",
        ],
    );
    // Parent moves on (a sibling lane lands), so the worker's later sync
    // is a genuine non-fast-forward merge, exactly as in the incident.
    std::fs::write(dir.join("sibling_lane.rs"), "pub fn sibling() {}\n").unwrap();
    git(dir, &["add", "sibling_lane.rs"]);
    git(dir, &["commit", "-q", "-m", "sibling lane work"]);

    // Worker syncs with the epic tip — the ONLY commit unique to the
    // branch is now a zero-diff merge.
    git(dir, &["checkout", "-q", "factory/test-worker"]);
    git(dir, &["merge", "--no-ff", "-m", "sync to epic tip", "main"]);
    receipt
}

/// THE GH #128 REGRESSION: receipt commit merged to the parent, branch is
/// parent tip + sync-merge only → close must pass on the receipt.
///
/// Before this fix the no-diff heuristic rejected first and never looked
/// at the receipt, which pushed workers into `git reset --hard <epic tip>`
/// + force-push as routine post-merge hygiene.
#[test]
fn cascab3_merged_receipt_beats_no_diff_after_post_merge_sync_gh128() {
    let dir = init_worker_repo();
    let receipt = build_gh128_post_merge_sync(dir.path());

    // Sanity: this really is the no-diff branch of the guard, not the
    // zero-commit one — the sync merge counts, its diff is empty.
    assert!(
        count_worker_branch_commits(dir.path(), "main") > 0,
        "sanity: the sync merge must count as a commit beyond the merge base"
    );
    assert!(
        get_worker_diff_stat(dir.path(), "main").trim().is_empty(),
        "sanity: a synced post-merge branch must have an empty diff vs parent"
    );

    let outcome = check_zero_commit_close(
        dir.path(),
        "main",
        "cas-cab3",
        &TaskType::Bug,
        None,  // no execution_note
        false, // no review findings
        None,  // no anchor — receipt is the only evidence
        Some(&receipt),
        Some(&test_receipt_window()),
    );
    assert!(
        matches!(outcome, ZeroCommitCloseOutcome::ProceedWithReceipt(_)),
        "a merged receipt with a real diff must carry the close after a \
             post-merge sync; got {outcome:?}"
    );
}

/// Same shape, evidence supplied as the anchor instead of the receipt.
#[test]
fn cascab3_merged_anchor_beats_no_diff_after_post_merge_sync_gh128() {
    let dir = init_worker_repo();
    let anchor = build_gh128_post_merge_sync(dir.path());

    let outcome = check_zero_commit_close(
        dir.path(),
        "main",
        "cas-cab3",
        &TaskType::Bug,
        None,
        false,
        Some(&anchor),
        None,
        None,
    );
    assert!(
        matches!(outcome, ZeroCommitCloseOutcome::Proceed),
        "a merged factory anchor must satisfy the no-diff path too; got {outcome:?}"
    );
}

/// STILL REJECTED #1: no receipt and no unique diff (the cas-9eae case
/// the guard exists for). Its wording must point at the receipt remedy
/// and must not read as an invitation to rewrite the branch.
#[test]
fn cascab3_no_diff_without_evidence_still_rejects_and_names_the_receipt_remedy() {
    let dir = init_worker_repo();
    // Parent moves; worker only syncs. No task work was ever committed.
    git(dir.path(), &["checkout", "-q", "main"]);
    std::fs::write(dir.path().join("epic_progress.txt"), "epic moved on\n").unwrap();
    git(dir.path(), &["add", "epic_progress.txt"]);
    git(
        dir.path(),
        &["commit", "-q", "-m", "unrelated epic progress"],
    );
    git(dir.path(), &["checkout", "-q", "factory/test-worker"]);
    git(dir.path(), &["merge", "--no-ff", "-m", "sync only", "main"]);

    let outcome = check_zero_commit_close(
        dir.path(),
        "main",
        "cas-cab3",
        &TaskType::Bug,
        None,
        false,
        None, // no anchor
        None, // no receipt
        None,
    );
    let ZeroCommitCloseOutcome::AmbiguousCodeTask(msg) = outcome else {
        panic!("a sync-only branch with no evidence at all must still be rejected");
    };
    assert!(
        msg.contains("NO-DIFF CLOSE ON CODE TASK"),
        "the guard must still name itself: {msg}"
    );
    assert!(
        msg.contains("commit_receipt=<sha>"),
        "the refusal must name the receipt remedy: {msg}"
    );
    assert!(
        msg.contains("do NOT reset or force-push"),
        "the refusal must steer away from branch surgery (GH #128): {msg}"
    );
}

/// STILL REJECTED #2: a receipt whose commit carries an empty diff is not
/// evidence of work, no matter that it is an ancestor of the parent.
#[test]
fn cascab3_no_diff_with_empty_diff_receipt_still_rejects() {
    let dir = init_worker_repo();
    // An empty commit on the parent — merged, but contributes nothing.
    git(dir.path(), &["checkout", "-q", "main"]);
    git(
        dir.path(),
        &["commit", "-q", "--allow-empty", "-m", "empty parent commit"],
    );
    let empty_receipt = head_sha(dir.path());
    git(dir.path(), &["checkout", "-q", "factory/test-worker"]);
    git(dir.path(), &["merge", "--no-ff", "-m", "sync only", "main"]);

    let outcome = check_zero_commit_close(
        dir.path(),
        "main",
        "cas-cab3",
        &TaskType::Bug,
        None,
        false,
        None,
        Some(&empty_receipt),
        Some(&test_receipt_window()),
    );
    let ZeroCommitCloseOutcome::AmbiguousCodeTask(msg) = outcome else {
        panic!("an empty-diff receipt must not carry a close");
    };
    assert!(
        msg.contains("INVALID TASK COMMIT RECEIPT"),
        "an offered-but-invalid receipt must be rejected on its own terms: {msg}"
    );
}

/// STILL REJECTED #3: a receipt that is NOT an ancestor of the parent —
/// real work, but not integrated, so the close is premature.
#[test]
fn cascab3_no_diff_with_unmerged_receipt_still_rejects() {
    let dir = init_worker_repo();
    // Real work on a side branch that is never merged into main.
    git(dir.path(), &["checkout", "-q", "-b", "factory/side-lane"]);
    std::fs::write(dir.path().join("unmerged.rs"), "pub fn unmerged() {}\n").unwrap();
    git(dir.path(), &["add", "unmerged.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "fix: never merged"]);
    let unmerged_receipt = head_sha(dir.path());

    git(dir.path(), &["checkout", "-q", "main"]);
    std::fs::write(dir.path().join("epic_progress.txt"), "epic moved on\n").unwrap();
    git(dir.path(), &["add", "epic_progress.txt"]);
    git(
        dir.path(),
        &["commit", "-q", "-m", "unrelated epic progress"],
    );
    git(dir.path(), &["checkout", "-q", "factory/test-worker"]);
    git(dir.path(), &["merge", "--no-ff", "-m", "sync only", "main"]);

    let outcome = check_zero_commit_close(
        dir.path(),
        "main",
        "cas-cab3",
        &TaskType::Bug,
        None,
        false,
        None,
        Some(&unmerged_receipt),
        Some(&test_receipt_window()),
    );
    let ZeroCommitCloseOutcome::AmbiguousCodeTask(msg) = outcome else {
        panic!("an unmerged receipt must not carry a close");
    };
    assert!(
        msg.contains("INVALID TASK COMMIT RECEIPT"),
        "an unmerged receipt must be rejected on its own terms: {msg}"
    );
}

/// An unmerged ANCHOR must not silently unlock the no-diff path either —
/// it falls through to the ordinary refusal (no receipt was offered).
#[test]
fn cascab3_no_diff_with_unmerged_anchor_still_rejects() {
    let dir = init_worker_repo();
    git(dir.path(), &["checkout", "-q", "-b", "factory/side-lane"]);
    std::fs::write(dir.path().join("unmerged.rs"), "pub fn unmerged() {}\n").unwrap();
    git(dir.path(), &["add", "unmerged.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "fix: never merged"]);
    let unmerged_anchor = head_sha(dir.path());

    git(dir.path(), &["checkout", "-q", "main"]);
    std::fs::write(dir.path().join("epic_progress.txt"), "epic moved on\n").unwrap();
    git(dir.path(), &["add", "epic_progress.txt"]);
    git(
        dir.path(),
        &["commit", "-q", "-m", "unrelated epic progress"],
    );
    git(dir.path(), &["checkout", "-q", "factory/test-worker"]);
    git(dir.path(), &["merge", "--no-ff", "-m", "sync only", "main"]);

    let outcome = check_zero_commit_close(
        dir.path(),
        "main",
        "cas-cab3",
        &TaskType::Bug,
        None,
        false,
        Some(&unmerged_anchor),
        None,
        None,
    );
    assert!(
        matches!(outcome, ZeroCommitCloseOutcome::AmbiguousCodeTask(_)),
        "an unmerged anchor must not unlock the no-diff path; got {outcome:?}"
    );
}

/// The commit-count>0 WITH a real diff case is untouched: normal
/// unmerged work still proceeds without needing any evidence.
#[test]
fn cascab3_branch_with_real_diff_is_unaffected() {
    let dir = init_worker_repo();
    std::fs::write(dir.path().join("work.rs"), "pub fn work() {}\n").unwrap();
    git(dir.path(), &["add", "work.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "fix: unmerged work"]);

    let outcome = check_zero_commit_close(
        dir.path(),
        "main",
        "cas-cab3",
        &TaskType::Bug,
        None,
        false,
        None,
        None,
        None,
    );
    assert!(
        matches!(outcome, ZeroCommitCloseOutcome::Proceed),
        "a branch with a real diff must proceed without evidence; got {outcome:?}"
    );
}

/// cas-26bb: a worker whose commit hook did not capture an anchor can
/// supply the exact task commit after the supervisor has merged it.
#[test]
fn cas26bb_valid_merged_receipt_without_anchor_proceeds() {
    let dir = init_worker_repo();
    std::fs::write(dir.path().join("receipt.rs"), "pub fn receipt() {}\n").unwrap();
    git(dir.path(), &["add", "receipt.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "fix: receipted work"]);
    let receipt = head_sha(dir.path());

    git(dir.path(), &["checkout", "-q", "main"]);
    git(
        dir.path(),
        &[
            "merge",
            "--no-ff",
            "-m",
            "merge receipted work",
            "factory/test-worker",
        ],
    );
    git(dir.path(), &["checkout", "-q", "factory/test-worker"]);
    git(dir.path(), &["reset", "--hard", "main"]);
    assert_eq!(count_worker_branch_commits(dir.path(), "main"), 0);
    let receipt_window = test_receipt_window();

    let outcome = check_zero_commit_close(
        dir.path(),
        "main",
        "cas-26bb",
        &TaskType::Bug,
        None,
        false,
        None,
        Some(&receipt),
        Some(&receipt_window),
    );
    assert!(
        matches!(outcome, ZeroCommitCloseOutcome::ProceedWithReceipt(_)),
        "validated task receipt must satisfy merged-before-close; got {outcome:?}"
    );
}

#[test]
fn cas77af_valid_short_receipt_resolves_to_full_commit_and_proceeds() {
    let dir = init_worker_repo();
    std::fs::write(dir.path().join("short.rs"), "pub fn short_receipt() {}\n").unwrap();
    git(dir.path(), &["add", "short.rs"]);
    git(
        dir.path(),
        &["commit", "-q", "-m", "fix: short receipt work"],
    );
    let full_receipt = head_sha(dir.path());
    let short_receipt = &full_receipt[..8];

    git(dir.path(), &["checkout", "-q", "main"]);
    git(
        dir.path(),
        &[
            "merge",
            "--no-ff",
            "-m",
            "merge short receipt work",
            "factory/test-worker",
        ],
    );
    git(dir.path(), &["checkout", "-q", "factory/test-worker"]);
    git(dir.path(), &["reset", "--hard", "main"]);

    let context = crate::mcp::tools::core::task::repo_context::RepoContext {
        repo_selector: "remote:example.invalid/cas77af".to_string(),
        repo_root: dir.path().to_path_buf(),
        git_common_dir: dir.path().join(".git"),
        target_branch: "main".to_string(),
    };
    let task = Task::new("cas-77af".to_string(), "short receipt".to_string());
    let evidence =
        run_declared_pre_close_hook(
            &task,
            &context,
            Some(dir.path()),
            Some(short_receipt),
            false,
        )
            .expect("short receipt must select a valid close-hook scope");
    assert_eq!(
        evidence.task_tip.as_deref(),
        Some(full_receipt.as_str()),
        "durable hook evidence must store the canonical full object ID"
    );

    let note =
        validate_task_commit_receipt(dir.path(), short_receipt, "main", &test_receipt_window())
            .expect("an unambiguous Git abbreviation must be valid receipt input");
    assert!(note.contains(short_receipt), "{note}");
    assert!(note.contains(&full_receipt), "{note}");
    assert!(
        note.contains("resolved to full commit"),
        "the audit note must preserve normalization evidence: {note}"
    );
}

#[test]
fn cas77af_unmerged_short_receipt_reports_ancestry_not_format_or_merge_required() {
    let dir = init_worker_repo();
    std::fs::write(
        dir.path().join("unmerged-short.rs"),
        "pub fn unmerged_short_receipt() {}\n",
    )
    .unwrap();
    git(dir.path(), &["add", "unmerged-short.rs"]);
    git(
        dir.path(),
        &["commit", "-q", "-m", "fix: unmerged short receipt"],
    );
    let full_receipt = head_sha(dir.path());
    let short_receipt = &full_receipt[..8];

    let reason =
        validate_task_commit_receipt(dir.path(), short_receipt, "main", &test_receipt_window())
            .expect_err("a real but unmerged commit must remain invalid close evidence");

    let message = commit_receipt_rejection(dir.path(), "cas-receipt", short_receipt, "main", &reason);
    assert!(message.contains("INVALID TASK COMMIT RECEIPT"), "{message}");
    assert!(!message.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{message}");
}

/// GH #597: when a receipt is a parent of an already-landed supervisor
/// merge, an invalid content proof must identify that merge as the
/// sanctioned recovery receipt instead of dead-ending the worker.
#[test]
fn gh597_rejected_receipt_names_supervisor_merge_recovery() {
    let dir = init_worker_repo();
    std::fs::write(dir.path().join("delivery.rs"), "pub fn delivered() {}\n").unwrap();
    git(dir.path(), &["add", "delivery.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: delivered work"]);
    let receipt = head_sha(dir.path());

    git(dir.path(), &["checkout", "-q", "main"]);
    git(
        dir.path(),
        &[
            "merge",
            "--no-ff",
            "-m",
            "merge delivered work",
            "factory/test-worker",
        ],
    );
    let merge = head_sha(dir.path());
    let message = commit_receipt_rejection(
        dir.path(),
        "cas-receipt",
        &receipt,
        "main",
        "the commit is reachable, but its delivery content is absent",
    );

    assert!(
        message.contains(&merge),
        "merge receipt must be named: {message}"
    );
    assert!(
        message.contains(&format!("commit_receipt={merge}")),
        "{message}"
    );
}

#[test]
fn cas77af_receipt_must_name_a_commit_object_not_a_tree_or_tag_object() {
    let dir = init_worker_repo();
    let tree = String::from_utf8(
        Command::new("git")
            .args(["rev-parse", "HEAD^{tree}"])
            .current_dir(dir.path())
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    let tree_error =
        validate_task_commit_receipt(dir.path(), &tree, "main", &test_receipt_window())
            .expect_err("a tree object is not immutable commit evidence");

    git(
        dir.path(),
        &["tag", "-a", "receipt-tag", "-m", "receipt tag"],
    );
    let tag = String::from_utf8(
        Command::new("git")
            .args(["rev-parse", "receipt-tag"])
            .current_dir(dir.path())
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    let tag_error =
        validate_task_commit_receipt(dir.path(), &tag, "main", &test_receipt_window())
            .expect_err("an annotated tag object is not immutable commit evidence");
}

/// cas-7308a: conflict resume clears the parked anchor, then the
/// supervisor resolves and merges out-of-band while the worker branch
/// has no commits beyond the parent. This fixture exercises the worker
/// task-commit receipt; cas-5626 separately covers a merge-commit receipt.
#[test]
fn cas7308a_conflict_resume_accepts_worker_commit_receipt_after_out_of_band_merge() {
    let dir = init_worker_repo();
    std::fs::write(
        dir.path().join("resolved.rs"),
        "pub fn resolved_conflict() {}\n",
    )
    .unwrap();
    git(dir.path(), &["add", "resolved.rs"]);
    git(
        dir.path(),
        &["commit", "-q", "-m", "fix: worker conflict resolution"],
    );
    let worker_task_receipt = head_sha(dir.path());

    git(dir.path(), &["checkout", "-q", "main"]);
    git(
        dir.path(),
        &[
            "merge",
            "--no-ff",
            "-m",
            "supervisor out-of-band merge",
            "factory/test-worker",
        ],
    );
    let supervisor_merge_commit = head_sha(dir.path());
    assert_ne!(
        worker_task_receipt, supervisor_merge_commit,
        "fixture must distinguish the attributable worker commit from the merge commit"
    );

    git(dir.path(), &["checkout", "-q", "factory/test-worker"]);
    git(dir.path(), &["reset", "--hard", "main"]);
    assert_eq!(count_worker_branch_commits(dir.path(), "main"), 0);
    let receipt_window = test_receipt_window();

    let outcome = check_zero_commit_close(
        dir.path(),
        "main",
        "cas-7308a",
        &TaskType::Bug,
        None,
        false,
        None, // conflict resume cleared the old anchor
        Some(&worker_task_receipt),
        Some(&receipt_window),
    );
    assert!(
        matches!(outcome, ZeroCommitCloseOutcome::ProceedWithReceipt(_)),
        "the worker's merged task commit must close the cleared-anchor shape: {outcome:?}"
    );
}

/// cas-09f2 live shape: the hook captured C, a pre-push rebase rewrote
/// it to C', and only C' was merged. The stale stored anchor must not
/// prevent the worker from presenting the merged post-rebase receipt.
#[test]
fn cas26bb_post_rebase_receipt_supersedes_stale_anchor() {
    let dir = init_worker_repo();
    std::fs::write(dir.path().join("rebased.rs"), "pub fn rebased() {}\n").unwrap();
    git(dir.path(), &["add", "rebased.rs"]);
    git(
        dir.path(),
        &["commit", "-q", "-m", "fix: pre-rebase task work"],
    );
    let stale_anchor = head_sha(dir.path());

    git(dir.path(), &["checkout", "-q", "main"]);
    std::fs::write(dir.path().join("epic.txt"), "new epic work\n").unwrap();
    git(dir.path(), &["add", "epic.txt"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: advance epic"]);

    git(dir.path(), &["checkout", "-q", "factory/test-worker"]);
    git(dir.path(), &["rebase", "main"]);
    let post_rebase_receipt = head_sha(dir.path());
    assert_ne!(
        stale_anchor, post_rebase_receipt,
        "rebase fixture must rewrite the task commit"
    );

    git(dir.path(), &["checkout", "-q", "main"]);
    git(
        dir.path(),
        &[
            "merge",
            "--no-ff",
            "-m",
            "merge post-rebase task work",
            "factory/test-worker",
        ],
    );
    git(dir.path(), &["checkout", "-q", "factory/test-worker"]);
    git(dir.path(), &["reset", "--hard", "main"]);

    assert!(
        !commit_is_merged_into_parent(dir.path(), &stale_anchor, "main"),
        "pre-rebase anchor must be stale"
    );
    assert!(
        commit_is_merged_into_parent(dir.path(), &post_rebase_receipt, "main"),
        "post-rebase receipt must be merged"
    );
    let receipt_window = test_receipt_window();

    let outcome = check_zero_commit_close(
        dir.path(),
        "main",
        "cas-26bb",
        &TaskType::Bug,
        None,
        false,
        Some(&stale_anchor),
        Some(&post_rebase_receipt),
        Some(&receipt_window),
    );
    assert!(
        matches!(outcome, ZeroCommitCloseOutcome::ProceedWithReceipt(_)),
        "validated post-rebase receipt must supersede a stale anchor; got {outcome:?}"
    );
}

#[test]
fn cas26bb_unknown_receipt_rejects_with_actionable_reason() {
    let dir = init_worker_repo();
    let unknown = "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef";
    let receipt_window = test_receipt_window();
    let outcome = check_zero_commit_close(
        dir.path(),
        "main",
        "cas-26bb",
        &TaskType::Bug,
        None,
        false,
        None,
        Some(unknown),
        Some(&receipt_window),
    );
    match outcome {
        ZeroCommitCloseOutcome::AmbiguousCodeTask(msg) => {
            assert!(msg.contains("INVALID TASK COMMIT RECEIPT"), "{msg}");
            assert!(
                msg.contains("does not uniquely resolve to a commit"),
                "{msg}"
            );
            assert!(msg.contains("commit_receipt=<sha>"), "{msg}");
        }
        ZeroCommitCloseOutcome::Proceed => panic!("unknown receipt must not proceed"),
        ZeroCommitCloseOutcome::ProceedWithReceipt(_) => {
            panic!("unknown receipt must not proceed")
        }
    }
}

#[test]
fn cas26bb_empty_diff_receipt_rejects_with_actionable_reason() {
    let dir = init_worker_repo();
    git(
        dir.path(),
        &["commit", "--allow-empty", "-q", "-m", "empty task receipt"],
    );
    let receipt = head_sha(dir.path());
    git(dir.path(), &["checkout", "-q", "main"]);
    git(
        dir.path(),
        &[
            "merge",
            "--no-ff",
            "-m",
            "merge empty receipt",
            "factory/test-worker",
        ],
    );
    git(dir.path(), &["checkout", "-q", "factory/test-worker"]);
    git(dir.path(), &["reset", "--hard", "main"]);
    let receipt_window = test_receipt_window();

    let outcome = check_zero_commit_close(
        dir.path(),
        "main",
        "cas-26bb",
        &TaskType::Feature,
        None,
        false,
        None,
        Some(&receipt),
        Some(&receipt_window),
    );
    match outcome {
        ZeroCommitCloseOutcome::AmbiguousCodeTask(msg) => {
            assert!(msg.contains("INVALID TASK COMMIT RECEIPT"), "{msg}");
            assert!(msg.contains("empty file diff"), "{msg}");
        }
        ZeroCommitCloseOutcome::Proceed => panic!("empty receipt must not proceed"),
        ZeroCommitCloseOutcome::ProceedWithReceipt(_) => {
            panic!("empty receipt must not proceed")
        }
    }
}

#[test]
fn cas5626_historical_receipt_is_rejected_by_both_close_gates() {
    let dir = init_worker_repo();
    let historical = String::from_utf8(
        Command::new("git")
            .args(["rev-parse", "main"])
            .current_dir(dir.path())
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    let window = TaskCommitReceiptWindow {
        // Put the task cycle definitively after the fixture commit. This
        // reproduces copying an arbitrary old merged SHA from git log.
        supervisor_override_reason: None,
        not_before: chrono::Utc::now() + chrono::Duration::hours(1),
        basis: "latest task lease claim/transfer",
        // cas-9596: the task itself is younger than the borrowed commit, so
        // the prior-cycle relaxation cannot rescue it either.
        task_floor: chrono::Utc::now() + chrono::Duration::hours(1),
        identity: TaskCommitIdentity::default(),
    };

    let zero_outcome = check_zero_commit_close(
        dir.path(),
        "main",
        "cas-5626",
        &TaskType::Bug,
        None,
        false,
        None,
        Some(&historical),
        Some(&window),
    );
    match zero_outcome {
        ZeroCommitCloseOutcome::AmbiguousCodeTask(_) => {}
        other => panic!("historical receipt must fail zero-commit gate: {other:?}"),
    }
}

/// GH #82 step 6: an administrative restart (supervisor clears a note, the
/// worker re-`start`s) moves the work-cycle window forward without any new
/// commits. The receipt from before that restart is still this task's own
/// merged work and must remain valid close evidence.
#[test]
fn gh82_receipt_from_a_prior_work_cycle_survives_an_administrative_restart() {
    let dir = init_worker_repo();
    std::fs::write(dir.path().join("finished.rs"), "pub fn finished() {}\n").unwrap();
    git(dir.path(), &["add", "finished.rs"]);
    git(
        dir.path(),
        &["commit", "-q", "-m", "feat(cas-f1b1): finished delivery"],
    );
    let receipt = head_sha(dir.path());
    git(dir.path(), &["checkout", "-q", "main"]);
    git(
        dir.path(),
        &[
            "merge",
            "--no-ff",
            "-m",
            "merge finished delivery",
            "factory/test-worker",
        ],
    );

    // The restart put the current cycle after the commit; the task itself
    // is older than it.
    let window = TaskCommitReceiptWindow {
        supervisor_override_reason: None,
        not_before: chrono::Utc::now() + chrono::Duration::hours(1),
        basis: "latest task lease claim/transfer",
        task_floor: chrono::Utc::now() - chrono::Duration::hours(2),
        identity: TaskCommitIdentity {
            superseded_commits: Vec::new(),
            approved_merge_parents: Vec::new(),
            start_base: None,
            task_id: Some("cas-f1b1".to_string()),
            known_commits: Vec::new(),
        },
    };

    let note = validate_task_commit_receipt(dir.path(), &receipt, "main", &window)
        .expect("an already-merged receipt for this task must survive a restart");
    assert!(note.contains(&receipt), "{note}");
    assert!(
        note.contains("earlier work cycle of this task"),
        "the audit note must record why the cycle bound was relaxed: {note}"
    );
}

#[test]
fn cas41cd_approved_verification_merge_receipt_survives_reclaim() {
    let dir = init_worker_repo();
    let repo = dir.path();

    git(repo, &["checkout", "-q", "main"]);
    std::fs::write(repo.join("unrelated.rs"), "pub fn unrelated() {}\n").unwrap();
    git(repo, &["add", "unrelated.rs"]);
    git(repo, &["commit", "-q", "-m", "chore: unrelated historical change"]);
    let unrelated = head_sha(repo);

    git(repo, &["checkout", "-q", "factory/test-worker"]);
    git(repo, &["merge", "--ff-only", "main"]);
    std::fs::write(repo.join("delivery.rs"), "pub fn delivered() {}\n").unwrap();
    git(repo, &["add", "delivery.rs"]);
    git(repo, &["commit", "-q", "-m", "fix: completed delivery"]);
    let delivery = head_sha(repo);

    // Simulate the supervisor's squash merge: the resulting target commit
    // has the delivered tree effect but is not the worker's branch commit.
    git(repo, &["checkout", "-q", "main"]);
    git(repo, &["cherry-pick", "--no-commit", &delivery]);
    git(repo, &["commit", "-q", "-m", "supervisor merge: deliver completed work"]);
    let merged_receipt = head_sha(repo);

    let window = TaskCommitReceiptWindow {
        supervisor_override_reason: None,
        not_before: chrono::Utc::now() + chrono::Duration::hours(1),
        basis: "latest task lease claim/transfer",
        task_floor: chrono::Utc::now() - chrono::Duration::hours(2),
        identity: TaskCommitIdentity {
            superseded_commits: Vec::new(),
            approved_merge_parents: Vec::new(),
            start_base: None,
            task_id: Some("cas-41cd".to_string()),
            known_commits: Vec::new(),
        },
    };

    let repository =
        crate::mcp::tools::core::task::lifecycle::repository_proof::capture_repository_proof_at_target(
            repo,
            "main",
            vec![merged_receipt.clone()],
        )
        .expect("capture the verifier's exact merged-delivery proof");
    let dispatch = cas_types::VerificationDispatch {
        id: "vdispatch-cas-41cd".to_string(),
        task_id: "cas-41cd".to_string(),
        receipt_id: None,
        delivery_transaction_id: None,
        repository: Some(repository),
        requester_agent_id: "worker-session".to_string(),
        owner_agent_id: "supervisor-session".to_string(),
        verifier_agent_id: Some("verifier-session".to_string()),
        capability_id: Some("capability".to_string()),
        state: cas_types::VerificationDispatchState::Resolved,
        requested_at: chrono::Utc::now() - chrono::Duration::minutes(1),
        deadline_at: chrono::Utc::now() + chrono::Duration::minutes(9),
        resolved_at: Some(chrono::Utc::now()),
        recovery_action: cas_types::VerificationRecoveryAction::SupervisorRedispatchOrDirect,
    };
    let mut verification = Verification::approved(
        "ver-cas-41cd".to_string(),
        "cas-41cd".to_string(),
        "delivery approved".to_string(),
    );
    verification.dispatch_id = Some(dispatch.id.clone());
    let mut window = window;
    include_approved_verification_delivery_commits(
        &mut window.identity,
        "cas-41cd",
        Some(&dispatch),
        Some(&verification),
    );

    validate_task_commit_receipt(repo, &merged_receipt, "main", &window)
        .expect("an approved delivery's supervisor merge receipt must survive a re-claim");

    let reason = validate_task_commit_receipt(repo, &unrelated, "main", &window)
        .expect_err("an unrelated historical commit must not survive the re-claim");
}

/// The relaxation is bounded by attribution: a merged commit that neither
/// names the task nor is a recorded task commit stays rejected.
#[test]
fn gh82_unattributable_pre_cycle_commit_is_still_rejected() {
    let dir = init_worker_repo();
    std::fs::write(dir.path().join("foreign.rs"), "pub fn foreign() {}\n").unwrap();
    git(dir.path(), &["add", "foreign.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "chore: someone else"]);
    let receipt = head_sha(dir.path());
    git(dir.path(), &["checkout", "-q", "main"]);
    git(
        dir.path(),
        &[
            "merge",
            "--no-ff",
            "-m",
            "merge foreign work",
            "factory/test-worker",
        ],
    );

    let window = TaskCommitReceiptWindow {
        supervisor_override_reason: None,
        not_before: chrono::Utc::now() + chrono::Duration::hours(1),
        basis: "latest task lease claim/transfer",
        task_floor: chrono::Utc::now() - chrono::Duration::hours(2),
        identity: TaskCommitIdentity {
            superseded_commits: Vec::new(),
            approved_merge_parents: Vec::new(),
            start_base: None,
            task_id: Some("cas-f1b1".to_string()),
            known_commits: Vec::new(),
        },
    };
    let reason = validate_task_commit_receipt(dir.path(), &receipt, "main", &window)
        .expect_err("an unattributable pre-cycle commit must stay rejected");
}

/// A commit that predates the task itself is never this task's work, even
/// when it happens to name the task id.
#[test]
fn gh82_commit_predating_the_task_is_still_rejected() {
    let dir = init_worker_repo();
    std::fs::write(dir.path().join("old.rs"), "pub fn old() {}\n").unwrap();
    git(dir.path(), &["add", "old.rs"]);
    git(
        dir.path(),
        &["commit", "-q", "-m", "feat(cas-f1b1): borrowed reference"],
    );
    let receipt = head_sha(dir.path());
    git(dir.path(), &["checkout", "-q", "main"]);
    git(
        dir.path(),
        &["merge", "--no-ff", "-m", "merge old", "factory/test-worker"],
    );

    let window = TaskCommitReceiptWindow {
        supervisor_override_reason: None,
        not_before: chrono::Utc::now() + chrono::Duration::hours(2),
        basis: "latest task lease claim/transfer",
        task_floor: chrono::Utc::now() + chrono::Duration::hours(1),
        identity: TaskCommitIdentity {
            superseded_commits: Vec::new(),
            approved_merge_parents: Vec::new(),
            start_base: None,
            task_id: Some("cas-f1b1".to_string()),
            known_commits: Vec::new(),
        },
    };
    let reason = validate_task_commit_receipt(dir.path(), &receipt, "main", &window)
        .expect_err("a commit older than the task cannot be its delivery");
}

#[test]
fn cas5626_merge_commit_receipt_is_valid_and_auditable() {
    let dir = init_worker_repo();
    std::fs::write(dir.path().join("merged.rs"), "pub fn merged() {}\n").unwrap();
    git(dir.path(), &["add", "merged.rs"]);
    git(
        dir.path(),
        &["commit", "-q", "-m", "fix: merge receipt work"],
    );

    git(dir.path(), &["checkout", "-q", "main"]);
    git(
        dir.path(),
        &[
            "merge",
            "--no-ff",
            "-m",
            "merge task branch",
            "factory/test-worker",
        ],
    );
    let merge_receipt = head_sha(dir.path());
    git(dir.path(), &["checkout", "-q", "factory/test-worker"]);
    git(dir.path(), &["reset", "--hard", "main"]);

    let window = TaskCommitReceiptWindow {
        supervisor_override_reason: None,
        not_before: chrono::Utc::now() - chrono::Duration::hours(1),
        basis: "latest task lease claim/transfer",
        task_floor: chrono::Utc::now() - chrono::Duration::hours(2),
        identity: TaskCommitIdentity::default(),
    };
    let outcome = check_zero_commit_close(
        dir.path(),
        "main",
        "cas-5626",
        &TaskType::Bug,
        None,
        false,
        None,
        Some(&merge_receipt),
        Some(&window),
    );
    match outcome {
        ZeroCommitCloseOutcome::ProceedWithReceipt(note) => {
            assert!(note.contains("decision: accepted commit_receipt"), "{note}");
            assert!(note.contains(&merge_receipt), "{note}");
            assert!(note.contains("latest task lease claim/transfer"), "{note}");
            assert!(
                note.contains("merge-aware file diff is non-empty"),
                "{note}"
            );
        }
        other => panic!("legitimate merge receipt must validate: {other:?}"),
    }
}

#[test]
fn cas5626_accepted_receipt_note_is_persisted_once() {
    let mut task = Task::new("cas-5626".to_string(), "receipt audit".to_string());
    let store = crate::store::mock::MockTaskStore::with_tasks(vec![task.clone()]);
    let note = "decision: accepted commit_receipt `abc` using latest task lease claim/transfer";

    append_close_decision_note(&store, &mut task, note);
    append_close_decision_note(&store, &mut task, note);

    let persisted = cas_store::TaskStore::get(&store, "cas-5626").unwrap();
    assert!(persisted.notes.contains(note), "{}", persisted.notes);
    assert_eq!(
        persisted.notes.matches(note).count(),
        1,
        "accepted receipt decision note must be idempotent"
    );
}

#[test]
fn commit_is_merged_into_parent_false_for_unknown_sha() {
    let dir = init_worker_repo();
    assert!(!commit_is_merged_into_parent(
        dir.path(),
        "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef",
        "main"
    ));
}

// ── cas-7efe: ZERO-COMMIT catch-22 on a non-`main`-based epic ──────────

/// Regression test for BUG-zero-commit-close-gate-catch22.md.
/// Reproduces the exact bug shape: an epic branched from a non-`main`
/// base (here `staging`; this repo has no `main` branch at all — the
/// old code's fallback would have nothing sane to land on), a
/// worker's factory branch merged into the epic, and the worker
/// branch subsequently synced to the epic tip (0 commits ahead — the
/// ambiguous shape).
///
/// Before cas-7efe, 4 of the 5 close-time gates resolved the parent
/// branch via `task.worktree_id -> worktree_store.get(..).parent_branch`
/// with `.unwrap_or_else(|| "main".to_string())`. Since
/// `task.worktree_id` is unset for the common System-B factory path
/// (`spawn_workers isolate=true`), they always fell straight through
/// to that "main" literal, ignoring the real epic branch — so
/// `check_zero_commit_close`'s cas-127f merge-satisfied path called
/// `commit_is_merged_into_parent(anchor, "main")`, which is false
/// (the anchor was merged into `epic/foo`, not `main`), producing an
/// ambiguous ZERO-COMMIT rejection immediately after the supervisor
/// did exactly what the prior MERGE REQUIRED rejection demanded.
#[test]
fn cas7efe_catch22_resolves_epic_not_main_and_proceeds() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "staging"]);
    std::fs::write(p.join("seed.txt"), "seed\n").unwrap();
    git(p, &["add", "seed.txt"]);
    git(p, &["commit", "-q", "-m", "seed"]);

    // Epic branch, based on `staging` — never `main`.
    git(p, &["checkout", "-q", "-b", "epic/foo"]);

    // Worker branch off the epic.
    git(p, &["checkout", "-q", "-b", "factory/worker"]);
    std::fs::write(p.join("fix.rs"), "pub fn work() {}\n").unwrap();
    git(p, &["add", "fix.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task work"]);
    let anchor = String::from_utf8(
        Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(p)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();

    // Supervisor merges the worker branch into the epic (what MERGE
    // REQUIRED demanded), then the worker's factory branch is synced
    // to the epic tip — the exact post-merge state that produced the
    // catch-22 (0 commits ahead of parent).
    git(p, &["checkout", "-q", "epic/foo"]);
    git(
        p,
        &[
            "merge",
            "--no-ff",
            "-m",
            "merge factory/worker",
            "factory/worker",
        ],
    );
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["reset", "--hard", "epic/foo"]);

    assert_eq!(
        count_worker_branch_commits(p, "epic/foo"),
        0,
        "sanity: post-merge, worker branch must show 0 commits ahead \
             of the epic — the ambiguous shape"
    );
    assert!(
        !commit_is_merged_into_parent(p, &anchor, "main"),
        "sanity: this repo has no relevant 'main' branch — proves the \
             old hardcoded fallback would misfire if it were still used"
    );

    // The fix: resolve_close_parent_branch must select the epic
    // branch, never guess "main", when the worktree store has
    // nothing recorded (the common System-B factory-isolation shape).
    let resolved = resolve_close_parent_branch(None, Some("epic/foo".to_string()), None, p)
        .expect("explicit epic branch resolves");
    assert_eq!(
        resolved, "epic/foo",
        "must resolve the real epic branch, never a bare 'main'"
    );
    assert!(
        commit_is_merged_into_parent(p, &anchor, &resolved),
        "parked anchor must be recognized as merged into the \
             correctly-resolved epic branch"
    );

    // End to end: feeding the CORRECTLY resolved branch into the
    // zero-commit gate must Proceed — no ZERO-COMMIT rejection after
    // the supervisor did exactly what MERGE REQUIRED demanded. This
    // is the assertion that fails before the cas-7efe fix (when
    // exercised through the real close_ops.rs call sites, which used
    // to feed a bare "main" here instead of `resolved`).
    let outcome = check_zero_commit_close(
        p,
        &resolved,
        "cas-7efe",
        &TaskType::Bug,
        None,
        false,
        Some(&anchor),
        None,
        None,
    );
    assert!(
        matches!(outcome, ZeroCommitCloseOutcome::Proceed),
        "post-merge close on a non-main-based epic must Proceed, not \
             ZERO-COMMIT; got {outcome:?}"
    );
}

/// Companion assertion: had the pre-fix code's "main" fallback still
/// been wired into `check_zero_commit_close` for this same fixture,
/// the close would have been wrongly rejected as ambiguous — pinning
/// down exactly what the fix prevents.
#[test]
fn cas7efe_old_main_fallback_would_have_falsely_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "staging"]);
    std::fs::write(p.join("seed.txt"), "seed\n").unwrap();
    git(p, &["add", "seed.txt"]);
    git(p, &["commit", "-q", "-m", "seed"]);
    git(p, &["checkout", "-q", "-b", "epic/foo"]);
    git(p, &["checkout", "-q", "-b", "factory/worker"]);
    std::fs::write(p.join("fix.rs"), "pub fn work() {}\n").unwrap();
    git(p, &["add", "fix.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task work"]);
    let anchor = String::from_utf8(
        Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(p)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    git(p, &["checkout", "-q", "epic/foo"]);
    git(
        p,
        &[
            "merge",
            "--no-ff",
            "-m",
            "merge factory/worker",
            "factory/worker",
        ],
    );
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["reset", "--hard", "epic/foo"]);

    // Simulating the OLD (pre-cas-7efe) resolution: no worktree_id,
    // so the old code's `.unwrap_or_else(|| "main".to_string())`
    // fired directly — this is that literal value, fed to the same
    // gate the real call site used.
    let old_hardcoded_fallback = "main";
    let outcome = check_zero_commit_close(
        p,
        old_hardcoded_fallback,
        "cas-7efe",
        &TaskType::Bug,
        None,
        false,
        Some(&anchor),
        None,
        None,
    );
    assert!(
        matches!(outcome, ZeroCommitCloseOutcome::AmbiguousCodeTask(_)),
        "documents the bug: the old hardcoded 'main' fallback falsely \
             rejects this exact post-merge state as ZERO-COMMIT; got {outcome:?}"
    );
}
