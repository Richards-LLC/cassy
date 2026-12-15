//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/review_tier.rs` that need the `cas` application.

use cas_types::Task;

use crate::mcp::tools::core::task::lifecycle::review_tier::{
    FORCE_VERIFIER_LABEL, VerificationTier, tier_for_delivery,
};

/// The cas-b01a lane: `main` changed guard code after the lane's recorded
/// start, the lane synced with it and then delivered `path`.
fn delivery_after_main_changed_a_guard(path: &str) -> (tempfile::TempDir, Task) {
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git").arg("-C").arg(repo.path()).args(args).output().unwrap();
        assert!(output.status.success(), "{args:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    git(&["init", "-q", "-b", "main"]);
    let commit = |path: &str| {
        let file = repo.path().join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, path).unwrap();
        git(&["add", "-A"]);
        git(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", path]);
        git(&["rev-parse", "HEAD"])
    };
    let start = commit("src/lib.rs");
    git(&["branch", "factory/worker"]);
    commit("crates/cas-hooks/src/guard.rs");
    git(&["checkout", "-q", "factory/worker"]);
    git(&["merge", "-q", "main"]);
    let tip = commit(path);

    let mut task = Task::new("cas-tier".to_string(), "tier".to_string());
    task.deliverables.factory_branch_anchor = Some(tip);
    task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: cas_types::WorkTarget { repo_selector: "project:test".into(), target_branch: "main".into() },
        assignee: "worker".into(),
        branch: "factory/worker".into(),
        base_sha: start,
    });
    (repo, task)
}

/// The target's guard change is not the delivery's. An unmeasurable delivery
/// keeps today's verifier, and the supervisor's label overrides Tier 0.
#[test]
fn delivery_keeps_its_own_tier_when_main_changes_a_guard_cas_10da() {
    let (repo, task) = delivery_after_main_changed_a_guard("hub-web/src/lanes.ts");
    assert_eq!(tier_for_delivery(&task, repo.path()).unwrap().tier, VerificationTier::Standard);

    let (repo, mut task) = delivery_after_main_changed_a_guard("docs/guide.md");
    let tip = task.deliverables.factory_branch_anchor.take().unwrap();
    assert_eq!(tier_for_delivery(&task, repo.path()), None, "no anchor stays on today's path");
    task.deliverables.factory_branch_anchor = Some(tip.clone());
    let measured = tier_for_delivery(&task, repo.path()).unwrap();
    assert_eq!(measured.tier, VerificationTier::Mechanical);
    assert_eq!(measured.tip, tip);

    task.labels.push(FORCE_VERIFIER_LABEL.to_string());
    assert_eq!(tier_for_delivery(&task, repo.path()).unwrap().tier, VerificationTier::Standard);
}

#[test]
fn delivery_that_changes_a_guard_still_escalates() {
    let (repo, task) = delivery_after_main_changed_a_guard("crates/cas-hooks/src/own.rs");
    assert_eq!(tier_for_delivery(&task, repo.path()).unwrap().tier, VerificationTier::Adversarial);
}
