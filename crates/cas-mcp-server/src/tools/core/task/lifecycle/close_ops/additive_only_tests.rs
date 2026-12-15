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

fn git_output(dir: &std::path::Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git");
    assert!(output.status.success(), "git {args:?} failed");
    String::from_utf8_lossy(&output.stdout).trim().to_string()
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

// Legacy `check_additive_only_violations` unit tests (non_git_dir,
// clean_repo, new_file, modified_file, deleted_file, renamed_file)
// were removed alongside the function itself. The `branch_check_*`
// tests below cover the replacement path — see cas-bc1b follow-up.

#[test]
fn parse_name_status_mixed() {
    let out = "A\tadded.txt\nM\tmodified.txt\nD\tdeleted.txt\nR100\told.txt\tnew.txt\n";
    let v = parse_name_status_filtered(out, &|status| matches!(status, 'M' | 'D' | 'R'));
    assert_eq!(v.len(), 3);
    assert_eq!(v[0].path, "modified.txt");
    assert_eq!(v[1].path, "deleted.txt");
    assert_eq!(v[2].path, "new.txt");
    assert!(v[2].status.starts_with('R'));
}

#[test]
fn value_only_parser_allows_modifications_but_rejects_new_surface() {
    let out = "A\tadded.txt\nM\tlocalized.ftl\nD\tdeleted.txt\nR100\told.ftl\tnew.ftl\n";
    let v = parse_name_status_filtered(out, &|status| status != 'M');
    assert_eq!(v.len(), 3, "only M is allowed for value-only: {v:?}");
    assert_eq!(v[0].path, "added.txt");
    assert_eq!(v[1].path, "deleted.txt");
    assert_eq!(v[2].path, "new.ftl");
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

/// `commit_receipt` accepts unambiguous abbreviations, so prefix
/// equality — not string equality — is the right comparison.
#[test]
fn commit_ids_match_handles_abbreviations_and_empties() {
    let full = "1234567890abcdef1234567890abcdef12345678";
    assert!(commit_ids_match(full, full));
    assert!(commit_ids_match(full, "1234567"));
    assert!(commit_ids_match("1234567", full));
    assert!(!commit_ids_match(full, "1234568"));
    assert!(!commit_ids_match(full, ""));
    assert!(!commit_ids_match("", ""));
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

// --- cas-bc1b: check_additive_only_branch_violations ------------------

/// Helper: initialize a repo, create a `main` commit, branch off into
/// `factory/worker`, and return the tempdir. The caller can then commit
/// whatever it wants on `factory/worker` before running the check.
fn init_branched_repo() -> tempfile::TempDir {
    let dir = tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "main"]);
    std::fs::write(p.join("existing.txt"), "original\n").unwrap();
    git(p, &["add", "existing.txt"]);
    git(p, &["commit", "-q", "-m", "main: initial"]);
    git(p, &["checkout", "-q", "-b", "factory/worker"]);
    dir
}

#[test]
fn branch_check_non_git_returns_empty() {
    let dir = tempdir().unwrap();
    assert!(
        check_additive_only_branch_violations(
            dir.path(),
            "main",
            None,
            &TaskCommitIdentity::default()
        )
        .is_empty()
    );
}

#[test]
fn branch_check_missing_parent_branch_returns_empty() {
    // New repo with `main` but no such branch `nope` — merge-base
    // fails → empty. The gate must not fire when it can't reason
    // about history.
    let dir = init_branched_repo();
    let v = check_additive_only_branch_violations(
        dir.path(),
        "nope",
        None,
        &TaskCommitIdentity::default(),
    );
    assert!(v.is_empty(), "unknown parent must no-op, got: {v:?}");
}

#[test]
fn branch_check_clean_branch_is_empty() {
    // factory/worker has the same HEAD as main → no commits → no
    // violations.
    let dir = init_branched_repo();
    let v = check_additive_only_branch_violations(
        dir.path(),
        "main",
        None,
        &TaskCommitIdentity::default(),
    );
    assert!(v.is_empty(), "branch with no commits must be clean: {v:?}");
}

#[test]
fn branch_check_additive_commit_passes() {
    // cas-bc1b happy path: the worker committed one new file on
    // their branch. The branch-diff must be empty of M/D/R entries.
    let dir = init_branched_repo();
    std::fs::write(dir.path().join("new.rs"), "fn main() {}\n").unwrap();
    git(dir.path(), &["add", "new.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: new.rs"]);
    let v = check_additive_only_branch_violations(
        dir.path(),
        "main",
        None,
        &TaskCommitIdentity::default(),
    );
    assert!(
        v.is_empty(),
        "purely additive branch commit must pass: {v:?}"
    );
}

#[test]
fn branch_check_modifying_commit_fails() {
    // The worker modified an existing file on their branch. Must
    // be rejected.
    let dir = init_branched_repo();
    std::fs::write(dir.path().join("existing.txt"), "worker edit\n").unwrap();
    git(dir.path(), &["add", "existing.txt"]);
    git(
        dir.path(),
        &["commit", "-q", "-m", "fix: edit existing.txt"],
    );
    let v = check_additive_only_branch_violations(
        dir.path(),
        "main",
        None,
        &TaskCommitIdentity::default(),
    );
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].path, "existing.txt");
    assert!(v[0].status.starts_with('M'));
}

#[test]
fn branch_check_merge_satisfied_scopes_to_worker_merge_delta() {
    // cas-0a2d shape: the epic already modifies a baseline file, while
    // the additive-only worker contributes one new file. After the
    // supervisor merge, the epic-vs-main diff contains M+A, but the
    // task's merge delta contains only A and must pass.
    let dir = init_branched_repo();
    git(dir.path(), &["checkout", "-q", "main"]);
    git(dir.path(), &["checkout", "-q", "-b", "epic"]);
    std::fs::write(dir.path().join("existing.txt"), "pre-existing epic edit\n").unwrap();
    git(dir.path(), &["add", "existing.txt"]);
    git(dir.path(), &["commit", "-q", "-m", "epic: baseline drift"]);
    git(dir.path(), &["checkout", "-q", "-b", "factory/task"]);
    std::fs::write(dir.path().join("task-doc.md"), "task docs\n").unwrap();
    git(dir.path(), &["add", "task-doc.md"]);
    git(dir.path(), &["commit", "-q", "-m", "docs: additive task"]);
    let anchor = git_output(dir.path(), &["rev-parse", "HEAD"]);
    git(dir.path(), &["checkout", "-q", "epic"]);
    git(
        dir.path(),
        &["merge", "-q", "--no-ff", "factory/task", "-m", "merge task"],
    );

    let v = check_additive_only_branch_violations(
        dir.path(),
        "epic",
        Some(anchor.as_str()),
        &TaskCommitIdentity::default(),
    );
    assert!(
        v.is_empty(),
        "pre-existing epic modifications must not count against the task: {v:?}"
    );
}

/// GH #82 steps 1-3: worker 1 commits a WIP file for THIS task and dies;
/// the supervisor merges the WIP into the epic to preserve it. Worker 2
/// finishes the same task, superseding that file. The epic diff then shows
/// the file as Modified — but its only prior version is the task's own WIP,
/// so an additive-only close must not be rejected for it.
///
/// Fixture shape: WIP merged into the epic BEFORE worker 2 branches, then
/// worker 2's branch is merged and the anchor path scopes the diff.
fn init_same_task_wip_repo(wip_message: &str) -> (tempfile::TempDir, String, String) {
    let dir = init_branched_repo();
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    git(p, &["checkout", "-q", "-b", "epic"]);
    // Worker 1's preserved WIP for the same task.
    std::fs::write(p.join("feature.rs"), "// wip\n").unwrap();
    git(p, &["add", "feature.rs"]);
    git(p, &["commit", "-q", "-m", wip_message]);
    let wip_sha = git_output(p, &["rev-parse", "HEAD"]);
    // Worker 2 branches from the epic that already carries the WIP.
    git(p, &["checkout", "-q", "-b", "factory/worker-two"]);
    std::fs::write(p.join("feature.rs"), "// finished\n").unwrap();
    git(p, &["add", "feature.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "feat(cas-f1b1): finish the feature"],
    );
    let anchor = git_output(p, &["rev-parse", "HEAD"]);
    git(p, &["checkout", "-q", "epic"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "factory/worker-two",
            "-m",
            "merge worker two",
        ],
    );
    (dir, anchor, wip_sha)
}

#[test]
fn branch_check_same_task_wip_is_not_a_pre_existing_modification() {
    let (dir, anchor, _) = init_same_task_wip_repo("wip(cas-f1b1): partial feature");

    // Without attribution this is the GH #82 false positive.
    let blind = check_additive_only_branch_violations(
        dir.path(),
        "epic",
        Some(anchor.as_str()),
        &TaskCommitIdentity::default(),
    );
    assert_eq!(
        blind.len(),
        1,
        "fixture must reproduce the false positive when attribution is unavailable: {blind:?}"
    );

    let attributed = check_additive_only_branch_violations(
        dir.path(),
        "epic",
        Some(anchor.as_str()),
        &TaskCommitIdentity {
            superseded_commits: Vec::new(),
            approved_merge_parents: Vec::new(),
            start_base: None,
            task_id: Some("cas-f1b1".to_string()),
            known_commits: Vec::new(),
        },
    );
    assert!(
        attributed.is_empty(),
        "a file whose only prior version is this task's own WIP is not pre-existing: {attributed:?}"
    );
}

#[test]
fn branch_check_same_task_wip_is_attributable_by_recorded_commit_id() {
    // The WIP commit message never names the task (a dying worker's
    // scratch commit), but Cassy durably recorded its commit id for this
    // task — that is attribution evidence too.
    let (dir, anchor, wip_sha) = init_same_task_wip_repo("wip: partial feature");
    let attributed = check_additive_only_branch_violations(
        dir.path(),
        "epic",
        Some(anchor.as_str()),
        &TaskCommitIdentity {
            superseded_commits: Vec::new(),
            approved_merge_parents: Vec::new(),
            start_base: None,
            task_id: Some("cas-f1b1".to_string()),
            known_commits: vec![wip_sha],
        },
    );
    assert!(
        attributed.is_empty(),
        "a recorded task commit id must attribute the prior version: {attributed:?}"
    );
}

#[test]
fn branch_check_foreign_pre_existing_file_still_violates_under_attribution() {
    // Same shape, but the prior version came from unrelated work. The
    // gate must still reject: attribution relaxes only the task's own WIP.
    let (dir, anchor, _) = init_same_task_wip_repo("chore: unrelated baseline file");
    let violations = check_additive_only_branch_violations(
        dir.path(),
        "epic",
        Some(anchor.as_str()),
        &TaskCommitIdentity {
            superseded_commits: Vec::new(),
            approved_merge_parents: Vec::new(),
            start_base: None,
            task_id: Some("cas-f1b1".to_string()),
            known_commits: Vec::new(),
        },
    );
    assert_eq!(violations.len(), 1, "{violations:?}");
    assert_eq!(violations[0].path, "feature.rs");
}

#[test]
fn branch_check_same_task_wip_is_not_pre_existing_before_the_merge() {
    // Pre-merge path (merge-base..HEAD): worker 2's branch is not merged
    // yet, and the merge base already carries the task's own WIP.
    let dir = init_branched_repo();
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    git(p, &["checkout", "-q", "-b", "epic"]);
    std::fs::write(p.join("feature.rs"), "// wip\n").unwrap();
    git(p, &["add", "feature.rs"]);
    git(p, &["commit", "-q", "-m", "wip(cas-f1b1): partial feature"]);
    git(p, &["checkout", "-q", "-b", "factory/worker-two"]);
    std::fs::write(p.join("feature.rs"), "// finished\n").unwrap();
    git(p, &["add", "feature.rs"]);
    git(p, &["commit", "-q", "-m", "feat(cas-f1b1): finish"]);

    let attributed = check_additive_only_branch_violations(
        p,
        "epic",
        None,
        &TaskCommitIdentity {
            superseded_commits: Vec::new(),
            approved_merge_parents: Vec::new(),
            start_base: None,
            task_id: Some("cas-f1b1".to_string()),
            known_commits: Vec::new(),
        },
    );
    assert!(
        attributed.is_empty(),
        "the unmerged path must attribute the task's own WIP too: {attributed:?}"
    );
}

#[test]
fn branch_check_file_touched_by_foreign_history_still_violates() {
    // The file was created by unrelated work and only LATER touched by
    // this task. Its pre-image is genuinely foreign — fail closed.
    let dir = init_branched_repo();
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    git(p, &["checkout", "-q", "-b", "epic"]);
    std::fs::write(p.join("feature.rs"), "// baseline\n").unwrap();
    git(p, &["add", "feature.rs"]);
    git(p, &["commit", "-q", "-m", "chore: baseline feature"]);
    std::fs::write(p.join("feature.rs"), "// task wip\n").unwrap();
    git(p, &["add", "feature.rs"]);
    git(p, &["commit", "-q", "-m", "wip(cas-f1b1): touch feature"]);
    git(p, &["checkout", "-q", "-b", "factory/worker-two"]);
    std::fs::write(p.join("feature.rs"), "// finished\n").unwrap();
    git(p, &["add", "feature.rs"]);
    git(p, &["commit", "-q", "-m", "feat(cas-f1b1): finish"]);

    let violations = check_additive_only_branch_violations(
        p,
        "epic",
        None,
        &TaskCommitIdentity {
            superseded_commits: Vec::new(),
            approved_merge_parents: Vec::new(),
            start_base: None,
            task_id: Some("cas-f1b1".to_string()),
            known_commits: Vec::new(),
        },
    );
    assert_eq!(
        violations.len(),
        1,
        "a file with foreign history in its pre-image must still violate: {violations:?}"
    );
}

#[test]
fn task_commit_identity_collects_every_durable_task_commit() {
    let mut task = Task::new("cas-f1b1".to_string(), "same-task WIP".to_string());
    task.deliverables.factory_branch_anchor = Some("a".repeat(40));
    task.deliverables
        .historical_factory_branch_anchors
        .push("c".repeat(40));
    let identity = task_commit_identity(&task, Some("b".repeat(40)));
    assert_eq!(identity.task_id.as_deref(), Some("cas-f1b1"));
    assert_eq!(
        identity.known_commits,
        vec!["a".repeat(40), "c".repeat(40), "b".repeat(40)],
        "active anchor, historical anchor, and delivery receipt are all task-owned commit evidence"
    );

    let bare = Task::new("cas-f1b1".to_string(), "no durable commits".to_string());
    let identity = task_commit_identity(&bare, None);
    assert!(identity.known_commits.is_empty());
    assert!(
        !identity.is_empty(),
        "the task id alone still supports message attribution"
    );
}

#[test]
fn task_id_attribution_requires_a_whole_token_match() {
    assert!(message_references_task(
        "feat(cas-f1b1): finish the feature",
        "cas-f1b1"
    ));
    assert!(message_references_task(
        "body mentions cas-f1b1.\n",
        "cas-f1b1"
    ));
    assert!(
        !message_references_task("feat(cas-f1b12): different task", "cas-f1b1"),
        "a longer id must not be attributed to its prefix"
    );
    assert!(!message_references_task(
        "no task reference here",
        "cas-f1b1"
    ));
}

#[test]
fn branch_check_merge_satisfied_still_rejects_task_modification() {
    let dir = init_branched_repo();
    git(dir.path(), &["checkout", "-q", "main"]);
    git(dir.path(), &["checkout", "-q", "-b", "epic"]);
    git(dir.path(), &["checkout", "-q", "-b", "factory/task"]);
    std::fs::write(dir.path().join("existing.txt"), "task edit\n").unwrap();
    git(dir.path(), &["add", "existing.txt"]);
    git(dir.path(), &["commit", "-q", "-m", "fix: modify existing"]);
    let anchor = git_output(dir.path(), &["rev-parse", "HEAD"]);
    git(dir.path(), &["checkout", "-q", "epic"]);
    git(
        dir.path(),
        &["merge", "-q", "--no-ff", "factory/task", "-m", "merge task"],
    );

    let v = check_additive_only_branch_violations(
        dir.path(),
        "epic",
        Some(anchor.as_str()),
        &TaskCommitIdentity::default(),
    );
    assert_eq!(v.len(), 1, "task modification must still be rejected");
    assert_eq!(v[0].path, "existing.txt");
    assert!(v[0].status.starts_with('M'));
}

#[test]
fn branch_check_deleting_commit_fails() {
    let dir = init_branched_repo();
    git(dir.path(), &["rm", "-q", "existing.txt"]);
    git(
        dir.path(),
        &["commit", "-q", "-m", "chore: drop existing.txt"],
    );
    let v = check_additive_only_branch_violations(
        dir.path(),
        "main",
        None,
        &TaskCommitIdentity::default(),
    );
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].path, "existing.txt");
    assert!(v[0].status.starts_with('D'));
}

#[test]
fn branch_check_ignores_main_worktree_drift() {
    // The core cas-4333 repro: main has a dirty uncommitted file
    // after the worker's branch forked. The branch-diff view must
    // not attribute that dirt to the worker. We achieve this by
    // comparing `main..HEAD` from inside the worker's worktree,
    // which only sees the worker's own commits.
    //
    // This test runs everything in a single tempdir because the
    // production fix uses `git -C <worker_worktree_path>` which
    // already gives us the CWD isolation we need; a separate
    // physical worktree is not necessary for the unit. The main-
    // drift scenario is that the worker's branch is additive *and*
    // there's uncommitted dirt in the tree that isn't on the
    // branch. The branch-diff must not report it.
    let dir = init_branched_repo();
    // Additive commit on the worker branch.
    std::fs::write(dir.path().join("new.rs"), "fn main() {}\n").unwrap();
    git(dir.path(), &["add", "new.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: new.rs"]);
    // Now simulate drift: modify an existing tracked file but
    // leave it unstaged. The legacy `git diff HEAD` path would see
    // this and reject. The branch-diff path must not.
    std::fs::write(dir.path().join("existing.txt"), "drift\n").unwrap();
    let v = check_additive_only_branch_violations(
        dir.path(),
        "main",
        None,
        &TaskCommitIdentity::default(),
    );
    assert!(
        v.is_empty(),
        "uncommitted drift must not count against the branch: {v:?}"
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
