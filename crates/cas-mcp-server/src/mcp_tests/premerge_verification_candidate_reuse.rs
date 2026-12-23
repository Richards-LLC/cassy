//! `premerge_verification_candidate_reuse` tests that need nothing from the `cas` application.

use crate::test_fixtures::premerge_verification::*;

use std::path::Path;
use cas_types::RepositoryProofBoundary;
use crate::tools::core::workflow::premerge_verification::{
    Candidate,
    context_digest,
    git,
    refresh_review_target,
    review_target,
};

fn parked_candidate(repo: &Path, source: &str, target: &str) -> Candidate {
    let source_sha = run(repo, &["rev-parse", source]);
    let tree = run(repo, &["merge-tree", "--write-tree", target, source])
        .lines().next().unwrap().to_string();
    Candidate {
        cas_root: repo.to_path_buf(), task_id: source.into(), repository: repo.to_path_buf(),
        source_branch: source.into(), source_sha, target_branch: "main".into(),
        target_sha: target.into(), tree, context_digest: String::new(),
        proof: RepositoryProofBoundary {
            peer_premerge: None, repository_root: String::new(), worktree_root: String::new(),
            head_commit: String::new(), state_digest: String::new(), target_branch: None,
            anchor_commits: Vec::new(),
        },
        inherited_supervisor_call: None,
        preparation_ms: 0,
    }
}

#[test]
fn shared_upkeep_keeps_back_to_back_candidate_approvals_cas_e79d() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    run(repo, &["init", "-q", "-b", "main"]);
    let body = (0..24).map(|n| format!("section {n}\n")).collect::<String>();
    for path in [".claude/CODEMAP.md", "docs/PRODUCT_OVERVIEW.md",
        "cas-cli/src/builtins/reference-history.json"]
    {
        commit_file(repo, path, &body, "base upkeep");
    }
    let base = run(repo, &["rev-parse", "HEAD"]);
    for (branch, marker) in [("factory/a", 2), ("factory/b", 20)] {
        run(repo, &["checkout", "-q", "-b", branch, &base]);
        for path in [".claude/CODEMAP.md", "docs/PRODUCT_OVERVIEW.md",
            "cas-cli/src/builtins/reference-history.json"]
        {
            let edited = body.replace(&format!("section {marker}\n"),
                &format!("section {marker}\nadded by {branch}\n"));
            commit_file(repo, path, &edited, "delivery upkeep");
        }
    }
    let first = parked_candidate(repo, "factory/a", &base);
    let second = parked_candidate(repo, "factory/b", &base);
    run(repo, &["checkout", "-q", "main"]);
    for candidate in [&first, &second] {
        let target = run(repo, &["rev-parse", "main"]);
        let tree = candidate.tree_on(&target).expect("unchanged reviewed doc hunks keep approval");
        run(repo, &["merge", "-q", "--no-ff", &candidate.source_branch, "-m", "land delivery"]);
        let landed = run(repo, &["rev-parse", "main"]);
        assert_eq!(run(repo, &["rev-parse", "main^{tree}"]), tree);
        assert_eq!(candidate.verify_landing(&landed), Ok(()));
    }
    let overview = std::fs::read_to_string(repo.join("docs/PRODUCT_OVERVIEW.md")).unwrap();
    assert!(overview.contains("added by factory/a") && overview.contains("added by factory/b"));
}

#[test]
fn overlapping_code_still_holds_candidate_cas_e79d() {
  for path in ["src/lib.rs", "docs/PRODUCT_OVERVIEW.md"] {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    run(repo, &["init", "-q", "-b", "main"]);
    let base = commit_file(repo, path, "first\nsecond\nthird\nfourth\nfifth\nlast\n", "base");
    run(repo, &["checkout", "-q", "-b", "factory/a"]);
    commit_file(repo, path, "delivered\nsecond\nthird\nfourth\nfifth\nlast\n", "delivery");
    let candidate = parked_candidate(repo, "factory/a", &base);
    run(repo, &["checkout", "-q", "main"]);
    let target = commit_file(repo, path, "first\nsecond\nthird\nchanged\nfifth\nlast\n", "sibling edit");
    assert!(git(repo, &["merge-tree", "--write-tree", &target, &candidate.source_sha]).is_ok(),
        "the review guard must hold even a clean merge when reviewed context changed");
    assert!(candidate.tree_on(&target).is_err());
    assert_eq!(run(repo, &["rev-parse", "main"]), target);
  }
}

/// cas-bfa8: a train created on another machine exists only on origin
/// until the first merge into it. Its first candidate must resolve.
#[test]
fn origin_only_train_resolves_on_the_first_candidate_cas_bfa8() {
    let dir = tempfile::tempdir().unwrap();
    let origin = dir.path().join("origin.git");
    let seed = dir.path().join("seed");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&seed).unwrap();
    run(&seed, &["init", "-q", "-b", "main"]);
    commit_file(&seed, "README.md", "base\n", "base");
    run(&seed, &["clone", "-q", "--bare", seed.to_str().unwrap(), origin.to_str().unwrap()]);
    run(&seed, &["clone", "-q", origin.to_str().unwrap(), repo.to_str().unwrap()]);
    // The other machine creates the train after this clone was made.
    run(&seed, &["remote", "add", "origin", origin.to_str().unwrap()]);
    let train = commit_file(&seed, "train.md", "train\n", "train");
    run(&seed, &["push", "-q", "origin", "HEAD:refs/heads/epic/train"]);
    refresh_review_target(&repo, "epic/train").unwrap();
    assert_eq!(review_target(&repo, "epic/train").unwrap(), train);
    // A local train that diverged from origin is still refused.
    run(&repo, &["switch", "-q", "-c", "epic/train", "main"]);
    commit_file(&repo, "local.md", "local\n", "local");
    let refused = refresh_review_target(&repo, "epic/train").unwrap_err();
    assert!(refused.message.starts_with("TARGET_DIVERGED_FROM_ORIGIN"), "{refused}");
    assert_eq!(crate::gates::codes_in(&refused.message), ["G-110"]);
}
