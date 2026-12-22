//! Worker git and PR status collection and formatting.

use std::path::Path;
use std::time::{Duration, SystemTime};

use super::transcript_evidence::transcript_mtime_age;
pub use cas_observe::worker_git::*;
use super::*;

/// Age since the most recently modified path in the worker's scope — the "is
/// this worktree actively being edited" signal (cas-f781 AC c, third
/// corroborating signal alongside pid liveness and transcript mtime). Normal
/// worktrees use `git status --porcelain`; while `MERGE_HEAD` exists the shared
/// probe uses the branch's merge-base..HEAD contribution paths, so staged
/// incoming merge files cannot masquerade as this worker's activity/drift.
/// `.git/objects` and `target/` churn constantly regardless of real edits and
/// are never considered.
///
/// cas-c655: also considers the current branch tip (`git log -1 --format=%ct`)
/// so a worker that just committed/pushed (clean tree, fresh HEAD) still
/// counts as active. Takes the freshest (minimum age) of dirty-file mtime
/// and HEAD commit age.
///
/// `None` when `clone_path` isn't a git worktree, git isn't on `PATH`, and
/// neither dirty files nor HEAD resolve — callers must treat `None` as
/// "no signal", never as "confirmed clean".
pub fn worktree_recent_edit_age(clone_path: &Path) -> Option<Duration> {
    let dirty = worktree_dirty_file_age(clone_path);
    let tip = worktree_branch_tip_age(clone_path);
    match (dirty, tip) {
        (Some(d), Some(t)) => Some(d.min(t)),
        (Some(d), None) => Some(d),
        (None, Some(t)) => Some(t),
        (None, None) => None,
    }
}

fn worktree_dirty_file_age(clone_path: &Path) -> Option<Duration> {
    let mut newest: Option<Duration> = None;
    for rel in worker_scope_paths(clone_path).ok()? {
        if let Some(age) = transcript_mtime_age(&clone_path.join(rel)) {
            newest = Some(newest.map_or(age, |cur: Duration| cur.min(age)));
        }
    }
    newest
}

/// Age of `HEAD` on the worktree's current branch (`git log -1 --format=%ct`).
/// Used so a just-committed clean tree still counts as active (cas-c655).
pub(crate) fn worktree_branch_tip_age(clone_path: &Path) -> Option<Duration> {
    let output = crate::bounded_process::Command::new("git")
        .arg("-C")
        .arg(clone_path)
        .arg("log")
        .arg("-1")
        .arg("--format=%ct")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let ts: u64 = String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .ok()?;
    let commit_time = SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(ts))?;
    SystemTime::now().duration_since(commit_time).ok()
}

// =============================================================================
// B1 (cas-844bf): worker_status git introspection
// =============================================================================

/// Git state snapshot for a factory worker.
///
/// All fields are best-effort: a failed git sub-command yields a sentinel
/// value ("?" or "none" or 0) rather than aborting the status render.  The
/// PR lookup is deliberately tri-state so an unavailable lookup cannot be
/// mistaken for a successful query that found no PR.
/// See [`collect_worker_git_status`] for field semantics.
///
/// `pub(crate)` so the Stop hook (cas-5c0a) can reuse this struct without
/// creating a divergent duplicate.
#[derive(Debug)]
pub struct WorkerGitStatus {
    /// Current branch name (or "HEAD" if detached, "?" on error)
    pub branch: String,
    /// Full 40-char HEAD SHA (or "?" on error).
    ///
    /// cas-ea51: this was `git rev-parse --short HEAD`, whose width is git's
    /// *dynamic* abbreviation length — it grows with object count, so the live
    /// DB holds a mix (594 rows at 7 chars, 390 at 8 as measured for the
    /// cas-7ad6 spec). A consumer slicing `sha[0..8]` silently missed the
    /// 7-char rows. Storing the full SHA makes every new row an exact-match
    /// join key. Renderers truncate for display via `head_sha_for_display`;
    /// storage and the event metadata stay full-width.
    pub head_sha: String,
    /// Commits ahead of `base_branch` (0 when the count can't be determined)
    pub ahead: usize,
    /// Commits behind `base_branch` (0 when the count can't be determined)
    pub behind: usize,
    /// Branch used as the ahead/behind baseline (e.g. "origin/main")
    pub base_branch: String,
    /// `Some(true)` if the worker scope has changes: porcelain index state
    /// normally, or the committed contribution range while a merge is in
    /// progress. `None` when git could not answer (cas-2879: never "[clean]").
    pub dirty: Option<bool>,
    /// Entries in the repository's stash, which every worktree shares and
    /// which is never pushed. `None` when git could not answer.
    pub stash_count: Option<usize>,
    /// `"origin/<branch>"` when the remote-tracking ref exists, otherwise
    /// `"none"`. Existence alone is not "pushed": see `upstream`.
    pub pushed_ref: String,
    /// HEAD against `pushed_ref` as `(ahead, behind)`: commits only in HEAD
    /// and commits only on the remote ref. `None` when there is no remote ref
    /// or the count failed. cas-2879: "[pushed]" requires `ahead == 0`.
    pub upstream: Option<(usize, usize)>,
    /// The task delivery bound to this worker, when it is not simply the
    /// worktree's HEAD (cas-2879). The `git:` line always shows the real HEAD.
    pub delivery: Option<TaskDeliveryGit>,
    /// Result of the open pull-request lookup.
    pub pr_url: WorkerPrUrl,
    /// `true` when this path is the SHARED primary checkout (the main
    /// working tree) rather than a linked `git worktree`.
    ///
    /// cas-5bef (GH #120): a non-isolated worker branching in place re-points
    /// the HEAD that the supervisor's landing sequence runs against, so the
    /// distinction has to survive into the rendered status. Defaults to
    /// `false` (treated as a linked worktree) whenever git can't answer —
    /// a false alarm on every non-git dir would train the reader to ignore it.
    pub is_shared_checkout: bool,
}

/// The bound task delivery measured beside a worker's real HEAD (cas-2879).
///
/// QA cas-881f: worker_status printed the parked anchor as the worktree's
/// HEAD, so a commit made after parking read as "[clean] [pushed]" and a
/// supervisor told the operator the work was safe. The anchor now renders on
/// its own line and never replaces HEAD.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TaskDeliveryGit {
    /// Delivery branch bound to the task.
    pub branch: String,
    /// Parked anchor, else the delivery branch tip (full SHA).
    pub tip: String,
    /// Delivery tip against `base_branch`.
    pub ahead: usize,
    pub behind: usize,
    pub base_branch: String,
    /// Commits on the worktree HEAD after `tip`, when HEAD descends from it.
    pub head_past_tip: Option<usize>,
}

impl WorkerGitStatus {
    /// The one place that says whether HEAD is on the remote (cas-2879).
    /// "[pushed: …]" means every HEAD commit is on that remote-tracking ref.
    /// The ref is the local copy from the last fetch or push, and says so.
    pub fn push_state_label(&self) -> String {
        let remote = self.pushed_ref.as_str();
        match self.upstream {
            _ if remote == "none" => "[not pushed]".to_string(),
            Some((0, 0)) => format!("[pushed: {remote} as of last fetch]"),
            Some((0, behind)) => format!(
                "[pushed: {remote} as of last fetch; it has {behind} commit(s) HEAD lacks]"
            ),
            Some((ahead, _)) => {
                format!("[NOT PUSHED: {ahead} commit(s) not on {remote} as of last fetch]")
            }
            None => format!("[push unknown: {remote} exists; HEAD containment unmeasured]"),
        }
    }
}

/// Outcome of the best-effort open pull-request lookup used by
/// [`WorkerGitStatus`].
///
/// `None` is reserved for a successful `gh` query with empty output.  Every
/// other inability to answer is `Unknown` with a fixed, redacted reason; the
/// reason must never include command output, paths, or authentication data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerPrUrl {
    /// `gh` returned a non-empty URL.
    Url(String),
    /// `gh` succeeded and reported no open PR.
    None,
    /// The lookup could not establish whether an open PR exists.
    Unknown(&'static str),
}

impl std::fmt::Display for WorkerPrUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Url(url) => f.write_str(url),
            Self::None => f.write_str("none"),
            Self::Unknown(reason) => write!(f, "unknown ({reason})"),
        }
    }
}

/// Collect git introspection data for a worker's worktree path.
///
/// Every git sub-command degrades gracefully on failure — a non-git dir or
/// missing network produces sentinel values, never a panic.
///
/// `pub(crate)` so the Stop hook (cas-5c0a / B3) can call this without
/// duplicating the collector.
///
/// NOTE: This is a synchronous, blocking function that shells out to `git`
/// and, optionally, `gh`. `factory_worker_status` calls it through
/// `tokio::task::spawn_blocking` and bounds the wait; other strict async callers
/// should do the same.
pub fn collect_worker_git_status(worktree_path: &std::path::Path) -> WorkerGitStatus {
    collect_worker_git_status_with_gh(worktree_path, std::path::Path::new("gh"))
}

/// Collect git status while using the supplied `gh` executable.
///
/// The executable parameter keeps the production collector's subprocess
/// behavior intact while allowing tests to cover missing, failed, and empty
/// `gh` responses without changing the process-wide `PATH`.
pub(super) fn collect_worker_git_status_with_gh(
    worktree_path: &std::path::Path,
    gh_program: &std::path::Path,
) -> WorkerGitStatus {
    // --- current branch -------------------------------------------------------
    let branch = run_git(worktree_path, &["rev-parse", "--abbrev-ref", "HEAD"])
        .unwrap_or_else(|_| "?".to_string());

    // --- HEAD SHA (full 40 chars, cas-ea51) -----------------------------------
    // Deliberately NOT `--short`: that returns git's dynamic abbreviation,
    // which varies by repo size and made stored SHAs unjoinable without a
    // variable-width prefix match. Display truncation happens at render.
    let head_sha =
        run_git(worktree_path, &["rev-parse", "HEAD"]).unwrap_or_else(|_| "?".to_string());

    // --- base branch for ahead/behind ----------------------------------------
    // Prefer origin/HEAD (most authoritative), then fall back to "main".
    // `--short` strips the "refs/remotes/" prefix → "origin/main".
    let base_branch = run_git(
        worktree_path,
        &["symbolic-ref", "refs/remotes/origin/HEAD", "--short"],
    )
    .unwrap_or_else(|_| {
        // No remote HEAD symref; try origin/main, then plain "main".
        let probe = run_git(
            worktree_path,
            &["rev-parse", "--verify", "refs/remotes/origin/main"],
        );
        if probe.is_ok() {
            "origin/main".to_string()
        } else {
            "main".to_string()
        }
    });

    // --- ahead / behind -------------------------------------------------------
    // `git rev-list --left-right --count <base>...HEAD`
    // Output: "<behind>\t<ahead>" (the left side is commits in base not in HEAD).
    let (ahead, behind) = run_git(
        worktree_path,
        &[
            "rev-list",
            "--left-right",
            "--count",
            &format!("{base_branch}...HEAD"),
        ],
    )
    .map(|s| {
        let parts: Vec<&str> = s.split_whitespace().collect();
        let behind = parts.first().and_then(|v| v.parse().ok()).unwrap_or(0usize);
        let ahead = parts.get(1).and_then(|v| v.parse().ok()).unwrap_or(0usize);
        (ahead, behind)
    })
    .unwrap_or((0, 0));

    // --- worker scope changes -------------------------------------------------
    // `MERGE_HEAD` stages clean incoming paths. `worker_scope_paths` switches
    // to merge-base..HEAD there so another lane's incoming files do not render
    // as this worker's dirty/drift signal (cas-d04f / cas-7a21).
    let dirty = worker_scope_paths(worktree_path)
        .ok()
        .map(|paths| !paths.is_empty());
    let stash_count = run_git(worktree_path, &["stash", "list"])
        .ok()
        .map(|list| list.lines().filter(|line| !line.trim().is_empty()).count());

    // --- pushed ref -----------------------------------------------------------
    // Check whether `refs/remotes/origin/<branch>` exists locally (i.e. has the
    // branch been pushed and fetched at least once).
    let pushed_ref = if branch == "?" {
        "none".to_string()
    } else {
        let origin_ref = format!("origin/{branch}");
        let exists = run_git(
            worktree_path,
            &[
                "rev-parse",
                "--verify",
                &format!("refs/remotes/{origin_ref}"),
            ],
        )
        .is_ok();
        if exists {
            origin_ref
        } else {
            "none".to_string()
        }
    };

    // cas-2879: a remote ref that exists is not proof HEAD is on it.
    let upstream = (pushed_ref != "none")
        .then(|| left_right_counts(worktree_path, &pushed_ref, "HEAD"))
        .flatten()
        .map(|(remote_only, head_only)| (head_only, remote_only));

    // --- open PR URL (gh, graceful degrade) -----------------------------------
    // Keep the pushed-ref short-circuit to avoid an unnecessary ~200ms query,
    // but report why it could not answer instead of claiming "none".
    let pr_url = collect_worker_pr_url(worktree_path, &branch, &pushed_ref, gh_program);

    // --- shared checkout or linked worktree? ----------------------------------
    // cas-5bef (GH #120). In a linked worktree `--git-dir` resolves to
    // `<repo>/.git/worktrees/<name>` while `--git-common-dir` stays at
    // `<repo>/.git`; in the primary checkout the two are the same path. Both
    // must answer for the claim to be made — an unreadable/non-git path stays
    // `false` so the loud warning below can only fire on a positive ID.
    let is_shared_checkout = match (
        run_git(worktree_path, &["rev-parse", "--git-dir"]),
        run_git(worktree_path, &["rev-parse", "--git-common-dir"]),
    ) {
        (Ok(git_dir), Ok(common_dir)) => git_dir == common_dir,
        _ => false,
    };

    WorkerGitStatus {
        branch,
        head_sha,
        ahead,
        behind,
        base_branch,
        dirty,
        stash_count,
        pushed_ref,
        upstream,
        delivery: None,
        pr_url,
        is_shared_checkout,
    }
}

/// `git rev-list --left-right --count left...right` as `(left_only, right_only)`.
pub(super) fn left_right_counts(
    repo: &std::path::Path,
    left: &str,
    right: &str,
) -> Option<(usize, usize)> {
    let counts = run_git(
        repo,
        &["rev-list", "--left-right", "--count", &format!("{left}...{right}")],
    )
    .ok()?;
    let mut parts = counts.split_whitespace();
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// Resolve an open PR for a branch without exposing subprocess details.
pub(super) fn collect_worker_pr_url(
    worktree_path: &std::path::Path,
    branch: &str,
    pushed_ref: &str,
    gh_program: &std::path::Path,
) -> WorkerPrUrl {
    if branch == "?" {
        return WorkerPrUrl::Unknown("branch unknown");
    }
    if pushed_ref == "none" {
        return WorkerPrUrl::Unknown("branch not on origin locally");
    }

    let output = match crate::gh_budget::output(
        crate::bounded_process::Command::new(gh_program)
            .args(["pr", "list", "--head", branch, "--json", "url", "--jq", ".[0].url"])
            .current_dir(worktree_path),
        std::time::Duration::from_secs(10),
    ) {
        Ok(output) => output,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return WorkerPrUrl::Unknown("gh unavailable");
        }
        Err(_) => return WorkerPrUrl::Unknown("gh could not start"),
    };

    if !output.status.success() {
        return WorkerPrUrl::Unknown("gh lookup failed");
    }

    let stdout = match String::from_utf8(output.stdout) {
        Ok(stdout) => stdout,
        Err(_) => return WorkerPrUrl::Unknown("gh returned invalid output"),
    };
    let url = stdout.trim();
    if url.is_empty() {
        WorkerPrUrl::None
    } else {
        WorkerPrUrl::Url(url.to_string())
    }
}

/// Warning text for a SHARED primary checkout whose HEAD is parked on a
/// `factory/*` branch, or `None` when that is not the situation.
///
/// cas-5bef (GH #120): a non-isolated worker refused by the WORKER COMMIT
/// GUARD created `factory/bright-eagle-91` in the shared checkout and left it
/// checked out. The supervisor's landing sequence in that directory then
/// misfired silently — `git merge --ff-only <sha>` said "Already up to date"
/// (it merged into the factory branch), `git push origin main` pushed the
/// stale local trunk, and the release tag pointed at a commit unreachable from
/// `origin/main`. Every step "succeeded"; only the parked HEAD was wrong.
///
/// Pure so the wording is testable without a git fixture.
pub(crate) fn shared_checkout_parked_warning(
    is_shared_checkout: bool,
    branch: &str,
    base_branch: &str,
) -> Option<String> {
    let branch = branch.trim();
    if !is_shared_checkout || !branch.starts_with("factory/") {
        return None;
    }
    // "origin/main" → "main": the remedy is a local switch, not a remote ref.
    let trunk = base_branch
        .trim()
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("main");

    let [push, switch, ff, add] = match crate::worktree::GitOperations::git_remedies([
        &["push", "origin", trunk],
        &["switch", trunk],
        &["merge", "--ff-only"],
        &["worktree", "add"],
    ]) {
        Ok(commands) => commands,
        Err(refusal) => return Some(refusal),
    };
    let branch = crate::worktree::GitOperations::visible_git_label(branch);
    let trunk = crate::worktree::GitOperations::visible_git_label(trunk);
    Some(format!(
        "\n    ⚠️ SHARED CHECKOUT PARKED ON '{branch}': this is the shared primary checkout, \
         not an isolated worktree, and its HEAD is '{branch}' instead of '{trunk}'. \
         Any `{ff}`, `{push}` or release tag run in this \
         directory targets '{branch}' and reports success while landing nothing on \
         '{trunk}' (GH #120). Remedy: once that work is pushed, restore trunk here with \
         `{switch}`, and give the worker `{add}` instead of a branch \
         created in place."
    ))
}

/// Render a `WorkerGitStatus` as a multi-line block for injection into the
/// `worker_status` output.  Returns an empty string when the status is
/// entirely unknown (all sentinel values).
pub(crate) fn format_worker_git_status(gs: &WorkerGitStatus) -> String {
    // Skip entirely if everything is unknown — this keeps the output clean for
    // non-isolated (non-worktree) workers where the clone_path may not be set.
    if gs.branch == "?" && gs.head_sha == "?" {
        return String::new();
    }

    let dirty_label = match gs.dirty {
        Some(true) => "[dirty]",
        Some(false) => "[clean]",
        None => "[dirty state unknown]",
    };
    let pushed_label = gs.push_state_label();
    let pr_label = gs.pr_url.to_string(); // URL, "none", or "unknown (...)"

    // cas-ecf7 (GH #118): a worktree that is behind its base was the failure
    // mode that cost an epic three workers built on 25-commit-old history. The
    // count alone reads as background noise in a wall of status lines, so state
    // the consequence on its own line.
    let stale_label = if gs.behind > 0 {
        format!(
            "\n    ⚠️ STALE BASE: {} commit(s) behind {} — this worktree is missing that work; \
             rebase/sync before trusting builds or tests here.",
            gs.behind, gs.base_branch,
        )
    } else {
        String::new()
    };

    // cas-5bef (GH #120): a shared checkout parked on factory/* is rendered
    // with the same loudness as STALE BASE — it is the same class of failure
    // (the supervisor's next git command silently operates on the wrong thing).
    let parked_label =
        shared_checkout_parked_warning(gs.is_shared_checkout, &gs.branch, &gs.base_branch)
            .unwrap_or_default();

    let stash_label = match gs.stash_count {
        Some(0) => String::new(),
        Some(count) => format!(
            "\n    stash: {count} entr{} in this repository's shared stash; stashes are never pushed",
            if count == 1 { "y" } else { "ies" }
        ),
        None => "\n    stash: unknown (git stash list failed)".to_string(),
    };
    let delivery_label = gs
        .delivery
        .as_ref()
        .map(|delivery| format_task_delivery_git(gs, delivery))
        .unwrap_or_default();

    format!(
        "\n    git: {} @ {} {} {}\
         \n    ahead: {} behind: {} (vs {}){}{}{}{}\
         \n    PR: {}",
        gs.branch,
        head_sha_for_display(&gs.head_sha),
        dirty_label,
        pushed_label,
        gs.ahead,
        gs.behind,
        gs.base_branch,
        stash_label,
        delivery_label,
        stale_label,
        parked_label,
        pr_label,
    )
}

/// The task-delivery line beside the real HEAD (cas-2879). Silent when the
/// delivery is exactly the worktree's HEAD.
pub(super) fn format_task_delivery_git(gs: &WorkerGitStatus, delivery: &TaskDeliveryGit) -> String {
    let tip = head_sha_for_display(&delivery.tip);
    if delivery.branch != gs.branch {
        return format!(
            "\n    task delivery: {} @ {tip} ahead: {} behind: {} (vs {}); this worktree has \
             {} checked out, so the git: line above is not the delivery",
            delivery.branch, delivery.ahead, delivery.behind, delivery.base_branch, gs.branch,
        );
    }
    if delivery.tip == gs.head_sha {
        return String::new();
    }
    let head = head_sha_for_display(&gs.head_sha);
    match delivery.head_past_tip {
        Some(count) => format!(
            "\n    ⚠️ PARKED TIP {tip} IS NOT HEAD {head}: HEAD has {count} commit(s) after \
             the parked tip that are not in the delivery"
        ),
        None => format!(
            "\n    ⚠️ PARKED TIP {tip} IS NOT HEAD {head}: HEAD does not descend from the \
             parked tip"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktree_recent_edit_age_detects_dirty_file() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        let status = crate::bounded_process::Command::new("git")
            .arg("init")
            .arg("-q")
            .current_dir(repo)
            .status()
            .expect("git init should run");
        assert!(status.success());
        std::fs::write(repo.join("touched.txt"), "hello").unwrap();
        let age = worktree_recent_edit_age(repo).expect("dirty file should be detected");
        assert!(
            age < Duration::from_secs(5),
            "expected fresh edit age, got {age:?}"
        );
    }

    #[test]
    fn worktree_recent_edit_age_none_when_not_a_git_repo() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(worktree_recent_edit_age(tmp.path()).is_none());
    }
}
