//! Merge reality, close repo root, epic shipping, work target and System B worktree resolution.
use super::*;

// ---------------------------------------------------------------------------
// cas-762e (B2): factory branch merge-reality gate
// ---------------------------------------------------------------------------

/// Outcome of the B2 factory-branch merge-reality close gate.
///
/// Mirrors [`MergeStateGateOutcome`] in shape. The gate refuses close when
/// a factory branch exists locally with 0 commits beyond the parent branch
/// AND the branch was never pushed to `origin` — the combination that
/// distinguishes "committed to wrong place" from "merged and pruned".
#[derive(Debug)]
pub(crate) enum MergeRealityOutcome {
    /// Close may proceed — the factory branch is absent, has commits, or
    /// shows evidence of a prior push (remote tracking ref exists).
    Proceed,
    /// Close must be refused with this user-facing error message.
    Refuse(String),
}

/// B2 gate: refuse close when the worker's factory branch exists locally,
/// has **zero** commits beyond `parent_branch`, and was **never pushed** to
/// `origin`.
///
/// ## Why this gate is needed
///
/// `run_factory_branch_merge_gate` (cas-95ce) returns `Proceed` when
/// `count_unmerged_factory_commits == 0`.  Zero is correct for the normal
/// merged path (all commits landed on parent), but also true when the worker
/// never committed to `factory/<name>` — e.g., the commits leaked into the
/// supervisor's main checkout instead of the isolated worktree (cas-073f).
///
/// B2 distinguishes the two cases by checking the remote tracking ref:
/// - `origin/factory/<name>` present → branch was pushed → PR likely
///   opened/merged → 0 commits = correct post-merge state → **Proceed**
/// - `origin/factory/<name>` absent AND 0 commits AND branch exists →
///   work was never delivered through the normal push/review path →
///   **Refuse**
///
/// ## Safe-fail behaviour
///
/// - If `factory/<name>` does not exist locally (push+merge+prune),
///   returns `Proceed` — matching the graceful-pass documented in
///   [`count_unmerged_factory_commits`].
/// - If `count_unmerged_factory_commits > 0`, returns `Proceed` so the
///   existing cas-95ce gate (which runs earlier) handles that rejection;
///   B2 must not double-reject.
/// - Any git failure inside the helpers returns the safe-default
///   `Proceed` (never a false `Refuse`).
///
/// ## Call-site bypass conditions
///
/// The caller in `cas_task_close` gates this function behind:
/// - `is_factory_worker` — supervisor closes are not affected
/// - `task.task_type != Epic` — epic close is handled elsewhere
/// - `execution_note != "additive-only"` — no commit expected
/// - `!bypass_close_gates` — delivered closes retain the merge-state guard
/// - `effective_has_reviewable` — zero-diff tasks don't need commits
#[cfg(test)] // cas-38e7: test-only delegate to the live gate
pub(crate) fn check_factory_branch_merge_reality(
    repo_path: &std::path::Path,
    assignee: &str,
    parent_branch: &str,
) -> MergeRealityOutcome {
    check_factory_branch_merge_reality_with_delivery_mode(
        repo_path,
        &format!("factory/{assignee}"),
        parent_branch,
        cas_types::DeliveryMode::PushBranch,
        None,
    )
}

/// cas-db91 (GH #1698): G-81 judges the lane every other close probe resolves,
/// so a lane bound by rebind (e.g. `-r2`) is measured, not the earlier build.
pub(crate) fn check_close_merge_reality(
    repo_path: &std::path::Path,
    task: &Task,
    assignee: &str,
    parent_branch: &str,
) -> MergeRealityOutcome {
    let measured = close_measured_factory_branch(repo_path, task, assignee);
    let target = if origin_remote_configured(repo_path) {
        format!("origin/{parent_branch}")
    } else {
        parent_branch.to_string()
    };
    let identity = TaskCommitIdentity {
        task_id: Some(task.id.clone()),
        ..Default::default()
    };
    if git_commit_is_ancestor(repo_path, &measured, &target)
        && let Some((Some(own), _)) = task_attribution::branch_task_claims(repo_path, &measured, &identity)
        && task_attribution::has_first_parent_tree_effect(repo_path, &own) == Some(true)
    {
        return MergeRealityOutcome::Proceed;
    }
    check_factory_branch_merge_reality_with_delivery_mode(
        repo_path,
        measured.strip_prefix("origin/").unwrap_or(&measured),
        parent_branch,
        task.delivery_mode,
        Some(&task.id),
    )
}

/// `factory_branch` is the lane the close resolved for this task (the caller
/// strips `origin/`); `task_id` names the task in the emitted retry command,
/// and `None` renders a `<task-id>` placeholder.
pub(crate) fn check_factory_branch_merge_reality_with_delivery_mode(
    repo_path: &std::path::Path,
    factory_branch: &str,
    parent_branch: &str,
    delivery_mode: cas_types::DeliveryMode,
    task_id: Option<&str>,
) -> MergeRealityOutcome {
    // Branch absent locally → push+merge+prune path; treat as merged.
    if !git_ref_exists(repo_path, &factory_branch) {
        return MergeRealityOutcome::Proceed;
    }

    // ≥1 unmerged commits: cas-95ce (run earlier in the pipeline) already
    // blocks this case. Return Proceed so B2 doesn't double-reject.
    if count_unmerged_factory_commits(repo_path, &factory_branch, parent_branch) > 0 {
        return MergeRealityOutcome::Proceed;
    }

    // local_merge has no publication step by design. A locally reachable
    // factory tip on the local integration target is positive delivery proof;
    // requiring origin/factory/<worker> here would reject every valid local
    // supervisor merge after the ordinary merge-state gate already passed.
    if delivery_mode == cas_types::DeliveryMode::LocalMerge
        && git_commit_is_ancestor(repo_path, &factory_branch, parent_branch)
    {
        return MergeRealityOutcome::Proceed;
    }

    // 0 unmerged commits. Check whether the branch was ever pushed: if
    // `origin/<factory_branch>` exists, the work went through the normal
    // push/PR path and 0 commits = post-merge clean state.
    let remote_ref = format!("origin/{factory_branch}");
    if git_ref_exists(repo_path, &remote_ref) {
        return MergeRealityOutcome::Proceed;
    }

    // Branch exists + 0 commits beyond parent + no remote push evidence.
    // The worker's commits almost certainly landed on the wrong branch.
    //
    // cas-dc1b (M38/M03): the steps follow the delivery model. An epic
    // parent integrates by a supervisor merge (never a PR against the epic
    // branch), local_merge never pushes, and every command is complete.
    let tool_prefix = crate::mcp::tools::core::guidance::caller_prefix();
    let task_id = task_id.unwrap_or("<task-id>");
    let local_merge = delivery_mode == cas_types::DeliveryMode::LocalMerge;
    let [push, target_log, lane_log, switch, cherry_pick, pr] =
        match crate::worktree::GitOperations::shell_remedies([
            ("git", &["push", "origin", &factory_branch][..]),
            ("git", &["log", "--oneline", parent_branch, "-5"]),
            ("git", &["log", "--oneline", &factory_branch, "-5"]),
            ("git", &["switch", &factory_branch]),
            ("git", &["cherry-pick", "<sha>..."]),
            (
                "gh",
                &[
                    "pr",
                    "create",
                    "--base",
                    parent_branch,
                    "--head",
                    &factory_branch,
                ],
            ),
        ]) {
            Ok(commands) => commands,
            Err(refusal) => return MergeRealityOutcome::Refuse(refusal),
        };
    let publish_step = if local_merge {
        format!(
            "3. Do NOT push: delivery mode is local_merge, so {factory_branch} stays \
             local and the supervisor merges it from this checkout.\n"
        )
    } else {
        format!(
            "3. Push {factory_branch} to origin:\n\
                `{push}`\n"
        )
    };
    let integrate_step = if local_merge || parent_branch.starts_with("epic/") {
        // cas-90e8 (M38 follow-through): the same merge-request renderer as
        // MERGE REQUIRED, naming the tip rather than dictating the wording.
        let tip = resolve_branch_sha(repo_path, &factory_branch)
            .unwrap_or_else(|| "<current tip>".to_string());
        format!(
            "4. Ask your supervisor to merge it into {parent_branch} (do NOT open a \
             PR against an epic branch): {}\n",
            gate_text::merge_request_call(tool_prefix, task_id, &factory_branch, &tip)
        )
    } else {
        format!(
            "4. Open a PR targeting {parent_branch} and merge it:\n\
                `{pr}`\n"
        )
    };
    MergeRealityOutcome::Refuse(format!(
        "⚠️ MERGE REALITY CHECK FAILED\n\n\
         task close rejected: {factory_branch} has no commits beyond \
         {parent_branch} and has no cached origin ref. This does not prove it was never pushed.\n\n\
         This typically means commits landed on the wrong branch (e.g., the \
         supervisor's main checkout instead of the factory worktree), or the \
         branch was never committed to at all.\n\n\
         Remediation:\n\
         1. Check where your commits actually landed:\n\
            `{target_log}` and \
            `{lane_log}`\n\
         2. If commits are on the wrong branch, copy them onto \
         {factory_branch} from its worktree:\n\
            `{switch} && {cherry_pick}`\n\
         {publish_step}\
         {integrate_step}\
         5. Retry: `{tool_prefix}task action=close id={task_id}`\n\n\
         If this task intentionally has no code commits, record an \
         execution_note or ask the supervisor to audit and close it."
    ))
}


/// Resolve the immutable baseline a scoped proof must use for a declared
/// WorkTarget. The worker's HEAD is intentionally taken from `proof_repo`,
/// while the target branch is resolved from the WorkTarget repository. This
/// matters when the primary checkout is parked on another branch or the
/// worker is a linked worktree. A target tip is a safe fallback when the
/// merge-base cannot be queried, and keeps the close instruction actionable.
pub(super) fn scoped_proof_base_for_work_target(
    proof_repo: &std::path::Path,
    target_repo: &std::path::Path,
    target_branch: &str,
) -> Option<String> {
    let target_ref = [
        target_branch.to_string(),
        format!("refs/heads/{target_branch}"),
        format!("refs/remotes/origin/{target_branch}"),
    ]
    .into_iter()
    .find(|candidate| resolve_branch_sha(target_repo, candidate).is_some())?;
    git_merge_base(proof_repo, "HEAD", &target_ref)
        .or_else(|| resolve_branch_sha(target_repo, &target_ref))
}

/// Resolve the git repository that owns `cas_root` for close-time enforcement.
///
/// A Cassy root is conventionally `<repo>/.cas`, but custom state layouts may
/// place it more deeply inside the checkout. Walking ancestors keeps those
/// layouts bound to the owning repository while refusing roots that are not
/// contained in a git checkout at all. A `.git` file is accepted as well as a
/// directory so linked worktrees use the same path.
pub(crate) fn resolve_close_gate_repo_root(
    cas_root: &std::path::Path,
) -> Result<std::path::PathBuf, String> {
    use crate::bounded_process::Command;

    // Like Git's own discovery, never move up into a GIT_CEILING_DIRECTORIES
    // entry: a fixture beneath an unrelated checkout must not bind to it.
    let canonical = |path: &std::path::Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let ceilings: Vec<std::path::PathBuf> = std::env::var_os("GIT_CEILING_DIRECTORIES")
        .map(|value| std::env::split_paths(&value)
            .filter(|path| path.is_absolute())
            .map(|path| canonical(&path))
            .collect())
        .unwrap_or_default();
    for (index, ancestor) in cas_root.ancestors().enumerate() {
        if index > 0 && ceilings.contains(&canonical(ancestor)) {
            break;
        }
        if !ancestor.join(".git").exists() {
            continue;
        }
        let output = Command::new("git")
            .args(["rev-parse", "--show-toplevel"])
            .current_dir(ancestor)
            .output();
        match output {
            Ok(output) if output.status.success() => {
                let root = String::from_utf8_lossy(&output.stdout).trim().to_string();
                if !root.is_empty() {
                    return Ok(std::path::PathBuf::from(root));
                }
            }
            _ => continue,
        }
    }

    Err(crate::gates::tag("G-38", format!(
        "⚠️ CLOSE GATE GIT REPOSITORY ERROR\n\n\
         Cannot resolve a git repository containing Cassy root {}. Close-time \
         merge enforcement refuses to proceed because git state would be \
         unknowable. Start Cassy from a project checkout or configure CAS_ROOT \
         beneath the intended repository, then retry.",
        cas_root.display()
    )))
}

/// Resolve the repository's default branch for close-time merge enforcement.
///
/// `origin/HEAD` is authoritative when configured. Local-only repositories
/// then use the conventional branch refs in deterministic order (`main`,
/// followed by `master`). No current-HEAD or hardcoded fallback is allowed:
/// close gates must not bind to an arbitrary feature branch or silently guess
/// when HEAD is detached and neither conventional default exists.
pub(super) fn resolve_close_gate_default_branch(repo_path: &std::path::Path) -> Result<String, String> {
    use crate::bounded_process::Command;

    let remote_head = Command::new("git")
        .args(["symbolic-ref", "refs/remotes/origin/HEAD"])
        .current_dir(repo_path)
        .measurement_output();
    if let Ok(output) = remote_head {
        if output.status.success() {
            let reference = String::from_utf8_lossy(&output.stdout);
            if let Some(branch) = reference
                .trim()
                .strip_prefix("refs/remotes/origin/")
                .filter(|branch| is_safe_git_refname(branch))
            {
                return Ok(branch.to_string());
            }
        }
    }

    for candidate in ["main", "master"] {
        let reference = format!("refs/heads/{candidate}");
        let exists = Command::new("git")
            .args(["show-ref", "--verify", "--quiet", &reference])
            .current_dir(repo_path)
            .measurement_status();
        if matches!(exists, Ok(status) if status.success()) {
            return Ok(candidate.to_string());
        }
    }

    Err(crate::gates::tag("G-38", format!(
        "⚠️ CLOSE GATE DEFAULT BRANCH ERROR\n\n\
         Cannot resolve the default branch for git repository {}. \
         refs/remotes/origin/HEAD is unset and neither local `main` nor \
         `master` exists. Close-time merge enforcement refuses to guess; \
         configure origin/HEAD or set an explicit task/epic base branch, \
         then retry.",
        repo_path.display()
    )))
}

/// cas-9452: commits on an epic's own branch that the default branch lacks.
///
/// Children merge into the epic branch and close there, so "every child is
/// closed" says nothing about whether the epic's content ever shipped. A ref
/// counts as shipped when any copy of the default branch (local or
/// origin-tracking) already holds it, so a stale local default never makes a
/// merged epic look unshipped. Unresolvable refs answer `None`: the check only
/// blocks on positive evidence.
pub(super) fn epic_branch_commits_absent_from_default(
    repo_path: &std::path::Path,
    epic_branch: &str,
    default_branch: &str,
) -> Option<usize> {
    use crate::bounded_process::Command;
    if epic_branch == default_branch
        || !is_safe_git_refname(epic_branch)
        || !is_safe_git_refname(default_branch)
    {
        return None;
    }
    let resolve = |name: &str| -> Vec<String> {
        [format!("refs/remotes/origin/{name}"), format!("refs/heads/{name}")]
            .into_iter()
            .filter(|reference| {
                Command::new("git")
                    .args(["show-ref", "--verify", "--quiet", reference])
                    .current_dir(repo_path)
                    .measurement_status()
                    .is_ok_and(|status| status.success())
            })
            .collect()
    };
    let epic_refs = resolve(epic_branch);
    let default_refs = resolve(default_branch);
    let ahead = |epic: &str, default: &str| -> Option<usize> {
        let output = Command::new("git")
            .args(["rev-list", "--no-merges", "--count", &format!("{default}..{epic}")])
            .current_dir(repo_path)
            .measurement_output()
            .ok()?;
        output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim().parse().ok()).flatten()
    };
    let mut worst: Option<usize> = None;
    for epic in &epic_refs {
        let mut best: Option<usize> = None;
        for default in &default_refs {
            if let Some(count) = ahead(epic, default) {
                best = Some(best.map_or(count, |current| current.min(count)));
            }
        }
        if let Some(count) = best {
            worst = Some(worst.map_or(count, |current| current.max(count)));
        }
    }
    worst
}

/// cas-9452: whether an epic's closing branch has reached the default branch.
/// Close refuses on `Unshipped`; `epic_status` prints the same answer as a
/// token so the board shows merged-to-epic apart from shipped before anyone
/// tries to close.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EpicShipping {
    Shipped { default_branch: String, squash_receipt: Option<String> },
    Unshipped { default_branch: String, commits: usize },
    Unknown,
}

/// The task's branch is the epic's delivery branch (where its children landed);
/// `destination` is where it is meant to end up, the declared target or, when
/// none is declared, the default branch. A destination alone proves nothing:
/// an epic that names `main` is shipped only once its own branch is on it.
/// An epic with no branch of its own delivers straight to its destination.
pub(crate) fn epic_shipping(
    repo_path: &std::path::Path,
    task: &Task,
    destination: Option<&str>,
    receipt: Option<&str>,
) -> EpicShipping {
    let destination = match destination {
        Some(destination) => destination.to_string(),
        None => match resolve_close_gate_default_branch(repo_path) {
            Ok(default_branch) => default_branch,
            Err(_) => return EpicShipping::Unknown,
        },
    };
    let Some(delivery_branch) = task.branch.as_deref().filter(|branch| *branch != destination) else {
        return EpicShipping::Shipped { default_branch: destination, squash_receipt: None };
    };
    match epic_branch_commits_absent_from_default(repo_path, delivery_branch, &destination) {
        Some(0) => EpicShipping::Shipped { default_branch: destination, squash_receipt: None },
        Some(commits) if task.delivery_mode == cas_types::DeliveryMode::LocalMerge =>
            EpicShipping::Unshipped { default_branch: destination, commits },
        Some(commits) => {
            match epic_autoclose::published_squash_receipt(repo_path, delivery_branch, &destination, receipt) {
                Some(receipt) => EpicShipping::Shipped { default_branch: destination, squash_receipt: Some(receipt) },
                None => EpicShipping::Unshipped { default_branch: destination, commits },
            }
        }
        None => EpicShipping::Unknown,
    }
}

impl EpicShipping {
    /// One machine-readable line for `epic_status`.
    pub(crate) fn status_token(&self) -> String {
        match self {
            Self::Shipped { default_branch, .. } => format!("epic_shipping: shipped default={default_branch}"),
            Self::Unshipped { default_branch, commits } => {
                format!("epic_shipping: unshipped commits={commits} default={default_branch}")
            }
            Self::Unknown => "epic_shipping: unknown".to_string(),
        }
    }
}

/// cas-cf64: resolve the real integration target for a non-epic task with
/// no parent-epic branch recorded.
///
/// cas-4b3f's original fix for BUG-close-guard-nonepic-task-targets-main
/// skipped the merge-state gate ENTIRELY in this case (treating the target
/// as unset) rather than guess `"main"`. That over-corrected: a standalone
/// task that commits real code to `factory/<assignee>` and never merges it
/// now closed cleanly with no backstop at all. The right target isn't
/// "skip" or "main" — it's whatever this repo's actual configured/detected
/// trunk is, exactly what epic-branch creation and worker-spawn base
/// resolution already agree on (cas-b082):
///
/// 1. `[factory] epic_base_branch` from `.cas/config.toml`, if configured.
/// 2. Otherwise the shared close-gate default resolver (remote HEAD →
///    existing `main` → existing `master`), which fails closed rather than
///    guessing from current HEAD.
///
/// Genuine review/docs/zero-commit standalone tasks are unaffected: when
/// `factory/<assignee>` has no commits beyond whatever this resolves to,
/// `count_unmerged_factory_commits` still naturally returns 0 → Proceed.
pub(super) fn resolve_standalone_merge_target(repo_path: &std::path::Path) -> Result<String, String> {
    match crate::config::Config::configured_epic_base_branch(repo_path) {
        Some(branch) => Ok(branch),
        None => resolve_close_gate_default_branch(repo_path),
    }
}

/// Resolve the task-owned WorkTarget used by close-time repository binding.
///
/// A child created before it was attached to an epic can retain the epic's
/// original WorkTarget (usually the repository trunk). Treat that exact
/// parent-default value as implicit epic scope, matching task creation and
/// worker-spawn normalization, so a late parent link cannot leave close
/// checking the stale trunk. A distinct task target remains explicit
/// supervisor authority and is never overwritten.
pub(crate) fn effective_close_work_target(
    task: &Task,
    parent_epic: Option<&Task>,
) -> Option<cas_types::WorkTarget> {
    // A parked delivery's target is a recorded proof boundary. Normalizing
    // it against a later epic lane would measure a different delivery.
    if task.deliverables.parked_branch.is_some()
        && let Some(target) = task.deliverables.work_target.as_ref()
        && !parent_epic.is_some_and(|epic| {
            epic.branch.as_deref() == Some(target.target_branch.as_str())
                && epic.deliverables.work_target.as_ref()
                    .is_some_and(|current| current.target_branch != target.target_branch)
        })
    {
        return Some(target.clone());
    }
    crate::mcp::tools::core::task::repo_context::effective_task_work_target(task, parent_epic)
}

/// cas-7efe: the single, authoritative parent-branch resolution policy for
/// every close-time gate in `cas_task_close` (merge gate, commit-claim
/// gate, additive-only gate, zero-commit gate, diff stat).
///
/// Before this fix, four of the five gates resolved the parent branch via
/// `task.worktree_id -> worktree_store.get(..).parent_branch`, falling back
/// to a hardcoded `.unwrap_or_else(|| "main".to_string())` whenever
/// `worktree_id` was unset (the common System-B factory-isolation case —
/// see `resolve_worker_worktree_path`) or the worktree-store lookup failed.
/// On an epic based on a non-`main` branch (e.g. `staging`), that silently
/// evaluated every downstream gate against the wrong branch:
///
/// - `check_zero_commit_close`'s cas-127f merge-satisfied path calls
///   `commit_is_merged_into_parent(anchor, "main")`. The anchor was merged
///   into the epic, not `main` -> `false` -> an ambiguous ZERO-COMMIT
///   rejection immediately after the supervisor did exactly what the prior
///   MERGE REQUIRED rejection demanded (the catch-22 documented in
///   BUG-zero-commit-close-gate-catch22.md).
/// - `get_worker_diff_stat(wt, "main")` diffs across the *entire*
///   staging/main divergence instead of the task's own contribution,
///   producing a ~110KB result that overflows the MCP tool-result token
///   limit (BUG-task-close-returns-110kb-diffstat-overflowing-token-limit.md).
///
/// Resolution order (first `Some` wins):
///
/// 1. `worktree_parent_branch` — the `WorktreeStore` row's recorded parent
///    for `task.worktree_id` (System A). Most specific when present: it's
///    the actual recorded parent of this task's own worktree.
/// 2. `epic_branch` — `task_store.get_parent_epic(task_id).branch`. Covers
///    System-B isolated workers (`spawn_workers isolate=true`), which are
///    the day-to-day factory path and almost never set `worktree_id`.
/// 3. `epic_work_target_branch` — the parent epic's durable WorkTarget when
///    no live legacy branch is recorded. This is the authoritative fallback
///    for legacy children and staging-first epics whose branch field is absent.
/// 4. [`resolve_standalone_merge_target`] — configured `epic_base_branch`,
///    falling back to git's own detected default branch. Used only when
///    neither tier above resolves (a standalone task with no parent epic).
///
/// Never a bare `"main"` literal: tier 3 is a real resolution (configured
/// value or git-detected default), not a guess, so this function always
/// returns a genuine answer rather than silently guessing.
pub(crate) fn resolve_close_parent_branch(
    worktree_parent_branch: Option<String>,
    epic_branch: Option<String>,
    epic_work_target_branch: Option<String>,
    repo_path: &std::path::Path,
) -> Result<String, String> {
    match worktree_parent_branch
        .or(epic_branch)
        .or(epic_work_target_branch)
    {
        Some(branch) => Ok(branch),
        None => resolve_standalone_merge_target(repo_path).map_err(|error| {
            format!(
                "close target could not be resolved: declare target_branch or attach an epic ({error})"
            )
        }),
    }
}

/// cas-e093: build the `task.close` success message with the confirmation
/// line always first (`"Closed task: <id> - <title>"`), so it survives
/// truncation/spilling if the rest of the payload (e.g. a wide diff stat)
/// turns out to be large. See BUG-task-close-returns-110kb-diffstat-
/// overflowing-token-limit.md: a successful close whose confirmation is
/// buried inside a spilled file presents as a failure to the caller.
#[allow(clippy::too_many_arguments)]
pub(super) fn format_close_success_message(
    task_id: &str,
    task_title: &str,
    verification_note: &str,
    lease_msg: &str,
    worktree_msg: &str,
    diff_stat_msg: &str,
    epic_close_msg: &str,
    commit_nudge_msg: &str,
    auto_unblock_msg: &str,
) -> String {
    format!(
        "Closed task: {task_id} - {task_title}{verification_note}{lease_msg}{worktree_msg}\
         {diff_stat_msg}{epic_close_msg}{commit_nudge_msg}{auto_unblock_msg}"
    )
}

// ---------------------------------------------------------------------------
// cas-4b3f: System B (factory-isolation) worktree resolution
// ---------------------------------------------------------------------------

/// Resolve the filesystem path of a "System B" factory-isolation worktree
/// for `assignee`, if one exists on disk.
///
/// `spawn_workers isolate=true` places every worker at the fixed
/// convention `<cas_root>/worktrees/<assignee>` on branch
/// `factory/<assignee>` (see `cas-cli/src/store/detect.rs`,
/// `cas-cli/src/mcp/tools/core/workflow/worktree_ops.rs:154-156`). That
/// directory is never registered in the `WorktreeStore` (System A) —
/// it's created directly by the worktree manager and nothing writes
/// `task.worktree_id` for non-epic tasks. This helper is the pure,
/// directly-testable core of that lookup; [`CasCore::resolve_worker_worktree_path`]
/// wires it in as a fallback when System A doesn't resolve.
///
/// Returns `None` when the path doesn't exist or isn't a git worktree
/// (no `.git` entry) — the same graceful-pass posture as every other
/// git-backed check in this module: an unknowable worktree is not
/// treated as a false positive.
///
/// cas-cf64 (P3, path-traversal hardening): `assignee` is validated as a
/// single, safe path COMPONENT before ever being joined onto a filesystem
/// path. Without this, an `assignee` like `"../.."` would let
/// `cas_root.join("worktrees").join(assignee)` escape `worktrees/` entirely
/// — e.g. resolving all the way back up to the MAIN repo checkout (which
/// has its own `.git`), reintroducing the exact cas-895d "reject every
/// close on unrelated dirty state" bug this whole System-B resolution path
/// exists to fix.
///
/// cas-cf64 (P3, configurable layout): the base directory is resolved via
/// [`system_b_worktree_base`], which honors a configured
/// `[worktrees] base_path` override instead of always hardcoding
/// `<cas_root>/worktrees`.
pub(crate) fn resolve_system_b_worktree_path(
    cas_root: &std::path::Path,
    assignee: &str,
) -> Option<std::path::PathBuf> {
    if !is_safe_path_component(assignee) {
        return None;
    }
    let path = system_b_worktree_base(cas_root).join(assignee);
    if path.join(".git").exists() {
        Some(path)
    } else {
        None
    }
}

pub(super) fn resolve_system_b_worktree_path_for_repo(
    cas_root: &std::path::Path,
    repo_root: &std::path::Path,
    assignee: &str,
) -> Option<std::path::PathBuf> {
    if !is_safe_path_component(assignee) {
        return None;
    }
    let path = system_b_worktree_base_for_repo(cas_root, repo_root).join(assignee);
    path.join(".git").exists().then_some(path)
}

/// The branch a System-B worker worktree must be on for a close to run its
/// gates there. cas-73b8 accepted the worker's per-task branch for *this*
/// task; cas-8606 accepts any of the worker's own branches. A worker whose
/// `factory/<name>` is frozen commits each task on `factory/<name>-<task>`,
/// so re-closing a merged, verified task A while checked out on task B's
/// branch is ordinary, and was refused for cas-ac390, cas-bf07 and five
/// cas-459b deliveries. A sibling worker's branch, trunk, or a detached HEAD
/// is still refused.
pub(super) fn system_b_expected_branch(assignee: &str, current: Option<&str>) -> String {
    match current {
        Some(branch)
            if crate::factory_isolation::classify_worker_binding(assignee, Some(branch))
                == crate::factory_isolation::WorkerBinding::Own =>
        {
            branch.to_string()
        }
        _ => format!("factory/{}", assignee.trim()),
    }
}

pub(super) fn supervisor_merged_anchor_close(
    supervisor_override: bool,
    anchor: Option<&str>,
    repo: &std::path::Path,
    target_branch: &str,
) -> bool {
    supervisor_override
        && anchor.is_some_and(|anchor| commit_is_merged_into_parent(repo, anchor, target_branch))
}

pub(super) fn receipt_is_on_target(
    context: &crate::mcp::tools::core::task::repo_context::RepoContext,
    receipt: &str,
) -> bool {
    resolve_task_commit_receipt_sha(&context.repo_root, receipt)
        .is_ok_and(|sha| commit_is_merged_into_parent(&context.repo_root, &sha, &context.target_branch))
}

// gate-audit[input]: Validates requested Git refs and receipt bindings; caller retains gate authority.
pub(super) fn validate_pre_close_worktree(
    path: &std::path::Path,
    expected: &crate::mcp::tools::core::task::repo_context::RepoContext,
    expected_branch: Option<&str>,
) -> Result<(), TaskLifecycleGateError> {
    let actual = crate::mcp::tools::core::task::repo_context::resolve_path_context(
        path,
        &expected.target_branch,
    )
    .map_err(|reason| TaskLifecycleGateError::PreCloseWorktree {
        message: format!(
            "PRE-CLOSE HOOK CONTEXT REJECTED: cannot resolve the task-owned worktree: {reason}"
        ),
    })?;
    // A WorkTarget can be stamped before a checkout gains a project pin, so
    // its durable `remote:` selector may legitimately differ from the
    // current `project:` selector. The repository resolver already treats a
    // checkout as the full set of identities it answers to; retain that same
    // equivalence here instead of reintroducing a raw-string close-path gate.
    let selector_matches =
        crate::mcp::tools::core::task::repo_context::canonical_selector(&actual.repo_selector)
            == crate::mcp::tools::core::task::repo_context::canonical_selector(
                &expected.repo_selector,
            )
            || crate::mcp::tools::core::task::repo_context::repo_answers_to(
                &actual.repo_root,
                &expected.repo_selector,
            );
    if !selector_matches || actual.git_common_dir != expected.git_common_dir {
        return Err(TaskLifecycleGateError::PreCloseWorktree {
            message: format!(
                "PRE-CLOSE HOOK CONTEXT REJECTED: task targets repository `{}`, but its recorded \
             worktree resolves to `{}`. No close-time executable gate was run.",
                expected.repo_selector, actual.repo_selector
            ),
        });
    }
    if let Some(expected_branch) = expected_branch {
        let output = crate::bounded_process::Command::new("git")
            .arg("-C")
            .arg(path)
            .args(["branch", "--show-current"])
            .output()
            .map_err(|error| TaskLifecycleGateError::PreCloseWorktree {
                message: format!(
                    "PRE-CLOSE HOOK CONTEXT REJECTED: cannot inspect task worktree branch: {error}"
                ),
            })?;
        let actual_branch = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !output.status.success() || actual_branch != expected_branch {
            return Err(TaskLifecycleGateError::PreCloseWorktree {
                message: format!(
                    "PRE-CLOSE HOOK CONTEXT REJECTED: expected task worktree branch \
                 `{expected_branch}`, found `{actual_branch}`. No close-time executable gate was run."
                ),
            });
        }
    }
    Ok(())
}

/// cas-cf64 (P3, path-traversal hardening): `true` when `name` is safe to
/// use as a single filesystem path COMPONENT (not a full path) — i.e. it
/// cannot escape the directory it's joined onto. Rejects empty strings,
/// `.`/`..`, and any path separator (`/` or `\`, so this is safe on both
/// Unix and Windows layouts regardless of which platform actually runs
/// the check).
pub(super) fn is_safe_path_component(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains('/') && !name.contains('\\')
}

/// Default `[worktrees] base_path` template, mirrored from
/// `WorktreeConfig`/`WorktreesConfig`'s own default
/// (`cas-cli/src/worktree/manager/mod.rs`, `cas-cli/src/config/runtime.rs`).
/// Used to detect "no override configured" so the common case resolves via
/// the simple, unchanged `<cas_root>/worktrees` convention rather than
/// re-deriving an equivalent (but not test-fixture-friendly) path through
/// the full `{project}` + repo-root-parent formula.
pub(super) const DEFAULT_WORKTREE_BASE_PATH_TEMPLATE: &str = "{project}/.cas/worktrees";

/// cas-cf64 (P3, configurable worktree layout): resolve the System-B
/// worktree base directory, honoring a configured `[worktrees] base_path`
/// override.
///
/// `resolve_system_b_worktree_path` previously hardcoded
/// `<cas_root>/worktrees` unconditionally — but that's only ONE of the two
/// places `base_path` is allowed to point. `WorktreeManager::worktree_root()`
/// (the code that actually CREATES these directories for
/// `spawn_workers isolate=true`) resolves the same config-driven
/// `[worktrees] base_path` (`{project}` placeholder, absolute-or-relative-
/// to-the-repo-root's-parent) — a customized base path (e.g. a sibling
/// directory outside `.cas` entirely) would silently no-op every close
/// gate that depends on finding the worker's real worktree, exactly like
/// the original System-A/System-B gap cas-4b3f fixed, just triggered by a
/// config choice instead of a code path.
///
/// When no override is configured (the overwhelmingly common case —
/// `[worktrees]` absent, or `base_path` left at its default), this
/// resolves to the SAME `<cas_root>/worktrees` path as before — zero
/// behavior change and no dependency on `cas_root` looking like a real
/// `<repo>/.cas` directory (existing tests construct `cas_root` as an
/// arbitrary tempdir with no real repo structure above it).
pub(super) fn system_b_worktree_base(cas_root: &std::path::Path) -> std::path::PathBuf {
    let configured_base_path = crate::config::Config::load(cas_root)
        .ok()
        .map(|c| c.worktrees().base_path);
    match configured_base_path {
        Some(base_path_template) if base_path_template != DEFAULT_WORKTREE_BASE_PATH_TEMPLATE => {
            let repo_root = cas_root.parent().unwrap_or(cas_root);
            let project_name = repo_root
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("project");
            let base = base_path_template.replace("{project}", project_name);
            if base.starts_with('/') {
                std::path::PathBuf::from(base)
            } else {
                repo_root.parent().unwrap_or(repo_root).join(base)
            }
        }
        _ => cas_root.join("worktrees"),
    }
}

pub(super) fn system_b_worktree_base_for_repo(
    cas_root: &std::path::Path,
    repo_root: &std::path::Path,
) -> std::path::PathBuf {
    let configured_base_path = crate::config::Config::load(cas_root)
        .ok()
        .map(|c| c.worktrees().base_path);
    match configured_base_path {
        Some(base_path_template) if base_path_template != DEFAULT_WORKTREE_BASE_PATH_TEMPLATE => {
            let project_name = repo_root
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("project");
            let base = base_path_template.replace("{project}", project_name);
            if base.starts_with('/') {
                std::path::PathBuf::from(base)
            } else {
                repo_root.parent().unwrap_or(repo_root).join(base)
            }
        }
        _ => repo_root.join(".cas").join("worktrees"),
    }
}

// ---------------------------------------------------------------------------
// cas-490f: commit-claim integrity helpers
// ---------------------------------------------------------------------------

/// Count commits reachable from `HEAD` but not from `parent_branch`,
/// running `git` inside `worker_worktree_path`.
///
/// Used by the zero-commit close gate to distinguish a worker branch that
/// carries no commits beyond the parent. The key difference from
/// [`count_unmerged_factory_commits`] is that this function operates on
/// `HEAD` — it is meant to be called from inside the worker's own
/// worktree, where `HEAD` IS the worker branch.
///
/// Returns 0 on any git failure (graceful degradation — an unknowable
/// history is not treated as fabrication evidence).
pub(crate) fn count_worker_branch_commits(
    worker_worktree_path: &std::path::Path,
    parent_branch: &str,
) -> u32 {
    use crate::bounded_process::Command;

    let merge_base_out = Command::new("git")
        .args(["merge-base", "HEAD", parent_branch])
        .current_dir(worker_worktree_path)
        .output();
    let merge_base = match merge_base_out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        _ => return 0,
    };
    if merge_base.is_empty() {
        return 0;
    }

    let count_out = Command::new("git")
        .args(["rev-list", "--count", &format!("{merge_base}..HEAD")])
        .current_dir(worker_worktree_path)
        .output();
    match count_out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
            .trim()
            .parse::<u32>()
            .unwrap_or(u32::MAX),
        _ => 0,
    }
}
