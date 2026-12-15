//! Merge-request revalidation tests, moved from
//! `cas_factory_ops::prompt_revalidation`: delivery content and supervisor
//! guidance come from the application host.

use cas_types::TaskStatus;

use crate::bounded_process::Command;
use crate::prompt_revalidation::*;

fn git(repo: &std::path::Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .expect("git command");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// cas-afa9 fixture (the cas-3508 shape): the previous cycle's branch
/// `factory/old-cas-t` landed on main; the task was reopened and
/// reassigned, and its current delivery `factory/new-cas-t` is unmerged.
/// The task still records the stale `parked_branch`. Returns the repo,
/// the task as stored then, and the worker's merge-request envelope.
fn reassigned_delivery_fixture() -> (tempfile::TempDir, cas_types::Task, MergeRequestEnvelope) {
    let repo = tempfile::tempdir().expect("temp repo");
    let p = repo.path();
    git(p, &["init", "-b", "main"]);
    git(p, &["config", "user.email", "cas-test@example.invalid"]);
    git(p, &["config", "user.name", "Cassy Test"]);
    std::fs::write(p.join("base"), "base\n").expect("base file");
    git(p, &["add", "base"]);
    git(p, &["commit", "-m", "base"]);
    git(p, &["checkout", "-b", "factory/old-cas-t"]);
    std::fs::write(p.join("draft"), "first cycle\n").expect("draft file");
    git(p, &["add", "draft"]);
    git(p, &["commit", "-m", "first cycle (cas-t)"]);
    let old_tip = git(p, &["rev-parse", "HEAD"]);
    git(p, &["checkout", "main"]);
    git(p, &["merge", "--no-ff", "factory/old-cas-t", "-m", "merge first cycle"]);
    let target_tip = git(p, &["rev-parse", "main"]);
    git(p, &["checkout", "-b", "factory/new-cas-t"]);
    std::fs::write(p.join("draft"), "second cycle\n").expect("draft file");
    git(p, &["add", "draft"]);
    git(p, &["commit", "-m", "second cycle (cas-t)"]);
    let new_tip = git(p, &["rev-parse", "HEAD"]);
    git(p, &["checkout", "main"]);

    let mut task = cas_types::Task::new("cas-t".to_string(), "reopened delivery".to_string());
    task.status = TaskStatus::AwaitingMerge;
    task.assignee = Some("new".to_string());
    task.deliverables.parked_branch = Some("factory/old-cas-t".to_string());
    task.deliverables.factory_branch_anchor = Some(new_tip.clone());
    task.deliverables.historical_factory_branch_anchors = vec![old_tip];
    let envelope = MergeRequestEnvelope {
        task_id: "cas-t".to_string(),
        branch_tip: new_tip,
        target_branch: "main".to_string(),
        target_branch_tip: target_tip,
        anchor_tip: None,
        commits_not_on_target_base: 1,
        pr_number: None,
        source_freshness_unavailable: None,
    };
    (repo, task, envelope)
}

/// cas-afa9: once that delivery really lands, the landed notice is right.
#[test]
fn the_landed_notice_follows_the_requested_delivery_cas_afa9() {
    let (repo, task, envelope) = reassigned_delivery_fixture();
    git(repo.path(), &["merge", "--no-ff", "factory/new-cas-t", "-m", "merge second cycle"]);
    let git_decision = queued_merge_request_decision(repo.path(), Some(&task), &envelope);
    assert!(
        matches!(git_decision, MergeRequestDecision::AlreadyIntegrated { .. }),
        "{git_decision:?}"
    );
    assert!(matches!(
        merge_request_delivery_decision(Some(&task), &envelope, &git_decision),
        MergeRequestDelivery::SuppressLanded { .. }
    ));
}

/// GH #703 (cas-b17c) — the reported defect, replayed.
///
/// A merge lands at A, the worker pushes B, and the request for B was
/// suppressed as "already landed" because revalidation ran against the
/// recorded anchor A instead of the live branch tip. The tip under test
/// must be resolved live; the anchor is evidence about the previous cycle.
#[test]
fn a_commit_pushed_after_the_merge_is_revalidated_against_the_live_tip() {
    let repo = tempfile::tempdir().expect("temp repo");
    git(repo.path(), &["init", "-b", "main"]);
    git(
        repo.path(),
        &["config", "user.email", "cas-test@example.invalid"],
    );
    git(repo.path(), &["config", "user.name", "Cassy Test"]);
    std::fs::write(repo.path().join("base"), "base\n").expect("base file");
    git(repo.path(), &["add", "base"]);
    git(repo.path(), &["commit", "-m", "base"]);
    git(repo.path(), &["checkout", "-b", "factory/test-worker"]);
    std::fs::write(repo.path().join("work"), "work\n").expect("work file");
    git(repo.path(), &["add", "work"]);
    git(repo.path(), &["commit", "-m", "first"]);
    let anchor = git(repo.path(), &["rev-parse", "factory/test-worker"]);

    // The supervisor merges A and records it as the branch anchor.
    git(repo.path(), &["checkout", "main"]);
    git(
        repo.path(),
        &["merge", "--no-ff", "factory/test-worker", "-m", "merge A"],
    );

    // The worker keeps working: B lands on the branch, unmerged.
    git(repo.path(), &["checkout", "factory/test-worker"]);
    std::fs::write(repo.path().join("more"), "more\n").expect("more file");
    git(repo.path(), &["add", "more"]);
    git(repo.path(), &["commit", "-m", "second"]);
    let live_tip = git(repo.path(), &["rev-parse", "factory/test-worker"]);
    assert_ne!(live_tip, anchor);

    // The anchor still looks merged — this is why anchor-first suppressed
    // the request.
    assert!(matches!(
        revalidate_merge_request(repo.path(), &anchor, "main"),
        MergeRequestDecision::AlreadyIntegrated { .. }
    ));

    // The resolver must return the live tip, not the recorded anchor.
    let resolved = resolve_live_branch_tip(
        repo.path(),
        "factory/test-worker",
        Some(anchor.as_str()),
    )
    .expect("live tip resolves");
    assert_eq!(resolved, live_tip);

    // And the request for it is Pending, i.e. delivered.
    assert!(matches!(
        revalidate_merge_request(repo.path(), &resolved, "main"),
        MergeRequestDecision::Pending { .. }
    ));
}

/// Once B is merged too, suppression is correct again.
#[test]
fn the_live_tip_suppresses_only_after_it_is_actually_merged() {
    let repo = tempfile::tempdir().expect("temp repo");
    git(repo.path(), &["init", "-b", "main"]);
    git(
        repo.path(),
        &["config", "user.email", "cas-test@example.invalid"],
    );
    git(repo.path(), &["config", "user.name", "Cassy Test"]);
    std::fs::write(repo.path().join("base"), "base\n").expect("base file");
    git(repo.path(), &["add", "base"]);
    git(repo.path(), &["commit", "-m", "base"]);
    git(repo.path(), &["checkout", "-b", "factory/test-worker"]);
    std::fs::write(repo.path().join("work"), "work\n").expect("work file");
    git(repo.path(), &["add", "work"]);
    git(repo.path(), &["commit", "-m", "first"]);
    let anchor = git(repo.path(), &["rev-parse", "factory/test-worker"]);
    std::fs::write(repo.path().join("more"), "more\n").expect("more file");
    git(repo.path(), &["add", "more"]);
    git(repo.path(), &["commit", "-m", "second"]);
    git(repo.path(), &["checkout", "main"]);
    git(
        repo.path(),
        &["merge", "--no-ff", "factory/test-worker", "-m", "merge B"],
    );

    let resolved =
        resolve_live_branch_tip(repo.path(), "factory/test-worker", Some(anchor.as_str()))
            .expect("live tip resolves");
    assert!(matches!(
        revalidate_merge_request(repo.path(), &resolved, "main"),
        MergeRequestDecision::AlreadyIntegrated { .. }
    ));
}

#[test]
fn merge_then_stale_request_is_suppressed_with_current_target_tip() {
    let repo = tempfile::tempdir().expect("temp repo");
    git(repo.path(), &["init", "-b", "main"]);
    git(
        repo.path(),
        &["config", "user.email", "cas-test@example.invalid"],
    );
    git(repo.path(), &["config", "user.name", "Cassy Test"]);
    std::fs::write(repo.path().join("base"), "base\n").expect("base file");
    git(repo.path(), &["add", "base"]);
    git(repo.path(), &["commit", "-m", "base"]);
    git(repo.path(), &["checkout", "-b", "factory/test-worker"]);
    std::fs::write(repo.path().join("work"), "work\n").expect("work file");
    git(repo.path(), &["add", "work"]);
    git(repo.path(), &["commit", "-m", "work"]);
    let worker_tip = git(repo.path(), &["rev-parse", "factory/test-worker"]);

    // Reproduce the production ordering: the supervisor merges first, but
    // the worker's already-composed merge request reaches delivery later.
    git(repo.path(), &["checkout", "main"]);
    git(
        repo.path(),
        &["merge", "--no-ff", "factory/test-worker", "-m", "merge"],
    );
    let target_tip = git(repo.path(), &["rev-parse", "main"]);

    assert_eq!(
        revalidate_merge_request(repo.path(), &worker_tip, "main"),
        MergeRequestDecision::AlreadyIntegrated {
            target_tip: target_tip.clone(),
        }
    );

    let envelope = MergeRequestEnvelope {
        task_id: "cas-test".to_string(),
        branch_tip: worker_tip,
        target_branch: "main".to_string(),
        target_branch_tip: target_tip,
        anchor_tip: None,
        commits_not_on_target_base: 0,
        pr_number: None,
        source_freshness_unavailable: None,
    };
    assert_eq!(
        parse_merge_request_envelope(&attach_merge_request_envelope("please merge", &envelope)),
        Some(envelope)
    );
    let guidance = merge_landed_guidance(
        "cas-test",
        &git(repo.path(), &["rev-parse", "factory/test-worker"]),
        "main",
        &git(repo.path(), &["rev-parse", "main"]),
    );

    // pin: a suppressed landed request needs no worker close action.
}

/// GH #1022: a merge request for a branch whose parked anchor landed but
/// whose pushed tip did not is answered with the reopen path, not with
/// "Merge already landed".
#[test]
fn beyond_landed_anchor_guidance_names_both_tips_and_the_reopen_path() {
    let guidance =
        merge_request_beyond_landed_anchor_guidance("cas-test", "aaa111", "bbb222", "main");

    assert!(guidance.contains("aaa111") && guidance.contains("bbb222"));
    assert!(guidance.contains("task action=request_changes id=cas-test"));
}

#[test]
fn reachable_request_with_dropped_content_is_not_suppressed_cas_b278() {
    let repo = tempfile::tempdir().expect("temp repo");
    git(repo.path(), &["init", "-b", "main"]);
    git(
        repo.path(),
        &["config", "user.email", "cas-test@example.invalid"],
    );
    git(repo.path(), &["config", "user.name", "Cassy Test"]);
    std::fs::write(repo.path().join("base"), "base\n").expect("base file");
    git(repo.path(), &["add", "base"]);
    git(repo.path(), &["commit", "-m", "base"]);
    let base = git(repo.path(), &["rev-parse", "HEAD"]);
    git(repo.path(), &["checkout", "-b", "factory/test-worker"]);
    std::fs::write(repo.path().join("credits.rs"), "restore grant\n").expect("delivery file");
    git(repo.path(), &["add", "credits.rs"]);
    git(repo.path(), &["commit", "-m", "restore grant"]);
    let worker_tip = git(repo.path(), &["rev-parse", "HEAD"]);

    git(repo.path(), &["checkout", "-b", "factory/other", &base]);
    std::fs::write(repo.path().join("credits.rs"), "competing credits work\n")
        .expect("competing file");
    git(repo.path(), &["add", "credits.rs"]);
    git(repo.path(), &["commit", "-m", "competing credits work"]);

    git(repo.path(), &["checkout", "main"]);
    git(
        repo.path(),
        &["merge", "--no-ff", "factory/test-worker", "-m", "merge"],
    );
    let conflict = crate::bounded_process::Command::new("git")
        .args(["merge", "--no-ff", "factory/other"])
        .current_dir(repo.path())
        .status()
        .expect("start conflicting merge");
    assert!(!conflict.success(), "fixture must conflict");
    std::fs::write(repo.path().join("credits.rs"), "competing credits work\n")
        .expect("resolve without delivery");
    git(repo.path(), &["add", "credits.rs"]);
    git(repo.path(), &["commit", "-m", "merge drops restore"]);
    let target_tip = git(repo.path(), &["rev-parse", "main"]);

    assert!(
        crate::git_evidence::git_commit_is_ancestor(
            repo.path(),
            &worker_tip,
            "main"
        )
    );
    assert_eq!(
        revalidate_merge_request(repo.path(), &worker_tip, "main"),
        MergeRequestDecision::Pending { target_tip },
        "a reachable commit with absent content must keep the supervisor merge/correction relay live"
    );
}

/// GH #986: the envelope's target tip is origin's, not a stale local ref.
/// The shared repository's `refs/heads/main` lags the supervisor's pushed
/// merge; revalidation must judge against the newer origin tip, and a
/// repository whose local ref is ahead (local-merge delivery) keeps it.
#[test]
fn merge_request_target_tip_follows_origin_when_the_local_ref_is_stale() {
    let repo = tempfile::tempdir().expect("temp repo");
    let path = repo.path();
    git(path, &["init", "-b", "main"]);
    git(path, &["config", "user.email", "cas-test@example.invalid"]);
    git(path, &["config", "user.name", "Cassy Test"]);
    std::fs::write(path.join("base"), "base\n").expect("base file");
    git(path, &["add", "base"]);
    git(path, &["commit", "-m", "base"]);
    let stale_local = git(path, &["rev-parse", "main"]);

    git(path, &["checkout", "-b", "factory/w"]);
    std::fs::write(path.join("a"), "a\n").expect("a file");
    git(path, &["add", "a"]);
    git(path, &["commit", "-m", "task A"]);
    let task_a_tip = git(path, &["rev-parse", "HEAD"]);

    // The supervisor merged A on origin; only the remote-tracking ref
    // moved. Local `main` still sits at the base commit.
    git(path, &["checkout", "--detach", &stale_local]);
    git(path, &["merge", "--no-ff", "factory/w", "-m", "merge A"]);
    let origin_tip = git(path, &["rev-parse", "HEAD"]);
    git(
        path,
        &["update-ref", "refs/remotes/origin/main", &origin_tip],
    );
    assert_eq!(git(path, &["rev-parse", "main"]), stale_local);

    assert_eq!(
        resolve_target_branch_tip(path, "main").as_deref(),
        Some(origin_tip.as_str())
    );
    assert!(
        matches!(
            revalidate_merge_request(path, &task_a_tip, "main"),
            MergeRequestDecision::AlreadyIntegrated { ref target_tip } if *target_tip == origin_tip
        ),
        "A landed on origin; the stale local ref must not report it pending"
    );

    // Task B is pending: its envelope carries origin's tip.
    git(path, &["checkout", "factory/w"]);
    std::fs::write(path.join("b"), "b\n").expect("b file");
    git(path, &["add", "b"]);
    git(path, &["commit", "-m", "task B"]);
    let task_b_tip = git(path, &["rev-parse", "HEAD"]);
    assert!(matches!(
        revalidate_merge_request(path, &task_b_tip, "main"),
        MergeRequestDecision::Pending { ref target_tip } if *target_tip == origin_tip
    ));

    // Local ahead of origin (a local merge not yet pushed): local wins.
    git(path, &["update-ref", "refs/heads/main", &origin_tip]);
    git(
        path,
        &["update-ref", "refs/remotes/origin/main", &stale_local],
    );
    assert_eq!(
        resolve_target_branch_tip(path, "main").as_deref(),
        Some(origin_tip.as_str())
    );
}
