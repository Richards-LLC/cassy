use super::*;
use cas_store::TaskStore;
use cas_types::{Dependency, DependencyType, Task, TaskStatus, TaskType};
use serde_json::json;

pub fn active_ready_epic(stores: &DirectorStores, task_id: &str) {
    let mut epic = Task::new("cas-active".into(), "Active work".into());
    epic.task_type = TaskType::Epic;
    epic.status = TaskStatus::InProgress;
    stores.task_store.add(&epic).unwrap();
    stores.task_store.add_dependency(&Dependency::new(
        task_id.into(), epic.id, DependencyType::ParentChild,
    )).unwrap();
}

// app-include: cas-cli/tests/factory_app/pending_delivery.rs

#[cfg(unix)]
pub fn pending_delivery_fixture(env: &mut crate::test_env_guard::TestEnvGuard) -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt;

    let project = tempfile::tempdir().unwrap();
    let repo = project.path();
    let bare = repo.join("origin.git");
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git").current_dir(repo).args(args).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "--bare", "origin.git"]);
    git(&["init", "-b", "main"]);
    git(&["config", "user.name", "Fixture"]);
    git(&["config", "user.email", "fixture@example.invalid"]);
    let slug = format!("fixture/delivery-{}", repo.file_name().unwrap().to_str().unwrap());
    let url = format!("https://github.com/{slug}");
    git(&["config", &format!("url.{}.insteadOf", bare.display()), &url]);
    git(&["remote", "add", "origin", &url]);
    git(&["commit", "--allow-empty", "-m", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    git(&["push", "origin", "main"]);
    git(&["switch", "-c", "factory/local-only"]);
    git(&["commit", "--allow-empty", "-m", "delivery"]);
    let anchor = git(&["rev-parse", "HEAD"]);
    git(&["push", bare.to_str().unwrap(), "HEAD:refs/heads/factory/delivered", "HEAD:refs/heads/factory/reused"]);
    git(&["update-ref", "refs/remotes/origin/factory/local-only", &anchor]);

    let cas = crate::store::init_cas_dir(repo).unwrap();
    std::fs::write(cas.join("config.toml"), "[project]\ncanonical_id = \"pending-fixture\"\n").unwrap();
    let store = crate::store::open_task_store(&cas).unwrap();
    store.init().unwrap();
    let stores = DirectorStores::open(&cas).unwrap();
    for (id, branch, tip) in [
        ("cas-delivered", "factory/delivered", &anchor),
        ("cas-open-pr", "factory/open-pr", &anchor),
        ("cas-queued-pr", "factory/queued-pr", &anchor),
        ("cas-local-only", "factory/local-only", &anchor),
        ("cas-reused", "factory/reused", &base),
    ] {
        let mut task = Task::new(id.into(), id.into());
        task.deliverables.record_park(Some(branch), Some(tip), None);
        if id == "cas-reused" {
            // A reused lane parked at its own start base holds no delivery.
            task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
                work_target: cas_types::WorkTarget { repo_selector: "project:fixture".into(), target_branch: "main".into() },
                assignee: "worker".into(), branch: branch.into(), base_sha: base.clone(),
            });
        }
        store.add(&task).unwrap();
        if id == "cas-delivered" {
            active_ready_epic(&stores, id);
        } else {
            store.add_dependency(&Dependency::new(id.into(), "cas-active".into(), DependencyType::ParentChild)).unwrap();
        }
    }

    // Rows that recorded only their start. A tip is submitted once an open PR
    // carries it or main contains it; a pushed branch alone is resumable work.
    let selector = "project:pending-fixture".to_string();
    let tip = |name: &str| {
        git(&["switch", "-c", &format!("tmp/{name}"), &base]);
        git(&["commit", "--allow-empty", "-m", name]);
        git(&["rev-parse", "HEAD"])
    };
    let mut queued_tip = String::new();
    for id in ["cas-start-queued", "cas-start-merged", "cas-start-unsubmitted"] {
        let branch = format!("factory/worker-{id}");
        let sha = tip(id);
        git(&["update-ref", &format!("refs/remotes/origin/{branch}"), &sha]);
        match id {
            "cas-start-queued" => queued_tip = sha,
            "cas-start-merged" => { git(&["update-ref", "refs/heads/main", &sha]); }
            _ => {}
        }
        let target = cas_types::WorkTarget { repo_selector: selector.clone(), target_branch: "main".into() };
        let mut task = Task::new(id.into(), id.into());
        task.deliverables.work_target = Some(target.clone());
        task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: target, assignee: "worker".into(), branch, base_sha: base.clone(),
        });
        store.add(&task).unwrap();
        store.add_dependency(&Dependency::new(id.into(), "cas-active".into(), DependencyType::ParentChild)).unwrap();
    }
    crate::cloud::peers_detail::save_pr_snapshot(&cas, vec![crate::cloud::peers_detail::PeerPr {
        url: None, head_sha: queued_tip, branch: "factory/worker-cas-start-queued".into(),
        number: 3, state: "OPEN".into(), in_merge_queue: true,
    }], Utc::now());

    let pulls: Vec<_> = [(1, "factory/open-pr", false), (2, "factory/queued-pr", true)]
        .into_iter().map(|(number, branch, queued)| json!({
            "number": number, "headRefName": branch, "headRefOid": anchor,
            "isInMergeQueue": queued, "updatedAt": "2026-01-01T00:00:00Z",
        })).collect();
    let response = json!({"data": {"repository": {"pullRequests": {"nodes": pulls}}}});
    let gh = repo.join("gh-fixture");
    std::fs::write(&gh, format!("#!/bin/sh\ncase \"$1 $2\" in\n'repo view') printf '%s\\n' '{{\"nameWithOwner\":\"{slug}\"}}';;\n'api graphql') printf '%s\\n' '{response}';;\n*) exit 1;;\nesac\n")).unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    env.set(crate::github_issue_attach::GH_BIN_ENV, gh);
    project
}
