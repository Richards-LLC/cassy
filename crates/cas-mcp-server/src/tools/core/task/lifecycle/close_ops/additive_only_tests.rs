use super::*;
use crate::bounded_process::Command;
use tempfile::tempdir;

fn git(dir: &std::path::Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@test")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@test")
        .status()
        .expect("git");
    assert!(status.success(), "git {args:?} failed");
}

fn init_repo() -> tempfile::TempDir {
    let dir = tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "main"]);
    std::fs::write(p.join("existing.txt"), "original\n").unwrap();
    git(p, &["add", "existing.txt"]);
    git(p, &["commit", "-q", "-m", "initial"]);
    dir
}

// --- cas-895d: check_uncommitted_work ---------------------------------

#[test]
fn uncommitted_non_git_dir_is_empty() {
    let dir = tempdir().unwrap();
    assert!(check_uncommitted_work(dir.path()).is_empty());
}

#[test]
fn uncommitted_clean_repo_is_empty() {
    let dir = init_repo();
    assert!(check_uncommitted_work(dir.path()).is_empty());
}

#[test]
fn uncommitted_untracked_file_is_ignored() {
    let dir = init_repo();
    std::fs::write(dir.path().join("scratch.log"), "noise\n").unwrap();
    let v = check_uncommitted_work(dir.path());
    assert!(
        v.is_empty(),
        "untracked files must not count as lost work, got: {v:?}"
    );
}

#[test]
fn uncommitted_staged_new_file_is_caught() {
    // cas-895d core scenario: the worker wrote a new file and staged
    // it, but never committed. This is EXACTLY the cas-953d miss —
    // the work exists on disk but would be GC'd with the worktree.
    let dir = init_repo();
    std::fs::write(dir.path().join("new.rs"), "fn main() {}\n").unwrap();
    git(dir.path(), &["add", "new.rs"]);
    let v = check_uncommitted_work(dir.path());
    assert_eq!(v.len(), 1, "staged-but-uncommitted must block: {v:?}");
    assert_eq!(v[0].path, "new.rs");
    assert!(
        v[0].status.starts_with('A'),
        "staged-new status should start with A, got {}",
        v[0].status
    );
}

#[test]
fn uncommitted_unstaged_modification_is_caught() {
    let dir = init_repo();
    std::fs::write(dir.path().join("existing.txt"), "changed\n").unwrap();
    let v = check_uncommitted_work(dir.path());
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].path, "existing.txt");
    assert!(
        v[0].status.contains('M'),
        "modified status should contain M, got {}",
        v[0].status
    );
}

#[test]
fn uncommitted_staged_modification_is_caught() {
    let dir = init_repo();
    std::fs::write(dir.path().join("existing.txt"), "changed\n").unwrap();
    git(dir.path(), &["add", "existing.txt"]);
    let v = check_uncommitted_work(dir.path());
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].path, "existing.txt");
    assert!(v[0].status.contains('M'));
}

#[test]
fn uncommitted_deleted_tracked_file_is_caught() {
    let dir = init_repo();
    std::fs::remove_file(dir.path().join("existing.txt")).unwrap();
    let v = check_uncommitted_work(dir.path());
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].path, "existing.txt");
    assert!(v[0].status.contains('D'));
}

#[test]
fn uncommitted_renamed_tracked_file_is_caught() {
    let dir = init_repo();
    git(dir.path(), &["mv", "existing.txt", "renamed.txt"]);
    let v = check_uncommitted_work(dir.path());
    assert_eq!(v.len(), 1);
    assert!(
        v[0].status.contains('R'),
        "renamed status should contain R, got {}",
        v[0].status
    );
    // Porcelain prints "R  old -> new"; check_uncommitted_work
    // records the new path.
    assert_eq!(v[0].path, "renamed.txt");
}

// --- cas-40c9 (GH #143): clean-tree receipt ---------------------------

/// The whole point of the receipt: "clean" and "could not be checked"
/// must not be the same value. `check_uncommitted_work` returns an empty
/// vec for both, which is what let the cas-f102 divergence pass silently.
#[test]
fn clean_tree_receipt_separates_clean_from_unknowable() {
    let non_git = tempdir().unwrap();
    let unknown = clean_tree_receipt(non_git.path());
    assert!(
        unknown.unavailable.is_some(),
        "a non-git dir must report WHY the check could not run"
    );
    assert!(
        !unknown.is_clean(),
        "an unavailable check is unknown, never clean"
    );

    let repo = init_repo();
    let clean = clean_tree_receipt(repo.path());
    assert_eq!(clean.unavailable, None);
    assert!(clean.is_clean());
    assert!(clean.head.is_some(), "a clean repo must resolve HEAD");
    assert_eq!(
        clean.discrepancy_note(None),
        None,
        "a clean receipt with nothing claimed has nothing to name"
    );
}

/// An unavailable receipt must say so loudly rather than pass as clean.
#[test]
fn clean_tree_receipt_names_an_unavailable_check() {
    let non_git = tempdir().unwrap();
    let note = clean_tree_receipt(non_git.path())
        .discrepancy_note(Some("deadbeef"))
        .expect("an unavailable check must produce a note");
    assert!(note.contains("CLEAN-TREE RECEIPT UNAVAILABLE"), "{note}");
    assert!(note.contains("cas-40c9"), "{note}");
}

/// Untracked files still do not block close (cas-895d contract), but
/// they are no longer dropped on the floor.
#[test]
fn clean_tree_receipt_reports_untracked_without_blocking() {
    let repo = init_repo();
    std::fs::write(repo.path().join("scratch.log"), "noise\n").unwrap();

    let receipt = clean_tree_receipt(repo.path());
    assert!(
        receipt.tracked_dirty.is_empty(),
        "untracked must never become a close blocker"
    );
    assert_eq!(receipt.untracked, vec!["scratch.log".to_string()]);
    assert!(
        receipt.is_clean(),
        "untracked-only is still a clean tracked tree"
    );

    let note = receipt
        .discrepancy_note(None)
        .expect("untracked leftovers must be named");
    assert!(note.contains("scratch.log"), "{note}");
    assert!(note.contains("untracked"), "{note}");
}

/// HEAD not matching the commit the close claims is the second half of
/// the receipt — the cas-f102 shape where the tree and the reviewed tip
/// diverge.
#[test]
fn clean_tree_receipt_names_head_claim_mismatch() {
    let repo = init_repo();
    let receipt = clean_tree_receipt(repo.path());
    let head = receipt.head.clone().expect("HEAD must resolve");

    // A full-length SHA that is not HEAD.
    let bogus = "0".repeat(head.len());
    let note = receipt
        .discrepancy_note(Some(&bogus))
        .expect("a HEAD/claim mismatch must be named");
    assert!(note.contains(&head), "note must name the real HEAD: {note}");
    assert!(note.contains(&bogus), "note must name the claim: {note}");

    // The exact SHA, and an abbreviation of it, both match.
    assert_eq!(receipt.discrepancy_note(Some(&head)), None);
    assert_eq!(receipt.discrepancy_note(Some(&head[..8])), None);
}

// --- cas-8aba: merge-then-close receipts are evidence, not divergence -

/// Build the exact shape the guard used to false-alarm on: a worker
/// branch with a commit, merged into `main` by the supervisor with a
/// real merge commit. Returns (repo, worker_tip, merge_sha).
fn init_repo_with_supervisor_merge() -> (tempfile::TempDir, String, String) {
    let dir = init_repo();
    let p = dir.path();
    git(p, &["checkout", "-q", "-b", "factory/worker"]);
    std::fs::write(p.join("delivered.txt"), "work\n").unwrap();
    git(p, &["add", "delivered.txt"]);
    git(p, &["commit", "-q", "-m", "worker delivery"]);
    let worker_tip = resolve_branch_sha(p, "HEAD").expect("worker tip");

    git(p, &["checkout", "-q", "main"]);
    // --no-ff guarantees a real merge commit with two parents, which is
    // what a supervisor's `worktree_merge` produces.
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "Merge factory/worker",
            "factory/worker",
        ],
    );
    let merge_sha = resolve_branch_sha(p, "HEAD").expect("merge sha");

    // Put the worker back on their own tip: this is the real situation —
    // the worker's worktree HEAD is the factory tip, never the merge.
    git(p, &["checkout", "-q", "factory/worker"]);
    (dir, worker_tip, merge_sha)
}

/// AC(1): the supervisor's merge commit, supplied as `commit_receipt`
/// after a MERGE REQUIRED rejection, must NOT be reported as a
/// discrepancy — it is the definitive delivery evidence.
///
/// This is the cas-9d92 / cas-ab75 false alarm, reproduced.
#[test]
fn merge_receipt_carrying_worker_tip_is_evidence_not_discrepancy() {
    let (repo, worker_tip, merge_sha) = init_repo_with_supervisor_merge();
    let receipt = clean_tree_receipt(repo.path());
    assert_eq!(
        receipt.head.as_deref(),
        Some(worker_tip.as_str()),
        "the worker's HEAD is their factory tip, not the merge"
    );
    assert_ne!(
        worker_tip, merge_sha,
        "by construction the merge is never the worker's HEAD"
    );

    let provenance =
        classify_commit_receipt(repo.path(), Some(&worker_tip), &merge_sha, "main");
    assert!(
        provenance.is_merge_of_worker_tip(),
        "a merge on the target branch carrying the worker's tip is evidence: {provenance:?}"
    );

    assert_eq!(
        receipt.discrepancy_note_with_provenance(Some(&merge_sha), &provenance),
        None,
        "the merge-then-close cycle must not stamp a discrepancy note"
    );

    // The positive fact is recorded instead of silence.
    let note = provenance
        .merge_evidence_note(&merge_sha)
        .expect("merge evidence must be named");
    assert!(note.contains("MERGE EVIDENCE"), "{note}");
    assert!(note.contains("cas-8aba"), "{note}");
    assert!(note.contains(&worker_tip), "note must name the tip: {note}");

    // An abbreviated receipt is the same fact.
    let abbrev =
        classify_commit_receipt(repo.path(), Some(&worker_tip), &merge_sha[..8], "main");
    assert!(abbrev.is_merge_of_worker_tip(), "{abbrev:?}");
}

/// AC(2): the guard still fires for the case it exists for — a receipt
/// that is neither the worker's HEAD nor a commit carrying their work.
#[test]
fn receipt_not_carrying_worker_tip_still_reports_discrepancy() {
    let (repo, worker_tip, _merge) = init_repo_with_supervisor_merge();
    let receipt = clean_tree_receipt(repo.path());

    // A commit that exists but predates (does not contain) the worker's
    // delivery — the misattributed-diff shape.
    let unrelated = resolve_branch_sha(repo.path(), "factory/worker~1").expect("parent commit");
    let provenance =
        classify_commit_receipt(repo.path(), Some(&worker_tip), &unrelated, "main");
    assert_eq!(
        provenance,
        ReceiptProvenance::Unknown,
        "a commit that does not carry the worker's tip is never evidence"
    );
    let note = receipt
        .discrepancy_note_with_provenance(Some(&unrelated), &provenance)
        .expect("a receipt that drops the worker's work must still be named");
    assert!(note.contains("CLEAN-TREE RECEIPT DISCREPANCY"), "{note}");

    // A SHA that does not resolve at all cannot be upgraded to evidence.
    let bogus = "0".repeat(worker_tip.len());
    let bogus_provenance =
        classify_commit_receipt(repo.path(), Some(&worker_tip), &bogus, "main");
    assert_eq!(bogus_provenance, ReceiptProvenance::Unknown);
    assert!(
        receipt
            .discrepancy_note_with_provenance(Some(&bogus), &bogus_provenance)
            .is_some(),
        "an unresolvable receipt must keep firing the guard"
    );
}

/// The cas-9d92 shape, which is NOT the cas-ab75 false alarm despite
/// being filed as the same class: there the receipt was the worker's own
/// (already-merged) branch tip and their HEAD had moved *past* it with a
/// correction commit that was not yet on main. The receipt therefore does
/// not carry HEAD, and the note is a TRUE positive — the worker really
/// did have delivered-looking work beyond what the receipt claimed.
/// Suppressing it would hide exactly what the guard is for.
#[test]
fn receipt_behind_worker_head_keeps_firing() {
    let dir = init_repo();
    let p = dir.path();
    git(p, &["checkout", "-q", "-b", "factory/worker"]);
    std::fs::write(p.join("delivered.txt"), "work\n").unwrap();
    git(p, &["add", "delivered.txt"]);
    git(p, &["commit", "-q", "-m", "delivered work"]);
    let delivered = resolve_branch_sha(p, "HEAD").expect("delivered tip");

    // The worker keeps going after the receipt was earned.
    std::fs::write(p.join("correction.txt"), "later fix\n").unwrap();
    git(p, &["add", "correction.txt"]);
    git(p, &["commit", "-q", "-m", "correction after delivery"]);
    let head = resolve_branch_sha(p, "HEAD").expect("head");

    let receipt = clean_tree_receipt(p);
    let provenance = classify_commit_receipt(p, Some(&head), &delivered, "main");
    assert_eq!(
        provenance,
        ReceiptProvenance::Unknown,
        "a receipt BEHIND the worker's HEAD leaves later commits unaccounted for"
    );
    let note = receipt
        .discrepancy_note_with_provenance(Some(&delivered), &provenance)
        .expect("the un-delivered later commit must still be named");
    assert!(note.contains("CLEAN-TREE RECEIPT DISCREPANCY"), "{note}");
}

/// Untracked-path reporting is independent of the merge-evidence path:
/// recognising the receipt must not swallow the other audit facts.
#[test]
fn merge_evidence_does_not_suppress_untracked_reporting() {
    let (repo, worker_tip, merge_sha) = init_repo_with_supervisor_merge();
    std::fs::write(repo.path().join("scratch.log"), "noise\n").unwrap();

    let receipt = clean_tree_receipt(repo.path());
    let provenance =
        classify_commit_receipt(repo.path(), Some(&worker_tip), &merge_sha, "main");
    assert!(provenance.is_merge_of_worker_tip());

    let note = receipt
        .discrepancy_note_with_provenance(Some(&merge_sha), &provenance)
        .expect("untracked paths must still be reported");
    assert!(note.contains("scratch.log"), "{note}");
    assert!(
        !note.contains("but the close claims commit"),
        "the HEAD/receipt mismatch must be gone, only untracked remains: {note}"
    );
}

/// A dirty tracked tree keeps its own hard-reject path, so the note
/// must not duplicate it.
#[test]
fn clean_tree_receipt_leaves_dirty_reporting_to_the_blocking_gate() {
    let repo = init_repo();
    std::fs::write(repo.path().join("existing.txt"), "changed\n").unwrap();

    let receipt = clean_tree_receipt(repo.path());
    assert_eq!(receipt.tracked_dirty.len(), 1);
    assert!(!receipt.is_clean());
    assert_eq!(
        receipt.discrepancy_note(None),
        None,
        "dirty tracked work is reported by the UNCOMMITTED WORK rejection, \
             not by a second advisory note"
    );
}

#[test]
fn uncommitted_after_commit_is_empty() {
    // Complement scenario: the worker commits their work before
    // calling close. The gate must not fire.
    let dir = init_repo();
    std::fs::write(dir.path().join("new.rs"), "fn main() {}\n").unwrap();
    git(dir.path(), &["add", "new.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: add new.rs"]);
    let v = check_uncommitted_work(dir.path());
    assert!(v.is_empty(), "committed work must pass the gate: {v:?}");
}
