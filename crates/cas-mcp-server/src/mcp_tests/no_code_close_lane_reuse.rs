//! `no_code_close_lane_reuse` tests that need nothing from the `cas` application.

use crate::test_fixtures::no_code_close::*;
use cas_types::{Task, TaskStatus, TaskType};
use rmcp::handler::server::wrapper::Parameters;
use crate::store::{open_agent_store, open_task_store};
use crate::test_env_guard::TestEnvGuard;
use cas_types::{Dependency, DependencyType};

/// GH #2022: read-only work in artifacts does not own the shared checkout.
/// Starting it must preserve another worker's branch and uncommitted edits.
#[tokio::test]
async fn no_code_start_preserves_the_shared_checkout_gh2022() {
    for (branch, no_code) in [("main", true), ("factory/other-cas-2022", true), ("factory/other-cas-2022", false)] {
        let mut env = TestEnvGuard::temp_home();
        let f = fixture(&mut env, "main");
        let repo = f.dir.path();
        if branch != "main" {
            git(repo, &["switch", "-qc", branch]);
        }
        std::fs::write(repo.join(".gitignore"), ".cas/\ndurable-artifacts/\nshared-edits/\n").unwrap();
        let before = git(repo, &["status", "--porcelain"]);
        let tip = git(repo, &["rev-parse", "HEAD"]);
        let agents = open_agent_store(&f.cas_dir()).unwrap();
        let mut worker = agents.get("nocode-worker-session").unwrap();
        worker.metadata.insert("clone_path".into(), repo.display().to_string());
        agents.update(&worker).unwrap();
        let id = "cas-a2022";
        let mut task = assigned(id, TaskType::Task, "main");
        task.status = TaskStatus::Open;
        if no_code {
            task.execution_note = Some("no-code".into());
            task.external_ref = Some(PROOF.into());
        }
        f.put(&task);
        let result = f.worker.task(Parameters(serde_json::from_value(serde_json::json!({
            "action":"start", "id":id,
        })).unwrap())).await;
        if no_code {
            assert!(result.is_ok(), "{result:?}");
            assert_eq!(f.task(id).status, TaskStatus::InProgress, "{result:?}");
            assert!(f.task(id).deliverables.factory_branch_start.is_none());
        } else {
            assert!(result.is_err(), "{result:?}");
            assert_eq!(f.task(id).status, TaskStatus::Open);
        }
        assert_eq!(git(repo, &["rev-parse", "HEAD"]), tip);
        assert_eq!(git(repo, &["branch", "--show-current"]), branch);
        assert_eq!(git(repo, &["status", "--porcelain"]), before);
    }
}

/// GH2022: queue admission reads the declared task before judging a shared
/// checkout. A no-code task never acquires or mutates that checkout.
#[test]
fn shared_queue_checkout_rebinds_only_executable_work_gh2022() {
    let mut env = TestEnvGuard::temp_home();
    for (no_code, dirty, foreign_active) in [(false, false, false), (false, true, false), (false, false, true), (true, true, true)] {
        let f = fixture(&mut env, "main");
        let root = f.cas_dir();
        let checkout = root.join("worktrees").join(WORKER);
        git(f.dir.path(), &["worktree", "remove", checkout.to_str().unwrap()]);
        git(f.dir.path(), &["switch", "-c", "factory/retired-worker"]);
        let agents = open_agent_store(&root).unwrap();
        let mut worker = agents.get("nocode-worker-session").unwrap();
        worker.metadata.insert("clone_path".into(), f.dir.path().display().to_string());
        agents.update(&worker).unwrap();
        let mut task = assigned("cas-shared-queue", TaskType::Task, "main");
        task.status = TaskStatus::Open;
        task.execution_note = no_code.then(|| "no-code".into());
        f.put(&task);
        if foreign_active {
            let mut other = assigned("cas-other-active", TaskType::Task, "main");
            other.assignee = Some("another-worker".into());
            f.put(&other);
        }
        if dirty { std::fs::write(f.dir.path().join("operator-draft.txt"), "unsaved\n").unwrap(); }
        let before = git(f.dir.path(), &["status", "--porcelain"]);
        let result = crate::worker_task_queue::ensure_owned_queue_checkout(&root, &worker, Some(&task.id));
        assert_eq!(result.is_ok(), no_code || (!dirty && !foreign_active), "{result:?}");
        assert_eq!(git(f.dir.path(), &["status", "--porcelain"]), before);
        if no_code || dirty || foreign_active {
            assert_eq!(git(f.dir.path(), &["branch", "--show-current"]), "factory/retired-worker");
        } else {
            assert_eq!(crate::factory_isolation::classify_worker_binding(&worker.name,
                crate::factory_isolation::branch_at(f.dir.path()).as_deref()), crate::factory_isolation::WorkerBinding::Own);
        }
    }
}

/// GH #2384: an operations-only epic whose branch is the repository's root
/// commit has no structural range to lint. Its approved epic verification and
/// code-free children close it by the ordinary path; a child code delivery
/// keeps the pre-close hook and its refusal.
#[tokio::test]
async fn ops_only_epic_on_root_commit_closes_by_ordinary_path_gh2384() {
    use cas_types::{Verification, VerificationStatus, VerificationType};
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    let epic_branch = "epic/ops-cas-e2384";
    let f = fixture(&mut env, epic_branch);
    let root = git(f.dir.path(), &["rev-parse", epic_branch]);
    assert!(git(f.dir.path(), &["rev-list", "--parents", "-n1", &root]).split_whitespace().count() == 1);
    let mut epic = assigned("cas-e2384", TaskType::Epic, epic_branch);
    epic.assignee = None;
    epic.branch = Some(epic_branch.into());
    epic.epic_verification_owner = Some("nocode-supervisor-session".into());
    f.put(&epic);
    let mut child = assigned("cas-c2384", TaskType::Chore, epic_branch);
    child.status = TaskStatus::Closed;
    child.assignee = None;
    child.execution_note = Some("no-code".into());
    child.external_ref = Some(PROOF.into());
    child.deliverables.commit_hash = Some(root.clone());
    f.put(&child);
    open_task_store(&f.cas_dir()).unwrap().add_dependency(&Dependency::new(
        child.id.clone(), epic.id.clone(), DependencyType::ParentChild,
    )).unwrap();
    let mut verdict = Verification::new("ver-e2384".into(), epic.id.clone());
    verdict.verification_type = VerificationType::Epic;
    verdict.status = VerificationStatus::Approved;
    verdict.summary = "Operations epic reviewed".into();
    crate::test_fixtures::recovery_delivery::record_late_verdict(
        &f.cas_dir(), "nocode-supervisor-session", verdict, VerificationStatus::Rejected,
    );
    let close = serde_json::json!({"action":"close", "id":epic.id, "reason":"All operations children verified"});

    let refused = call(&f.supervisor, close.clone()).await;
    assert!(refused.contains("G-41"), "a child code delivery keeps the hook: {refused}");
    assert_ne!(f.task(&epic.id).status, TaskStatus::Closed);

    // cas-9b06: an integration batch alone is a recorded delivery too.
    child.deliverables.commit_hash = None;
    child.deliverables.integration_batch = Some(cas_types::IntegrationBatchEvidence {
        branch: "batch/ops".into(), tip: root.clone(), base: root.clone(), delivered_head: root.clone(),
        supervisor_id: "nocode-supervisor-session".into(), recorded_at: chrono::Utc::now(),
    });
    f.put(&child);
    let refused = call(&f.supervisor, close.clone()).await;
    assert!(refused.contains("G-41"), "an integration batch keeps the hook: {refused}");
    assert_ne!(f.task(&epic.id).status, TaskStatus::Closed);

    child.deliverables.integration_batch = None;
    f.put(&child);

    // GH #2411: the repository is on GitHub with no merge queue and no
    // declared required checks. The root-commit epic has no delivery, so no
    // CI authority is owed for it.
    let gh = env.home().join("gh");
    crate::test_paths::warm_stub(&gh, r#"#!/bin/sh
case "$1 $2" in
'repo view') printf '%s\n' '{"nameWithOwner":"acme/epic"}' ;;
'api graphql') printf '%s\n' '{"data":{"repository":{"mergeQueue":null}}}' ;;
*) exit 1 ;;
esac
"#);
    env.set(crate::github_issue_attach::GH_BIN_ENV, &gh);
    let bare = f._origin.path().to_str().unwrap();
    git(f.dir.path(), &["config", &format!("url.{bare}.insteadOf"), "https://github.com/acme/epic"]);
    git(f.dir.path(), &["config", "remote.origin.url", "https://github.com/acme/epic"]);

    let response = call(&f.supervisor, close).await;
    let closed = f.task(&epic.id);
    assert_eq!(closed.status, TaskStatus::Closed, "{response}");
    assert!(closed.notes.contains("ver-e2384"), "audit names the verdict: {}", closed.notes);
}

#[tokio::test]
async fn pushed_identity_g59_refuses_empty_and_unpushed_work() {
    let mut env = TestEnvGuard::temp_home();
    for mode in ["empty", "unpushed", "local-ahead", "landed-anchor-ahead"] {
        let f = fixture(&mut env, "main");
        let id = "cas-89d85";
        let (checkout, lane) = issue_delivery(&f, id, "main");
        if mode != "unpushed" { git(&checkout, &["push", "-q", "origin", &lane]); }
        if mode != "empty" {
            std::fs::write(checkout.join("feature.rs"), "pub fn feature() {}\n").unwrap();
            git(&checkout, &["add", "feature.rs"]);
            git(&checkout, &["commit", "-qm", "feat(cas-89d85): unpushed delivery"]);
        }
        let receipt = (mode == "landed-anchor-ahead").then(|| {
            let base = git(&checkout, &["rev-parse", "main"]);
            let mut task = f.task(id);
            task.deliverables.factory_branch_anchor = Some(base.clone());
            f.put(&task);
            base
        });
        let response = call(&f.worker, serde_json::json!({
            "action":"close", "id":id, "reason":"Attempt delivery", "commit_receipt":receipt,
        })).await;
        assert!(crate::gates::codes_in(&response).contains(&"G-59"), "{mode}: {response}");
        assert_eq!(f.task(id).status, TaskStatus::InProgress);
    }
}
