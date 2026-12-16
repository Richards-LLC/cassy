use super::{checkout_task_beside_parked_delivery, reconcile_reused_factory_branch, ReusedFactoryBranchStart};
use std::path::Path;
use crate::bounded_process::Command;

fn git(path: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(path)
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn repo() -> tempfile::TempDir {
    let repo = tempfile::tempdir().expect("temp repo");
    git(repo.path(), &["init", "-b", "main"]);
    git(repo.path(), &["config", "user.email", "cas-test@example.invalid"]);
    git(repo.path(), &["config", "user.name", "Cassy Test"]);
    std::fs::write(repo.path().join("base"), "base\n").expect("base file");
    git(repo.path(), &["add", "base"]);
    git(repo.path(), &["commit", "-m", "base"]);
    repo
}

/// cas-8bc4: an epic target branch that exists neither locally nor on
/// origin must be refused naming that branch, never passed to git as an
/// empty start point, and must leave no task branch behind.
#[test]
fn missing_target_branch_is_refused_by_name_and_creates_no_task_branch() {
    let repo = repo();
    let target = "epic/never-pushed";
    for require_fresh_base in [false, true] {
        let error = checkout_task_beside_parked_delivery(
            repo.path(), "test-worker", "cas-8bc4", target, require_fresh_base, &|| Ok(()),
        )
        .expect_err("missing target must be refused");
        assert!(error.contains(target), "{error}");
    }
    let branches = git(repo.path(), &["branch", "--list", "factory/*"]);
    assert!(branches.is_empty(), "no task branch may be created: {branches}");
}

/// cas-8bc4 adversarial probe: with an origin configured, a target that is
/// absent there is still refused by name; a target present only locally or
/// only on origin still starts from its own tip, never an empty start point.
#[test]
fn target_branch_present_only_locally_or_only_on_origin_still_starts() {
    let repo = repo();
    let origin = tempfile::tempdir().expect("origin dir");
    git(origin.path(), &["init", "--bare", "-b", "main"]);
    git(repo.path(), &["remote", "add", "origin", &origin.path().display().to_string()]);
    git(repo.path(), &["push", "origin", "main"]);
    git(repo.path(), &["branch", "epic/local-only"]);
    git(repo.path(), &["push", "origin", "main:refs/heads/epic/origin-only"]);

    let error = checkout_task_beside_parked_delivery(repo.path(), "test-worker", "cas-0001", "epic/absent", false, &|| Ok(()))
        .expect_err("a target absent locally and on origin is refused");
    assert!(error.contains("epic/absent"), "{error}");
    assert!(git(repo.path(), &["branch", "--list", "factory/*"]).is_empty());

    for (task, target) in [("cas-0002", "epic/local-only"), ("cas-0003", "epic/origin-only")] {
        let branch = checkout_task_beside_parked_delivery(repo.path(), "test-worker", task, target, false, &|| Ok(()))
            .expect("a target present in one place starts");
        assert_eq!(git(repo.path(), &["rev-parse", &branch]), git(repo.path(), &["rev-parse", "main"]));
    }
}

#[test]
fn merged_prior_delivery_is_reset_to_the_new_target_base() {
    let repo = repo();
    git(repo.path(), &["checkout", "-b", "factory/test-worker"]);
    std::fs::write(repo.path().join("prior"), "prior\n").expect("prior file");
    git(repo.path(), &["add", "prior"]);
    git(repo.path(), &["commit", "-m", "prior delivery"]);
    git(repo.path(), &["checkout", "main"]);
    git(repo.path(), &["merge", "--no-ff", "factory/test-worker", "-m", "merge prior delivery"]);
    git(repo.path(), &["checkout", "factory/test-worker"]);

    let result = reconcile_reused_factory_branch(repo.path(), "test-worker", "factory/test-worker", "main", None, None, None, |_| None, &|| Ok(()))
        .expect("merged prior delivery can be reset");

    assert_eq!(result, ReusedFactoryBranchStart::Reset);
    assert_eq!(
        git(repo.path(), &["rev-parse", "HEAD"]),
        git(repo.path(), &["rev-parse", "main"])
    );
}

#[test]
fn unrelated_prior_delivery_occupies_the_lane_with_commit_identity() {
    let repo = repo();
    git(repo.path(), &["checkout", "-b", "factory/test-worker"]);
    std::fs::write(repo.path().join("prior"), "prior\n").expect("prior file");
    git(repo.path(), &["add", "prior"]);
    git(repo.path(), &["commit", "-m", "prior delivery"]);
    let worker_tip = git(repo.path(), &["rev-parse", "HEAD"]);
    git(repo.path(), &["checkout", "main"]);
    std::fs::write(repo.path().join("target"), "target\n").expect("target file");
    git(repo.path(), &["add", "target"]);
    git(repo.path(), &["commit", "-m", "target work"]);
    git(repo.path(), &["checkout", "factory/test-worker"]);

    let result = reconcile_reused_factory_branch(repo.path(), "test-worker", "factory/test-worker", "main", None, None, None, |_| None, &|| Ok(()))
        .expect("unrelated prior delivery is reported, not reset");
    let ReusedFactoryBranchStart::Occupied { commit } = result else {
        panic!("unrelated prior delivery must occupy the lane: {result:?}");
    };
    let error = super::occupied_lane_refusal("factory/test-worker", &commit, "main");

    assert!(error.contains(&worker_tip), "{error}");

    assert_eq!(git(repo.path(), &["rev-parse", "HEAD"]), worker_tip);
}

/// GH #1976, #1988 (cas-f45f): a lane that lands someone else's PR, one
/// commit naming another task, resumes once the supervisor grants that
/// PR's head. Without the grant the same lane still occupies.
#[test]
fn granted_import_is_task_work_at_resume_and_ungranted_still_occupies() {
    let repo = repo();
    git(repo.path(), &["checkout", "-b", "teammate/pr"]);
    for (file, subject) in [("widget", "Add teammate widget"), ("red", "test(cas-f4a2): reuse the red test")] {
        std::fs::write(repo.path().join(file), "teammate\n").expect("teammate file");
        git(repo.path(), &["add", file]);
        git(repo.path(), &["commit", "-m", subject]);
    }
    let pr_head = git(repo.path(), &["rev-parse", "HEAD"]);
    git(repo.path(), &["checkout", "-b", "factory/test-worker", "main"]);
    git(repo.path(), &["merge", "--no-ff", "teammate/pr", "-m", "Land the teammate PR for cas-1976a"]);
    let tip = git(repo.path(), &["rev-parse", "HEAD"]);
    let identity = |grants: Vec<String>| super::close_ops::TaskCommitIdentity {
        approved_merge_parents: grants,
        task_id: Some("cas-1976a".into()),
        ..Default::default()
    };

    let ungranted = identity(Vec::new());
    let result = reconcile_reused_factory_branch(repo.path(), "test-worker", "factory/test-worker", "main", None, Some(&ungranted), None, |_| None, &|| Ok(()))
        .expect("ungranted import is reported");
    assert!(matches!(result, ReusedFactoryBranchStart::Occupied { .. }), "{result:?}");

    let granted = identity(vec![pr_head]);
    let result = reconcile_reused_factory_branch(repo.path(), "test-worker", "factory/test-worker", "main", None, Some(&granted), None, |_| None, &|| Ok(()))
        .expect("granted import resumes");
    assert_eq!(result, ReusedFactoryBranchStart::Unchanged);
    assert_eq!(git(repo.path(), &["rev-parse", "HEAD"]), tip);
}

/// cas-2c75: a reused lane whose only off-target commit already shipped on
/// origin's trunk, and which lacks the epic's tip, starts from the epic tip
/// rather than resuming on its stale base.
#[test]
fn released_only_lane_resets_to_the_moved_epic_cas_2c75() {
    let repo = repo();
    let origin = tempfile::tempdir().expect("origin dir");
    git(origin.path(), &["init", "--bare", "-b", "main"]);
    git(repo.path(), &["remote", "add", "origin", &origin.path().display().to_string()]);
    git(repo.path(), &["push", "origin", "main"]);
    git(repo.path(), &["checkout", "-b", "epic/train"]);
    std::fs::write(repo.path().join("epic"), "epic\n").expect("epic file");
    git(repo.path(), &["add", "epic"]);
    git(repo.path(), &["commit", "-m", "epic work"]);
    git(repo.path(), &["checkout", "-b", "factory/test-worker", "main"]);
    std::fs::write(repo.path().join("released"), "released\n").expect("released file");
    git(repo.path(), &["add", "released"]);
    git(repo.path(), &["commit", "-m", "released fix"]);
    git(repo.path(), &["push", "origin", "factory/test-worker:main"]);
    let identity = super::close_ops::TaskCommitIdentity {
        task_id: Some("cas-2c75".into()),
        ..Default::default()
    };

    let result = reconcile_reused_factory_branch(repo.path(), "test-worker", "factory/test-worker", "epic/train", None, Some(&identity), None, |_| None, &|| Ok(()))
        .expect("a released-only lane starts");

    assert_eq!(result, ReusedFactoryBranchStart::Reset);
    assert_eq!(git(repo.path(), &["rev-parse", "HEAD"]), git(repo.path(), &["rev-parse", "epic/train"]));
}

#[test]
fn spawn_merge_starts_only_from_the_epic_tip_and_its_published_parent_cas_35b30() {
    let repo = repo();
    let origin = tempfile::tempdir().expect("origin dir");
    git(origin.path(), &["init", "--bare", "-b", "main"]);
    git(repo.path(), &["remote", "add", "origin", &origin.path().display().to_string()]);
    git(repo.path(), &["branch", "epic/train"]);
    git(repo.path(), &["branch", "staging"]);
    let commit = |branch: &str, file: &str| {
        git(repo.path(), &["checkout", "-q", branch]);
        std::fs::write(repo.path().join(file), file).expect("file");
        git(repo.path(), &["add", file]);
        git(repo.path(), &["commit", "-q", "-m", file]);
        git(repo.path(), &["rev-parse", "HEAD"])
    };
    let stale_epic = commit("epic/train", "epic-1");
    commit("epic/train", "epic-2");
    commit("staging", "staging");
    commit("main", "main");
    git(repo.path(), &["push", "-q", "origin", "main", "staging"]);
    let identity = super::close_ops::TaskCommitIdentity {
        task_id: Some("cas-35b30".into()),
        ..Default::default()
    };

    for (base, parent, starts) in [
        ("epic/train", "origin/staging", true),
        (stale_epic.as_str(), "origin/staging", false),
        ("epic/train", "origin/main", false),
    ] {
        git(repo.path(), &["checkout", "-q", "-B", "factory/test-worker", base]);
        git(repo.path(), &["merge", "-q", "--no-ff", "--no-edit", parent]);
        let merge = git(repo.path(), &["rev-parse", "HEAD"]);
        let result = reconcile_reused_factory_branch(repo.path(), "test-worker", "factory/test-worker", "epic/train", Some("staging"), Some(&identity), None, |_| None, &|| Ok(()))
            .expect("a two-parent lane is inspected");
        match result {
            ReusedFactoryBranchStart::Unchanged => assert!(starts, "{base} + {parent} must occupy the lane"),
            ReusedFactoryBranchStart::Occupied { commit } => {
                assert!(!starts && commit.starts_with(&merge), "{base} + {parent}: {commit}")
            }
            other => panic!("{base} + {parent}: {other:?}"),
        }
        assert_eq!(git(repo.path(), &["rev-parse", "HEAD"]), merge);
    }
}

#[test]
fn matching_target_base_is_left_untouched() {
    let repo = repo();
    git(repo.path(), &["checkout", "-b", "factory/test-worker"]);
    let before = git(repo.path(), &["rev-parse", "HEAD"]);

    let result = reconcile_reused_factory_branch(repo.path(), "test-worker", "factory/test-worker", "main", None, None, None, |_| None, &|| Ok(()))
        .expect("matching base needs no reset");

    assert_eq!(result, ReusedFactoryBranchStart::Unchanged);
    assert_eq!(git(repo.path(), &["rev-parse", "HEAD"]), before);
}

#[test]
fn tracked_changes_on_reused_branch_are_refused() {
    let repo = repo();
    git(repo.path(), &["checkout", "-b", "factory/test-worker"]);
    std::fs::write(repo.path().join("prior"), "prior\n").expect("prior file");
    git(repo.path(), &["add", "prior"]);
    git(repo.path(), &["commit", "-m", "prior delivery"]);
    git(repo.path(), &["checkout", "main"]);
    git(repo.path(), &["merge", "--no-ff", "factory/test-worker", "-m", "merge prior delivery"]);
    git(repo.path(), &["checkout", "factory/test-worker"]);
    std::fs::write(repo.path().join("base"), "modified\n").expect("tracked change");

    let error = reconcile_reused_factory_branch(repo.path(), "test-worker", "factory/test-worker", "main", None, None, None, |_| None, &|| Ok(()))
        .expect_err("tracked changes must block reset");

}

/// GH #1006 item 3: a branch parked for merge on another target is kept
/// as `parked/<task>` and the worker branch moves onto the new target.
#[test]
fn parked_tip_on_another_target_is_kept_and_the_branch_moves() {
    let repo = repo();
    git(repo.path(), &["checkout", "-b", "factory/test-worker"]);
    std::fs::write(repo.path().join("parked"), "parked\n").expect("parked file");
    git(repo.path(), &["add", "parked"]);
    git(repo.path(), &["commit", "-m", "parked delivery"]);
    let parked_tip = git(repo.path(), &["rev-parse", "HEAD"]);
    git(repo.path(), &["checkout", "main"]);
    std::fs::write(repo.path().join("target"), "target\n").expect("target file");
    git(repo.path(), &["add", "target"]);
    git(repo.path(), &["commit", "-m", "target work"]);
    git(repo.path(), &["checkout", "factory/test-worker"]);

    let result = reconcile_reused_factory_branch(repo.path(), "test-worker", "factory/test-worker", "main", None, None, None, |tip| {
        (tip == parked_tip).then(|| "cas-park".to_string())
    }, &|| Ok(()))
    .expect("a parked tip moves instead of refusing");

    assert_eq!(
        result,
        ReusedFactoryBranchStart::MovedFromParked {
            task_id: "cas-park".to_string(),
            tip: parked_tip.clone(),
            delivery_branch: Some("factory/test-worker-cas-park".to_string()),
        }
    );
    assert_eq!(git(repo.path(), &["rev-parse", "HEAD"]), git(repo.path(), &["rev-parse", "main"]));
    assert_eq!(git(repo.path(), &["rev-parse", "parked/cas-park"]), parked_tip);
    // cas-7ce6: the parked SHA keeps a delivery branch of its own.
    assert_eq!(git(repo.path(), &["rev-parse", "factory/test-worker-cas-park"]), parked_tip);
}

/// cas-7ce6: a per-task branch of that name that already points elsewhere
/// is never moved; the parked SHA stays recorded as the anchor.
#[test]
fn existing_foreign_delivery_branch_is_left_alone() {
    let repo = repo();
    git(repo.path(), &["branch", "factory/test-worker-cas-park", "main"]);
    let foreign = git(repo.path(), &["rev-parse", "factory/test-worker-cas-park"]);
    git(repo.path(), &["checkout", "-b", "factory/test-worker"]);
    std::fs::write(repo.path().join("parked"), "parked\n").expect("parked file");
    git(repo.path(), &["add", "parked"]);
    git(repo.path(), &["commit", "-m", "parked delivery"]);
    let parked_tip = git(repo.path(), &["rev-parse", "HEAD"]);
    git(repo.path(), &["checkout", "main"]);
    std::fs::write(repo.path().join("target"), "target\n").expect("target file");
    git(repo.path(), &["add", "target"]);
    git(repo.path(), &["commit", "-m", "target work"]);
    git(repo.path(), &["checkout", "factory/test-worker"]);

    let result = reconcile_reused_factory_branch(repo.path(), "test-worker", "factory/test-worker", "main", None, None, None, |tip| {
        (tip == parked_tip).then(|| "cas-park".to_string())
    }, &|| Ok(()))
    .expect("a parked tip moves instead of refusing");
    let ReusedFactoryBranchStart::MovedFromParked { delivery_branch, .. } = result else {
        panic!("moved from parked: {result:?}");
    };
    assert_eq!(delivery_branch, None);
    assert_eq!(git(repo.path(), &["rev-parse", "factory/test-worker-cas-park"]), foreign);
}
