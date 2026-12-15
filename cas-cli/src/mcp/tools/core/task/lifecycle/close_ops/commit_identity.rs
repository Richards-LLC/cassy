//! Task commit identity, attribution and clean-tree and branch-violation receipts.
use super::*;

/// A single additive-only violation: a file whose git status indicates it
/// was modified, deleted, or renamed relative to HEAD.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AdditiveOnlyViolation {
    pub status: String,
    pub path: String,
}

/// cas-9596 (GH #82): evidence that a commit belongs to one task, regardless
/// of which assignee produced it.
///
/// A task can span several workers and work cycles — worker 1 pushes WIP and
/// dies, the supervisor preserves it, worker 2 finishes. Commits from those
/// earlier cycles are still *this task's* work, so gates that ask "was this
/// pre-existing / foreign?" must be able to recognize them.
///
/// Empty (`default()`) means "attribution unavailable", which reproduces the
/// pre-cas-9596 behavior: nothing is recognized as the task's own.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TaskCommitIdentity {
    /// Exact side parents the supervisor approved for this work target.
    pub approved_merge_parents: Vec<String>,
    /// Validated start boundary. Backward receipt expansion must stop here;
    /// explicitly identified earlier-cycle work remains attributable.
    pub start_base: Option<String>,
    /// The task id, matched as a whole token against commit messages.
    pub task_id: Option<String>,
    /// Commit ids Cassy durably recorded for this task (active and historical
    /// parked factory anchors, worker delivery receipts, and exact approved
    /// verification delivery anchors), plus any server-validated current
    /// delivery tip supplied by the close path. Exact evidence that needs no
    /// commit-message convention.
    pub known_commits: Vec<String>,
    /// Exact unmerged commits transferred by a cancelled task's explicit
    /// successor link. Keep this authority distinct from ordinary WIP anchors.
    pub superseded_commits: Vec<String>,
}

impl TaskCommitIdentity {
    pub(super) fn is_empty(&self) -> bool {
        self.task_id.is_none() && self.known_commits.is_empty() && self.superseded_commits.is_empty()
    }

    /// True when `commit` is one of the recorded task commits.
    ///
    /// Both sides are git object ids, so a prefix match in either direction is
    /// the same commit (Cassy records full ids; git may hand back an
    /// abbreviation).
    pub(crate) fn matches_known_commit(&self, commit: &str) -> bool {
        Self::matches_commit_in(&self.known_commits, commit) || self.matches_superseded_commit(commit)
    }

    pub(crate) fn matches_superseded_commit(&self, commit: &str) -> bool {
        Self::matches_commit_in(&self.superseded_commits, commit)
    }

    pub(super) fn matches_commit_in(known_commits: &[String], commit: &str) -> bool {
        let commit = commit.trim().to_ascii_lowercase();
        if commit.is_empty() {
            return false;
        }
        known_commits.iter().any(|known| {
            let known = known.trim().to_ascii_lowercase();
            !known.is_empty() && (known.starts_with(&commit) || commit.starts_with(&known))
        })
    }
}

/// Collect every durable commit id Cassy recorded for this task, plus the task
/// id itself, into one attribution record.
///
/// `latest_delivery_commit` is the commit sha from the task's most recent
/// worker delivery receipt (the caller reads it from the delivery store).
pub(crate) fn task_commit_identity(
    task: &Task,
    latest_delivery_commit: Option<String>,
) -> TaskCommitIdentity {
    let mut known_commits = Vec::new();
    for commit in task
        .deliverables
        .factory_branch_anchor
        .iter()
        .cloned()
        .chain(
            task.deliverables
                .historical_factory_branch_anchors
                .iter()
                .cloned(),
        )
        .chain(latest_delivery_commit)
        .map(|commit| commit.trim().to_string())
        .filter(|commit| !commit.is_empty())
    {
        if !known_commits
            .iter()
            .any(|known: &String| known.eq_ignore_ascii_case(&commit))
        {
            known_commits.push(commit);
        }
    }
    TaskCommitIdentity {
        superseded_commits: Vec::new(),
        approved_merge_parents: task_attribution::authorized_merge_parents(task),
        start_base: None,
        task_id: Some(task.id.clone()),
        known_commits,
    }
}

/// Include the validated start-to-delivery graph without treating its base
/// (the preceding task's tip) as this task's commit.
pub(crate) fn task_commit_identity_in_repo(
    repo: &std::path::Path,
    task: &Task,
    latest_delivery_commit: Option<String>,
) -> Result<TaskCommitIdentity, String> {
    let mut identity = task_commit_identity(task, latest_delivery_commit);
    if task.deliverables.factory_branch_start.is_some()
        && let Some(target) = task.deliverables.work_target.as_ref()
    {
        fetch_parent_branch_best_effort(repo, &target.target_branch);
    }
    task_attribution::include_superseded_commits(repo, task, &mut identity)?;
    task_attribution::include_cycle_anchors(repo, task, &mut identity);
    if let Some(delivery) = task_attribution::validated_started_delivery(repo, task)? {
        identity.start_base = task.deliverables.factory_branch_start.as_ref()
            .map(|start| start.base_sha.clone());
        for commit in delivery.commits {
            if !identity.known_commits.contains(&commit) {
                identity.known_commits.push(commit);
            }
        }
    }
    Ok(identity)
}

/// Return only the exact commits a still-valid, approved task dispatch bound
/// as delivery evidence. The head is accepted only when the dispatch also
/// records a task delivery anchor; an unrelated task-only proof cannot widen
/// the receipt identity set.
pub(super) fn include_approved_verification_delivery_commits(
    identity: &mut TaskCommitIdentity,
    task_id: &str,
    dispatch: Option<&cas_types::VerificationDispatch>,
    verification: Option<&Verification>,
) {
    let (Some(dispatch), Some(verification)) = (dispatch, verification) else {
        return;
    };
    if dispatch.task_id != task_id
        || dispatch.state != cas_types::VerificationDispatchState::Resolved
        || verification.task_id != task_id
        || verification.dispatch_id.as_deref() != Some(dispatch.id.as_str())
        || verification.status != VerificationStatus::Approved
    {
        return;
    }
    let Some(repository) = dispatch.repository.as_ref() else {
        return;
    };
    if repository.anchor_commits.is_empty()
        || crate::mcp::tools::core::task::lifecycle::repository_proof::verify_repository_proof(
            repository,
        )
        .is_err()
    {
        return;
    }

    let mut commits = repository.anchor_commits.clone();
    commits.push(repository.head_commit.clone());
    for commit in commits
        .into_iter()
        .map(|commit| commit.trim().to_string())
        .filter(|commit| !commit.is_empty())
    {
        if !identity
            .known_commits
            .iter()
            .any(|known| known.eq_ignore_ascii_case(&commit))
        {
            identity.known_commits.push(commit);
        }
    }
}

/// Return a supplied close receipt as task identity only when it names the
/// exact tip of the currently assigned factory branch.
///
/// A post-merge re-close may submit a commit from an earlier continuation,
/// after a later claim has moved the work-cycle boundary forward. The current
/// branch tip is the server-observable link that distinguishes that delivery
/// from an arbitrary old target commit; the receipt still passes the complete
/// merge, diff, and target-content validators afterward.
pub(super) fn current_factory_branch_receipt_for_identity(
    repo_path: &std::path::Path,
    task: &Task,
    receipt: &str,
) -> Option<String> {
    let assignee = task.assignee.as_deref()?;
    let branch = close_measured_factory_branch(repo_path, task, assignee);
    let full_receipt = resolve_task_commit_receipt_sha(repo_path, receipt).ok()?;
    let current_tip = resolve_branch_sha(repo_path, &branch)?;
    (current_tip == full_receipt).then_some(full_receipt)
}

/// True when `message` references `task_id` as a whole token.
///
/// Guards against prefix collisions: `cas-f1b12` must not be read as a
/// reference to `cas-f1b1`.
pub(crate) fn message_references_task(message: &str, task_id: &str) -> bool {
    if task_id.is_empty() {
        return false;
    }
    let haystack = message.to_ascii_lowercase();
    let needle = task_id.to_ascii_lowercase();
    let boundary = |character: Option<char>| {
        character.is_none_or(|character| !character.is_ascii_alphanumeric() && character != '-')
    };
    let mut offset = 0;
    while let Some(found) = haystack[offset..].find(&needle) {
        let start = offset + found;
        let end = start + needle.len();
        let before = haystack[..start].chars().next_back();
        let after = haystack[end..].chars().next();
        if boundary(before) && boundary(after) {
            return true;
        }
        offset = start + 1;
    }
    false
}

/// cas-2664: does `message` claim a task other than `own_task_id`? Workers
/// commit with their task ID, and one worker's lane carries its next task's
/// commits on top of a parked delivery. A commit naming another task (and not
/// this one) is that task's work, whatever its timestamp. Matches
/// `TaskStore::generate_hash_id`'s `cas-<4..8 hex>` form, so crate and path
/// words such as `cas-cli` are not claims.
pub(crate) fn message_claims_other_task(message: &str, own_task_id: Option<&str>) -> bool {
    if own_task_id.is_some_and(|own| message_references_task(message, own)) {
        return false;
    }
    message
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .any(|word| {
            word.get(..4)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("cas-"))
                && word.get(4..).is_some_and(|id| {
                    (4..=8).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
                && own_task_id.is_none_or(|own| !word.eq_ignore_ascii_case(own))
        })
}

/// True when `commit` is attributable to the task described by `identity`.
///
/// Two independent signals, either sufficient: a durably recorded task commit
/// id, or a commit message that names the task. Returns false when attribution
/// evidence is unavailable — callers use this to *relax* a gate, so an unknown
/// commit must stay unattributed.
pub(crate) fn commit_is_task_attributable(
    repo_path: &std::path::Path,
    commit: &str,
    identity: &TaskCommitIdentity,
) -> bool {
    use crate::bounded_process::Command;

    if commit.is_empty() || commit.starts_with('-') || identity.is_empty() {
        return false;
    }
    if identity.matches_known_commit(commit) {
        return true;
    }
    let Some(task_id) = identity.task_id.as_deref() else {
        return false;
    };
    let message = Command::new("git")
        .args(["log", "-1", "--format=%B", commit, "--"])
        .current_dir(repo_path)
        .output();
    match message {
        Ok(output) if output.status.success() => {
            message_references_task(&String::from_utf8_lossy(&output.stdout), task_id)
        }
        _ => false,
    }
}

/// True when every commit that ever touched `path` up to `base_rev` belongs to
/// this task — i.e. the "pre-existing" version the diff compares against is the
/// task's own earlier work (GH #82 step 3), not foreign code.
///
/// Fails closed: unknowable git state, no history for the path, or a single
/// unattributable commit all mean "genuinely pre-existing".
pub(super) fn pre_image_is_task_owned(
    repo_path: &std::path::Path,
    base_rev: &str,
    path: &str,
    identity: &TaskCommitIdentity,
) -> bool {
    use crate::bounded_process::Command;

    /// A path touched by more commits than this was not produced by one task's
    /// WIP; scanning further would only burn git calls. Fail closed instead.
    const MAX_PRE_IMAGE_COMMITS: usize = 500;

    if identity.is_empty() || base_rev.is_empty() || base_rev.starts_with('-') {
        return false;
    }
    // One git call for the whole path history: `%H<US>%B<RS>` records, so
    // attribution never costs a subprocess per commit.
    let history = Command::new("git")
        .args(["log", "--format=%H%x1f%B%x1e", base_rev, "--", path])
        .current_dir(repo_path)
        .output();
    let Ok(history) = history else {
        return false;
    };
    if !history.status.success() {
        return false;
    }
    let stdout = String::from_utf8_lossy(&history.stdout);
    let records: Vec<&str> = stdout
        .split('\u{1e}')
        .map(str::trim)
        .filter(|record| !record.is_empty())
        .collect();
    if records.is_empty() || records.len() > MAX_PRE_IMAGE_COMMITS {
        return false;
    }
    records.iter().all(|record| {
        let (commit, message) = record.split_once('\u{1f}').unwrap_or((record, ""));
        let commit = commit.trim();
        identity.matches_known_commit(commit)
            || identity
                .task_id
                .as_deref()
                .is_some_and(|task_id| message_references_task(message, task_id))
    })
}

/// Drop violations whose pre-existing version was produced by this same task.
pub(super) fn retain_foreign_violations(
    repo_path: &std::path::Path,
    base_rev: &str,
    identity: &TaskCommitIdentity,
    violations: Vec<AdditiveOnlyViolation>,
) -> Vec<AdditiveOnlyViolation> {
    if identity.is_empty() || violations.is_empty() {
        return violations;
    }
    violations
        .into_iter()
        .filter(|violation| {
            !pre_image_is_task_owned(repo_path, base_rev, &violation.path, identity)
        })
        .collect()
}

/// A single uncommitted-work entry: a tracked file that `git status` reports
/// as modified, deleted, added-but-not-committed, renamed, or copied.
///
/// `status` is the raw two-char porcelain field (e.g. ` M`, `M `, `A `,
/// `D `, `R `) and `path` is the workspace-relative path git reported.
/// Untracked (`??`) entries are excluded by [`check_uncommitted_work`];
/// they never belonged to the task in the first place so they cannot
/// represent lost work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UncommittedEntry {
    pub status: String,
    pub path: String,
}

/// Return tracked files that are modified, staged, or otherwise in a
/// non-committed state relative to HEAD in the git repo at
/// `project_root`. Returns an empty vec for non-git directories or if
/// the `git` subprocess fails — the gate is advisory and must not
/// block closes it cannot reason about.
///
/// The check is deliberately scoped to **tracked** files. Untracked
/// files (`??`) are allowed through because:
///   * They're safe to delete if the task is disposable.
///   * They're often scratch output (`*.log`, `target/`) that the
///     worker had no intention of committing.
///   * If the worker *did* intend to commit them, they would have run
///     `git add` first, which promotes them to the `A ` status and the
///     gate catches them.
#[cfg(test)] // cas-38e7: test-only delegate to the live gate
pub(crate) fn check_uncommitted_work(project_root: &std::path::Path) -> Vec<UncommittedEntry> {
    clean_tree_receipt(project_root).tracked_dirty
}

/// cas-40c9 (GH #143): the observable result of the close-time clean-tree
/// check, with "clean" and "could not be determined" kept as *distinct*
/// states.
///
/// [`check_uncommitted_work`] returns `Vec<UncommittedEntry>`, so an empty
/// vec means either "the tree is clean" or "git failed / this is not a repo
/// / the binary is missing". Those are opposite facts wearing the same
/// value: the first is evidence, the second is the absence of evidence. The
/// cas-f102 incident is exactly the failure mode that ambiguity hides — a
/// worker's tree diverged from the reviewed tip (an `Edit` reported REJECTED
/// but the write landed on disk) and nothing at close said so. Same anti-
/// pattern Cassy already fixed for review evidence in cas-acf83: an empty
/// receipt must not be indistinguishable from a check that never ran.
///
/// So the receipt carries all four facts and the close path NAMES whichever
/// one it got. `unavailable` is `Some(reason)` only when the check could not
/// be performed at all — in that case `tracked_dirty` and `untracked` are
/// empty and mean nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CleanTreeReceipt {
    /// Tracked paths that are modified/staged/deleted/renamed vs HEAD.
    pub tracked_dirty: Vec<UncommittedEntry>,
    /// Untracked (`??`) paths. Never blocks close — but no longer silent.
    pub untracked: Vec<String>,
    /// Resolved `HEAD` commit id, when git could report one.
    pub head: Option<String>,
    /// Why the check could not run, when it could not run.
    pub unavailable: Option<String>,
}

impl CleanTreeReceipt {
    /// True only when git actually answered and reported no tracked changes.
    /// An unavailable receipt is NOT clean — it is unknown.
    #[cfg(test)] // cas-38e7: test-only delegate to the live gate
    pub(crate) fn is_clean(&self) -> bool {
        self.unavailable.is_none() && self.tracked_dirty.is_empty()
    }

    /// A one-paragraph discrepancy note for the close audit trail, or `None`
    /// when the receipt is fully clean, HEAD matches `claimed_commit`, and
    /// there is nothing worth naming.
    ///
    /// Deliberately does NOT cover `tracked_dirty` — that path is a hard
    /// close rejection with its own message, so a note would be redundant.
    /// This is the "everything the old code passed over in silence" path:
    /// an unavailable check, stray untracked files, and a HEAD that is not
    /// the commit the worker claims to have delivered.
    #[cfg(test)] // cas-38e7: test-only delegate to the live gate
    pub(crate) fn discrepancy_note(&self, claimed_commit: Option<&str>) -> Option<String> {
        self.discrepancy_note_with_provenance(claimed_commit, &ReceiptProvenance::Unknown)
    }

    /// As [`Self::discrepancy_note`], but told what the claimed commit
    /// actually *is* relative to the worker's tip.
    ///
    /// cas-8aba: the HEAD-vs-receipt comparison assumed the only honest
    /// receipt is the worker's own HEAD. That is false for the sanctioned
    /// merge-then-close cycle: a `MERGE REQUIRED` rejection is resolved by
    /// the supervisor merging the factory branch, and the worker then
    /// re-closes with *the merge commit* — which is the definitive delivery
    /// evidence and, by construction, never equals the worker's HEAD. The
    /// guard fired on every such close (observed on cas-9d92 and cas-ab75
    /// within one session), stamping a scary permanent note on correctly
    /// delivered work. That is cry-wolf erosion of a real check, so the
    /// merge case is now recognised rather than reported as divergence.
    ///
    /// Everything the guard exists for still fires: a receipt that is
    /// neither the worker's HEAD nor a commit carrying the worker's tip is
    /// still named, because that is the misattributed-diff case.
    pub(crate) fn discrepancy_note_with_provenance(
        &self,
        claimed_commit: Option<&str>,
        provenance: &ReceiptProvenance,
    ) -> Option<String> {
        const MAX_LISTED: usize = 10;

        if let Some(reason) = self.unavailable.as_deref() {
            return Some(format!(
                "CLEAN-TREE RECEIPT UNAVAILABLE (cas-40c9): the close path could not \
                 verify that this worker's tree matches what was reviewed — {reason}. \
                 This close carries no clean-tree evidence; treat the delivered diff \
                 as unconfirmed against the working tree."
            ));
        }

        let mut parts: Vec<String> = Vec::new();

        if !self.untracked.is_empty() {
            let shown = self
                .untracked
                .iter()
                .take(MAX_LISTED)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            let overflow = self.untracked.len().saturating_sub(MAX_LISTED);
            let suffix = if overflow > 0 {
                format!(" (+{overflow} more)")
            } else {
                String::new()
            };
            parts.push(format!(
                "{} untracked path(s) left in the tree: {shown}{suffix}",
                self.untracked.len()
            ));
        }

        if let Some(claimed) = claimed_commit.map(str::trim).filter(|c| !c.is_empty()) {
            match self.head.as_deref() {
                // cas-8aba: the receipt carries this worker's tip and is
                // integrated — that is delivery evidence, not divergence.
                Some(_) if provenance.is_merge_of_worker_tip() => {}
                Some(head) if !commit_ids_match(head, claimed) => {
                    parts.push(format!(
                        "worktree HEAD is {head} but the close claims commit {claimed}"
                    ));
                }
                None => parts.push(format!(
                    "worktree HEAD could not be resolved, so the claimed commit \
                     {claimed} was not matched against it"
                )),
                Some(_) => {}
            }
        }

        if parts.is_empty() {
            return None;
        }
        Some(format!(
            "CLEAN-TREE RECEIPT DISCREPANCY (cas-40c9): {}. Not a close blocker, \
             but recorded so the divergence is named rather than discovered later \
             as a misattributed diff.",
            parts.join("; ")
        ))
    }
}

/// cas-8aba: what a worker-supplied `commit_receipt` actually is, relative
/// to that worker's own worktree HEAD.
///
/// The close path used to model this as a boolean — the receipt either was
/// the worker's HEAD or was "a divergence". The sanctioned merge-then-close
/// cycle is a third thing, and it is the *good* one: after `MERGE REQUIRED`
/// the supervisor merges the factory branch and the worker re-closes with
/// the merge commit, which contains the worker's tip and is reachable from
/// the target branch.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) enum ReceiptProvenance {
    /// The receipt names an integrated commit that carries the worker's
    /// tip — the supervisor's merge of this lane.
    MergeOfWorkerTip {
        /// The worker's worktree HEAD that this receipt contains.
        worker_tip: String,
        /// How the receipt was shown to be integrated: the ref it is
        /// reachable from, or that it is itself a merge commit.
        integration: String,
    },
    /// Nothing better could be established — the receipt is unresolvable in
    /// this repo, does not carry the worker's tip, or git could not answer.
    #[default]
    Unknown,
}

impl ReceiptProvenance {
    pub(crate) fn is_merge_of_worker_tip(&self) -> bool {
        matches!(self, Self::MergeOfWorkerTip { .. })
    }

    /// The positive audit fact to record when the receipt is a merge that
    /// carries the worker's delivery. Recording it (rather than staying
    /// silent) keeps the close trail explicit about *why* HEAD and the
    /// receipt legitimately differ.
    pub(crate) fn merge_evidence_note(&self, claimed_commit: &str) -> Option<String> {
        match self {
            Self::MergeOfWorkerTip {
                worker_tip,
                integration,
            } => Some(format!(
                "CLEAN-TREE RECEIPT: MERGE EVIDENCE (cas-8aba): commit_receipt {claimed_commit} \
                 is not this worker's HEAD ({worker_tip}) because it is the integrated merge \
                 that carries it — {integration}. This is the expected shape after a MERGE \
                 REQUIRED rejection is resolved by a supervisor merge, and is recorded as \
                 valid delivery evidence rather than a divergence."
            )),
            Self::Unknown => None,
        }
    }
}

/// Classify a worker-supplied `commit_receipt` against the worker's own
/// worktree (cas-8aba).
///
/// Returns [`ReceiptProvenance::MergeOfWorkerTip`] only when BOTH hold:
///   1. the receipt resolves to a real commit that **contains the worker's
///      HEAD as an ancestor** — i.e. it demonstrably carries the delivered
///      work; and
///   2. the receipt is **integrated**: reachable from the task's target
///      branch (local or `origin/`), or itself a merge commit.
///
/// Condition 1 is the load-bearing one: a receipt that does not contain the
/// worker's tip cannot be that worker's delivery, which is precisely the
/// misattributed-diff case the guard was built for. Anything unresolvable
/// (receipt not fetched into this worktree, git unavailable) falls through
/// to `Unknown`, so the guard keeps its old behaviour rather than failing
/// open on an unverifiable claim.
pub(crate) fn classify_commit_receipt(
    worker_worktree: &std::path::Path,
    worker_head: Option<&str>,
    claimed_commit: &str,
    target_branch: &str,
) -> ReceiptProvenance {
    let claimed = claimed_commit.trim();
    let Some(head) = worker_head.map(str::trim).filter(|h| !h.is_empty()) else {
        return ReceiptProvenance::Unknown;
    };
    if claimed.is_empty() || commit_ids_match(head, claimed) {
        // Identical: the plain HEAD-match path already handles this.
        return ReceiptProvenance::Unknown;
    }
    // Resolve the receipt in the worker's own object database. A receipt the
    // worker never fetched cannot be verified here, and an unverifiable
    // claim must NOT be upgraded to evidence.
    let Some(resolved) = resolve_branch_sha(worker_worktree, &format!("{claimed}^{{commit}}"))
    else {
        return ReceiptProvenance::Unknown;
    };
    // 1. Does the receipt actually carry this worker's work?
    if !git_commit_is_ancestor(worker_worktree, head, &resolved) {
        return ReceiptProvenance::Unknown;
    }
    // 2. Is it integrated? Prefer naming the target ref it landed on.
    let target = target_branch.trim();
    let candidates = [target.to_string(), format!("origin/{target}")];
    for candidate in candidates.iter().filter(|c| !c.trim().is_empty()) {
        if resolve_branch_sha(worker_worktree, candidate).is_some()
            && git_commit_is_ancestor(worker_worktree, &resolved, candidate)
        {
            return ReceiptProvenance::MergeOfWorkerTip {
                worker_tip: head.to_string(),
                integration: format!("it carries {head} and is reachable from {candidate}"),
            };
        }
    }
    if git_commit_parent_count(worker_worktree, &resolved) >= 2 {
        return ReceiptProvenance::MergeOfWorkerTip {
            worker_tip: head.to_string(),
            integration: format!("it is a merge commit carrying {head}"),
        };
    }
    ReceiptProvenance::Unknown
}


/// Return whether a merge tip carries the recorded delivery anchor on a
/// non-first-parent side. A supervisor merge has the worker tip as its second
/// parent in the normal `--no-ff` shape, but accepting ancestry here also
/// covers a merge whose side branch added commits after the parked anchor.
pub(super) fn merge_tip_contains_recorded_anchor(
    repo_path: &std::path::Path,
    merge_tip: &str,
    recorded_anchor: &str,
) -> bool {
    if git_commit_parent_count(repo_path, merge_tip) < 2
        || recorded_anchor.trim().is_empty()
        || merge_tip.starts_with('-')
        || recorded_anchor.starts_with('-')
    {
        return false;
    }

    let output = match crate::bounded_process::Command::new("git")
        .arg("-C")
        .arg(repo_path)
        .args(["rev-list", "--parents", "-n", "1", merge_tip])
        .output()
    {
        Ok(output) if output.status.success() => output,
        _ => return false,
    };
    let output = String::from_utf8_lossy(&output.stdout);
    let mut parents = output.split_whitespace();
    let _merge = parents.next();
    parents.skip(1).any(|parent| {
        parent == recorded_anchor || git_commit_is_ancestor(repo_path, recorded_anchor, parent)
    })
}

/// Two commit ids refer to the same commit when one is a prefix of the
/// other — `commit_receipt` accepts unambiguous abbreviations, so a literal
/// `==` would report a false discrepancy for `abc1234` vs its full SHA.
pub(super) fn commit_ids_match(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim(), b.trim());
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let (long, short) = if a.len() >= b.len() { (a, b) } else { (b, a) };
    long.starts_with(short)
}

/// cas-49c0: a decision note naming files that are dirty in the session's
/// main checkout *and* changed by this worker's delivery (`parent...HEAD` in
/// its worktree): the shape of a worker edit that landed in the supervisor's
/// checkout instead of its own. `None` when the worktree is the main
/// checkout, nothing matches, or git cannot answer. Audit only, never a
/// refusal: the supervisor's own edits can share a path.
pub(super) fn stray_main_checkout_edit_note(
    worker_worktree: &std::path::Path,
    parent_branch: &str,
) -> Option<String> {
    use crate::bounded_process::Command;
    let git = |args: &[&str]| -> Option<String> {
        let output = Command::new("git")
            .arg("-C")
            .arg(worker_worktree)
            .args(args)
            .output()
            .ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
    };
    // The main checkout owns the shared git dir; a linked worktree does not.
    let common_dir = std::path::PathBuf::from(git(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?);
    if common_dir.file_name() != Some(std::ffi::OsStr::new(".git")) {
        return None;
    }
    let main = common_dir.parent()?.canonicalize().ok()?;
    if worker_worktree.canonicalize().ok()? == main {
        return None;
    }
    let delivery: std::collections::BTreeSet<String> = git(&[
        "diff",
        "--name-only",
        &format!("{parent_branch}...HEAD"),
        "--",
    ])?
    .lines()
    .map(str::to_string)
    .collect();
    if delivery.is_empty() {
        return None;
    }
    let receipt = clean_tree_receipt(&main);
    if receipt.unavailable.is_some() {
        return None;
    }
    let stray: Vec<String> = receipt
        .tracked_dirty
        .iter()
        .map(|entry| entry.path.clone())
        .chain(receipt.untracked.iter().cloned())
        .filter(|path| delivery.contains(path))
        .collect();
    (!stray.is_empty()).then(|| {
        format!(
            "STRAY MAIN-CHECKOUT EDITS (cas-49c0): {} has uncommitted changes to {} file(s) this delivery also changes: {}. A worker may have written to the main checkout instead of its worktree {}; the supervisor should review them before they are committed or discarded.",
            main.display(),
            stray.len(),
            stray.join(", "),
            worker_worktree.display()
        )
    })
}

/// Collect the close-time clean-tree receipt for the git repo at
/// `project_root`: `git status --porcelain` split into tracked-dirty and
/// untracked, plus the resolved HEAD.
///
/// The tracked/untracked split is unchanged from cas-895d: untracked files
/// (`??`) do not block close because they're safe to delete if the task is
/// disposable, they're usually scratch output (`*.log`, `target/`), and a
/// worker who meant to keep them would have `git add`ed them into `A `.
/// What changed in cas-40c9 is that they are now *reported* instead of
/// dropped on the floor, and that a check which could not run says so.
pub(crate) fn clean_tree_receipt(project_root: &std::path::Path) -> CleanTreeReceipt {
    use crate::bounded_process::Command;

    let output = match Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(project_root)
        .output()
    {
        Ok(output) => output,
        Err(err) => {
            return CleanTreeReceipt {
                unavailable: Some(format!(
                    "`git status --porcelain` could not be run in {}: {err}",
                    project_root.display()
                )),
                ..CleanTreeReceipt::default()
            };
        }
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.lines().next().unwrap_or("no stderr").trim();
        return CleanTreeReceipt {
            unavailable: Some(format!(
                "`git status --porcelain` failed in {} ({detail})",
                project_root.display()
            )),
            ..CleanTreeReceipt::default()
        };
    }

    let mut receipt = CleanTreeReceipt::default();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        // Porcelain format: "XY path" where XY is a 2-char status.
        // Short lines, empty lines → skip.
        if line.len() < 4 {
            continue;
        }
        let (status, rest) = line.split_at(2);
        // Rename format: "R  old -> new". Record the new path.
        let path = if let Some((_, new)) = rest.trim_start().split_once(" -> ") {
            new.to_string()
        } else {
            rest.trim_start().to_string()
        };
        if status == "??" {
            receipt.untracked.push(path);
            continue;
        }
        receipt.tracked_dirty.push(UncommittedEntry {
            status: status.to_string(),
            path,
        });
    }

    receipt.head = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(project_root)
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|head| !head.is_empty());

    receipt
}

/// cas-bc1b: check additive-only violations by comparing the worker
/// branch's committed history against its parent branch. This is the
/// path used for factory worker tasks — it inspects only what the
/// worker committed on their isolated branch, immune to the
/// main-worktree dirty-state confusion that tripped cas-4333.
///
/// Before the factory branch is merged, runs
/// `git diff --name-status <merge-base>..HEAD`. After MERGE REQUIRED parked a
/// `factory_branch_anchor` and that anchor is merged into the parent, scopes
/// the diff to the supervisor merge's first-parent delta instead. This avoids
/// attributing the epic's pre-existing baseline to the additive-only task.
/// Untracked files don't exist in committed history, so `??` handling isn't
/// needed here.
///
/// Graceful degradation: if the worktree isn't a git repo, git can't
/// find `parent_branch`, or the merge-base computation fails, returns
/// an empty vec. The gate is advisory when git state is unknowable.
/// cas-9596 (GH #82): whichever window is used, a file whose pre-existing
/// version came from this same task's earlier commits (a dead worker's WIP
/// that the supervisor preserved) is not "pre-existing code" — `identity`
/// filters those out. Pass [`TaskCommitIdentity::default`] when attribution is
/// unavailable; the gate then behaves exactly as it did before.
pub(crate) fn check_additive_only_branch_violations(
    worker_worktree_path: &std::path::Path,
    parent_branch: &str,
    factory_branch_anchor: Option<&str>,
    identity: &TaskCommitIdentity,
) -> Vec<AdditiveOnlyViolation> {
    check_branch_violations(
        worker_worktree_path,
        parent_branch,
        factory_branch_anchor,
        identity,
        |status| matches!(status, 'M' | 'D' | 'R'),
    )
}

/// Return task-attributed changes which violate `execution_note=value-only`.
/// A value-only task may modify existing files but cannot add, delete, copy,
/// or rename them. Git cannot prove that a modification is semantically a
/// copy or translation value, so that intent remains task metadata; this gate
/// enforces the mechanically observable no-new-file-surface boundary.
pub(crate) fn check_value_only_branch_violations(
    worker_worktree_path: &std::path::Path,
    parent_branch: &str,
    factory_branch_anchor: Option<&str>,
    identity: &TaskCommitIdentity,
) -> Vec<AdditiveOnlyViolation> {
    check_branch_violations(
        worker_worktree_path,
        parent_branch,
        factory_branch_anchor,
        identity,
        |status| status != 'M',
    )
}

/// Inspect a task's committed diff and retain entries selected by
/// `is_violation`. Both constrained execution-note gates share this exact
/// task-window and post-merge attribution logic.
pub(super) fn check_branch_violations(
    worker_worktree_path: &std::path::Path,
    parent_branch: &str,
    factory_branch_anchor: Option<&str>,
    identity: &TaskCommitIdentity,
    is_violation: impl Fn(char) -> bool,
) -> Vec<AdditiveOnlyViolation> {
    use crate::bounded_process::Command;

    if !identity.is_empty() && factory_branch_anchor.is_none() {
        let floor = chrono::DateTime::from_timestamp(0, 0).expect("Unix epoch");
        let window = TaskCommitReceiptWindow {
            supervisor_override_reason: None,
            not_before: floor,
            task_floor: floor,
            basis: "legacy task identity",
            identity: identity.clone(),
        };
        if let Some(violations) = task_attribution::violations(
            worker_worktree_path,
            parent_branch,
            &window,
            &is_violation,
        ) {
            return violations;
        }
    }

    // cas-3f7f: once the parked worker tip is integrated, HEAD and the
    // parent branch may both point at (or beyond) an epic merge. Re-scanning
    // merge-base..HEAD then includes unrelated epic history. Find the
    // first-parent merge whose non-first parent is the parked worker tip and
    // inspect only that merge delta. This preserves every commit introduced
    // by the worker side, including real M/D/R changes.
    if let Some(anchor) = factory_branch_anchor {
        if commit_is_merged_into_parent(worker_worktree_path, anchor, parent_branch) {
            let parent_ref = if git_ref_exists(worker_worktree_path, parent_branch) {
                parent_branch.to_string()
            } else {
                format!("origin/{parent_branch}")
            };
            let history = Command::new("git")
                .args(["rev-list", "--first-parent", "--parents", &parent_ref])
                .current_dir(worker_worktree_path)
                .output();
            if let Ok(history) = history {
                if history.status.success() {
                    for line in String::from_utf8_lossy(&history.stdout).lines() {
                        let commits = line.split_whitespace().collect::<Vec<_>>();
                        if commits.len() >= 3 && commits[2..].contains(&anchor) {
                            let diff_out = Command::new("git")
                                .args(["diff", "--name-status", commits[1], commits[0]])
                                .current_dir(worker_worktree_path)
                                .output();
                            return match diff_out {
                                Ok(o) if o.status.success() => retain_foreign_violations(
                                    worker_worktree_path,
                                    commits[1],
                                    identity,
                                    parse_name_status_filtered(
                                        &String::from_utf8_lossy(&o.stdout),
                                        &is_violation,
                                    ),
                                ),
                                _ => Vec::new(),
                            };
                        }
                    }
                }
            }

            // Fast-forward or squash-less integration without a merge commit:
            // the parked tip itself is still the narrowest reliable task
            // window available (and is the documented fallback for cas-3f7f).
            let anchor_parent = format!("{anchor}^");
            let diff_out = Command::new("git")
                .args(["diff", "--name-status", &anchor_parent, anchor])
                .current_dir(worker_worktree_path)
                .output();
            return match diff_out {
                Ok(o) if o.status.success() => retain_foreign_violations(
                    worker_worktree_path,
                    &anchor_parent,
                    identity,
                    parse_name_status_filtered(&String::from_utf8_lossy(&o.stdout), &is_violation),
                ),
                _ => Vec::new(),
            };
        }
    }

    // Resolve the merge base first. Using `git merge-base` explicitly
    // (rather than the `a..b` revspec shorthand) means we get a clear
    // failure signal if the parent branch ref can't be resolved — we
    // don't silently compare against the wrong thing.
    let merge_base_out = Command::new("git")
        .args(["merge-base", "HEAD", parent_branch])
        .current_dir(worker_worktree_path)
        .output();
    let merge_base = match merge_base_out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        _ => return Vec::new(),
    };
    if merge_base.is_empty() {
        return Vec::new();
    }

    let diff_out = Command::new("git")
        .args(["diff", "--name-status", &format!("{merge_base}..HEAD")])
        .current_dir(worker_worktree_path)
        .output();
    match diff_out {
        Ok(o) if o.status.success() => retain_foreign_violations(
            worker_worktree_path,
            &merge_base,
            identity,
            parse_name_status_filtered(&String::from_utf8_lossy(&o.stdout), &is_violation),
        ),
        _ => Vec::new(),
    }
}
