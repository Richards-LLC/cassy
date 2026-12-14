use super::audit;
use crate::mcp::tools::core::imports::*;
use crate::mcp::tools::core::workflow::verification_tools::VERIFICATION_REJECTED_REOPEN_LABEL;
use crate::worktree::GitOperations;
use thiserror::Error;

fn validate_parent_blockers(epic: Option<&str>, blocked_by: &[String]) -> Result<(), McpError> {
    if let Some(epic) = epic.filter(|epic| blocked_by.iter().any(|id| id == epic)) {
        return Err(McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!(
                "Task cannot be both a child of and blocked by the same task ({epic}). \
                Use `blocked_by` for peer tasks only."
            )),
            data: None,
        });
    }
    Ok(())
}

/// Typed failures from lifecycle gates. The MCP boundary renders these with
/// `Display`; lifecycle callers retain the failure kind instead of deriving it
/// from response text.
#[derive(Debug, Error)]
pub(crate) enum TaskLifecycleGateError {
    #[error(
        "Epic {epic_id} is owned by epic_verification_owner={owner}; caller identity is unknown — refusing close (fail closed, cas-9fff). Present Cassy agent id / CAS_AGENT_NAME / CAS_SESSION_ID matching the owner, or transfer epic_verification_owner first."
    )]
    OwnerIdentityUnknown { epic_id: String, owner: String },
    #[error(
        "Epic {epic_id} is owned by epic_verification_owner={owner}; this session cannot close it. Update epic_verification_owner if ownership has transferred (cas-9fff)."
    )]
    OwnerMismatch { epic_id: String, owner: String },
    #[error("{message}")]
    ArtifactPath { message: String },
    #[error("{message}")]
    NegativeResultReference { message: String },
    #[error("{message}")]
    SupervisorOnly { message: String },
    #[error("{message}")]
    MissingGateDecision { message: String },
    #[error("{message}")]
    DeliveryState { message: String },
    #[error("{message}")]
    UnmergedChildBranch { message: String },
    #[error("{message}")]
    PreCloseWorktree { message: String },
    #[error("{message}")]
    ProofScope { message: String },
    #[error("{message}")]
    RepositoryProof { message: String },
    #[error("{message}")]
    PromptDelivery { message: String },
}

#[cfg(test)]
impl TaskLifecycleGateError {
    /// Keeps legacy wording assertions focused on the rendered MCP text while
    /// production callers use enum variants.
    fn contains(&self, needle: &str) -> bool {
        self.to_string().contains(needle)
    }
}

pub(crate) mod close_ops;
pub(crate) mod parked_conflicts;
pub(crate) mod epic_lane;
mod epic_overlap;
mod recall_terms;
pub(crate) mod merge_close;

/// Publish a newly recorded delivery start base as
/// `refs/cas/delivery-base/<branch>` on origin, where lane CI reads it
/// (cas-2e1b). Best effort: a missing remote or a failed push leaves lane CI
/// on its inferred base, which it logs.
fn publish_delivery_base(repo: &std::path::Path, branch: &str, base_sha: &str) {
    let refspec = format!("+{base_sha}:refs/cas/delivery-base/{branch}");
    let pushed = crate::bounded_process::Command::new("git")
        .args(["push", "--quiet", "--no-verify", "origin", &refspec])
        .current_dir(repo)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .output();
    if !pushed.as_ref().is_ok_and(|output| output.status.success()) {
        tracing::debug!(branch, "delivery start base not published; lane CI will use its inferred base");
    }
}

#[cfg(test)]
mod gate_error_tests;
#[cfg(test)] mod source_claim_tests;
pub(crate) mod proof_scope;
mod qa_dispatch;
pub(crate) mod qa_impact;
pub(crate) mod qa_evidence_gate;
pub(crate) mod repository_proof;
pub(crate) mod report_proof;
pub(crate) mod review_loop;
pub(crate) mod review_tier;
pub(crate) mod stale_close_guard;
pub(crate) mod supervisor_push;

/// Resolve `epic_verification_owner` for a factory-mode epic create (cas-9fff).
///
/// Preference: agent id → display name → session id. Returns `Err` when none
/// resolve so factory epic creation cannot silently leave the owner unset
/// (which would disable both director routing and the close ownership gate).
pub(crate) fn resolve_factory_epic_owner(
    agent_id: Option<String>,
    agent_name: Option<String>,
    session_id: Option<String>,
) -> Result<String, String> {
    // cas-cc74: normalize/trim at the create write boundary so close gating
    // and owner-routed compares never see padded owner strings.
    let trim_nonempty = |s: Option<String>| {
        s.and_then(|v| {
            let t = v.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            }
        })
    };
    trim_nonempty(agent_id)
        .or_else(|| trim_nonempty(agent_name))
        .or_else(|| trim_nonempty(session_id))
        .ok_or_else(|| {
            "Factory epic create requires a resolvable agent identity for \
             epic_verification_owner (Cassy agent id / CAS_AGENT_NAME / CAS_SESSION_ID). \
             Refusing ownerless factory epic (cas-9fff)."
                .to_string()
        })
}

const RELATED_RECALL_LIMIT: usize = 3;
const RELATED_RECALL_CHAR_CAP: usize = 1_200;
const EPIC_PLANNING_RACE_WINDOW: chrono::Duration = chrono::Duration::minutes(10);
const DUPLICATE_TITLE_SIMILARITY_THRESHOLD: f64 = 0.7;
const GENERIC_TITLE_SIMILARITY_THRESHOLD: f64 = 0.95;
const DUPLICATE_DESCRIPTION_SIMILARITY_THRESHOLD: f64 = 0.2;
const MIN_SHARED_DISTINCTIVE_IDENTIFIERS: usize = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
enum ReusedFactoryBranchStart {
    Unchanged,
    Reset,
    /// GH #1006 item 3: the branch sat on a delivery parked for merge. Its tip
    /// is kept as local branch `parked/<task>` (a convenience; the parked
    /// task's recorded anchor SHA is its delivery, cas-ba4a) and the worker
    /// branch was reset onto the new target.
    ///
    /// cas-7ce6: `delivery_branch` is `<worker branch>-<task>` at the parked
    /// tip, so the reviewed SHA keeps a branch (and lane CI) of its own that
    /// the next task's pushes to the worker branch cannot cancel or move.
    /// `None` when a different per-task branch already exists there.
    MovedFromParked {
        task_id: String,
        tip: String,
        delivery_branch: Option<String>,
    },
    /// cas-dd0e: the lane carries commits this task cannot claim, such as an
    /// earlier hotfix PR that was squash-merged or is still open. Nothing was
    /// changed; a fresh start cuts its own branch beside it, a resume refuses.
    Occupied { commit: String },
}

/// The resume refusal for a lane carrying work this task cannot claim.
fn occupied_lane_refusal(branch: &str, commit: &str, target_branch: &str) -> String {
    format!(
        "Cannot start task: {branch} carries unattributed commit {commit} outside target base `{target_branch}`. Confirm its ownership with the supervisor; restore this task's delivery attribution or preserve foreign work on its own branch before resuming."
    )
}

/// cas-7ce6: keep a parked tip on its own per-task delivery branch, unless a
/// branch of that name already points somewhere else.
fn keep_parked_delivery_branch(
    worktree_path: &std::path::Path,
    worker_branch: &str,
    task_id: &str,
    tip: &str,
) -> Option<String> {
    let branch = format!("{worker_branch}-{task_id}");
    let git = GitOperations::new(worktree_path.to_path_buf());
    match git.resolve_commit(&format!("refs/heads/{branch}")) {
        Some(existing) => (existing == tip).then_some(branch),
        None => git.create_branch_from(&branch, tip).ok().map(|_| branch),
    }
}

/// cas-7ce6: publish the parked task's own delivery branch so its lane CI
/// runs on a ref the next task never pushes to, and say how to merge it.
/// Best effort: a repository with no origin keeps the local branch.
fn publish_parked_delivery_branch(
    repo_root: &std::path::Path,
    task_id: &str,
    delivery_branch: Option<&str>,
) -> String {
    let Some(branch) = delivery_branch else {
        return String::new();
    };
    let git = GitOperations::new(repo_root.to_path_buf());
    let pushed = if !git.has_origin_remote() {
        "kept locally (no origin)".to_string()
    } else {
        match git.push_branch(branch) {
            Ok(()) => "pushed to origin (Git acknowledged the push; CI not checked)".to_string(),
            Err(error) => format!("pushing it to origin failed: {error}"),
        }
    };
    format!(
        " Its delivery stays on {branch} ({pushed}); merge it with \
         `factory action=worktree_merge id={branch} task_id={task_id}`."
    )
}

/// cas-2bdf: the first target ref (local, then `origin/<target>`) that the
/// parked tip cannot merge into, with its conflicting paths. A missing ref or
/// a failed preflight is not evidence of a conflict.
fn parked_tip_target_conflicts(
    repo: &std::path::Path,
    target_branch: &str,
    tip: &str,
) -> Option<(String, Vec<String>)> {
    let git = crate::worktree::GitOperations::new(repo.to_path_buf());
    [target_branch.to_string(), format!("refs/remotes/origin/{target_branch}")]
        .into_iter()
        .find_map(|target| {
            let paths = git.preflight_merge_conflicts(&target, tip).ok()?;
            (!paths.is_empty()).then_some((target, paths))
        })
}

/// cas-ff6c: starting a task on another task's `factory/<worker>-<task>`
/// branch reset and reused that delivery ref (cas-8001), which broke
/// worktree_merge and close attribution. Refuse and name the exact cut.
fn foreign_task_branch_start_refusal(
    worker_checkout: &std::path::Path,
    worker_name: &str,
    branch: &str,
    owner_task: &str,
    task: &Task,
    target_branch: &str,
) -> String {
    let task_id = task.id.as_str();
    let own = format!("factory/{worker_name}-{task_id}");
    let git = GitOperations::new(worker_checkout.to_path_buf());
    // GH #2844: a delivery recorded on another worker's branch is adopted with
    // its tip, whether or not the receiver's own branch already exists: that
    // branch may sit at the target base, behind the reviewed delivery.
    if crate::factory_isolation::delivery_recorded_beside(task, worker_name) {
        return format!(
            "Cannot start task {task_id}: {branch} is {owner_task}'s per-task branch; reusing it for \
             {task_id} breaks worktree_merge and close attribution. Leave {branch} unchanged. {}",
            crate::factory_isolation::adopt_recorded_delivery_advice(worker_name, task_id),
        );
    }
    let remedy = if git.resolve_commit(&format!("refs/heads/{own}")).is_some() {
        format!("git switch {own}")
    } else if git.has_origin_remote() {
        format!(
            "git fetch origin {target_branch} && git switch -c {own} origin/{target_branch} && git push -u origin {own}"
        )
    } else {
        format!("git switch -c {own} {target_branch}")
    };
    format!(
        "Cannot start task {task_id}: {branch} is {owner_task}'s per-task branch; reusing it for \
         {task_id} breaks worktree_merge and close attribution. Leave {branch} unchanged, cut \
         this task's own branch from `{target_branch}`, then retry \
         `{tool_prefix}task action=start id={task_id}`:\n  {remedy}",
        tool_prefix = crate::mcp::tools::core::guidance::caller_prefix()
    )
}

/// A parked ref may back an open PR. Switch the new task to its own lane
/// without moving that ref or publishing a replacement for the parked task.
/// A worker joins published target history. A supervisor's shared local epic
/// may contain an unpublished cut commit that must not become its start base.
/// Keep the resolved SHA immutable across branch preparation and checkout.
fn worker_start_target_base(git: &GitOperations, target: &str) -> Result<String, String> {
    let fresh = git.resolve_fresh_base(target).map_err(|error| error.to_string())?;
    let base = git.resolve_commit(&format!("refs/remotes/origin/{target}")).unwrap_or(fresh.sha);
    // cas-8bc4: resolve_fresh_base reports an absent branch as an empty sha;
    // never hand git an empty start point.
    if base.is_empty() {
        return Err(format!(
            "target branch `{target}` exists neither locally nor on origin; ask the supervisor to create or push it from the project base, then retry task start"
        ));
    }
    Ok(base)
}

/// GH #2592: cleanup after a merged delivery removes the worker's checkout,
/// but its registration still names that path, so the successor's start could
/// not inspect it. Recreate a wholly absent checkout at the worker's own
/// registered path, detached at the published target base: the start then
/// prepares the task branch from it like any clean detached checkout. A path
/// that exists in any form and every surviving branch are left untouched.
/// A queued start validates the checkout against the worker's own lane before
/// it reaches the branch logic, so it asks `bind_lane` to attach that lane:
/// the existing branch as it is, else a new one at the same base.
fn restore_removed_worker_checkout(
    worker: &cas_types::Agent,
    checkout: &std::path::Path,
    repo_root: &std::path::Path,
    target: &str,
    bind_lane: bool,
) -> Result<(), String> {
    let absent = matches!(std::fs::symlink_metadata(checkout),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound);
    if !absent || checkout.file_name().and_then(|name| name.to_str()) != Some(worker.name.as_str()) {
        return Ok(());
    }
    let git = GitOperations::new(repo_root.to_path_buf());
    let base = worker_start_target_base(&git, target)
        .map_err(|error| format!("Cannot recreate worker checkout {}: {error}", checkout.display()))?;
    // `--force` also replaces a registration whose directory was deleted by hand.
    let added = crate::bounded_process::Command::new("git")
        .args(["worktree", "add", "--detach", "--force"])
        .arg(checkout)
        .arg(&base)
        .current_dir(repo_root)
        .output()
        .map_err(|error| format!("Cannot recreate worker checkout {}: {error}", checkout.display()))?;
    if !added.status.success() {
        return Err(format!(
            "Cannot recreate worker checkout {}: {}",
            checkout.display(),
            String::from_utf8_lossy(&added.stderr).trim()
        ));
    }
    if bind_lane {
        let lane = crate::factory_isolation::expected_worker_branch(&worker.name);
        let git_in = |dir: &std::path::Path, args: &[&str]| crate::bounded_process::Command::new("git")
            .current_dir(dir).args(args).output();
        let exists = git_in(repo_root, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{lane}")])
            .is_ok_and(|output| output.status.success());
        let switched = git_in(checkout, &if exists { vec!["switch", &lane] } else { vec!["switch", "-c", &lane] });
        if let Some(refusal) = switched.as_ref().map_or_else(
            |error| Some(error.to_string()),
            |output| (!output.status.success()).then(|| String::from_utf8_lossy(&output.stderr).trim().to_string()),
        ) {
            // A half-bound checkout would read as an existing one on retry.
            let _ = git_in(repo_root, &["worktree", "remove", "--force", &checkout.to_string_lossy()]);
            return Err(format!("Cannot bind recreated worker checkout {} to {lane}: {refusal}", checkout.display()));
        }
    }
    let _ = git.init_submodules(checkout);
    let _ = git.mark_config_skip_worktree(checkout);
    crate::worktree::provision_worker_project_config(repo_root, checkout, &worker.name);
    Ok(())
}

fn checkout_task_beside_parked_delivery(
    checkout: &std::path::Path,
    worker: &str,
    task_id: &str,
    target: &str,
    require_fresh_base: bool,
    admit_switch: &dyn Fn() -> Result<(), String>,
) -> Result<String, String> {
    let git = GitOperations::new(checkout.to_path_buf());
    // cas-22c6: already on the task branch, nothing below moves the checkout.
    if crate::factory_isolation::branch_at(checkout).as_deref()
        != Some(crate::factory_isolation::worker_task_branch(worker, task_id).as_str())
    {
        admit_switch()?;
    }
    let status = crate::bounded_process::Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=no"])
        .current_dir(checkout)
        .output()
        .map_err(|error| format!("Cannot inspect parked checkout: {error}"))?;
    if !status.status.success() || !status.stdout.is_empty() {
        return Err("Cannot start task on its own branch: commit or stash tracked changes before switching branches.".into());
    }
    let branch = crate::factory_isolation::worker_task_branch(worker, task_id);
    if require_fresh_base {
        let base = worker_start_target_base(&git, target)
            .map_err(|error| format!("Cannot resolve task target `{target}`: {error}"))?;
        let expected = git.resolve_commit(&base);
        if crate::factory_isolation::branch_at(checkout).is_none()
            && (expected.is_none() || git.resolve_commit("HEAD") != expected)
        {
            return Err(format!(
                "Cannot start task: detached HEAD differs from target `{target}`. Preserve the detached work on a named branch, then switch to task branch `{branch}` from `{target}` before retrying."
            ));
        }
        for reference in [format!("refs/heads/{branch}"), format!("origin/{branch}")] {
            if let Some(existing) = git.resolve_commit(&reference)
                && Some(existing) != expected {
                return Err(format!("Task branch {branch} differs from its current target {target}; inspect the prior preparation before retrying"));
            }
        }
    }
    if git.resolve_commit(&format!("refs/heads/{branch}")).is_none() {
        let remote = format!("origin/{branch}");
        let base = if git.resolve_commit(&remote).is_some() {
            remote
        } else {
            worker_start_target_base(&git, target)
                .map_err(|error| format!("Cannot resolve task target `{target}`: {error}"))?
        };
        git.create_branch_from(&branch, &base)
            .map_err(|error| format!("Cannot create task branch {branch}: {error}"))?;
    }
    git.checkout(&branch)
        .map_err(|error| format!("Cannot check out task branch {branch}: {error}"))?;
    if crate::factory_isolation::branch_at(checkout).as_deref() != Some(branch.as_str()) {
        return Err(format!("Cannot start task: checkout did not attach to `{branch}`. Switch to that branch before retrying."));
    }
    Ok(branch)
}

/// The declared target eligible for a first-start branch reset at assignment.
/// Assignment passes its proposed final status, so a batched ownership/status
/// update cannot promise a reset that start will skip. Resumes with anchors
/// instead require task attribution in the start-time reconciliation.
pub(crate) fn initial_factory_branch_reset_target(
    task: &Task,
    status: TaskStatus,
) -> Option<&cas_types::WorkTarget> {
    if status != TaskStatus::Open
        || task.deliverables.factory_branch_anchor.is_some()
        || task.deliverables.factory_branch_start.is_some()
        || !task.deliverables.historical_factory_branch_anchors.is_empty()
    {
        return None;
    }
    task.deliverables.work_target.as_ref()
}

/// Keep a reused worker branch from silently carrying a prior task into a new
/// target. A branch whose old tip is already reachable from the target is safe
/// to reset; this task's own unmerged work is retained on resume. An unrelated
/// tip is refused with the first commit whose ownership could not be established.
fn reconcile_reused_factory_branch(
    worktree_path: &std::path::Path,
    worker_name: &str,
    expected_branch: &str,
    target_branch: &str,
    task_identity: Option<&close_ops::TaskCommitIdentity>,
    recorded_start_branch: Option<&str>,
    parked_task_for_tip: impl Fn(&str) -> Option<String>,
    admit_move: &dyn Fn() -> Result<(), String>,
) -> Result<ReusedFactoryBranchStart, String> {
    if crate::factory_isolation::branch_at(worktree_path).as_deref() != Some(expected_branch) {
        return Ok(ReusedFactoryBranchStart::Unchanged);
    }

    let repo_root = GitOperations::detect_repo_root(worktree_path).map_err(|error| {
        format!("Cannot inspect reused factory branch {expected_branch}: {error}")
    })?;
    let git = GitOperations::new(repo_root);
    let factory_tip = git.ref_sha(expected_branch).map_err(|error| {
        format!("Cannot inspect reused factory branch {expected_branch}: {error}")
    })?;

    // GH #1843: before its first commit, an accepted same-task start is
    // the provenance for dirty work. Identity validation already checked the
    // task's assignee, target and graph; also require this exact source branch.
    // Keep its original boundary while edits remain, even if the target advanced.
    // A clean lane still refreshes to the target before recording a new boundary.
    // The base remains a boundary, never an owned delivery commit.
    if recorded_start_branch == Some(expected_branch)
        && task_identity.and_then(|identity| identity.start_base.as_deref())
            == Some(factory_tip.as_str())
        && git.has_uncommitted_changes(worktree_path).map_err(|error| {
            format!("Cannot inspect reused factory branch {expected_branch}: {error}")
        })?
    {
        return Ok(ReusedFactoryBranchStart::Unchanged);
    }

    // cas-09cf: a matching target alone does not prove this is a resume.
    // Recorded anchors, or named work already on the target before first
    // park, distinguish this task's continuation from a fresh assignment.
    // cas-32fa: only anchors on this worker's branch count. A task
    // transferred from another worker carries that worker's anchors, and
    // this worker's leftover edits are not its prior work.
    // Equal-tip starts consult this before checking a dirty tree; reuse the
    // answer rather than walking the same attribution history twice.
    let prior_task_work = std::cell::OnceCell::new();
    let has_prior_task_work = || *prior_task_work.get_or_init(|| {
        task_identity.is_some_and(|identity| {
            identity
                .known_commits
                .iter()
                .any(|anchor| git.is_ancestor(anchor, &factory_tip))
                || close_ops::task_attribution::branch_task_claims(
                    worktree_path,
                    &factory_tip,
                    identity,
                )
                .is_some_and(|(own, _)| own.is_some())
        })
    });

    // Fresh tasks must not inherit another task's edits; resets must not
    // discard edits. Proven task continuations may retain their own dirty
    // tree when no reset is needed. Untracked CAS metadata is ignored.
    let require_clean_tracked_tree = || -> Result<(), String> {
        let status = crate::bounded_process::Command::new("git")
            .args(["status", "--porcelain", "--untracked-files=no"])
            .current_dir(worktree_path)
            .output()
            .map_err(|error| {
                format!("Cannot inspect reused factory branch {expected_branch}: {error}")
            })?;
        if !status.status.success() {
            return Err(format!(
                "Cannot inspect reused factory branch {expected_branch}: git status failed: {}",
                String::from_utf8_lossy(&status.stderr).trim()
            ));
        }
        if !status.stdout.is_empty() {
            // cas-32fa: a fresh start's edits belong to earlier work. A
            // commit here would later be refused as unattributed, so stash.
            if !has_prior_task_work() {
                return Err(format!(
                    "Cannot start task: {expected_branch} has uncommitted changes from earlier work, \
                     not this task. Stash them, including untracked files, with \
                     `git stash push -u -m \"<tag>\"` before starting; \
                     committing them on this branch would later be refused as unattributed work."
                ));
            }
            return Err(format!(
                "Cannot start task: {expected_branch} has uncommitted changes. Commit or stash them before starting."
            ));
        }
        Ok(())
    };

    // cas-21db: another merge can land after assignment or the worker's
    // manual sync. Resolve the current target before deciding to reset,
    // using the existing bounded fetch and local-only/offline fallback.
    let target_tip = worker_start_target_base(&git, target_branch).map_err(|error| {
        format!("Cannot start task: target base `{target_branch}` could not be resolved: {error}")
    })?;

    if target_tip == factory_tip {
        if !has_prior_task_work() {
            require_clean_tracked_tree()?;
        }
        return Ok(ReusedFactoryBranchStart::Unchanged);
    }

    if git.is_ancestor(&factory_tip, &target_tip) {
        admit_move()?;
        require_clean_tracked_tree()?;
        git.reset_hard_in_dir(worktree_path, &target_tip)
            .map_err(|error| {
                format!(
                    "Cannot reset reused factory branch {expected_branch} to `{target_branch}`: {error}"
                )
            })?;
        return Ok(ReusedFactoryBranchStart::Reset);
    }

    // Every off-target commit needs identity, anchor ancestry, or a merge
    // from the target. Anchor ancestry admits unnamed WIP, but never explicit
    // foreign-task claims. Oldest-first diagnostics point to the obstruction
    // rather than a later own tip or the bookkeeping merge above it.
    let mut unattributed_commit = factory_tip.clone();
    let mut has_task_commits = false;
    let mut only_released_commits = false;
    let carries_only_task_commits = task_identity
        .and_then(|identity| {
            // Released imports are upstream, not this task's foreign work.
            // Exclude them before the bounded history scan. Local-only trunk
            // commits cannot vouch for shipping.
            let released = close_ops::task_attribution::released_trunk_ref(worktree_path, target_branch)
                .filter(|reference| reference.starts_with("refs/remotes/"))
                .map(|reference| format!("^{reference}"));
            let history = crate::git_evidence::git_text(
                worktree_path,
                &[
                    "log",
                    "--reverse",
                    "--topo-order",
                    "--max-count=201",
                    "--format=%H %P%x1f%B%x1e",
                    &factory_tip,
                    &format!("^{target_tip}"),
                ].into_iter().chain(released.iter().map(String::as_str)).chain(["--"]).collect::<Vec<_>>(),
            )?;
            let records: Vec<_> = history
                .split('\u{1e}')
                .map(str::trim)
                .filter(|record| !record.is_empty())
                .collect();
            if records.len() > 200 {
                unattributed_commit = format!(
                    "{factory_tip} (task history exceeds the 200-commit attribution limit)"
                );
                return Some(false);
            }
            only_released_commits = records.is_empty();
            let anchors: Vec<_> = identity
                .known_commits
                .iter()
                .filter(|anchor| git.is_ancestor(anchor, &factory_tip))
                .collect();
            for record in records {
                let (metadata, message) = record.split_once('\u{1f}')?;
                let mut metadata = metadata.split_whitespace();
                let sha = metadata.next()?;
                let parents: Vec<_> = metadata.collect();
                let subject = message.trim().lines().next().unwrap_or("");
                // cas-f45f (GH #1976, #1988): a supervisor's merge_source grant
                // adopts the named commit and its ancestors, as at close.
                let granted = |commit: &str| {
                    identity.approved_merge_parents.iter().any(|source| git.is_ancestor(commit, source))
                };
                let target_merge = parents.len() > 1
                    && parents[1..]
                        .iter()
                        .all(|parent| git.is_ancestor(parent, &target_tip) || granted(*parent));
                // Target-sync subjects often name the target epic. Parent
                // provenance intentionally wins over that subject here; this
                // also trusts manual merge resolutions as synchronization.
                // Every off-target ancestor still faces the ownership check.
                // cas-f45f (GH #1944): Cassy's own record of a task commit and
                // a grant answer before the subject rule.
                let task_owned = identity.matches_known_commit(sha)
                    || granted(sha)
                    || !close_ops::task_attribution::commit_claims_another_task(worktree_path, sha, identity)
                        && (identity
                            .task_id
                            .as_deref()
                            .is_some_and(|id| close_ops::message_references_task(message, id))
                            || close_ops::commit_is_task_attributable(worktree_path, sha, identity)
                            || anchors.iter().any(|anchor| git.is_ancestor(sha, anchor)));
                has_task_commits |= task_owned;
                if !target_merge && !task_owned {
                    unattributed_commit = format!("{sha} ({subject})");
                    return Some(false);
                }
            }
            Some(true)
        })
        .unwrap_or(false);
    if carries_only_task_commits {
        // A bare target-sync merge is not task-owned work by itself.
        if !has_task_commits && !has_prior_task_work() {
            require_clean_tracked_tree()?;
            // cas-2c75: every off-target commit already shipped on trunk and
            // none is this task's; start from the target, as an ancestor tip does.
            if only_released_commits {
                admit_move()?;
                git.reset_hard_in_dir(worktree_path, &target_tip).map_err(|error| {
                    format!("Cannot reset reused factory branch {expected_branch} to `{target_branch}`: {error}")
                })?;
                return Ok(ReusedFactoryBranchStart::Reset);
            }
        }
        return Ok(ReusedFactoryBranchStart::Unchanged);
    }

    // A tip parked for merge is someone else's review, not stray work: keep
    // it under a local name and start the new task from its own target.
    // Nothing is pushed, so origin keeps the parked tip for its reviewer.
    if let Some(task_id) = parked_task_for_tip(&factory_tip) {
        // A per-task branch already is the parked delivery's stable ref.
        // Only the reusable base lane may move after preserving its old tip.
        if crate::factory_isolation::own_task_branch_task_id(worker_name, expected_branch).is_some() {
            return Err(format!(
                "Cannot start task: {expected_branch} is parked for {task_id} at {factory_tip}; its delivery branch must remain unchanged. Switch to this task's own branch from `{target_branch}` BEFORE `{tool_prefix}task action=start`; do not start and then switch branches.",
                tool_prefix = crate::mcp::tools::core::guidance::caller_prefix()
            ));
        }
        admit_move()?;
        require_clean_tracked_tree()?;
        let keep = format!("parked/{task_id}");
        let kept = crate::bounded_process::Command::new("git")
            .args(["branch", "-f", &keep, &factory_tip])
            .current_dir(worktree_path)
            .output()
            .map_err(|error| format!("Cannot keep parked tip as {keep}: {error}"))?;
        if !kept.status.success() {
            return Err(format!(
                "Cannot start task: keeping parked tip {factory_tip} as {keep} failed: {}",
                String::from_utf8_lossy(&kept.stderr).trim()
            ));
        }
        git.reset_hard_in_dir(worktree_path, &target_tip)
            .map_err(|error| {
                format!(
                    "Cannot move parked factory branch {expected_branch} to `{target_branch}`: {error}"
                )
            })?;
        let delivery_branch =
            keep_parked_delivery_branch(worktree_path, expected_branch, &task_id, &factory_tip);
        return Ok(ReusedFactoryBranchStart::MovedFromParked {
            task_id,
            tip: factory_tip,
            delivery_branch,
        });
    }

    Ok(ReusedFactoryBranchStart::Occupied {
        commit: unattributed_commit,
    })
}

#[cfg(test)]
mod reused_factory_branch_tests {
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

        let result = reconcile_reused_factory_branch(repo.path(), "test-worker", "factory/test-worker", "main", None, None, |_| None, &|| Ok(()))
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

        let result = reconcile_reused_factory_branch(repo.path(), "test-worker", "factory/test-worker", "main", None, None, |_| None, &|| Ok(()))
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
        let result = reconcile_reused_factory_branch(repo.path(), "test-worker", "factory/test-worker", "main", Some(&ungranted), None, |_| None, &|| Ok(()))
            .expect("ungranted import is reported");
        assert!(matches!(result, ReusedFactoryBranchStart::Occupied { .. }), "{result:?}");

        let granted = identity(vec![pr_head]);
        let result = reconcile_reused_factory_branch(repo.path(), "test-worker", "factory/test-worker", "main", Some(&granted), None, |_| None, &|| Ok(()))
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

        let result = reconcile_reused_factory_branch(repo.path(), "test-worker", "factory/test-worker", "epic/train", Some(&identity), None, |_| None, &|| Ok(()))
            .expect("a released-only lane starts");

        assert_eq!(result, ReusedFactoryBranchStart::Reset);
        assert_eq!(git(repo.path(), &["rev-parse", "HEAD"]), git(repo.path(), &["rev-parse", "epic/train"]));
    }

    #[test]
    fn matching_target_base_is_left_untouched() {
        let repo = repo();
        git(repo.path(), &["checkout", "-b", "factory/test-worker"]);
        let before = git(repo.path(), &["rev-parse", "HEAD"]);

        let result = reconcile_reused_factory_branch(repo.path(), "test-worker", "factory/test-worker", "main", None, None, |_| None, &|| Ok(()))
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

        let error = reconcile_reused_factory_branch(repo.path(), "test-worker", "factory/test-worker", "main", None, None, |_| None, &|| Ok(()))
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

        let result = reconcile_reused_factory_branch(repo.path(), "test-worker", "factory/test-worker", "main", None, None, |tip| {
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

        let result = reconcile_reused_factory_branch(repo.path(), "test-worker", "factory/test-worker", "main", None, None, |tip| {
            (tip == parked_tip).then(|| "cas-park".to_string())
        }, &|| Ok(()))
        .expect("a parked tip moves instead of refusing");
        let ReusedFactoryBranchStart::MovedFromParked { delivery_branch, .. } = result else {
            panic!("moved from parked: {result:?}");
        };
        assert_eq!(delivery_branch, None);
        assert_eq!(git(repo.path(), &["rev-parse", "factory/test-worker-cas-park"]), foreign);
    }
}

// gate[G-130 create]: User-facing task demo statement required
// gate-audit[supervisor_override]: bypass G-130 The create/proposal producer tags an accepted missing-demo waiver.
// gate-audit[is_supervisor]: input Authenticated role; supervisor waiver is tagged G-130 by the accepting create producer.
// gate-audit[accepted_by]: cas_task_create_with_delivery_mode,cas_task_proposal_create_with_delivery_mode
pub(crate) fn validate_demo_statement_requirement(
    task_type: TaskType,
    labels: &[String],
    demo_statement: Option<&str>,
    supervisor_override: bool,
    is_supervisor: bool,
    user_facing_labels: &[String],
) -> Result<(), String> {
    if supervisor_override && !is_supervisor {
        return Err(
            "SUPERVISOR OVERRIDE REJECTED: supervisor_override=true is only available to a registered supervisor."
                .to_string(),
        );
    }

    if supervisor_override
        || task_type == TaskType::Epic
        || !labels.iter().any(|label| {
            user_facing_labels
                .iter()
                .any(|configured| label.trim().eq_ignore_ascii_case(configured.trim()))
        })
    {
        return Ok(());
    }

    if demo_statement
        .map(str::trim)
        .is_some_and(|statement| !statement.is_empty())
    {
        return Ok(());
    }

    let matched_labels = labels
        .iter()
        .filter(|label| {
            user_facing_labels
                .iter()
                .any(|configured| label.trim().eq_ignore_ascii_case(configured.trim()))
        })
        .map(|label| label.trim())
        .collect::<Vec<_>>()
        .join(", ");
    Err(crate::gates::tag("G-130", format!(
        "TASK CREATE REJECTED: label(s) [{matched_labels}] mark this as user-facing, so a non-empty demo_statement is required. Expected shape: \"As a <user>, I <do X> and see <Y>\". Add demo_statement=... or ask a supervisor to use supervisor_override=true."
    )))
}

/// cas-5f28: refusal for a start whose task a peer on another machine holds.
// gate-audit[forward]: G-15 Pure renderer; task-start caller tags the peer-claim refusal.
fn peer_claim_refusal(task_id: &str, hold: &crate::cloud::peer_claims::PeerHold) -> String {
    let prefix = crate::mcp::tools::core::guidance::caller_prefix();
    format!(
        "⛔ HELD BY A PEER — task {task_id} is claimed by {} (a session of this repository on another machine or clone) until {}.\n\
         Starting it here would duplicate their work. Ask them first: \
         {prefix}coordination action=message target={} summary=\"{task_id}\" message=\"Are you still on {task_id}? I'd like to take it.\"\n\
         If it is safe to take over (they stopped, or the operator decided): \
         {prefix}task action=start id={task_id} force=true",
        hold.describe(),
        hold.until(),
        hold.name(),
    )
}

fn needs_target_footer(needs_target: &[(Task, String)]) -> String {
    const NAMED: usize = 10;
    if needs_target.is_empty() {
        return String::new();
    }
    let prefix = crate::mcp::tools::core::guidance::caller_prefix();
    let mut footer = format!(
        "\nNeeds a target ({})\nLand or refresh the lane, or retarget with `{prefix}task action=update id=<id> target_branch=<trunk>`.\n",
        needs_target.len(),
    );
    for (task, why) in needs_target.iter().take(NAMED) {
        footer.push_str(&format!("- [{}] P{} {} - {} ({why})\n", task.id, task.priority.0, task.task_type, task.title));
    }
    if needs_target.len() > NAMED {
        footer.push_str(&format!("…and {} more\n", needs_target.len() - NAMED));
    }
    footer
}

/// cas-5f28: advisory when a peer on another machine works the same epic.
fn shared_epic_note(epic_id: &str, hold: &crate::cloud::peer_claims::PeerHold) -> String {
    hold.shared_epic_note(epic_id, &crate::mcp::tools::core::guidance::caller_prefix())
}

fn no_code_external_ref_guidance(task: &Task) -> String {
    if task.execution_note.as_deref() != Some("no-code") {
        return String::new();
    }
    let [title, schema] = crate::qa_ledger::DECLARATION_MARKERS;
    format!(
        "\n\n📎 No-code close requirement: record a non-empty portable `external_ref` for the produced report/artifact before closing. Local absolute paths and secret-shaped values are not durable proof references.\n\
         QA ledger: a `LEDGER.md` in the task artifacts must pass `cas qa ledger check` only when it declares the canonical QA matrix with a `{title}` title, a `{schema}` header or the matrix header row; any other report is not parsed as QA evidence."
    )
}

/// Task start carries the no-code close requirement, or for any other task
/// the one-line test principle (cas-5a52).
fn start_guidance(task: &Task) -> String {
    let no_code = no_code_external_ref_guidance(task);
    if no_code.is_empty() {
        format!("\n\n🧪 {}", crate::task_assignment::TEST_PRINCIPLE)
    } else {
        no_code
    }
}

fn title_terms(title: &str) -> std::collections::HashSet<String> {
    title
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_ascii_lowercase)
        // Task titles are often short enumerated families (`Task A`, `Task B`,
        // `List task 0`). Unlike memory text, their short tokens can carry the
        // only distinction between legitimate sibling tasks.
        .filter(|term| !term.is_empty())
        .collect()
}

/// A deliberately small, transparent adaptation of memory overlap scoring for
/// task titles. Planning titles are short, so a Jaccard score over normalized
/// terms is less surprising than a search-index score and is stable before the
/// new task has been indexed. A candidate may add wording to an existing title,
/// but cannot replace a title term: `Task A` and `Task B` are siblings, not
/// duplicates, even when their remaining wording is identical.
fn title_similarity(left: &str, right: &str) -> f64 {
    let left = title_terms(left);
    let right = title_terms(right);
    if !left.is_subset(&right) && !right.is_subset(&left) {
        return 0.0;
    }
    let union = left.union(&right).count();
    if union == 0 {
        return 0.0;
    }
    left.intersection(&right).count() as f64 / union as f64
}

fn description_terms(description: &str) -> std::collections::HashSet<String> {
    description
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_ascii_lowercase)
        .filter(|term| term.len() > 2)
        .collect()
}

fn description_similarity(left: &str, right: &str) -> f64 {
    let left = description_terms(left);
    let right = description_terms(right);
    let union = left.union(&right).count();
    if union == 0 {
        return 0.0;
    }
    left.intersection(&right).count() as f64 / union as f64
}

// Generic planning language is not a code identifier merely because it is
// uppercase, quoted, or joined with a prose slash (GH #1108). Underscores,
// extensions and line numbers remain technical markers; quoted domain names
// such as Inbox/ideas are retained for the GH #679 duplicate contract.
fn is_generic_task_token(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    lower.split(['/', '-']).all(|part| matches!(part,
        "a" | "an" | "the" | "and" | "or" | "not" | "no" | "do" | "does" | "is"
        | "are" | "be" | "been" | "to" | "of" | "for" | "in" | "on" | "with" | "without"
        | "before" | "after" | "all" | "only" | "when" | "then" | "this" | "that"
        | "must" | "should" | "can" | "will" | "use" | "using" | "add" | "remove"
        | "update" | "create" | "publish" | "prepare" | "review" | "report" | "reports"
        | "task" | "tasks" | "release" | "releases" | "note" | "notes" | "test" | "tests"
        | "change" | "changes" | "output" | "input" | "result" | "results" | "status"
        | "file" | "files" | "command" | "commands" | "code" | "service" | "build"
        | "batch" | "done" | "true" | "false" | "none" | "warning" | "warnings"
    ))
}

fn distinctive_identifier_terms(text: &str) -> std::collections::HashSet<String> {
    let mut identifiers = std::collections::HashSet::new();

    let add_quoted = |value: &str, identifiers: &mut std::collections::HashSet<String>| {
        let value = value.trim();
        if value.len() >= 3
            && value
                .chars()
                .all(|character| character.is_alphanumeric() || ".-_/".contains(character))
        {
            identifiers.insert(value.to_string());
        }
    };
    let mut quote = None;
    let mut quoted = String::new();
    for character in text.chars() {
        match quote {
            Some(delimiter) if character == delimiter => {
                add_quoted(&quoted, &mut identifiers);
                quoted.clear();
                quote = None;
            }
            Some(_) => quoted.push(character),
            None if character == '\'' || character == '"' => {
                quote = Some(character);
            }
            None => {}
        }
    }

    for raw in text.split_whitespace() {
        let token = raw
            .trim_matches(|character: char| {
                !character.is_alphanumeric() && !"._/\\:-".contains(character)
            })
            .trim_end_matches(['.', ',', ';', ':']);
        if token.len() < 3 {
            continue;
        }
        let has_path_marker = token.contains('.') || token.contains('/') || token.contains('\\');
        let mut added_file_line_references = false;
        if let Some((file, lines)) = token.split_once(':') {
            let line_numbers = lines.split('/').collect::<Vec<_>>();
            if !file.is_empty()
                && line_numbers
                    .iter()
                    .all(|line| !line.is_empty() && line.chars().all(|c| c.is_ascii_digit()))
            {
                for line in line_numbers {
                    identifiers.insert(format!("{file}:{line}"));
                }
                added_file_line_references = true;
            }
        }
        let has_camel_case = token
            .chars()
            .skip(1)
            .any(|character| character.is_ascii_uppercase());
        let has_snake_case = token.contains('_');
        if !added_file_line_references && (has_path_marker || has_camel_case || has_snake_case) {
            identifiers.insert(token.to_string());
        }
    }

    identifiers.retain(|identifier| !is_generic_task_token(identifier));
    identifiers
}

fn task_similarity(
    title: &str,
    description: &str,
    existing_title: &str,
    existing_description: &str,
) -> Option<(f64, Vec<String>)> {
    let title_score = title_similarity(title, existing_title);
    let candidate_identifiers = distinctive_identifier_terms(description);
    let existing_identifiers = distinctive_identifier_terms(existing_description);
    let mut shared_identifiers = candidate_identifiers
        .into_iter()
        .filter(|candidate| {
            existing_identifiers
                .iter()
                .any(|existing| candidate.eq_ignore_ascii_case(existing))
        })
        .collect::<Vec<_>>();
    shared_identifiers.sort_unstable();
    let candidate_title = title_terms(title);
    let existing_title = title_terms(existing_title);
    let generic_title_overlap = candidate_title.intersection(&existing_title)
        .all(|term| is_generic_task_token(term));
    let title_threshold = if generic_title_overlap && shared_identifiers.is_empty() {
        GENERIC_TITLE_SIMILARITY_THRESHOLD
    } else {
        DUPLICATE_TITLE_SIMILARITY_THRESHOLD
    };
    if title_score >= title_threshold {
        return Some((title_score, shared_identifiers));
    }

    let description_score = description_similarity(description, existing_description);
    if shared_identifiers.len() >= MIN_SHARED_DISTINCTIVE_IDENTIFIERS
        && description_score >= DUPLICATE_DESCRIPTION_SIMILARITY_THRESHOLD
    {
        // Distinctive identifiers are intentionally weighted above generic
        // prose: two shared identifiers plus a modest description overlap are
        // enough to surface a likely twin, while common wording alone is not.
        let identifier_score = (shared_identifiers.len().min(4) as f64) / 4.0;
        let score = (description_score * 0.4 + identifier_score * 0.6).min(1.0);
        return Some((score, shared_identifiers));
    }

    None
}

/// One open task that overlaps a task being created.
type SimilarTask = (String, String, f64, Vec<String>);

fn normalize_task_scope(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// The overlap checks for a new task, split by whether they may block it.
#[derive(Debug, Default)]
struct OpenTaskOverlap {
    /// The best-scoring overlap that requires confirmation, including exact
    /// duplicates among siblings.
    blocking: Option<SimilarTask>,
    /// The best-scoring overlap with a sibling under the same epic. Children
    /// of one epic naturally share its identifiers, so this only warns.
    sibling: Option<SimilarTask>,
}

/// Compare a new task with every open task (cas-60e3, GH #1006 item 2).
///
/// A child created with `epic=X` naturally repeats X's identifiers, so X is
/// never a duplicate candidate for its own child. X's other children are still
/// compared, but a match among them only warns.
/// Epic creates exclude epic candidates here: the project-wide epic matcher
/// already owns those, while feature/task/bug candidates still need this gate.
fn open_task_similarity(
    task_store: &dyn cas_store::TaskStore,
    title: &str,
    description: &str,
    epic_id: Option<&str>,
    exclude_epics: bool,
) -> Result<OpenTaskOverlap, String> {
    let siblings: std::collections::HashSet<String> = match epic_id {
        Some(epic) => task_store
            .get_dependents(epic)
            .map_err(|error| error.to_string())?
            .into_iter()
            .filter(|dependency| dependency.dep_type == crate::types::DependencyType::ParentChild)
            .map(|dependency| dependency.from_id)
            .collect(),
        None => std::collections::HashSet::new(),
    };
    let tasks = task_store.list(None).map_err(|error| error.to_string())?;
    let sibling_descriptions: Vec<_> = tasks.iter()
        .filter(|task| siblings.contains(&task.id)
            && !matches!(task.status, TaskStatus::Closed | TaskStatus::Cancelled))
        .map(|task| task.description.as_str())
        .collect();
    let epic_description = tasks.iter().find(|task| epic_id == Some(task.id.as_str()))
        .map(|task| task.description.as_str()).unwrap_or_default();
    let common_blocks: std::collections::HashSet<String> = description.split("\n\n")
        .map(str::trim)
        .filter(|block| block.lines().filter(|line| !line.trim().is_empty()).count() >= 2
            && (epic_description.split("\n\n").any(|paragraph| paragraph.trim() == *block)
                || sibling_descriptions.iter().all(|description| {
                    description.split("\n\n").any(|paragraph| paragraph.trim() == *block)
                })))
        .map(str::to_string)
        .collect();
    let mut overlap = OpenTaskOverlap::default();
    for task in tasks {
        if matches!(task.status, TaskStatus::Closed | TaskStatus::Cancelled)
            || epic_id == Some(task.id.as_str())
            || (exclude_epics && task.task_type == TaskType::Epic)
        {
            continue;
        }
        // Siblings often repeat one mandatory safety/build block. Discount
        // multiline paragraphs shared by every open sibling or declared by the
        // epic, only when both briefs retain scope outside them. A block shared
        // by just a pair remains scope, as do identical full briefs and titles.
        let (candidate_scope, existing_scope) = if siblings.contains(&task.id) {
            let candidate_blocks: Vec<_> = description.split("\n\n").map(str::trim).collect();
            let existing_blocks: Vec<_> = task.description.split("\n\n").map(str::trim).collect();
            let candidate = candidate_blocks.into_iter()
                .filter(|block| !common_blocks.contains(*block)).collect::<Vec<_>>().join("\n\n");
            let existing = existing_blocks.into_iter()
                .filter(|block| !common_blocks.contains(*block)).collect::<Vec<_>>().join("\n\n");
            if !candidate.trim().is_empty() && !existing.trim().is_empty() {
                (candidate, existing)
            } else {
                (description.to_string(), task.description.clone())
            }
        } else {
            (description.to_string(), task.description.clone())
        };
        let Some((score, identifiers)) =
            task_similarity(title, &candidate_scope, &task.title, &existing_scope)
        else {
            continue;
        };
        let identical_scope = normalize_task_scope(&task.title) == normalize_task_scope(title)
            && normalize_task_scope(&task.description) == normalize_task_scope(description);
        let slot = if siblings.contains(&task.id) && !identical_scope {
            &mut overlap.sibling
        } else {
            &mut overlap.blocking
        };
        if slot.as_ref().is_none_or(|best| score > best.2) {
            *slot = Some((task.id, task.title, score, identifiers));
        }
    }
    Ok(overlap)
}

/// Describe an overlap in the shared warning format.
fn overlap_description(existing: &SimilarTask) -> (String, &'static str) {
    let (_, _, _, identifiers) = existing;
    let identifier_note = if identifiers.is_empty() {
        String::new()
    } else {
        format!("; overlapping identifiers: {}", identifiers.join(", "))
    };
    let overlap_subject = if identifiers.is_empty() {
        "title"
    } else {
        "task"
    };
    (identifier_note, overlap_subject)
}

fn recent_other_epic_planner(
    task_store: &dyn cas_store::TaskStore,
    epic_id: &str,
    creator: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<(String, chrono::DateTime<chrono::Utc>)>, String> {
    let recent = task_store
        .get_dependents(epic_id)
        .map_err(|error| error.to_string())?
        .into_iter()
        .filter(|dependency| dependency.dep_type == crate::types::DependencyType::ParentChild)
        .filter_map(|dependency| {
            let planner = dependency.created_by?;
            // Legacy transport tags contain no actor identity and cannot prove
            // that a different supervisor planned these children.
            (planner != "mcp"
                && planner != creator
                && dependency.created_at >= now - EPIC_PLANNING_RACE_WINDOW)
                .then_some((planner, dependency.created_at))
        })
        .max_by_key(|(_, created_at)| *created_at);
    Ok(recent)
}

/// cas-3e41 (GH #993): the recall query for a task: the content terms of its
/// title, labels and description, filtered by a shared stopword
/// floor so filler and harness words cannot carry a match. Labels come first
/// so a domain label such as `qa` is never cut by the term cap.
pub(crate) fn task_recall_query(title: &str, labels: &[String], description: &str) -> String {
    let mut terms: Vec<String> = Vec::new();
    for label in labels {
        let label = label.trim().to_ascii_lowercase();
        if !label.is_empty() && !terms.contains(&label) {
            terms.push(label);
        }
    }
    for term in recall_terms::content_terms(&format!("{title}\n{description}")) {
        if !terms.contains(&term) {
            terms.push(term);
        }
    }
    terms.join(" ")
}

/// Best-effort, response-only recall for write moments that establish work.
/// Uses the same unified BM25 index as `search`; failures deliberately add no
/// noise or friction to task creation/spawning.
impl CasCore {
    pub(crate) fn related_recall(&self, query: &str) -> Option<String> {
        self.related_recall_excluding(query, None)
    }

    /// [`Self::related_recall`] without one id, so a started epic never lists
    /// itself as its own prior context (cas-3e41).
    pub(crate) fn related_recall_excluding(
        &self,
        query: &str,
        exclude_id: Option<&str>,
    ) -> Option<String> {
        self.related_recall_context(query, exclude_id, true)
    }

    /// Durable start instructions retain matching context even if this session
    /// has already seen it. Only the response path claims session markers.
    fn related_recall_context(&self, query: &str, exclude_id: Option<&str>, dedupe: bool) -> Option<String> {
        use crate::hybrid_search::{DocType, SearchOptions};

        let query = query.trim();
        if query.is_empty() {
            return None;
        }
        let opts = SearchOptions {
            query: query.chars().take(600).collect(),
            limit: RELATED_RECALL_LIMIT * 3,
            // cas-3e41: standing rules (golden test data, brand voice)
            // are domain context too, not only memories and past epics.
            doc_types: vec![DocType::Entry, DocType::Rule, DocType::Task],
            ..Default::default()
        };
        let search = self.open_search_index().ok()?;
        let store = self.open_store().ok();
        let rules = self.open_rule_store().ok();
        let tasks = self.open_task_store().ok();
        let mut lines = Vec::new();
        let query_terms = recall_terms::content_terms(query);
        let session = self.get_registered_agent_id_read_only().ok().and_then(|id| {
            self.open_agent_store().ok()?.get(&id).ok().map(|agent| agent.cc_session_id.unwrap_or(id))
        }).or_else(|| std::env::var("CAS_SESSION_ID").ok())
            .or_else(|| crate::agent_id::read_session_for_mcp(&self.cas_root).ok()).unwrap_or_default();
        let relevant = |text: &str| {
            let terms = recall_terms::content_terms(text);
            // BM25 ranks even incidental single-word matches. Require two
            // content terms (or the complete query when it has one term).
            query_terms.iter().filter(|term| terms.contains(term)).count() >= query_terms.len().min(2).max(1)
        };
        let relevant_entry = |entry: &cas_types::Entry| {
            !entry.archived
                && relevant(&format!("{} {}", entry.title.as_deref().unwrap_or_default(), entry.content))
        };
        let recall = crate::memory_recall::MemoryRecall::open(&self.cas_root, None)
            .and_then(|view| {
                let accepted = view.accepted(Some(&opts.query), opts.limit, |entry| {
                    exclude_id != Some(entry.id.as_str()) && relevant_entry(entry)
                })?;
                Ok((view, accepted))
            })
            .ok();
        let accepted = recall.as_ref().map(|(_, entries)| entries.as_slice()).unwrap_or_default();
        let accepted_by_id: std::collections::HashMap<_, _> = accepted
            .iter()
            .map(|memory| (memory.entry.id.as_str(), &memory.entry))
            .collect();
        let legacy_entry = |id: &str| {
            let (view, _) = recall.as_ref()?;
            store.as_ref()?.get(id).ok().filter(|entry| !entry.archived && view.legacy_eligible(entry))
        };
        let eligible = |doc_type, id: &str| {
            exclude_id != Some(id)
                && (doc_type != DocType::Entry
                    || (!accepted_by_id.contains_key(id) && legacy_entry(id).is_some()))
        };
        let results = search.search_unified_with_eligibility(&opts, Some(&eligible)).ok()?;
        let mut indexed = results.iter().map(|hit| (hit.doc_type, hit.id.as_str()));
        let mut hits = Vec::with_capacity(accepted.len() + results.len());
        for memory in accepted {
            hits.push((DocType::Entry, memory.entry.id.as_str()));
            hits.extend(indexed.by_ref().take(1));
        }
        hits.extend(indexed);

        for (doc_type, id) in hits {
            if lines.len() == RELATED_RECALL_LIMIT {
                break;
            }
            let line = match doc_type {
                DocType::Entry => accepted_by_id
                    .get(id)
                    .copied()
                    .map(Cow::Borrowed)
                    .or_else(|| legacy_entry(id).map(Cow::Owned))
                    .filter(|entry| relevant_entry(entry))
                    .map(|entry| {
                        let title = entry.title.as_deref().unwrap_or("untitled memory");
                        format!(
                            "- Memory [{}]: {} — {}",
                            entry.id,
                            title,
                            entry.preview(140)
                        )
                    }),
                DocType::Rule => rules.as_ref().and_then(|rules| {
                    rules.get(id).ok().and_then(|rule| {
                        (relevant(&rule.content) && !matches!(
                            rule.status,
                            cas_types::RuleStatus::Stale | cas_types::RuleStatus::Retired
                        ))
                        .then(|| {
                            let first = rule.content.lines().next().unwrap_or_default();
                            format!("- Rule [{}]: {}", rule.id, truncate_str(first, 160))
                        })
                    })
                }),
                DocType::Task => tasks.as_ref().and_then(|tasks| {
                    tasks.get(id).ok().and_then(|task| {
                        (task.task_type == crate::types::TaskType::Epic && relevant(&format!("{} {}", task.title, task.description))).then(|| {
                            let detail = task.description.lines().next().unwrap_or_default();
                            format!(
                                "- Past epic [{}]: {} — {}",
                                task.id,
                                task.title,
                                truncate_str(detail, 140)
                            )
                        })
                    })
                }),
                _ => None,
            };
            if let Some(line) = line
                && lines.iter().map(String::len).sum::<usize>() + line.len()
                    <= RELATED_RECALL_CHAR_CAP
                && (!dedupe || crate::hooks::operation_lessons::claim_session_item(&self.cas_root, &session, id))
            {
                lines.push(line);
            }
        }
        (!lines.is_empty()).then(|| format!("\n\nRelated prior context:\n{}", lines.join("\n")))
    }
}

impl CasCore {
    /// One binding is inherited as a unit. A held/expired task is not active
    /// filing context, and multiple live tasks must agree before we default.
    fn active_task_create_binding(
        &self,
        task_store: &dyn cas_store::TaskStore,
        agent_id: &str,
    ) -> Result<Option<(String, Option<String>, Option<cas_types::WorkTarget>)>, McpError> {
        let agents = self.open_agent_store()?;
        let inspect_error = |error: cas_store::StoreError| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to inspect active task binding: {error}")),
            data: None,
        };
        let mut leases = agents.list_agent_leases(agent_id).map_err(inspect_error)?;
        leases.sort_by(|a, b| a.task_id.cmp(&b.task_id));
        let mut binding: Option<(String, Option<String>, Option<cas_types::WorkTarget>)> = None;
        for lease in leases.into_iter().filter(|lease| lease.is_valid()) {
            let task = match task_store.get(&lease.task_id) {
                Ok(task) => task,
                Err(cas_store::StoreError::TaskNotFound(_)) => continue,
                Err(error) => return Err(inspect_error(error)),
            };
            if task.status != TaskStatus::InProgress {
                continue;
            }
            let (epic, target) = if task.task_type == TaskType::Epic {
                // A Standard caller also leases the epic when starting a child.
                // Compare that lease using the same live lane a child inherits,
                // rather than the epic's own PR/base target.
                let target = super::repo_context::inherited_work_target_from_epic(&task);
                (Some(task.id.clone()), target)
            } else {
                let epic = task_store
                    .get_parent_epic(&task.id)
                    .map_err(inspect_error)?
                    .map(|t| t.id);
                (epic, task.deliverables.work_target)
            };
            if let Some((_, previous_epic, previous_target)) = &binding {
                if previous_epic != &epic || previous_target != &target {
                    return Err(McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(format!(
                            "Active tasks have different epic or target bindings. Retry {tool_prefix}task action=create with an explicit epic, target_repo or target_branch; epic=\"\" creates a standalone task.",
                            tool_prefix = crate::mcp::tools::core::guidance::caller_prefix(),
                        )),
                        data: None,
                    });
                }
            } else {
                binding = Some((task.id, epic, target));
            }
        }
        Ok(binding)
    }

    pub async fn cas_task_create(
        &self,
        Parameters(req): Parameters<TaskCreateRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.cas_task_create_with_delivery_mode(req, None, None, false, None)
            .await
    }

    /// cas-fd0a: only tests create with an explicit target since the
    /// integration-sweep task fan-out (`factory sweep_tasks`) was retired.
    #[cfg(test)]
    pub(crate) async fn cas_task_create_with_target(
        &self,
        req: TaskCreateRequest,
        target_repo: Option<&str>,
        target_branch: Option<&str>,
        confirm_warning: bool,
    ) -> Result<CallToolResult, McpError> {
        self.cas_task_create_with_delivery_mode(
            req,
            target_repo,
            target_branch,
            confirm_warning,
            None,
        )
        .await
    }

    // gate-audit[supervisor_override]: bypass G-130 The missing-demo waiver uses the same policy validator for attribution.
    // gate-audit[confirm_warning]: bypass G-147,G-148 Explicitly accepts a measured competing plan or duplicate create refusal.
    // gate-audit[override_grant]: selector Newly issued source-claim approval from G-133; final creation response retains its tag.
    pub(crate) async fn cas_task_create_with_delivery_mode(
        &self,
        req: TaskCreateRequest,
        target_repo: Option<&str>,
        target_branch: Option<&str>,
        confirm_warning: bool,
        delivery_mode: Option<&str>,
    ) -> Result<CallToolResult, McpError> {
        let review_dispatch_id = self.normalize_review_dispatch_id(req.review_dispatch_id.as_deref())?;
        self.ensure_review_assignee(review_dispatch_id.as_deref(), req.assignee.as_deref())?;
        if let Some(message) = [req.notes.as_deref(), req.reason.as_deref()]
            .into_iter()
            .flatten()
            .find_map(super::caller_note_marker_rejection)
        {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(message),
                data: None,
            });
        }
        let task_store = self.open_task_store()?;

        let task_type: TaskType = req.task_type.parse().unwrap_or(TaskType::Task);
        let labels: Vec<String> = req
            .labels
            .map(|l| {
                l.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        let supervisor_override = req.supervisor_override.unwrap_or(false);
        let door = req.door.as_deref().map(str::parse::<cas_types::TaskDoor>)
            .transpose().map_err(|error| McpError {
                code: ErrorCode::INVALID_PARAMS, message: Cow::from(error.to_string()), data: None,
            })?;
        let (risk, proof_targets) = crate::mcp::tools::types::parse_task_risk_declaration(
            req.risk.as_deref(),
            req.proof_targets.as_deref(),
        )
        .map_err(|message| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(message),
            data: None,
        })?;

        validate_demo_statement_requirement(
            task_type,
            &labels,
            req.demo_statement.as_deref(),
            supervisor_override,
            crate::harness_policy::is_supervisor_from_env(),
            &self.load_config().qa().user_facing_labels,
        )
        .map_err(|message| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(message),
            data: None,
        })?;

        let mut policy_override_tags = String::new();
        if supervisor_override {
            if validate_demo_statement_requirement(task_type, &labels, req.demo_statement.as_deref(),
                false, true, &self.load_config().qa().user_facing_labels).is_err()
            { policy_override_tags = crate::gates::override_tag("G-130", policy_override_tags); }
        }
        let status = TaskStatus::Open;
        let blocked_by_ids: Vec<String> = req
            .blocked_by
            .as_deref()
            .map(|blocked_by| {
                blocked_by
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let created_by = self.get_agent_id().ok();
        let active_binding = if task_type != TaskType::Epic
            && req.epic.is_none()
            && target_repo.is_none()
            && target_branch.is_none()
        {
            created_by
                .as_deref()
                .map(|agent| self.active_task_create_binding(task_store.as_ref(), agent))
                .transpose()?
                .flatten()
        } else {
            None
        };
        let epic_id = req
            .epic
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                active_binding
                    .as_ref()
                    .and_then(|(_, epic, _)| epic.clone())
            });
        let id = task_store.generate_id().map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to generate ID: {e}")),
            data: None,
        })?;

        // Set when the new task overlaps a sibling under its own epic; shown
        // in the create receipt, never a reason to refuse the write.
        let mut sibling_warning = String::new();

        // A recent sibling plan is a strong signal that another supervisor is
        // decomposing the same epic. Refuse the write until the caller makes a
        // conscious override; no task row or dependency is created on this path.
        if !confirm_warning {
            let mut blocking_warnings = Vec::new();
            if task_type == TaskType::Epic {
                let warning = epic_overlap::warning(
                    self, task_store.as_ref(), &req.title,
                    req.description.as_deref().unwrap_or_default(),
                ).await.map_err(|message| McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(message), data: None,
                })?;
                if let Some(message) = warning {
                    blocking_warnings.push(message);
                }
            }
            if let (Some(epic), Some(creator)) =
                (epic_id.as_deref(), created_by.as_deref())
            {
                if let Some((other_creator, planned_at)) = recent_other_epic_planner(
                    task_store.as_ref(),
                    epic,
                    creator,
                    chrono::Utc::now(),
                )
                .map_err(|error| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!("Failed to inspect recent epic planning: {error}")),
                    data: None,
                })? {
                    // gate[G-147 create]: Concurrent epic-planning admission
                    return Err(McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(crate::gates::tag("G-147",format!(
                            "PLANNING RACE WARNING: supervisor {other_creator} created children under epic {epic} at {planned_at}. \
                             Review that plan before adding another child; if this is intentional, retry with confirm_warning=true."
                        ))),
                        data: None,
                    });
                }
            }

            // Epic admission owns epic-to-epic comparisons. Keep checking
            // features, tasks and bugs for every create, including epics.
            let overlap = open_task_similarity(
                task_store.as_ref(),
                &req.title,
                req.description.as_deref().unwrap_or_default(),
                epic_id.as_deref(),
                task_type == TaskType::Epic,
            )
            .map_err(|error| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to inspect open task overlap: {error}")),
                data: None,
            })?;
            if let Some(existing) = &overlap.sibling {
                let (existing_id, existing_title, score, _) = existing;
                let (identifier_note, overlap_subject) = overlap_description(existing);
                sibling_warning = format!(
                    "\n\n⚠️ SIBLING OVERLAP: {existing_id} ({existing_title:?}), under the same epic, \
                     overlaps this {overlap_subject} at {:.0}%{identifier_note}. Created anyway; check \
                     the two do not duplicate each other's scope.",
                    score * 100.0,
                );
            }
            if let Some(existing) = &overlap.blocking {
                let (existing_id, existing_title, score, _) = existing;
                let (identifier_note, overlap_subject) = overlap_description(existing);
                blocking_warnings.push(format!(
                    "DUPLICATE TASK WARNING: open task {existing_id} ({existing_title:?}) overlaps this {overlap_subject} \
                     at {:.0}%{identifier_note}. Review or reuse it; if this is intentional, retry with confirm_warning=true.",
                    score * 100.0,
                ));
            }
            if !blocking_warnings.is_empty() {
                return Err(McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    // gate[G-148 create]: Duplicate task or epic admission
                    message: Cow::from(crate::gates::tag("G-148",blocking_warnings.join("\n\n"))),
                    data: None,
                });
            }
        }

        // Measurement only: a confirmation never adds a new failure path.
        if confirm_warning {
            if let (Some(epic),Some(creator))=(epic_id.as_deref(),created_by.as_deref())
                && matches!(recent_other_epic_planner(task_store.as_ref(),epic,creator,chrono::Utc::now()),Ok(Some(_)))
            {policy_override_tags=crate::gates::override_tag("G-147",policy_override_tags);}
            let epic_overlap=task_type==TaskType::Epic && matches!(epic_overlap::warning(self,task_store.as_ref(),&req.title,
                req.description.as_deref().unwrap_or_default()).await,Ok(Some(_)));
            let duplicate=matches!(open_task_similarity(task_store.as_ref(),&req.title,req.description.as_deref().unwrap_or_default(),
                epic_id.as_deref(),task_type==TaskType::Epic),Ok(overlap) if overlap.blocking.is_some());
            if epic_overlap||duplicate{policy_override_tags=crate::gates::override_tag("G-148",policy_override_tags);}
        }

        validate_parent_blockers(epic_id.as_deref(), &blocked_by_ids)?;

        let execution_note =
            crate::mcp::tools::types::validate_execution_note(req.execution_note.as_deref())
                .map_err(|msg| McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(msg),
                    data: None,
                })?;

        // Absent/empty depth defaults to Deep (full rigor); an invalid value
        // is rejected with a clear error.
        let depth = crate::mcp::tools::types::validate_depth(req.depth.as_deref())
            .map_err(|msg| McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(msg),
                data: None,
            })?
            .unwrap_or_default();
        let requested_delivery_mode =
            crate::mcp::tools::types::validate_delivery_mode(delivery_mode).map_err(|msg| {
                McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(msg),
                    data: None,
                }
            })?;
        let declared_work_target =
            super::repo_context::declare_work_target(&self.cas_root, target_repo, target_branch)
                .map_err(|message| McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(message),
                    data: None,
                })?;
        // A child created under an epic follows that epic's live delivery lane
        // unless the caller explicitly selected a branch. A repository-only
        // declaration carries the resolver's default branch and still inherits
        // the lane (GH #625). A supplied branch is task-owned authority, even
        // when it equals the epic's base (GH #2210).
        let mut inherited_default_note = None;
        let mut inherited_delivery_mode = None;
        let mut work_target_pinned = false;
        let inherited_from_epic = epic_id
            .as_deref()
            .map(|epic_id| {
                task_store.get(epic_id).map_err(|error| McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(format!("Epic not found: {error}")),
                    data: None,
                })
            })
            .transpose()?
            .filter(|epic| epic.task_type == TaskType::Epic)
            .and_then(|epic| {
                inherited_delivery_mode = Some(epic.delivery_mode);
                let inherited = super::repo_context::inherited_work_target_from_epic(&epic)?;
                // An explicit selection of the live lane still follows lane
                // renames, matching ordinary task updates. Off-lane choices
                // must survive the shared show/start/merge default resolver.
                work_target_pinned = target_branch.is_some()
                    && declared_work_target.as_ref().is_some_and(|target| target != &inherited);
                let matches_epic_default = target_branch.is_none()
                    && declared_work_target.as_ref().is_some_and(|target| {
                        target.repo_selector == inherited.repo_selector
                    });
                // An explicitly different repository binding is task-owned
                // authority even if its branch was omitted.
                if declared_work_target.is_none() || matches_epic_default {
                    if matches_epic_default {
                        inherited_default_note = Some(format!(
                            "decision: child WorkTarget matched parent epic {}'s default target; inherited live delivery lane {}.",
                            epic.id, inherited.target_branch
                        ));
                    }
                    Some(inherited)
                } else {
                    None
                }
            });
        let (work_target, default_target_warning) = if let Some((_, _, target)) = &active_binding {
            // Preserve the active task's exact binding, even when its target
            // differs from the parent epic's current lane (or is absent).
            (target.clone(), None)
        } else if let Some(target) = inherited_from_epic.or(declared_work_target) {
            (Some(target), None)
        } else if task_type == TaskType::Epic {
            // The branch created below is the epic's canonical WorkTarget.
            // A standalone trunk default here would persist `main` first and
            // prevent that branch from replacing it (cas-70ec).
            (None, None)
        } else {
            super::repo_context::standalone_work_target(&self.cas_root).map_err(|message| {
                McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(message),
                    data: None,
                }
            })?
        };
        let in_factory = std::env::var("CAS_FACTORY_MODE").is_ok()
            || std::env::var("CAS_FACTORY_SESSION").is_ok();
        // GH #2507: a factory task naming no mode, in a repository with no
        // `origin`, takes the local route instead of an impossible push.
        let remote_less_default = (in_factory
            && requested_delivery_mode.is_none()
            && inherited_delivery_mode.is_none())
        .then(|| super::repo_context::remote_less_delivery_default(&self.cas_root, target_repo))
        .flatten();
        let delivery_mode = requested_delivery_mode
            .or(inherited_delivery_mode)
            .or(remote_less_default)
            .unwrap_or_default();

        let mut task_notes = req.notes.unwrap_or_default();
        if let Some(note) = inherited_default_note {
            if !task_notes.is_empty() {
                task_notes.push('\n');
            }
            task_notes.push_str(&note);
        }
        if remote_less_default.is_some() {
            if !task_notes.is_empty() {
                task_notes.push('\n');
            }
            task_notes.push_str(
                "decision: delivery_mode defaulted to local_merge because the target repository has no origin remote; the worker commits locally and the supervisor merges. Pass delivery_mode=push_branch after adding an origin to publish instead.",
            );
        }

        let now = chrono::Utc::now();
        // cas-9fff: in factory mode, stamp the creating agent as
        // epic_verification_owner on new epics so director completion
        // notifications route to the owning session (not every concurrent
        // supervisor). Fail closed when identity cannot be resolved —
        // silent None would disable both routing and the close guard.
        // Outside factory mode leave unset (legacy solo flow).
        let epic_verification_owner = if task_type == TaskType::Epic && in_factory {
            match resolve_factory_epic_owner(
                self.get_agent_id().ok(),
                std::env::var("CAS_AGENT_NAME").ok(),
                std::env::var("CAS_SESSION_ID").ok(),
            ) {
                Ok(owner) => Some(owner),
                Err(msg) => {
                    return Err(McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(msg),
                        data: None,
                    });
                }
            }
        } else {
            None
        };
        // cas-dd56: a task that names its issue in the title records it as
        // external_ref, so issue reconciliation can tell when the fix has
        // shipped. A no-code task's external_ref is its proof artifact, so it
        // only gets the hint.
        let issue_hint = crate::issue_reconcile::external_ref_hint(
            &req.title,
            req.description.as_deref().unwrap_or(""),
            req.external_ref.as_deref(),
            crate::github_issue_attach::default_repo_for(&self.cas_root).as_deref(),
        );
        let issue_hint = match issue_hint {
            crate::issue_reconcile::ExternalRefHint::Set { issue, .. }
                if execution_note.as_deref() == Some("no-code") =>
            {
                crate::issue_reconcile::ExternalRefHint::Suggest { issues: vec![issue] }
            }
            hint => hint,
        };
        let external_ref = match &issue_hint {
            crate::issue_reconcile::ExternalRefHint::Set { url, .. } => Some(url.clone()),
            _ => req.external_ref,
        };
        let issue_hint_note = crate::issue_reconcile::external_ref_hint_note(&issue_hint);
        let source_admission = if execution_note.as_deref() == Some("no-code") {
            super::source_claim::SourceAdmission::default()
        } else {
            self.task_source_admission(external_ref.as_deref(), &id,
                supervisor_override.then_some(req.reason.as_deref().unwrap_or(""))).await?
        };
        if source_admission.override_grant.is_some() { task_notes.push_str(&source_admission.notice); }
        let mut task = Task {
            id: id.clone(),
            scope: crate::types::Scope::Project, // MCP tasks are project-scoped
            origin_project: crate::cloud::resolve_canonical_id(&self.cas_root),
            title: req.title,
            description: req.description.unwrap_or_default(),
            design: req.design.unwrap_or_default(),
            acceptance_criteria: req.acceptance_criteria.unwrap_or_default(),
            demo_statement: req.demo_statement.unwrap_or_default(),
            execution_note,
            notes: task_notes,
            status,
            priority: Priority(req.priority.min(4) as i32),
            task_type,
            risk,
            door,
            review_dispatch_id,
            proof_targets,
            assignee: req.assignee,
            labels,
            created_at: now,
            updated_at: now,
            closed_at: None,
            close_reason: None,
            terminal_outcome: None,
            external_ref,
            content_hash: None,
            branch: None,
            deliverables: crate::types::TaskDeliverables {
                work_target,
                work_target_pinned,
                source_claim_override: source_admission.override_grant.clone(),
                ..Default::default()
            },
            team_id: None,
            worktree_id: None,
            pending_verification: false,
            pending_worktree_merge: false,
            epic_verification_owner,
            share: None,
            depth,
            delivery_mode,
        };

        // Validate before the atomic create or assignment enqueue: refusing
        // the whole create leaves neither a task nor a misleading worker prompt.
        let mut assignee_warnings = Vec::new();
        if !source_admission.notice.is_empty() { assignee_warnings.push(source_admission.notice.clone()); }
        let mut assignee_override_audit = None;
        task.assignee = task.assignee.as_deref()
            .and_then(super::update::normalize_assignee_update_value)
            .map(|assignee| {
                self.validate_task_assignee(
                    task_store.as_ref(),
                    &task,
                    &assignee,
                    task.status,
                    false,
                    None,
                    &mut assignee_override_audit,
                    &mut assignee_warnings,
                )
            })
            .transpose()
            .map_err(|message| McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(format!("Task not created: {message}")),
                data: None,
            })?;
        let assignee_receipt = task.assignee.as_deref()
            .map(|assignee| format!("\nAssignee: {assignee}"))
            .unwrap_or_default();
        let assignee_receipt = if assignee_warnings.is_empty() {
            assignee_receipt
        } else {
            format!("{assignee_receipt}\n{}", assignee_warnings.join("\n"))
        };

        let requested_priority = task.priority;
        crate::finding_triage::apply(&self.cas_root, &mut task);
        let assignee_receipt = match crate::finding_triage::priority_not_applied(
            &task.labels, requested_priority, task.priority, requested_priority,
        ) {
            Some(notice) if requested_priority != Priority::MEDIUM => format!("{assignee_receipt}\n{notice}"),
            _ => assignee_receipt,
        };
        let predicted = qa_impact::predicted(self, &task);
        if !task.notes.is_empty() { task.notes.push_str("\n\n"); }
        task.notes.push_str(&qa_impact::prediction_note(&predicted));

        // Associate the creation event and dependency metadata with the
        // current session for the durable task audit trail.
        task_store
            .create_atomic(
                &task,
                &blocked_by_ids,
                epic_id.as_deref(),
                created_by.as_deref().or(Some("mcp")),
            )
            .map_err(|e| {
                let is_invalid_epic = match &e {
                    cas_store::StoreError::TaskNotFound(missing_id) => {
                        epic_id.as_deref() == Some(missing_id.as_str())
                    }
                    cas_store::StoreError::Parse(msg) => {
                        msg.starts_with("Task ") && msg.contains(" is not an epic")
                    }
                    _ => false,
                };
                let (code, message) = if is_invalid_epic {
                    let msg = match &e {
                        cas_store::StoreError::TaskNotFound(missing_id) => {
                            format!("Epic not found: {missing_id}")
                        }
                        _ => e.to_string(),
                    };
                    (ErrorCode::INVALID_PARAMS, msg)
                } else {
                    (
                        ErrorCode::INTERNAL_ERROR,
                        format!("Failed to create task: {e}"),
                    )
                };
                McpError {
                    code,
                    message: Cow::from(message),
                    data: None,
                }
            })?;

        crate::epic_design_review::observe(&self.cas_root, &id)
            .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR,
                format!("Task created, but epic design review trigger could not be evaluated: {error}")))?;
        crate::mcp::tools::service::mutation_receipt::task_committed(&id);
        let triage_notice = if task.assignee.is_some() {
            crate::finding_triage::staffing_notice(&self.cas_root, std::slice::from_ref(&task.id))
        } else { String::new() };
        let mut assignment_warning = match crate::task_assignment::enqueue(&self.cas_root, &task) {
            Ok(_) => String::new(),
            Err(error) => format!("\nAssignment persisted but dispatch could not be queued: {error}. Send the worker a coordination message."),
        };

        if task.assignee.is_some() {
            assignment_warning.push_str(&epic_lane::assignment_branch_note(&self.cas_root, task_store.as_ref(), &task));
            assignment_warning.push_str(&epic_lane::published_release_note(&self.cas_root, task_store.as_ref(), &task));
        }

        // Recall before indexing this task so an epic cannot surface itself as
        // "prior context" and turn an otherwise clean create receipt noisy.
        // cas-3e41 (GH #993): every task create, not only an epic, pushes the
        // domain-matched rules and memories back to the creating supervisor.
        // cas-1630: a follow-up citing commits its epic's branch lacks.
        let cited_commit_warning = epic_id
            .as_deref()
            .and_then(|epic| {
                let store = self.open_task_store().ok()?;
                let epic = store.get(epic).ok()?;
                let repo = self.cas_root.parent()?.to_path_buf();
                let text = format!(
                    "{}\n{}\n{}",
                    task.title,
                    task.description,
                    task.acceptance_criteria
                );
                Some(epic_lane::cited_commit_warning(&repo, store.as_ref(), &epic, &text))
            })
            .unwrap_or_default();
        let related_context = sibling_warning
            + &cited_commit_warning
            + &self
                .related_recall(&task_recall_query(
                    &task.title,
                    &task.labels,
                    &task.description,
                ))
                .unwrap_or_default()
            + default_target_warning.as_deref().unwrap_or_default()
            + &crate::task_assignment::test_policy_note(&task.acceptance_criteria)
            + &crate::task_assignment::acceptance_proof_warning(&task.acceptance_criteria)
            + &issue_hint_note;

        if let Ok(search) = self.open_search_index() {
            let _ = search.index_task(&task);
        }

        // GH #1216 (cas-cf8e0): an explicit `epic/` target_branch is the
        // epic's lane. Record it as epic.branch, which children and
        // worktree_merge follow, and create no auto lane.
        let new_epic_without_branch = task.task_type == crate::types::TaskType::Epic
            && task.branch.as_deref().unwrap_or("").is_empty();
        let adopted_lane = new_epic_without_branch
            .then(|| epic_lane::adopted_epic_lane(target_branch))
            .flatten()
            .zip(task.deliverables.work_target.as_ref());
        let branch_info = if let Some((lane, target)) = adopted_lane {
            let context = super::repo_context::resolve_repo_context(&self.cas_root, target)
                .map_err(|message| McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(message),
                    data: None,
                })?;
            let (receipt, origin) = epic_lane::ensure_adopted_lane(&context.repo_root, lane);
            let task_store = self.open_task_store()?;
            if let Ok(mut updated_task) = task_store.get(&id) {
                updated_task.branch = Some(lane.to_string());
                updated_task.deliverables.epic_branch_origin = origin;
                let _ = task_store.update(&updated_task);
            }
            Some(receipt)
        } else if new_epic_without_branch {
            // Auto-create epic branch for all other epic creates (regardless of
            // start flag). Epics get a branch (not a worktree); workers get
            // worktrees when spawned.
            use crate::worktree::GitOperations;

            let declared_context = match task.deliverables.work_target.as_ref() {
                Some(target) => Some(
                    super::repo_context::resolve_repo_context(&self.cas_root, target).map_err(
                        |message| McpError {
                            code: ErrorCode::INVALID_PARAMS,
                            message: Cow::from(message),
                            data: None,
                        },
                    )?,
                ),
                None => None,
            };
            let project_root = declared_context
                .as_ref()
                .map(|context| context.repo_root.as_path())
                .unwrap_or_else(|| self.cas_root.parent().unwrap_or(&self.cas_root));

            // Try to create epic branch using git operations directly
            // This works regardless of whether worktrees are enabled
            if GitOperations::is_git_available() {
                if let Ok(git_ops) =
                    GitOperations::detect_repo_root(project_root).map(GitOperations::new)
                {
                    let branch_name = crate::mcp::tools::epic_branch_name(&task.title, &id);
                    // Base epic branches on the configured trunk, never on
                    // the caller's incidental HEAD (cas-dc28).
                    let trunk = declared_context
                        .as_ref()
                        .map(|context| context.target_branch.clone())
                        .unwrap_or_else(|| git_ops.detect_default_branch());
                    // The supervisor checkout normally never checks out its
                    // delivery branch. Resolve the fetched tracking ref before
                    // cutting the epic so its stale local copy cannot backdate
                    // every worker that later inherits this branch.
                    let resolved = match git_ops.resolve_fresh_base(&trunk) {
                        Ok(resolved) => resolved,
                        Err(error) => {
                            eprintln!(
                                "Warning: Failed to resolve a fresh epic base '{trunk}': {error}"
                            );
                            return Ok(Self::success(format!(
                                "Created task: {} - {} (P{}){}{}{}{}",
                                id,
                                task.title,
                                task.priority.0,
                                assignee_receipt,
                                related_context,
                                no_code_external_ref_guidance(&task),
                                assignment_warning + &triage_notice,
                            )));
                        }
                    };
                    // cas-a85e (GH #99): trunk stays the default anchor, but a
                    // checkout sitting on the PREVIOUS epic branch must not
                    // silently strand that epic's commits — base from it, or
                    // say plainly what was left out.
                    let base_choice = git_ops.resolve_epic_base(&resolved.branch_ref);
                    let base_ref = base_choice.base_ref.clone();
                    let base_sha = if base_choice.used_head {
                        git_ops.ref_sha(&base_ref).unwrap_or_default()
                    } else {
                        resolved.sha.clone()
                    };
                    // cas-1630: an epic created blocked_by an open epic is its
                    // successor. Cut it from the predecessor's fresh tip, so
                    // follow-ups on that unreleased code can start; its
                    // delivery target is unchanged.
                    let predecessor = self
                        .open_task_store()
                        .ok()
                        .and_then(|store| epic_lane::open_predecessor_epic(store.as_ref(), &blocked_by_ids))
                        .and_then(|(id, branch)| {
                            // resolve_fresh_base reports success with an empty
                            // SHA for a branch that exists neither locally nor
                            // on origin (another repo, or deleted). Stack only
                            // on a tip that resolves to a commit here, falling
                            // back to a local-only lane, else to trunk.
                            let resolves = |sha: &str| {
                                !sha.is_empty()
                                    && git_ops.ref_sha(&format!("{sha}^{{commit}}")).is_ok()
                            };
                            match git_ops.resolve_fresh_base(&branch) {
                                Ok(fresh) if resolves(&fresh.sha) => {
                                    Some((id, branch, fresh.branch_ref, fresh.sha))
                                }
                                _ => git_ops
                                    .ref_sha(&branch)
                                    .ok()
                                    .filter(|sha| resolves(sha))
                                    .map(|sha| (id, branch.clone(), branch, sha)),
                            }
                        });
                    let (base_ref, base_sha) = match &predecessor {
                        Some((_, _, predecessor_ref, sha)) => (predecessor_ref.clone(), sha.clone()),
                        None => (base_ref, base_sha),
                    };
                    let sha_preview = &base_sha[..base_sha.len().min(8)];
                    match git_ops.create_branch_from(&branch_name, &base_sha) {
                        Ok(created) => {
                            // Update epic with branch info (no worktree)
                            let task_store = self.open_task_store()?;
                            if let Ok(mut updated_task) = task_store.get(&id) {
                                if updated_task.branch.as_deref().unwrap_or("").is_empty() {
                                    updated_task.branch = Some(branch_name.clone());
                                    updated_task.deliverables.epic_branch_origin = epic_lane::branch_origin(&branch_name);
                                }
                                // A newly-created epic owns its coordination
                                // branch. Persist that same canonical ref as
                                // its WorkTarget so child creation, spawn, and
                                // close all consume recorded authority rather
                                // than re-slugging the title later.
                                if updated_task.deliverables.work_target.is_none()
                                    && let Some(repo) = project_root.to_str()
                                {
                                    match super::repo_context::declare_work_target(
                                        &self.cas_root,
                                        Some(repo),
                                        Some(&branch_name),
                                    ) {
                                        Ok(target) => {
                                            updated_task.deliverables.work_target = target;
                                        }
                                        Err(error) => {
                                            eprintln!(
                                                "[Cassy] Warning: Failed to persist epic WorkTarget for {branch_name}: {error}"
                                            );
                                        }
                                    }
                                }
                                let _ = task_store.update(&updated_task);
                            }

                            // Push to origin only when explicitly enabled
                            let push_enabled = std::env::var("CAS_PUSH_EPIC_BRANCH")
                                .map(|v| {
                                    let v = v.to_ascii_lowercase();
                                    v == "1" || v == "true" || v == "on"
                                })
                                .unwrap_or(false);
                            let push_state = if !push_enabled {
                                "Push state: local-only (CAS_PUSH_EPIC_BRANCH is disabled); it will be published on first focus or spawn."
                                    .to_string()
                            } else if created {
                                match git_ops.push_branch(&branch_name) {
                                    Ok(()) => {
                                        format!("Push state: published {branch_name} to origin.")
                                    }
                                    Err(error) => format!(
                                        "Push state: local-only; publishing {branch_name} to origin failed: {error}."
                                    ),
                                }
                            } else {
                                format!(
                                    "Push state: local branch {branch_name} already existed; publication will be checked on first focus or spawn."
                                )
                            };

                            let divergence = match &predecessor {
                                Some((id, branch, _, _)) => format!(
                                    "\n   STACKED ON PREDECESSOR: {id} ({branch}) is open, so this epic starts from its tip. Merge {branch} into {branch_name} again until {id} lands on '{trunk}'."
                                ),
                                None => base_choice
                                    .notice
                                    .as_deref()
                                    .map(|notice| format!("\n   {notice}"))
                                    .unwrap_or_default(),
                            };
                            let freshness = (predecessor.is_none()
                                && !base_choice.used_head
                                && resolved.behind_count > 0)
                                .then(|| {
                                    if resolved.used_remote {
                                        format!(
                                            "\n   BASE REFRESHED: local '{trunk}' was {} commit(s) behind; used '{}' @ {sha_preview}.",
                                            resolved.behind_count, resolved.branch_ref
                                        )
                                    } else {
                                        format!(
                                            "\n   BASE REF DIVERGED: local '{trunk}' has {} local-only and {} remote-only commit(s); used local '{base_ref}' @ {sha_preview}.",
                                            resolved.ahead_count, resolved.behind_count
                                        )
                                    }
                                })
                                .unwrap_or_default();
                            let explicit_base =
                                epic_lane::explicit_base_note(target_branch, &branch_name);
                            Some(format!(
                                "\n\n🌿 Epic branch created: {branch_name}\n   Base: '{base_ref}' @ {sha_preview}. Workers will branch from this when spawned.\n   {push_state}{freshness}{divergence}{explicit_base}"
                            ))
                        }
                        Err(e) => {
                            // Log but continue - branch creation is optional enhancement
                            eprintln!("Warning: Failed to create epic branch: {e}");
                            None
                        }
                    }
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        let inherited_receipt = active_binding
            .as_ref()
            .map(|(source, epic, target)| {
                let mut receipt = format!(
                    "\nInherited epic: {} (active task {source})",
                    epic.as_deref().unwrap_or("(standalone)")
                );
                if let Some(target) = target {
                    receipt.push_str(&format!(
                        "\n  Repository: {}\n  Branch: {}",
                        target.repo_selector, target.target_branch
                    ));
                } else {
                    receipt.push_str("\n  Work target: (unbound)");
                }
                receipt
            })
            .unwrap_or_default();
        crate::quality_ledger::bug_labelled(
            &self.cas_root,
            &id,
            &task.title,
            task.task_type,
            &task.labels,
            None,
        );
        crate::quality_ledger::rendered_escape(&self.cas_root, &task);
        crate::quality_ledger::bug_filed(
            &self.cas_root,
            &id,
            &task.title,
            task.task_type,
            task.priority.0,
            task.created_at,
        );
        Ok(Self::success(format!(
            "Created task: {} - {} (P{}){}{}{}{}{}{}",
            id,
            task.title,
            task.priority.0,
            inherited_receipt,
            assignee_receipt,
            branch_info.unwrap_or_default() + &related_context,
            no_code_external_ref_guidance(&task),
            assignment_warning,
            policy_override_tags,
        ) + &crate::factory_build_routing::platform_prefix_warning(&task.title, &task.risk)
            .map(|warning| format!("\n\n{warning}"))
            .unwrap_or_default()))
    }

    /// List ready tasks
    pub async fn cas_task_ready(
        &self,
        Parameters(req): Parameters<TaskReadyBlockedRequest>,
    ) -> Result<CallToolResult, McpError> {
        if let Some(hold) = cas_store::project_hold::notice(&self.cas_root) {
            return Ok(Self::success(hold));
        }
        let task_store = self.open_task_store()?;

        let (mut tasks, mut needs_target) = super::list_ready_tasks(&self.cas_root, task_store.as_ref())
            .map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to list ready tasks: {e}")),
                data: None,
            })?;
        if let Some(ref epic_id) = req.epic {
            let subtask_ids = task_store
                .get_subtasks(epic_id)
                .map_err(|e| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!("Failed to get subtasks for epic {epic_id}: {e}")),
                    data: None,
                })?
                .into_iter()
                .map(|task| task.id)
                .collect::<std::collections::HashSet<_>>();
            tasks.retain(|task| subtask_ids.contains(&task.id));
            needs_target.retain(|(task, _)| subtask_ids.contains(&task.id));
        }

        for task in &mut tasks { crate::finding_triage::apply(&self.cas_root, task); }

        let project_scope = super::ProjectScope::current(&self.cas_root);
        let hidden_foreign = if req.include_foreign {
            0
        } else {
            tasks
                .iter()
                .filter(|task| !project_scope.shows(task))
                .count()
        };
        if !req.include_foreign {
            tasks.retain(|task| project_scope.shows(task));
            needs_target.retain(|(task, _)| project_scope.shows(task));
        }
        let needs_target_footer = needs_target_footer(&needs_target);

        // Apply sorting. cas-06f9 (GH #104): unspecified means priority order
        // here, not creation order — this is the "what should I pick up next"
        // surface, and incidental ordering combined with the cap below is what
        // buried thirteen ready P0s behind P2/P3 follow-ups.
        let sort_opts = crate::mcp::tools::ready_blocked_sort_options(
            req.sort.as_deref(),
            req.sort_order.as_deref(),
        );
        sort_tasks(&mut tasks, &sort_opts);

        if tasks.is_empty() {
            let msg = if req.epic.is_some() {
                "No ready tasks in this epic"
            } else {
                "No ready tasks"
            };
            let mut output = msg.to_string();
            output.push_str(&needs_target_footer);
            if let Some(footer) = super::foreign_tasks_hidden_footer(hidden_foreign) {
                output.push_str("\n");
                output.push_str(&footer);
            }
            return Ok(Self::success(output));
        }

        // cas-06f9 (GH #104): the cap stays (an unbounded dump is its own
        // problem) but it is no longer silent — the header carries the true
        // total and the footer says how to see the rest. "Ready tasks (10)"
        // read as a drained queue when 30 were waiting.
        let limit = req.limit.unwrap_or(10);
        let total = tasks.len();
        let shown = total.min(limit);
        let mut output =
            crate::mcp::tools::truncated_list_header("Ready tasks", total, shown, &sort_opts);
        for task in tasks.iter().take(limit) {
            let open_blocker_ids = super::open_blocker_ids(task_store.as_ref(), &task.id)?;
            let blocker_warning = if open_blocker_ids.is_empty() {
                String::new()
            } else {
                format!(
                    " ⚠️ open blockers: {}",
                    open_blocker_ids.join(", ")
                )
            };
            output.push_str(&format!(
                "- [{}] P{} {} - {}{}\n",
                task.id, task.priority.0, task.task_type, task.title, blocker_warning
            ));
        }
        output.push_str(&crate::mcp::tools::truncated_list_footer(total, shown));
        output.push_str(&needs_target_footer);
        if let Some(footer) = super::foreign_tasks_hidden_footer(hidden_foreign) {
            output.push_str("\n");
            output.push_str(&footer);
        }

        Ok(Self::success(output))
    }

    /// Start a task
    pub async fn cas_task_start(
        &self,
        Parameters(req): Parameters<IdRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.cas_task_start_with_options(Parameters(TaskStartRequest {
            id: req.id,
            brief: None,
            force: None,
        }))
        .await
    }

    /// Start a task with optional context-affordable output.
    pub async fn cas_task_start_with_options(
        &self,
        Parameters(req): Parameters<TaskStartRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.start_task_and_refresh_worker_launch(req, None).await
    }

    pub(crate) async fn task_start_for_queue(
        &self, req: TaskStartRequest, principal: crate::worker_task_queue::QueueStartPrincipal<'_>,
    ) -> Result<CallToolResult, McpError> {
        self.start_task_and_refresh_worker_launch(req, Some(principal)).await
    }

    async fn start_task_and_refresh_worker_launch(
        &self, req: TaskStartRequest, principal: Option<crate::worker_task_queue::QueueStartPrincipal<'_>>,
    ) -> Result<CallToolResult, McpError> {
        let worker = principal.as_ref().map(|principal| principal.agent().clone());
        let task_id = req.id.clone();
        let mut result = self.start_task_with_principal(req, principal).await?;
        let worker = match worker {
            Some(worker) => Some(worker),
            None => self.get_agent_id().ok().and_then(|id| self.open_agent_store().ok()?.get(&id).ok()),
        };
        if result.is_error != Some(true)
            && let Some(worker) = worker
            && let Some(text) = crate::worker_sandbox_profile::refresh_worker_launch(&self.cas_root, &worker, &task_id)
        {
            result.content.push(rmcp::model::ContentBlock::text(text));
        }
        Ok(result)
    }

    // gate-audit[force]: bypass G-15 Starts despite an actual peer claim; peer_notes carries the successful tag.
    async fn start_task_with_principal(
        &self, req: TaskStartRequest, mut principal: Option<crate::worker_task_queue::QueueStartPrincipal<'_>>,
    ) -> Result<CallToolResult, McpError> {
        let mut queued_start = principal.is_some();
        let agent_id = match principal.as_ref() {
            Some(principal) => principal.agent().id.clone(),
            None => self.get_agent_id()?,
        };
        let agents = self.open_agent_store()?;
        let worker = agents.get(&agent_id).ok().filter(|a| a.role == cas_types::AgentRole::Worker);
        let load_worker_queue = || worker.as_ref().filter(|a| a.factory_session.is_some())
            .map(|worker| cas_store::worker_task_queue_store::SqliteWorkerTaskQueueStore::open(&self.cas_root)
                .and_then(|queues| queues.get(worker.factory_session.as_deref().unwrap_or_default(), &worker.name)))
            .transpose().map_err(|e| Self::error(ErrorCode::INTERNAL_ERROR, e.to_string()));
        let mut worker_queue = load_worker_queue()?;
        let queue_enabled = worker_queue.as_ref().is_some_and(|queue|
            queue.current_task.is_some() || queue.starting || !queue.pending.is_empty());
        let _start_lock = if queued_start { None } else {
            match worker.as_ref().filter(|a| a.factory_session.is_some()) {
                Some(worker) if queue_enabled => Some(crate::worker_task_queue::worker_lock(
                    &self.cas_root, worker, "start")?),
                Some(worker) => Some(crate::worker_task_queue::wait_for_worker_start(
                    &self.cas_root, worker).await?),
                None => None,
            }
        };
        // Even a plain start fences first queue configuration/refill. Re-read
        // after waiting so any queue configured before us is observed.
        if _start_lock.is_some() {
            worker_queue = load_worker_queue()?;
        }
        let queue_enabled = worker_queue.as_ref().is_some_and(|queue|
            queue.current_task.is_some() || queue.starting || !queue.pending.is_empty());
        // gate[G-09 start]: Queued-start consistency (fresh context, snapshot changed, declared target)
        if let (Some(queue), Some(worker)) = (worker_queue.as_ref(), worker.as_ref())
            && queue.current_task.as_deref() == Some(req.id.as_str())
            && queue.context_reset_from.as_deref() == Some(crate::worker_task_queue::conversation_generation(worker).as_str())
        {
            return Err(Self::error(ErrorCode::INVALID_PARAMS,
                crate::gates::tag("G-09", "Queued successor is waiting for a fresh context; the daemon will restart this worker before it starts that task")));
        }
        if !queued_start && let Some(queue) = worker_queue.as_ref() {
            if queue.starting && queue.current_task.as_deref() == Some(req.id.as_str()) {
                queued_start = true;
            } else if queue.starting && !queue.current_started {
                return Err(Self::error(ErrorCode::INVALID_PARAMS,
                    crate::gates::tag("G-09", "The worker has a reserved queue task; resolve or start that task before starting another")));
            }
        }
        let task_store = self.open_task_store()?;

        if queue_enabled && let Some(worker) = worker.as_ref() {
            // GH #1695: a close saved with its active verification dispatch
            // resumes on the verdict without the worker; it is not WIP.
            let handed_off = |id: &str| task_store.get(id).is_ok_and(|task| {
                task.pending_verification
                    && task.deliverables.no_delivery_close_intent.as_ref().is_some_and(|intent|
                        cas_store::get_latest_verification_dispatch(&self.cas_root, id).ok().flatten()
                            .is_some_and(|dispatch| dispatch.id == intent.dispatch_id && matches!(dispatch.state,
                                cas_types::VerificationDispatchState::Pending | cas_types::VerificationDispatchState::Claimed)))
            });
            let mut active = task_store.list(Some(TaskStatus::InProgress))
                .map_err(|e| Self::error(ErrorCode::INTERNAL_ERROR, e.to_string()))?
                .into_iter().filter(|task| task.id != req.id
                    && !matches!(task.task_type, TaskType::Epic | TaskType::Gate)
                    && task.assignee.as_deref().is_some_and(|a| a == worker.name || a == worker.id))
                .map(|task| task.id).collect::<Vec<_>>();
            active.extend(crate::worker_task_queue::unfinished_worker_leases(task_store.as_ref(), agents.as_ref(), worker)
                .map_err(|e| Self::error(ErrorCode::INTERNAL_ERROR, e.to_string()))?
                .into_iter().filter(|lease| lease.task_id != req.id)
                .map(|lease| lease.task_id));
            active.retain(|id| !handed_off(id));
            active.sort();
            active.dedup();
            // gate[G-08 start]: Single active WIP per worker
            if !active.is_empty() {
                let prefix = self.guidance_prefix();
                let holds = active.iter().map(|id|
                    format!("{prefix}task action=update id={id} status=blocked"))
                    .collect::<Vec<_>>().join("\n");
                return Err(Self::error(ErrorCode::INVALID_PARAMS, crate::gates::tag("G-08", format!(
                    "Cannot start task {} while {} has active work: {}. Finish active work before starting unrelated work. For returned-delivery recovery, checkpoint the unfinished branch and put its task on hold:\n{holds}\nThen switch to the returned task's recorded branch (see `{prefix}task action=show id={} full=true`) and retry `{prefix}task action=start id={}`. The held successor keeps its queue slot. After the returned delivery is parked, switch back, set the held task open and start it again.",
                    req.id, worker.name, active.join(", "), req.id, req.id))));
            }
        }

        let mut task = task_store.get(&req.id).map_err(|e| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!("Task not found: {e}")),
            data: None,
        })?;

        let resolve_declared_repo = |task: &Task| {
            task.deliverables.work_target.as_ref()
                .map(|target| super::repo_context::resolve_repo_context(&self.cas_root, target))
                .transpose()
                .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))
        };
        let resuming_awaiting_merge = task.status == TaskStatus::AwaitingMerge;
        let (parked_repo_context, live_conflict) = if resuming_awaiting_merge && !task.deliverables.merge_conflicted {
            let context = resolve_declared_repo(&task)?;
            let conflict = context.as_ref().and_then(|context| {
                let tip = task.deliverables.factory_branch_anchor.as_deref()
                    .or(task.deliverables.parked_branch.as_deref())?;
                parked_tip_target_conflicts(&context.repo_root, &context.target_branch, tip)
            });
            if conflict.is_none() {
                // gate[G-05 start]: Clean AwaitingMerge task cannot be restarted by worker
                return Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    close_ops::gate_text::awaiting_merge_start_refusal(
                        &req.id,
                        self.supervisor_guidance_prefix().unwrap_or(""),
                    ),
                ));
            }
            (context, conflict)
        } else {
            (None, None)
        };

        let claim_error = |error| super::repeat_review::lease_claim_error(error, |error| Self::error(
            ErrorCode::INTERNAL_ERROR,
            format!("Failed to claim task before start: {error}"),
        ));
        let repair_review = if !task.is_terminal() {
            agents.preview_task_claim(&task.id, &agent_id).map_err(claim_error)?
        } else {
            None
        };
        if let Some(worker) = worker.as_ref() {
            crate::worker_lifecycle::ensure_assignment(task_store.as_ref(), worker, &task)
                .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
        }
        let _queue_lock = if queued_start {
            let worker = worker.as_ref().ok_or_else(|| Self::error(ErrorCode::INVALID_PARAMS,
                crate::gates::tag("G-09", "Queued start requires its registered worker")))?;
            let artifact_id = repair_review.as_deref();
            let lock = if task.status != TaskStatus::Open {
                None
            } else if let Some(principal) = principal.as_mut() {
                principal.persist_review(artifact_id)?;
                None
            } else {
                Some(crate::worker_task_queue::checkpoint_reserved_start_review(
                    &self.cas_root, worker, &req.id, artifact_id,
                )?)
            };
            // GH #2592: a queue-reserved successor meets its removed checkout
            // here, before the branch logic below. Resolution errors are the
            // later declared-repo lookup's to report.
            if let Ok(Some(context)) = resolve_declared_repo(&task)
                && let Some(clone) = worker.metadata.get("clone_path")
            {
                restore_removed_worker_checkout(
                    worker, std::path::Path::new(clone), &context.repo_root, &context.target_branch, true,
                ).map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
            }
            crate::worker_task_queue::ensure_owned_queue_checkout(&self.cas_root, worker, Some(&req.id))?;
            lock
        } else { None };

        crate::task_assignment::ensure_review_assignment(
            task.review_dispatch_id.as_deref(),
            agents.get(&agent_id).ok().filter(|agent| agent.is_alive()).map(|agent| agent.role),
        ).map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;

        let mut queued_start_snapshot = queued_start.then(|| task.clone());
        let branch_start_snapshot = task.clone();

        // cas-a0d2: an unattributed row is adopted into this project here. The
        // in-progress write below persists it, so the repair survives and every
        // later ownership check (claim, mine, board filters) agrees.
        if let Some(adopted) = super::ensure_task_origin(&task, &self.cas_root, "start")? {
            task.origin_project = Some(adopted);
        }

        if task.is_terminal() {
            // cas-3c23: this message used to tell EVERY caller "Use reopen
            // first" — a factory worker follows that verbatim, reopens an
            // already-merged task, re-verifies already-shipped code, and
            // re-closes it (the cas-a7c8 thrash loop). Reopen is now a
            // supervisor-only action (see `cas_task_reopen`), so the
            // guidance must differ by role: a supervisor may still reopen,
            // a worker must not.
            // cas-b269 review: do NOT clear halt_task_work here — failed
            // starts must preserve the urgent-stop halt.
            // gate[G-04 start]: Terminal task cannot start
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                crate::gates::tag("G-04", if crate::harness_policy::is_supervisor_from_env() {
                    "Cannot start a terminal task. Use reopen first if this task \
                     genuinely needs rework."
                        .to_string()
                } else {
                    format!(
                        "Cannot start a terminal task. Task {} is {} — do not \
                         reopen it; report to your supervisor if you believe \
                         this task needs rework.",
                        req.id, task.status
                    )
                }),
            ));
        }

        let declared_repo_context = match parked_repo_context {
            Some(context) => Some(context),
            None => resolve_declared_repo(&task)?,
        };

        // Artifact-only work does not own the shared repository checkout.
        // Keep branch checks and start boundaries for isolated worker trees.
        let shared_no_code_start = task.execution_note.as_deref() == Some("no-code")
            && declared_repo_context.as_ref().is_some_and(|context| {
                worker.as_ref().is_some_and(|worker| {
                    let checkout = worker.metadata.get("clone_path")
                        .map(std::path::Path::new).unwrap_or(&context.repo_root);
                    checkout.canonicalize().is_ok_and(|root| root == context.repo_root)
                })
            });

        // Use the commit guard's identity predicate before claiming QA or
        // mutating the task, lease or checkout. A foreign factory ref must not
        // silently fall back to the reusable worker lane (cas-b153).
        // gate[G-10 start]: Worker lane identity (foreign, occupied, parked, dirty or unresolved lane)
        if !shared_no_code_start
            && let Some(worker) = worker.as_ref()
            && let Some(checkout) = worker.metadata.get("clone_path")
                .map(std::path::Path::new)
                .or_else(|| declared_repo_context.as_ref().map(|context| context.repo_root.as_path()))
            && let Some(branch) = crate::factory_isolation::branch_at(checkout)
            && matches!(
                crate::factory_isolation::classify_worker_binding(&worker.name, Some(&branch)),
                crate::factory_isolation::WorkerBinding::Sibling { .. }
                    | crate::factory_isolation::WorkerBinding::Unowned
            )
        {
            // GH #2844: another worker's recorded delivery branch is adopted
            // with its tip, never replaced by a fresh cut from the target.
            if crate::factory_isolation::is_recorded_delivery_branch(&task, &branch) {
                return Err(Self::error(ErrorCode::INVALID_PARAMS, crate::gates::tag("G-10", format!(
                    "Cannot start task {}: '{branch}' is this task's recorded delivery branch, not worker '{}'s factory branch. {}",
                    task.id, worker.name,
                    crate::factory_isolation::adopt_recorded_delivery_advice(&worker.name, &task.id),
                ))));
            }
            let own = crate::factory_isolation::worker_task_branch(&worker.name, &task.id);
            let base = declared_repo_context.as_ref().map(|context| context.target_branch.clone())
                .unwrap_or_else(|| crate::factory_isolation::expected_worker_branch(&worker.name));
            let [switch] = GitOperations::git_remedies([&["switch", "-c", &own, &base]])
                .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
            return Err(Self::error(ErrorCode::INVALID_PARAMS, crate::gates::tag("G-10", format!(
                "Cannot start task {}: '{branch}' is not worker '{}'s factory branch.\n\
                 Use your own per-task branch '{own}' before starting:\n{switch}",
                task.id, worker.name,
            ))));
        }

        // cas-619f: a QA work item may never be started by the implementer of
        // the delivery it reviews; starting it claims the round.
        let qa_claim_note = self.claim_qa_round_on_start(&task, principal.as_ref().map(|p| p.agent().id.as_str()))?.unwrap_or_default();
        // cas-31a3: the QA preflight (cas-d5c1) appends its report to this
        // task's notes in the store. The start writes `task` back below, so
        // take the notes as they are now; the copy read above would overwrite
        // the ready report with the notes from before it.
        if !qa_claim_note.is_empty()
            && let Ok(fresh) = task_store.get(&req.id)
        {
            if let Some(expected) = queued_start_snapshot.as_mut() {
                let mut comparable = fresh.clone();
                comparable.notes = expected.notes.clone();
                comparable.updated_at = expected.updated_at;
                if serde_json::to_value(&comparable).ok() != serde_json::to_value(&*expected).ok() {
                    return Err(Self::error(ErrorCode::INVALID_PARAMS,
                        crate::gates::tag("G-09", "Queued task changed during QA preflight; retry before preparing Git")));
                }
                *expected = fresh.clone();
            }
            task.notes = fresh.notes;
        }

        crate::phase_outcome::check(&self.cas_root, task_store.as_ref(), &req.id, false)
            .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
        let open_blocker_ids = super::open_blocker_ids(task_store.as_ref(), &req.id)?;
        super::ensure_no_start_gates(task_store.as_ref(), &req.id)?;
        super::ensure_no_external_blockers(&self.cas_root, &req.id, "start")?;
        let mut blocker_warning = if open_blocker_ids.is_empty() {
            qa_claim_note
        } else {
            format!(
                "{qa_claim_note}\n⚠️ STARTING WITH OPEN BLOCKERS: {}. Start is allowed for parallel preparation, but close remains gated until these tasks are done.",
                open_blocker_ids.join(", ")
            )
        };

        if let Some(snapshot) = queued_start_snapshot.as_ref() {
            let fresh = task_store.get(&req.id).map_err(|e| Self::error(ErrorCode::INTERNAL_ERROR, e.to_string()))?;
            if snapshot.status != TaskStatus::Open || snapshot.assignee.as_deref()
                != worker.as_ref().map(|a| a.name.as_str())
                || serde_json::to_value(snapshot).ok() != serde_json::to_value(&fresh).ok() {
                return Err(Self::error(ErrorCode::INVALID_PARAMS, crate::gates::tag("G-09", "Queued task changed before start; no Git or lease mutation was applied")));
            }
        }

        if queued_start && declared_repo_context.is_none() {
            return Err(Self::error(ErrorCode::INVALID_PARAMS,
                crate::gates::tag("G-09", "Queued task needs a declared work target before its branch can be allocated")));
        }

        if resuming_awaiting_merge {
            if let Some((target_ref, paths)) = live_conflict.as_ref() {
                task.notes = format!(
                    "{}{}[{}] ✅ DECISION parked tip conflicts with {target_ref} in {}; owner resumes for a conflict-only repair (cas-2bdf). Merge the target into the branch rather than rebasing: prior test receipts stay valid when the resolution touches only CHANGELOG.md or generated hub-web/dist files",
                    task.notes,
                    if task.notes.is_empty() { "" } else { "\n\n" },
                    chrono::Utc::now().format("%Y-%m-%d %H:%M"),
                    paths.join(", "),
                );
            }

            let now = chrono::Utc::now();
            let parked_branch = task.deliverables.parked_branch.as_deref()
                .unwrap_or("the parked factory branch");
            let audit = audit::merge_recovery_note(now, parked_branch, task.delivery_mode);
            task.notes = if task.notes.is_empty() {
                audit
            } else {
                format!("{}\n\n{}", task.notes, audit)
            };
        }

        crate::epic_design_review::ensure_staffing_allowed(&self.cas_root, &req.id)
            .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error.to_string()))?;

        // The caller or validated queue principal owns this execution lease.
        let agent_store = self.open_agent_store()?;

        // A supervisor may grant exactly this registration one start. Check
        // before worker-assignee checks or worktree mutation; force is not
        // authority to take a child promised to a peer.
        // gate[G-07 start]: Epic split hold (supervisor-granted start)
        let split_note = match crate::cloud::epic_split::split_hold_for(&self.cas_root, &req.id) {
            Some(hold) => {
                let agent = agent_store.get(&agent_id).ok();
                let authorization = task.deliverables.split_takeover.as_ref().filter(|authorization| {
                    authorization.split_id == hold.split_id
                        && authorization.worker_id == agent_id
                        && !authorization.supervisor_id.is_empty()
                        && !authorization.reason.trim().is_empty()
                        && agent.as_ref().is_some_and(|agent| {
                            agent.role == cas_types::AgentRole::Worker
                                && super::task_assignee_matches_agent(
                                    agent_store.as_ref(), task.assignee.as_deref(), agent,
                                )
                        })
                });
                match authorization {
                    Some(authorization) => crate::gates::override_tag("G-07", hold.override_note(&req.id, authorization)),
                    None => return Err(Self::error(
                        ErrorCode::INVALID_PARAMS,
                        hold.refusal(&req.id, &crate::mcp::tools::core::guidance::caller_prefix()),
                    )),
                }
            }
            None => String::new(),
        };
        // Cloud admission below awaits I/O. A reassignment or another start
        // must invalidate this snapshot before its grant can be consumed.
        let split_start_snapshot = (!split_note.is_empty()).then(|| task.clone());

        // cas-7844 / GH #259: Gate tasks are supervisor-owned decisions,
        // not worker execution. Reuse the same live registered-supervisor
        // resolver as the other non-delivery terminal outcomes so env-role
        // spoofing cannot authorize the start.
        if task.task_type == crate::types::TaskType::Gate {
            self.resolve_live_supervisor_authority().map_err(|error| {
                Self::error(
                    ErrorCode::INVALID_PARAMS,
                    close_ops::gate_supervisor_authority_error("START", error),
                )
            })?;
        }

        // Check agent role for supervisor/worker-specific logic
        let is_worker = agent_store
            .get(&agent_id)
            .map(|a| a.role == cas_types::AgentRole::Worker)
            .unwrap_or(false);
        // Anchors identify prior work; they must not bypass the foreign-commit
        // check when an Open task resumes after review.
        let mut factory_branch_start = None;
        let mut delivery_base_repo = None;
        let mut reassigned_branch = None;
        let mut current_checkout_branch = None;
        let reused_factory_branch_reset = if is_worker && !shared_no_code_start && task.deliverables.work_target.is_some() {
            if let Ok(worker) = agent_store.get(&agent_id) {
                // A declared WorkTarget is the only authoritative target. Do
                // not guess from the worker's incidental checkout when legacy
                // test/local tasks have no repository binding; that can make
                // an unrelated existing branch look like a foreign delivery.
                if let Some(context) = declared_repo_context.as_ref() {
                    let target_repo_root = &context.repo_root;
                    let target_branch = &context.target_branch;
                    let worker_checkout = worker
                        .metadata
                        .get("clone_path")
                        .map(std::path::Path::new)
                        .unwrap_or(target_repo_root);
                    // cas-22c6 (GH #2286): queued or direct, a start that
                    // would move this checkout's branch or HEAD waits while a
                    // detached run reads it or it holds uncommitted work
                    // (G-165). A start that keeps the checkout as it is, such
                    // as a same-branch resume, is never refused here. Every
                    // move below runs before the task, lease or checkout
                    // records change; artifact-only shared starts skip this
                    // block (GH #2022).
                    let admit_task = task.id.clone();
                    let admit_switch = || -> Result<(), String> {
                        if !worker.metadata.contains_key("clone_path") {
                            return Ok(());
                        }
                        crate::worker_task_queue::admit_checkout_switch(&self.cas_root, &worker, &admit_task)
                            .map_err(|error| error.message.into_owned())
                    };
                    restore_removed_worker_checkout(&worker, worker_checkout, target_repo_root, target_branch, false)
                        .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
                    let (worker_repo_root, _) = super::repo_context::git_layout(worker_checkout)
                        .map_err(|error| {
                            Self::error(
                                ErrorCode::INVALID_PARAMS,
                                format!("Cannot inspect worker checkout before task start: {error}"),
                            )
                        })?;
                    // gate[G-11 start]: Worker checkout belongs to another repository
                    if !super::repo_context::repo_answers_to(&worker_repo_root, &context.repo_selector)
                    {
                        return Err(Self::error(
                            ErrorCode::INVALID_PARAMS,
                            crate::gates::tag("G-11", "Cannot start task: worker checkout belongs to another repository"),
                        ));
                    }
                    // A completed per-task lane is owned just like the base
                    // lane. Reconcile the branch actually checked out so an
                    // accepted clean-idle assignment also starts on fresh code.
                    let checkout_branch = crate::factory_isolation::branch_at(worker_checkout);
                    let detached_checkout = checkout_branch.is_none();
                    // cas-ce0d: only a fresh assignment may allocate a new
                    // branch from detached HEAD; a resume must name its work.
                    if detached_checkout
                        && initial_factory_branch_reset_target(&task, task.status).is_none()
                    {
                        let own = task.deliverables.factory_branch_start.as_ref()
                            .map(|start| start.branch.clone())
                            .unwrap_or_else(|| crate::factory_isolation::worker_task_branch(&worker.name, &task.id));
                        return Err(Self::error(ErrorCode::INVALID_PARAMS, crate::gates::tag("G-10", format!(
                            "Cannot resume task from detached HEAD. Preserve detached work and switch to its recorded branch `{own}` before retrying task start."
                        ))));
                    }
                    let mut worker_branch = checkout_branch
                        .filter(|branch| {
                            crate::factory_isolation::classify_worker_binding(
                                &worker.name,
                                Some(branch),
                            ) == crate::factory_isolation::WorkerBinding::Own
                        })
                        .unwrap_or_else(|| {
                            crate::factory_isolation::expected_worker_branch(&worker.name)
                        });
                    // A preassigned replacement can already carry the retired
                    // worker's delivery. Keep that owned lane only when the
                    // same ancestry proof used at persistence permits succession;
                    // a fresh queued successor still gets its own target lane.
                    let inherited_reassignment = queued_start
                        && task.status == TaskStatus::Open
                        && task.assignee.as_deref() == Some(worker.name.as_str())
                        && task.deliverables.factory_branch_start.as_ref().is_some_and(|start| {
                            start.assignee != worker.name && start.branch != worker_branch
                                && Some(&start.work_target) == task.deliverables.work_target.as_ref()
                        })
                        && super::rebind::reassigned_branch_start(
                            &self.cas_root, worker_checkout, &task, &worker, &worker_branch, queued_start,
                        ).is_some();
                    // GH #1353: both the reusable and per-task parked refs
                    // must remain stable while the next task starts.
                    let parked_branch_note = if (queued_start || detached_checkout)
                        && task.status == TaskStatus::Open && !inherited_reassignment {
                        let previous = worker_branch.clone();
                        worker_branch = checkout_task_beside_parked_delivery(
                            worker_checkout, &worker.name, &task.id, target_branch,
                            task.deliverables.factory_branch_start.is_none(), &admit_switch,
                        ).map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
                        Some(format!("\nTask start preserved {previous}; starting on {worker_branch}."))
                    } else if task.status == TaskStatus::Open {
                        crate::mcp::tools::worktree_head(worker_checkout)
                            .and_then(|tip| crate::mcp::tools::parked_delivery_at_tip(
                                task_store.as_ref(), &worker.name, &tip,
                            ))
                            .filter(|parked| parked.task_id != task.id
                                && crate::factory_isolation::branch_at(worker_checkout).as_deref()
                                    == Some(worker_branch.as_str()))
                            .map(|parked| {
                                let preserved = parked.branch.clone().unwrap_or_else(|| worker_branch.clone());
                                worker_branch = checkout_task_beside_parked_delivery(
                                    worker_checkout, &worker.name, &task.id, target_branch, false, &admit_switch,
                                ).map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
                                Ok::<_, McpError>(format!(
                                    "\n\n🔀 PARKED BRANCH PRESERVED: {} stays on {preserved} at {}. This task uses {worker_branch}.",
                                    parked.task_id, parked.tip,
                                ))
                            })
                            .transpose()?
                    } else {
                        None
                    };
                    // A proof-scope correction can reopen the same task while
                    // its delivery branch remains checked out. That branch is
                    // the task's own history, not a reusable worker lane to
                    // reconcile against a temporarily missing retarget.
                    // cas-dd0e: a fresh assignment has no work of its own to
                    // keep, so it never waits on a lane that still holds an
                    // earlier task's PR: it gets its own branch from the target.
                    let fresh_start =
                        initial_factory_branch_reset_target(&task, task.status).is_some();
                    let mut beside_note = None;
                    // cas-ff6c: another task's per-task branch is that task's
                    // delivery ref, never a reusable lane. A supervisor
                    // rebind that recorded this branch for the task is exempt.
                    if let Some(owner_task) = crate::factory_isolation::own_task_branch_task_id(
                        &worker.name,
                        &worker_branch,
                    )
                    .filter(|owner_task| {
                        *owner_task != task.id
                            && !owner_task.starts_with(&format!("{}-", task.id))
                    })
                        && task
                            .deliverables
                            .factory_branch_start
                            .as_ref()
                            .is_none_or(|start| start.branch != worker_branch)
                    {
                        if !fresh_start {
                            return Err(Self::error(
                                ErrorCode::INVALID_PARAMS,
                                crate::gates::tag("G-10", foreign_task_branch_start_refusal(
                                    worker_checkout,
                                    &worker.name,
                                    &worker_branch,
                                    owner_task,
                                    &task,
                                    target_branch,
                                )),
                            ));
                        }
                        let owner_task = owner_task.to_string();
                        let previous = worker_branch.clone();
                        worker_branch = checkout_task_beside_parked_delivery(
                            worker_checkout, &worker.name, &task.id, target_branch, false, &admit_switch,
                        ).map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
                        beside_note = Some(format!(
                            "\n\n🔀 TASK BRANCH CUT: {previous} stays {owner_task}'s delivery, unchanged. This task starts on {worker_branch} from `{target_branch}`."
                        ));
                    }
                    let is_current_task_branch = crate::factory_isolation::own_task_branch_task_id(
                        &worker.name,
                        &worker_branch,
                    )
                    .is_some_and(|owner_task| {
                        owner_task == task.id.as_str()
                            || owner_task.starts_with(&format!("{}-", task.id))
                    });
                    // cas-ff6c: another task's per-task branch is that task's
                    // delivery ref, never a reusable lane. A supervisor
                    // rebind that recorded this branch for the task is exempt.
                    if let Some(owner_task) = crate::factory_isolation::own_task_branch_task_id(
                        &worker.name,
                        &worker_branch,
                    )
                    .filter(|owner_task| {
                        *owner_task != task.id
                            && !owner_task.starts_with(&format!("{}-", task.id))
                    })
                        && task
                            .deliverables
                            .factory_branch_start
                            .as_ref()
                            .is_none_or(|start| start.branch != worker_branch)
                    {
                        return Err(Self::error(
                            ErrorCode::INVALID_PARAMS,
                            crate::gates::tag("G-10", foreign_task_branch_start_refusal(
                                worker_checkout,
                                &worker.name,
                                &worker_branch,
                                owner_task,
                                &task,
                                target_branch,
                            )),
                        ));
                    }
                    let mut reset_start_base = false;
                    let reset_note = if task.status == TaskStatus::Open && !is_current_task_branch {
                        let identity =
                            close_ops::task_commit_identity_in_repo(worker_checkout, &task, None)
                                .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
                        match reconcile_reused_factory_branch(
                            worker_checkout,
                            &worker.name,
                            &worker_branch,
                            &target_branch,
                            Some(&identity),
                            task.deliverables.factory_branch_start.as_ref().map(|start| start.branch.as_str()),
                            |tip| {
                                crate::mcp::tools::parked_delivery_at_tip(
                                    task_store.as_ref(),
                                    &worker.name,
                                    tip,
                                )
                                .filter(|parked| parked.task_id != task.id)
                                .map(|parked| parked.task_id)
                            },
                            &admit_switch,
                        ) {
                            Ok(ReusedFactoryBranchStart::Reset) => {
                                reset_start_base = true;
                                Some(format!(
                                    "\n\n🔄 REUSED FACTORY BRANCH RESET: {worker_branch} was already merged into `{target_branch}` and was reset to that target before starting."
                                ))
                            }
                            Ok(ReusedFactoryBranchStart::MovedFromParked {
                                task_id,
                                tip,
                                delivery_branch,
                            }) => Some(format!(
                                "\n\n🔀 PARKED BRANCH MOVED: {task_id} is parked for merge at anchor {tip}; that SHA is its delivery. \
                                 {worker_branch} was reset to `{target_branch}` for this task. \
                                 Don't force-push {worker_branch} while a PR is open on it.{}",
                                publish_parked_delivery_branch(
                                    worker_checkout,
                                    &task_id,
                                    delivery_branch.as_deref(),
                                ),
                            )),
                            Ok(ReusedFactoryBranchStart::Unchanged) => None,
                            Ok(ReusedFactoryBranchStart::Occupied { commit }) if fresh_start => {
                                let lane = worker_branch.clone();
                                let tip = crate::git_evidence::git_text(
                                    worker_checkout, &["log", "-1", "--format=%H (%s)", &lane],
                                ).ok_or_else(|| Self::error(
                                    ErrorCode::INVALID_PARAMS,
                                    format!("Cannot inspect retained branch {lane} before starting task {}.", task.id),
                                ))?;
                                let tip = tip.trim();
                                worker_branch = checkout_task_beside_parked_delivery(
                                    worker_checkout, &worker.name, &task.id, target_branch, false, &admit_switch,
                                ).map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
                                Some(format!(
                                    "\n\n🔀 TASK BRANCH CUT: {lane} stays unchanged at tip {tip}. Unattributed work outside `{target_branch}` includes {commit}. This task starts on {worker_branch} from `{target_branch}`, so its PR does not wait for that work."
                                ))
                            }
                            Ok(ReusedFactoryBranchStart::Occupied { commit }) => {
                                return Err(Self::error(
                                    ErrorCode::INVALID_PARAMS,
                                    crate::gates::tag("G-10", occupied_lane_refusal(&worker_branch, &commit, target_branch)),
                                ));
                            }
                            Err(message) => {
                                return Err(Self::error(ErrorCode::INVALID_PARAMS, crate::gates::tag("G-10", message)));
                            }
                        }
                    } else {
                        None
                    };
                    // Persist only with the successful InProgress transition
                    // below. Repeated starts preserve this boundary unless
                    // reconciliation actually reset the lane to its target;
                    // then the old base would attribute target history to it.
                    current_checkout_branch = Some(
                        crate::factory_isolation::branch_at(worker_checkout)
                            .unwrap_or_else(|| "(detached HEAD)".into()),
                    );
                    // Reassignment preserves prior deliveries. A queued,
                    // untouched successor can also adopt its fresh target;
                    // inspect before the guarded start write and shared audit.
                    let reassigned = task.deliverables.factory_branch_start.as_ref().is_some_and(|start| {
                            start.assignee != worker.name && start.branch != worker_branch
                        })
                        && task.assignee.as_deref().is_none_or(|assignee| assignee == worker.name);
                    if crate::factory_isolation::branch_at(worker_checkout).as_deref()
                        == Some(worker_branch.as_str())
                    {
                        if reassigned {
                            reassigned_branch = Some((
                                worker_checkout.to_path_buf(), worker.clone(), worker_branch,
                            ));
                        } else if task.deliverables.factory_branch_start.is_none() || reset_start_base {
                            delivery_base_repo = Some(worker_repo_root.clone());
                            let base_sha = GitOperations::new(worker_repo_root)
                                .ref_sha(&worker_branch)
                                .map_err(|error| {
                                    Self::error(
                                        ErrorCode::INVALID_PARAMS,
                                        format!("Cannot record task start base: {error}"),
                                    )
                                })?;
                            factory_branch_start = Some(cas_types::FactoryBranchStart {
                                work_target: task
                                    .deliverables
                                    .work_target
                                    .clone()
                                    .expect("declared target"),
                                assignee: task.assignee.clone().unwrap_or_else(|| worker.name.clone()),
                                branch: worker_branch,
                                base_sha,
                            });
                        }
                    }
                    parked_branch_note.or(beside_note).or(reset_note)
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        // cas-3558: reject a worker starting a task explicitly assigned to
        // someone else. This is the code-level half of the self-dispatch
        // guard — the skill-level half tells an idle worker to wait for an
        // explicit assignment instead of grabbing from `action=ready`. Only
        // fires for factory workers with a *pre-existing, different*
        // assignee: `assignee.is_none()` (the normal first-start case) and
        // Standard/interactive sessions are both exempt, so this can't
        // regress the auto-assign-on-start behavior above.
        if is_worker {
            if let (Ok(agent), Some(assignee)) =
                (agent_store.get(&agent_id), task.assignee.as_deref())
            {
                if !super::task_assignee_matches_agent(agent_store.as_ref(), Some(assignee), &agent)
                {
                    let assigned_identity =
                        super::agent_identity_label(agent_store.as_ref(), assignee);
                    let caller_identity = format!("{} ({})", agent.name, agent.id);
                    // gate[G-12 start]: Assignee mismatch (no self-dispatch)
                    return Err(Self::error(
                        ErrorCode::INVALID_PARAMS,
                        crate::gates::tag("G-12", format!(
                            "Task {} is assigned to {}, not you ({}). Do not self-dispatch — \
                            wait for an explicit assignment, or ask the supervisor to \
                            reassign it: {tool_prefix}task action=transfer id={} to_agent=<your-agent-id>",
                            req.id,
                            assigned_identity,
                            caller_identity,
                            req.id,
                            tool_prefix = self.supervisor_guidance_prefix().unwrap_or("")
                        )),
                    ));
                }
            }
        }

        // cas-7a19 (GH #305): a pre-assigned worker's startup prompt runs
        // `mine` -> `start` immediately after registration. A supervisor
        // correction queued while the pane was still booting can therefore
        // lose to this transition even though it predates registration. Gate
        // the transition on unread messages from the live owning supervisor
        // and surface those rows in this very tool result. This is a cheap
        // indexed query, not a poll/sleep: the common empty-inbox path proceeds
        // immediately, while a real correction gets one turn before work.
        //
        // Deliberately source-filtered: the daemon's own `director` task brief
        // is also unread during this window and must not defer every spawn.
        if is_worker
            && task.status == TaskStatus::Open
            && let Ok(worker) = agent_store.get(&agent_id)
            && task.assignee.as_deref().is_some_and(|assignee| {
                super::task_assignee_matches_agent(agent_store.as_ref(), Some(assignee), &worker)
            })
            && let Some(factory_session) = worker.factory_session.as_deref()
        {
            let mut supervisor_sources = vec!["supervisor".to_string()];
            if let Ok(agents) = agent_store.list(None) {
                for agent in agents.into_iter().filter(|agent| {
                    agent.role == cas_types::AgentRole::Supervisor
                        && agent.visible_to_factory_session(Some(factory_session))
                }) {
                    for source in [agent.name, agent.id] {
                        if !supervisor_sources
                            .iter()
                            .any(|known| known.eq_ignore_ascii_case(&source))
                        {
                            supervisor_sources.push(source);
                        }
                    }
                }
            }
            let source_refs = supervisor_sources
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>();
            let queue = crate::store::open_prompt_queue_store(&self.cas_root).map_err(|error| {
                Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    format!(
                        "Could not inspect queued supervisor corrections before start: {error}"
                    ),
                )
            })?;
            let corrections = queue
                .surface_unseen_from_sources_for_recipient(
                    &worker.name,
                    Some(factory_session),
                    &source_refs,
                    20,
                )
                .map_err(|error| {
                    Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!(
                            "Could not surface queued supervisor corrections before start: {error}"
                        ),
                    )
                })?;
            // gate[G-13 start]: Task start deferred for unread supervisor messages
            if !corrections.is_empty() {
                let rendered = corrections
                    .iter()
                    .map(|message| {
                        format!(
                            "Message from {} (notification {}):\n{}",
                            message.source, message.id, message.prompt
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n---\n\n");
                return Err(Self::error(
                    ErrorCode::INVALID_REQUEST,
                    crate::gates::tag("G-13", format!(
                        "TASK START DEFERRED: {} queued supervisor message(s) must be read before task {} starts. No lease or task status transition was applied. Act on the message(s) below, then retry the task start for {}.\n\n{}",
                        corrections.len(),
                        req.id,
                        req.id,
                        rendered
                    )),
                ));
            }
        }

        // Check if supervisor is trying to start an ordinary non-epic task.
        // Gate is the deliberate narrow exception: the authority check above
        // already proved the caller is a live registered supervisor.
        if let Ok(agent) = agent_store.get(&agent_id) {
            // gate[G-14 start]: Supervisors cannot start non-epic tasks
            if agent.role == cas_types::AgentRole::Supervisor
                && !matches!(
                    task.task_type,
                    crate::types::TaskType::Epic | crate::types::TaskType::Gate
                )
            {
                return Err(McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(crate::gates::tag("G-14", format!(
                        "Supervisors cannot start non-epic tasks. To delegate work:\n\n\
                        1. Assign to existing worker:\n\
                           {tool_prefix}task action=update id=<task_id> assignee=<worker_name>\n\
                           {tool_prefix}coordination action=message target=<worker_name> summary=\"task assigned\" message=\"Task <task_id> assigned\"\n\n\
                        2. Or spawn a new worker:\n\
                           {tool_prefix}factory action=spawn_workers count=1 task_id=<task_id>\n\n\
                        Supervisors coordinate and review; workers execute tasks.",
                        tool_prefix = crate::mcp::tools::core::guidance::caller_prefix()
                    ))),
                    data: None,
                });
            }
        }

        // cas-5f28: a task pulled from the cloud already in progress under an
        // assignee who is not an agent here is being worked on another
        // machine. Say who, before this start takes it over.
        let elsewhere_note = match task.assignee.as_deref() {
            Some(assignee) if task.status == TaskStatus::InProgress => {
                let local = agent_store.list(None).map(|agents| {
                    agents.iter().any(|agent| agent.name == assignee || agent.id == assignee)
                });
                if matches!(local, Ok(false)) {
                    format!(
                        "\n\n⚠️  IN PROGRESS ON ANOTHER MACHINE — {} is in progress for {assignee}, who is not an agent on this host. If they are still working it, you are duplicating their work: ask them first ({}coordination action=message target={assignee} summary=\"{}\" message=\"Are you still on {}?\").",
                        req.id,
                        crate::mcp::tools::core::guidance::caller_prefix(),
                        req.id,
                        req.id,
                    )
                } else {
                    String::new()
                }
            }
            _ => String::new(),
        };

        // cas-156b (GH #135): a task with no work target used to be leased with
        // no nativity check at all, so replicated foreign rows were claimed,
        // worked and closed from the wrong repository. Gather the four local
        // signals and warn (never block) when none of them anchors this task
        // here. Evaluated before the assignee defaults to the starting agent
        // further down — otherwise `start` would manufacture its own anchor and
        // the check could never fire. Every lookup is best-effort: a failed read
        // must not turn an advisory check into a failed start, and each
        // "unknown" resolves toward silence, preserving the fail-silent contract.
        let unanchored_warning = {
            let evidence = super::repo_context::TaskAnchorEvidence {
                has_work_target: task.deliverables.work_target.is_some(),
                dependency_edge_count: task_store
                    .get_dependencies(&req.id)
                    .map(|deps| deps.len())
                    .unwrap_or(usize::MAX),
                assignee_is_local_agent: match task.assignee.as_deref() {
                    // `None` status filter on purpose: a registered agent that
                    // is idle or stopped is still local provenance.
                    Some(assignee) => agent_store
                        .list(None)
                        .map(|agents| {
                            agents.iter().any(|agent| {
                                agent.id.eq_ignore_ascii_case(assignee)
                                    || agent.name.eq_ignore_ascii_case(assignee)
                            })
                        })
                        // An unreadable agent registry must not manufacture a
                        // warning about an assignee we simply could not check.
                        .unwrap_or(true),
                    None => false,
                },
                cloud_sync_configured:
                    crate::cloud::CloudConfig::load_from_cas_dir_inheriting_user_credentials(
                        &self.cas_root,
                    )
                    .map(|config| config.is_logged_in())
                    .unwrap_or(false),
            };
            if super::repo_context::task_has_no_local_anchor(&evidence) {
                Some(super::repo_context::unanchored_task_start_warning(
                    &req.id,
                    &self.cas_root,
                    crate::cloud::resolve_canonical_id(&self.cas_root).as_deref(),
                ))
            } else {
                None
            }
        };

        let config = self.load_config();
        let lease_duration = (config.lease().default_duration_mins as i64) * 60;

        // cas-5f28: a task leased here may be leased in another database of
        // this repository (another machine or clone). Mirror the lease as a
        // Cassy Cloud claim first, so a peer's live claim refuses this start
        // before anything changes. Not logged in, or no repository id: no
        // peers to see, nothing said.
        let peer_claims = crate::cloud::peer_claims::PeerClaims::for_project(&self.cas_root);
        let agent_name = agent_store
            .get(&agent_id)
            .map(|agent| agent.name)
            .unwrap_or_else(|_| agent_id.clone());
        // cas-0078: every cloud round trip below runs off the async runtime,
        // all of them within one bounded budget.
        let peer_budget = crate::cloud::peer_claims::PeerBudget::default();
        let peer_claims = peer_claims.map(|claims| claims.with_budget(peer_budget));
        let local_agents = std::sync::Arc::new(crate::cloud::peer_claims::local_agent_ids(
            agent_store.as_ref(),
        ));
        let cloud_duration = lease_duration.clamp(1, 3600) as u32;
        let mut peer_notes = elsewhere_note;
        let source_admission = self.task_source_admission_for(&task, None).await?;
        peer_notes.push_str(&source_admission.notice);
        peer_notes.push_str(&split_note);
        let mut cloud_claimed = false;
        let mut peer_claim_fence = None;
        let mut claim_snapshot = None;
        // cas-0078: another agent of this database holds the cloud claim. It
        // moves here only if this start wins the local lease below.
        let mut cloud_local_holder: Option<String> = None;
        let task_claim_kind = if task.task_type == crate::types::TaskType::Epic {
            crate::cloud::peer_claims::ClaimKind::Epic
        } else {
            crate::cloud::peer_claims::ClaimKind::Task
        };
        if let Some(claims) = peer_claims.as_ref() {
            use crate::cloud::peer_claims::{Acquire, ClaimKind};
            let kind = task_claim_kind;
            let (answer, fence, snapshot) = {
                let (claims, id, agent, name, local) = (
                    claims.clone(),
                    req.id.clone(),
                    agent_id.clone(),
                    agent_name.clone(),
                    std::sync::Arc::clone(&local_agents),
                );
                let cas_root = self.cas_root.clone();
                peer_budget
                    .run(move || {
                        claims.acquire_for_local_lease(&cas_root, &id, kind, &agent, &name, cloud_duration, &|holder| {
                            local.contains(holder)
                        })
                    })
                    .await
                    .unwrap_or_else(|reason| (Acquire::Unavailable(reason), None, None))
            };
            peer_claim_fence = fence;
            claim_snapshot = snapshot;
            match answer {
                Acquire::Claimed => cloud_claimed = true,
                Acquire::LocalHolder(holder) => cloud_local_holder = Some(holder),
                // Peers share epics; the overlap is worth knowing, not a block.
                Acquire::PeerHolds(hold) if kind == ClaimKind::Epic => {
                    peer_notes.push_str(&shared_epic_note(&req.id, &hold));
                }
                // The consumed supervisor decision also authorizes proceeding
                // past this split peer's claim; leave their Cloud lease intact.
                Acquire::PeerHolds(_) if !split_note.is_empty() => {}
                // gate[G-15 start]: Held by a peer (Cloud claim)
                Acquire::PeerHolds(hold) if !req.force.unwrap_or(false) => {
                    return Err(Self::error(
                        ErrorCode::INVALID_PARAMS,
                        crate::gates::tag("G-15", peer_claim_refusal(&req.id, &hold)),
                    ));
                }
                Acquire::PeerHolds(hold) => {
                    peer_notes = crate::gates::override_tag("G-15", peer_notes);
                    peer_notes.push_str(&format!(
                        "\n\n⚠️  PEER CLAIM OVERRIDE — {} holds the claim on {} until {}; started anyway (force=true). Tell your supervisor to coordinate the handoff: {}coordination action=message target=supervisor summary=\"took over {}\" message=\"...\"",
                        hold.describe(),
                        req.id,
                        hold.until(),
                        crate::mcp::tools::core::guidance::caller_prefix(),
                        req.id,
                    ));
                }
                Acquire::StalePeer(hold) => {
                    peer_notes.push_str(&format!(
                        "\n\n⚠️  STALE PEER CLAIM — {}'s claim on {} {}; Cloud recovery was not confirmed. Started here on the local lease.",
                        hold.describe(),
                        req.id,
                        hold.stale_reason(chrono::Utc::now()),
                    ));
                }
                Acquire::Unavailable(reason) => {
                    peer_notes.push_str(&format!(
                        "\n\n⚠️  PEERS NOT CHECKED — Cassy Cloud is unreachable ({}), so claims on {} from other machines could not be checked. Started on the local lease only.",
                        crate::mcp::tools::truncate_str(&reason, 200),
                        req.id,
                    ));
                }
            }
        }

        let local_claim =
            agent_store.try_claim(&req.id, &agent_id, lease_duration, Some("Task started"));
        let won = match &local_claim {
            Ok(ClaimResult::Success(_)) => true,
            Ok(ClaimResult::AlreadyClaimed { held_by, .. }) => held_by == &agent_id,
            _ => false,
        };
        if !won && cloud_claimed && let Some(claims) = peer_claims.clone() {
            // A refusal or failed local write leaves no newly acquired claim
            // behind. Never release a claim retained by another local agent.
            // cas-da31: the release holds the claim fence until it really
            // ends, even past this call's budget, so a same-agent restart
            // cannot claim first and then lose that claim to this release.
            // cas-da31: release only the lock this start claimed, so a late
            // copy of this release cannot drop a restart's newer claim.
            let (id, agent, fence) = (req.id.clone(), agent_id.clone(), peer_claim_fence.take());
            let _ = peer_budget
                .run(move || {
                    let _fence = fence;
                    claims.release_own_at(&id, &agent, claim_snapshot)
                })
                .await;
        }

        let mut start_lease_epoch = None;
        let claim_info = match local_claim {
            Ok(ClaimResult::Success(lease)) => {
                start_lease_epoch = Some(lease.epoch);
                Some(format!(" (claimed until {})", lease.expires_at.format("%H:%M")))
            }
            Ok(ClaimResult::AlreadyClaimed {
                held_by,
                expires_at,
                ..
            }) => {
                if held_by == agent_id {
                    Some(format!(
                        " (already claimed by you until {})",
                        expires_at.format("%H:%M")
                    ))
                } else {
                    // Resolve UUID → friendly name so the supervisor can
                    // identify the worker without cross-referencing worker_status.
                    let holder_display = agent_store
                        .get(&held_by)
                        .map(|a| format!("{} ({})", a.name, held_by))
                        .unwrap_or_else(|_| held_by.clone());
                    // gate[G-16 start]: Local task lease lock / lease refused
                    return Err(Self::error(
                        ErrorCode::INVALID_PARAMS,
                        crate::gates::tag("G-16", format!(
                            "Task is locked by {} until {}. A registered live supervisor can release it: {tool_prefix}task action=release id={}",
                            holder_display,
                            expires_at.format("%H:%M"),
                            task.id,
                            tool_prefix = self.supervisor_guidance_prefix().unwrap_or_else(
                                crate::mcp::tools::core::guidance::caller_prefix,
                            ),
                        )),
                    ));
                }
            }
            Ok(refused) => return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                crate::gates::tag("G-16", format!("Cannot start task: local lease refused: {refused:?}")),
            )),
            Err(error) => return Err(claim_error(error)),
        };
        // A delayed synchronous release now sees this lease under the same
        // fence. Never expose the Cloud-first/local-later publication gap.
        drop(peer_claim_fence);
        // Record working epic if this task belongs to one
        // This is used by the exit blocker to ensure all epic subtasks are completed
        // Also look up the parent epic's worktree and sibling notes
        let brief = req.brief.unwrap_or(true);
        let mut parent_worktree_info: Option<String> = None;
        let mut epic_ownership_info: Option<String> = None;
        let mut sibling_notes_info: Option<String> = None;
        if let Ok(deps) = task_store.get_dependencies(&req.id) {
            for dep in deps {
                if dep.dep_type == crate::types::DependencyType::ParentChild {
                    // This task is a subtask - dep.to_id is the parent epic
                    if let Ok(parent) = task_store.get(&dep.to_id) {
                        if parent.task_type == crate::types::TaskType::Epic {
                            let _ = agent_store.add_working_epic(&agent_id, &parent.id);

                            // Brief start is deliberately own-task-only. It
                            // still records the working epic, but avoids even
                            // fetching sibling notes so large sibling payloads
                            // cannot consume worker context (cas-0447).
                            if !brief {
                                if let Ok(sibling_notes) =
                                    task_store.get_sibling_notes(&parent.id, &req.id)
                                {
                                    if !sibling_notes.is_empty() {
                                        let mut notes_output = String::from(
                                            "\n\n📋 SIBLING TASK NOTES (from other workers on this epic):",
                                        );
                                        for (task_id, title, notes) in sibling_notes {
                                            notes_output.push_str(&format!(
                                                "\n\n**[{task_id}] {title}**\n{notes}"
                                            ));
                                        }
                                        sibling_notes_info = Some(notes_output);
                                    }
                                }
                            }

                            // Epic ownership logic - only for supervisors, not workers
                            // Workers just execute their assigned tasks; supervisors own the epic
                            if !is_worker {
                                // Auto-start epic if not already in progress
                                let epic_was_started = if parent.status != TaskStatus::InProgress {
                                    let mut parent_mut = parent.clone();
                                    parent_mut.status = TaskStatus::InProgress;
                                    parent_mut.updated_at = chrono::Utc::now();
                                    task_store.update(&parent_mut).is_ok()
                                } else {
                                    false
                                };

                                // Claim epic for this agent (they now own the entire epic)
                                let epic_claim_status = match agent_store.try_claim(
                                    &parent.id,
                                    &agent_id,
                                    lease_duration,
                                    Some("Epic auto-claimed from subtask start"),
                                ) {
                                    Ok(ClaimResult::Success(lease)) => {
                                        format!(
                                            "claimed until {}",
                                            lease.expires_at.format("%H:%M")
                                        )
                                    }
                                    Ok(ClaimResult::AlreadyClaimed {
                                        held_by,
                                        expires_at,
                                        ..
                                    }) => {
                                        if held_by == agent_id {
                                            format!(
                                                "already yours until {}",
                                                expires_at.format("%H:%M")
                                            )
                                        } else {
                                            format!("held by {held_by}")
                                        }
                                    }
                                    _ => "unclaimed".to_string(),
                                };

                                // Get subtask count
                                let subtask_count = task_store
                                    .get_subtasks(&parent.id)
                                    .map(|s| s.len())
                                    .unwrap_or(0);

                                // Build epic ownership message
                                let started_note = if epic_was_started {
                                    " (auto-started)"
                                } else {
                                    ""
                                };
                                if !brief {
                                    epic_ownership_info = Some(format!(
                                        "\n\n📋 EPIC OWNERSHIP: You are now responsible for epic [{}] {}{}\n   Subtasks: {} total | Status: {}",
                                        parent.id,
                                        parent.title,
                                        started_note,
                                        subtask_count,
                                        epic_claim_status
                                    ));
                                }
                            }

                            // Look up the parent epic's worktree
                            if let Some(ref worktree_id) = parent.worktree_id {
                                if let Ok(wt_store) = self.open_worktree_store() {
                                    if let Ok(worktree) = wt_store.get(worktree_id) {
                                        if worktree.path.exists() {
                                            parent_worktree_info = Some(format!(
                                                "\n\n🌳 This task belongs to epic [{}] {}\n   Work in directory: {}\n   Branch: {}",
                                                parent.id,
                                                parent.title,
                                                worktree.path.display(),
                                                worktree.branch
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // Try to create worktree if enabled AND task is an epic
        // Worktrees are scoped to epics, not individual tasks
        let worktree_info = if task.task_type == crate::types::TaskType::Epic {
            // Track this epic in working_epics for exit blocker
            // This ensures we can't stop while epic subtasks remain incomplete
            let _ = agent_store.add_working_epic(&agent_id, &req.id);

            if let Some(manager) = self.worktree_manager() {
                match manager.create_for_epic(&req.id, Some(&agent_id)) {
                    Ok(worktree) => {
                        // Store the worktree record
                        if let Ok(wt_store) = self.open_worktree_store() {
                            let _ = wt_store.add(&worktree);
                        }

                        // Update epic with worktree info
                        task.branch = Some(worktree.branch.clone());
                        task.worktree_id = Some(worktree.id.clone());

                        Some(format!(
                            "\n\n🌳 Worktree created for isolated development:\n   Branch: {}\n   Path: {}\n\n⚠️  Work in this directory for all changes.",
                            worktree.branch,
                            worktree.path.display()
                        ))
                    }
                    Err(e) => {
                        // Log but continue - worktree is optional enhancement
                        eprintln!("Warning: Failed to create worktree: {e}");
                        None
                    }
                }
            } else {
                None
            }
        } else {
            None
        };

        // cas-6945: `start` previously left `task.assignee` untouched, so the TUI's
        // epic-focus inference gate (task_assigned_to_session_agent, tasks.rs) could
        // never pass without the supervisor manually running
        // `task action=update assignee=<worker>`. Default the assignee to the
        // starting agent's display name — lifecycle ownership accepts either
        // the display name or registered agent id through the shared resolver
        // (cas-dbbb, see task/update.rs) — whenever it's unset.
        // Never clobber an existing assignee (e.g. the supervisor already assigned
        // it to someone else, or this is a resume after reassignment).
        if task.assignee.is_none() {
            if let Ok(agent) = agent_store.get(&agent_id) {
                task.assignee = Some(agent.name.clone());
            }
        }

        if let Some(reset_note) = reused_factory_branch_reset.as_deref() {
            task.notes = if task.notes.is_empty() {
                reset_note.trim().to_string()
            } else {
                format!("{}\n\n{}", task.notes, reset_note.trim())
            };
        }

        // A worker has acted on the supervisor's recovery choice; remove the
        // structured rejection-reopen marker so a later unrelated Open state
        // cannot be rendered as waiting on the supervisor.
        task.labels
            .retain(|label| label != VERIFICATION_REJECTED_REOPEN_LABEL);
        task.status = TaskStatus::InProgress;
        if !split_note.is_empty() {
            task.notes.push_str(&split_note);
        }
        task.deliverables.split_takeover = None;
        if let Some(start) = factory_branch_start {
            let actor = task.assignee.clone().unwrap_or_default();
            super::rebind::rebind_start(
                &mut task, start, &actor, "task start", super::rebind::StartAudit::Note,
            );
        }
        let automatic_rebind = reassigned_branch.and_then(|(checkout, worker, branch)| {
            super::rebind::reassigned_branch_start(
                &self.cas_root, &checkout, &task, &worker, &branch, queued_start,
            )
        });
        if let Some((start, _)) = automatic_rebind.as_ref() {
            let actor = task.assignee.clone().unwrap_or_default();
            super::rebind::rebind_start(
                &mut task, start.clone(), &actor, "reassigned start",
                super::rebind::StartAudit::Recorded,
            );
        }
        task.updated_at = chrono::Utc::now();

        // cas-ec74: `updated_at` is store-owned. Adopt the stamp the store
        // actually persisted so the lifecycle occurrence below is derived from
        // the same clock read as the stored row, not from a second one.
        // cas-d5f4: there is no await between acquiring the local lease and
        // persisting InProgress. A response deadline can cancel before this
        // local transition or after it, never between its two writes.
        let start_update = if let Some((_, audit)) = automatic_rebind.as_ref() {
            audit.persist(
                &self.cas_root,
                task_store.as_ref(),
                queued_start_snapshot.as_ref().or(split_start_snapshot.as_ref())
                    .unwrap_or(&branch_start_snapshot),
                &mut task,
            )
        } else {
            match queued_start_snapshot.as_ref().or(split_start_snapshot.as_ref()) {
                Some(expected) => task_store.update_if_current(&task, expected),
                None => task_store.update(&task),
            }
        };
        task.updated_at = match start_update {
            Ok(updated_at) => updated_at,
            Err(error) => {
                if matches!(error, crate::store::StoreError::SyncDegradedAfterCommit { .. }) {
                    // The local status committed, but publishing its sync intent
                    // failed. Keep the matching lease and report the commit.
                    crate::mcp::tools::service::mutation_receipt::task_terminal_committed(&req.id);
                } else if let Some(epoch) = start_lease_epoch {
                    agent_store.release_lease_if_owner_epoch(
                        &req.id, &agent_id, epoch, "Task start status write failed",
                    ).map_err(|rollback| Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!("Failed to start: {error}; lease rollback failed: {rollback}; re-query before retrying"),
                    ))?;
                }
                return Err(Self::error(ErrorCode::INTERNAL_ERROR, format!("Failed to update: {error}")));
            }
        };
        if is_worker {
            crate::worker_lifecycle::bind_task(&self.cas_root, &agent_id, &req.id)
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
            blocker_warning.push_str(&epic_lane::assignment_branch_note(&self.cas_root, task_store.as_ref(), &task));
        }
        // cas-2e1b: lane CI binds its impact selection to this newly recorded
        // start base. A repeated start without a new record leaves the ref.
        if let (Some(repo), Some(start)) = (
            delivery_base_repo.as_deref(),
            task.deliverables.factory_branch_start.as_ref(),
        ) {
            publish_delivery_base(repo, &start.branch, &start.base_sha);
        }
        // cas-b269 review 2: clear urgent-stop halt ONLY after start fully
        // succeeds, and only if halt gen is not newer than this start's
        // ceiling (concurrent urgent stop must win).
        if let Ok(agent_store) = self.open_agent_store() {
            if let Ok(mut agent) = agent_store.get(&agent_id) {
                if stale_close_guard::agent_task_work_halted(&agent.metadata) {
                    let clear_ceiling = chrono::Utc::now().timestamp_millis().max(0) as u64;
                    let stored_gen = stale_close_guard::halt_generation(&agent.metadata);
                    if stale_close_guard::should_clear_halt_at_generation(stored_gen, clear_ceiling)
                    {
                        stale_close_guard::clear_halt_metadata(&mut agent.metadata);
                        let _ = agent_store.update(&agent);
                    }
                }
            }
        }

        // Explicit even when notifications and Cloud syncing are disabled:
        // the receipt belongs to this start's completed local transition.
        crate::mcp::tools::service::mutation_receipt::task_terminal_committed(&req.id);

        // cas-0078: this start won the local lease, so a cloud claim another
        // agent of this database holds now moves here.
        if claim_info.is_some()
            && let (Some(claims), Some(holder)) = (peer_claims.clone(), cloud_local_holder.take())
        {
            let (id, agent, name) = (req.id.clone(), agent_id.clone(), agent_name.clone());
            let kind = task_claim_kind;
            let _ = peer_budget
                .run(move || claims.take_from_local(&id, kind, &holder, &agent, &name, cloud_duration))
                .await;
        }
        // cas-5f28: a standard agent's start also focuses the parent epic
        // (claimed locally above). Mirror that focus, and say when a peer on
        // another machine already works the same epic. A claim another agent
        // of this database holds stays with it; renewal moves it to whoever
        // holds the epic's local lease (cas-0078).
        if !is_worker && let Some(claims) = peer_claims.as_ref() {
            let parents: Vec<String> = task_store
                .get_dependencies(&req.id)
                .unwrap_or_default()
                .into_iter()
                .filter(|dep| dep.dep_type == crate::types::DependencyType::ParentChild)
                .filter_map(|dep| task_store.get(&dep.to_id).ok())
                .filter(|parent| parent.task_type == crate::types::TaskType::Epic)
                .map(|parent| parent.id)
                .collect();
            if !parents.is_empty() {
                use crate::cloud::peer_claims::{Acquire, ClaimKind};
                let (claims, agent, name, local) = (
                    claims.clone(),
                    agent_id.clone(),
                    agent_name.clone(),
                    std::sync::Arc::clone(&local_agents),
                );
                let answers = peer_budget
                    .run(move || {
                        parents
                            .into_iter()
                            .map(|parent| {
                                let answer = claims.acquire(
                                    &parent,
                                    ClaimKind::Epic,
                                    &agent,
                                    &name,
                                    cloud_duration,
                                    &|holder| local.contains(holder),
                                );
                                (parent, answer)
                            })
                            .collect::<Vec<_>>()
                    })
                    .await
                    .unwrap_or_default();
                for (parent, answer) in answers {
                    if let Acquire::PeerHolds(hold) = answer {
                        peer_notes.push_str(&shared_epic_note(&parent, &hold));
                    }
                }
            }
        }
        let actor = agent_store
            .get(&agent_id)
            .map(|a| a.name)
            .unwrap_or_else(|_| agent_id.clone());

        // For subtasks, show parent epic's worktree; for epics, show newly created worktree
        let wt_info = parent_worktree_info.or(worktree_info).unwrap_or_default();

        let _ = crate::hooks::handlers::session_hygiene::append_factory_session_event(
            &self.cas_root,
            "task_started",
            &[
                ("task_id", &req.id),
                ("title", &task.title),
                ("actor", &actor),
                ("assignee", task.assignee.as_deref().unwrap_or("")),
            ],
        );

        // cas-ea9c (GH #1005): the issues this task cites, read from disk
        // where the assigning supervisor or daemon attached them.
        let cited_issues = crate::github_issue_attach::cited_issue_section(&self.cas_root, &task)
            .map(|section| format!("\n\n📎 {section}"))
            .unwrap_or_default();
        // cas-3e41 (GH #993): the worker's first context for this task carries
        // the domain-matched rules and memories, bounded like the create and
        // spawn receipts. Empty when nothing matches.
        // cas-f205: a worker in a project with a production Neon branch is
        // told, in its first context, how to read production read-only.
        let readonly_line = if is_worker
            && let Some(project_root) = self.cas_root.parent()
            && let Ok(worktree) = std::env::var("CAS_CLONE_PATH")
            && std::path::Path::new(&worktree).is_dir()
        {
            // cas-1163: and, where the project has a dev or staging branch, how
            // the task's own database branch reaches it.
            [
                crate::db_branch::readonly_start_line(project_root, &self.cas_root, std::path::Path::new(&worktree), &task.id),
                crate::db_branch::auto_start_line(project_root, &self.cas_root, &task.id),
            ]
            .into_iter()
            .flatten()
            .map(|line| format!("\n\n{line}"))
            .collect::<String>()
        } else {
            String::new()
        };
        let start_guidance = format!("{}{}{readonly_line}", self.close_requirements(&task), start_guidance(&task));
        // cas-96a7: the predicted QA impact is reference context, not a
        // start-only instruction (bisected: brief starts overflowed from train
        // merge 818665b8ec, which added it here; 9abfce90a2 was green). It is saved and shown, but in a brief start
        // it is clipped with the other context instead of pushing the close
        // checks past the response budget.
        let prediction = qa_impact::predicted(self, &task);
        task_store.append_trusted_note(&task.id, &qa_impact::prediction_note(&prediction))
            .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR,
                format!("Task {} started, but saving its current QA impact failed: {error}", task.id)))?;
        let predicted_impact = format!("\n\n{prediction}");
        let related_context = self
            .related_recall_excluding(
                &task_recall_query(&task.title, &task.labels, &task.description),
                Some(&task.id),
            )
            .unwrap_or_default();

        // Diagnostics only: report the persisted boundary after a successful
        // start, including when an idempotent start observed another branch.
        let source_readback = super::query::recorded_source_readback(&task);
        let mut source_readback = if source_readback.is_empty() {
            source_readback
        } else {
            format!("\n{source_readback}")
        };
        if let (Some(start), Some(current)) = (
            task.deliverables.factory_branch_start.as_ref(),
            current_checkout_branch.as_deref(),
        ) && current != start.branch {
            source_readback.push_str(&format!(
                "WARNING: checkout branch {current} differs from recorded source branch {}.\n\
                 Keep working on {current}: commit and push your delivery, then ask the supervisor to use {prefix}task action=rebind_branch id={} (a rebind needs that pushed task commit); repeated start does not rebind.\n",
                start.branch, task.id,
                prefix = crate::mcp::tools::core::guidance::supervisor_prefix(),
            ));
        }
        if let Some(warning) = declared_repo_context.as_ref()
            .and_then(|context| super::repo_context::landed_task_warning(context, &task.id))
        {
            source_readback.push_str(&format!("\n{warning}\n"));
        }

        let repair_brief = repair_review.as_deref().map(super::repeat_review::mismatch_brief).unwrap_or_default();
        let acceptance_proof_warning = crate::task_assignment::acceptance_proof_warning(&task.acceptance_criteria);
        if brief {
            use super::query::{
                ReadClipping, TASK_PAGE_LIMIT, task_execution_state, task_read_target, task_scope,
                task_show_notes,
            };
            let mut clipping = ReadClipping::default();
            // Save start-only instructions before budgeting; full show cannot
            // otherwise recover warnings computed only during this start.
            let advisory = format!(
                "{source_readback}{peer_notes}{repair_brief}{acceptance_proof_warning}{}{}{}{}{}",
                blocker_warning,
                reused_factory_branch_reset.as_deref().unwrap_or_default(),
                unanchored_warning.unwrap_or_default(),
                wt_info,
                start_guidance,
            );
            let durable_recall = self
                .related_recall_context(
                    &task_recall_query(&task.title, &task.labels, &task.description),
                    Some(&task.id),
                    false,
                )
                .unwrap_or_default();
            let context = format!("{advisory}{durable_recall}{cited_issues}");
            let context = cas_store::task_note_markers::neutralize_new_markers(&context, None);
            let read_saved = || {
                task_store.get(&task.id).map_err(|error| {
                    Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!(
                            "Task {} started, but reading saved start instructions failed: {error}",
                            task.id
                        ),
                    )
                })
            };
            let mut saved = read_saved()?;
            // Only compare the most recent context, ignoring its timestamp and
            // any later progress notes. Lease display is intentionally transient.
            let previous = std::iter::once(0)
                .chain(saved.notes.match_indices("\n\n[").map(|(i, _)| i + 2))
                .filter_map(|offset| {
                    let entry = &saved.notes[offset..];
                    chrono::NaiveDateTime::parse_from_str(entry.get(..18)?, "[%Y-%m-%d %H:%M]")
                        .ok()?;
                    Some((offset, entry.get(18..)?.strip_prefix(" START CONTEXT")?))
                })
                .last();
            let existing = previous
                .filter(|(_, body)| {
                    body.strip_prefix(context.as_ref())
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with("\n\n["))
                })
                .map(|(offset, _)| offset);
            if existing.is_none() {
                let note = format!(
                    "[{}] START CONTEXT{context}",
                    chrono::Utc::now().format("%Y-%m-%d %H:%M"),
                );
                task_store.append_note(&task.id, &note).map_err(|error| Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    format!("Task {} started, but saving complete start instructions failed: {error}. Complete unsaved start advisories (read before acting):{advisory}", task.id),
                ))?;
                saved = read_saved()?;
                saved.notes.find(&note).ok_or_else(|| Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    "Task started, but its saved start instructions are unavailable; read task notes full=true before acting",
                ))?;
            }
            // Cloud reconciliation can reorder timestamped notes ahead of
            // undated history between start and notes. A tail offset from this
            // snapshot may then split UTF-8 or skip the instructions entirely.
            // Begin recovery at the stable document boundary instead.
            let navigation = format!(
                "\nStart advisories: task notes id={} offset=0 limit={TASK_PAGE_LIMIT} (follow next= to end and read the latest START CONTEXT before acting)\nAll start advisories: task notes id={} full=true",
                task.id, task.id
            );
            let state = task_execution_state(task_store.as_ref(), &task.id)?;
            let target = task_read_target(task_store.as_ref(), &saved)?;
            let details = self.task_read_details(&saved, target, state.as_ref(), true)?;
            let execution_state = state.map(|state| format!("Structured execution state: {state}"));
            let cited_pointer =
                crate::github_issue_attach::cited_issue_lines(&self.cas_root, &task)
                    .into_iter()
                    .next()
                    .map(|line| format!("Cited issue: {line}"))
                    .unwrap_or_default();
            let optional = format!(
                "\n{}\nNotes:\n{}\n{}\n{}\n{}\n{}",
                clipping.excerpt(&execution_state.unwrap_or_default(), 120),
                task_show_notes(&task.notes, &task.id, &mut clipping),
                task_scope(&task, &mut clipping),
                clipping.excerpt(&cited_pointer, 220),
                clipping.excerpt(predicted_impact.trim_start(), 600),
                clipping.excerpt(&related_context, 120),
            );
            let prefix = format!(
                "Started task: {} - {}\nDelivery mode: {}{}\n",
                task.id,
                clipping.excerpt(&task.title, 60),
                task.delivery_mode,
                claim_info.unwrap_or_default(),
            );
            return Ok(Self::success(details.render(
                &task.id, "show", &prefix, &navigation, clipping.clipped, |available| {
                    if let Some(fit) = close_ops::gate_preflight::cut_to_fit(&advisory, available) {
                        format!("{fit}{optional}")
                    } else {
                        let overflow = "\nStart advisories exceed the response budget. Read the saved start advisories below BEFORE acting.";
                        if overflow.len() + readonly_line.len() <= available {
                            format!("{overflow}{readonly_line}{optional}")
                        } else {
                            format!("{overflow}{optional}")
                        }
                    }
                },
            )));
        }

        let claim_info = if peer_notes.is_empty() {
            claim_info
        } else {
            Some(format!("{}{peer_notes}", claim_info.unwrap_or_default()))
        };

        Ok(Self::success(format!(
            "Started task: {} - {}\nDelivery mode: {}{}{}{repair_brief}{acceptance_proof_warning}{}{}{}{}{}{}{}{}{}{}{}",
            req.id,
            task.title,
            task.delivery_mode,
            claim_info.unwrap_or_default(),
            source_readback,
            reused_factory_branch_reset.as_deref().unwrap_or_default(),
            blocker_warning,
            // cas-156b: placed directly after the claim line so the nativity
            // warning cannot be pushed out of view by long sibling-note or
            // worktree blocks.
            unanchored_warning.unwrap_or_default(),
            cited_issues,
            related_context,
            epic_ownership_info.unwrap_or_default(),
            wt_info,
            sibling_notes_info.unwrap_or_default(),
            self.workflow_guidance(),
            start_guidance,
            predicted_impact,
        )))
    }
}

#[cfg(test)]
mod factory_epic_owner_tests {
    use super::resolve_factory_epic_owner;

    #[test]
    fn test_9fff_factory_epic_owner_prefers_agent_id() {
        let owner = resolve_factory_epic_owner(
            Some("agent-uuid".into()),
            Some("display-name".into()),
            Some("session".into()),
        )
        .unwrap();
        assert_eq!(owner, "agent-uuid");
    }

    #[test]
    fn test_9fff_factory_epic_owner_falls_back_to_name_then_session() {
        assert_eq!(
            resolve_factory_epic_owner(None, Some("owner-sup".into()), Some("sess".into()))
                .unwrap(),
            "owner-sup"
        );
        assert_eq!(
            resolve_factory_epic_owner(None, None, Some("sess-only".into())).unwrap(),
            "sess-only"
        );
    }

    #[test]
    fn test_9fff_factory_epic_create_rejects_when_identity_unresolvable() {
        let err = resolve_factory_epic_owner(None, None, None).unwrap_err();

        // Empty strings must not count as identity either.
        let err_empty =
            resolve_factory_epic_owner(Some("  ".into()), Some("".into()), None).unwrap_err();
    }

    /// cas-cc74: create write boundary trims owner identity before store.
    #[test]
    fn test_cc74_factory_epic_owner_trims_whitespace() {
        let owner =
            resolve_factory_epic_owner(Some("  agent-uuid  ".into()), Some("display".into()), None)
                .unwrap();
        assert_eq!(owner, "agent-uuid");
    }
}

#[cfg(test)]
mod demo_statement_gate_tests {
    use super::validate_demo_statement_requirement;
    use crate::types::TaskType;

    fn labels(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    #[test]
    fn user_facing_label_requires_non_empty_demo_statement() {
        let error = validate_demo_statement_requirement(
            TaskType::Feature,
            &labels(&["ui"]),
            None,
            false,
            false,
            &labels(&["ui", "frontend"]),
        )
        .unwrap_err();
    }

    #[test]
    fn user_facing_label_accepts_non_empty_demo_statement() {
        validate_demo_statement_requirement(
            TaskType::Feature,
            &labels(&["UI"]),
            Some(" As a reader, I open the page and see the result. "),
            false,
            false,
            &labels(&["ui"]),
        )
        .unwrap();
    }

    #[test]
    fn epics_and_unlabeled_tasks_are_unaffected() {
        validate_demo_statement_requirement(
            TaskType::Epic,
            &labels(&["frontend"]),
            None,
            false,
            false,
            &labels(&["frontend"]),
        )
        .unwrap();
        validate_demo_statement_requirement(
            TaskType::Task,
            &labels(&["internal"]),
            None,
            false,
            false,
            &labels(&["ui"]),
        )
        .unwrap();
    }

    #[test]
    fn supervisor_override_bypasses_gate_but_not_role_check() {
        validate_demo_statement_requirement(
            TaskType::Task,
            &labels(&["commander"]),
            None,
            true,
            true,
            &labels(&["commander"]),
        )
        .unwrap();
        let error = validate_demo_statement_requirement(
            TaskType::Task,
            &labels(&["commander"]),
            None,
            true,
            false,
            &labels(&["commander"]),
        )
        .unwrap_err();
    }

    #[test]
    fn configured_label_list_controls_the_gate() {
        validate_demo_statement_requirement(
            TaskType::Task,
            &labels(&["mobile"]),
            None,
            false,
            false,
            &labels(&["mobile"]),
        )
        .unwrap_err();
        validate_demo_statement_requirement(
            TaskType::Task,
            &labels(&["mobile"]),
            None,
            false,
            false,
            &labels(&["ui"]),
        )
        .unwrap();
    }
}

/// Response-level regression coverage for GH #257. Recall must be useful at
/// the decision point, but a project with no prior context must receive the
/// exact legacy create receipt rather than a permanent empty heading.
#[cfg(test)]
mod related_recall_response_tests {
    use super::*;
    use crate::test_support::TestEnvGuard;
    use cas_types::Entry;
    use tempfile::TempDir;

    fn text(result: CallToolResult) -> String {
        result
            .content
            .into_iter()
            .filter_map(|content| match content {
                rmcp::model::ContentBlock::Text(text) => Some(text.text),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn duplicate_title_similarity_flags_near_identical_titles_but_not_unrelated_work() {
        assert!(
            title_similarity(
                "Guard concurrent supervisors against planning race",
                "Guard concurrent supervisors against planning race conditions",
            ) >= DUPLICATE_TITLE_SIMILARITY_THRESHOLD
        );
        assert!(
            title_similarity(
                "Guard concurrent supervisors against planning race",
                "Add release note Slack publication receipts",
            ) < DUPLICATE_TITLE_SIMILARITY_THRESHOLD
        );
        assert_eq!(title_similarity("Task A", "Task B"), 0.0);
        assert_eq!(
            title_similarity(
                "Task A — no-dep-found error regression",
                "Task B — no-dep-found error regression",
            ),
            0.0
        );
    }

    /// cas-60e3 (GH #1006 item 2): a child created under an epic repeats the
    /// epic's identifiers; the epic is not its duplicate. A near-identical
    /// sibling still shows up, but only as a warning on the receipt. A
    /// matching task outside the epic still requires confirmation.
    #[tokio::test]
    async fn duplicate_check_skips_the_parent_epic_and_only_warns_on_siblings() {
        let temp = TempDir::new().expect("temporary project");
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        let identifiers = "Migrate refund readers in payments.service.ts:412 and \
                           refunds.controller.ts:88 to read paymentIntentId from the payments table";

        // Seed the epic straight into the store: a factory epic create needs
        // a resolvable agent identity for epic_verification_owner, and this
        // test is about the child's duplicate check, not epic creation.
        let store = core.open_task_store().expect("task store");
        store.init().expect("initialize task store");
        let mut epic = Task::new(
            "cas-60e3-epic".into(),
            "Payments SOW: refund readers read the payments table".into(),
        );
        epic.task_type = TaskType::Epic;
        epic.description = identifiers.to_string();
        store.add(&epic).expect("add epic");
        let epic_id = epic.id.clone();

        let mut first = child_request(
            "E1.8 refund readers read the payments table",
            epic_id.clone(),
        );
        first.description = Some(identifiers.to_string());
        let created = core
            .cas_task_create(Parameters(first))
            .await
            .expect("a child that repeats its epic's identifiers is not a duplicate of the epic");
        let text = format!("{:?}", created.content);
        assert!(!text.contains("SIBLING OVERLAP"), "{text}");
        let first_id = core
            .open_task_store()
            .expect("task store")
            .list(None)
            .expect("list tasks")
            .into_iter()
            .find(|task| task.title.starts_with("E1.8"))
            .expect("first child")
            .id;

        let mut second = child_request(
            "E1.9 refund readers read the payments table",
            epic_id.clone(),
        );
        second.description = Some(identifiers.to_string());
        let created = core
            .cas_task_create(Parameters(second))
            .await
            .expect("a sibling overlap never blocks creation");
        let text = format!("{:?}", created.content);
        assert!(
            text.contains("SIBLING OVERLAP") && text.contains(&first_id),
            "the sibling overlap is reported on the receipt: {text}"
        );
        assert!(
            !text.contains(&epic_id),
            "the parent epic is never named: {text}"
        );

        let outside = core
            .cas_task_create(Parameters(described_task_request(
                "E1.10 refund readers read the payments table",
                identifiers,
            )))
            .await
            .expect_err("a matching task outside the epic still needs confirmation");
    }

    #[tokio::test]
    async fn peer_created_task_searches_by_id_and_blocks_identical_sibling_recreation() {
        let temp = TempDir::new().expect("temporary project");
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        let store = core.open_task_store().expect("task store");
        store.init().expect("initialize task store");

        let mut epic = Task::new("cas-ep16".into(), "Search freshness epic".into());
        epic.task_type = TaskType::Epic;
        store.add(&epic).expect("add epic");
        let peer_task = Task::new(
            "cas-1668".into(),
            "Quasar marigold dependency reconciliation".into(),
        );
        store
            .create_atomic(
                &peer_task,
                &[],
                Some(&epic.id),
                None,
            )
            .expect("persist peer-created task and parent edge");

        let id_results = core
            .cas_search(Parameters(SearchRequest {
                query: peer_task.id.clone(),
                limit: 10,
                doc_type: Some("task".to_string()),
                scope: "all".to_string(),
                tags: None,
            }))
            .await
            .expect("search by canonical task ID");
        let id_results = text(id_results);
        assert!(id_results.contains(&peer_task.id), "{id_results}");

        let semantic_results = core
            .cas_search(Parameters(SearchRequest {
                query: "quasar marigold dependency".to_string(),
                limit: 10,
                doc_type: Some("task".to_string()),
                scope: "all".to_string(),
                tags: None,
            }))
            .await
            .expect("search peer-created task by content");
        let semantic_results = text(semantic_results);
        assert!(semantic_results.contains(&peer_task.id), "{semantic_results}");

        let mut changed_task = peer_task.clone();
        changed_task.title.push_str(" updated");
        store.update(&changed_task).expect("update one canonical task");
        let search_index = core.open_search_index().expect("search index");
        let refreshed = search_index
            .refresh_tasks(&store.list(None).expect("list tasks after update"))
            .expect("refresh changed task");
        assert_eq!(refreshed, 1, "only the updated task document is rewritten");

        let before = store.list(None).expect("list tasks before duplicate").len();
        let mut duplicate = child_request(&changed_task.title, epic.id.clone());
        duplicate.description = Some(changed_task.description.clone());
        let error = core
            .cas_task_create(Parameters(duplicate))
            .await
            .expect_err("identical sibling work must offer reuse before writing");
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
        assert!(error.message.contains(&peer_task.id), "{}", error.message);
        assert_eq!(
            store.list(None).expect("list tasks after duplicate").len(),
            before
        );
    }

    #[tokio::test]
    async fn sibling_safety_block_does_not_hide_distinct_scope_cas_8bcb() {
        let mut env = TestEnvGuard::temp_home();
        env.set("CAS_SESSION_ID", "boilerplate-planner");
        std::fs::create_dir_all(env.home().join("project")).unwrap();
        let core = CasCore::with_daemon(env.home().join("project"), None, None);
        let store = core.open_task_store().unwrap();
        store.init().unwrap();
        let mut epic = Task::new("cas-safety-epic".into(), "QA journeys".into());
        epic.task_type = TaskType::Epic;
        store.add(&epic).unwrap();
        let safety = "SAFETY: never read backend .env; stub /api/ and abort production hosts.\n\
                      BUILD: NUXT_SSR=false; use 200.html and tests/auth.setup.ts.\n\
                      DELIVER: ledger rows PASS or FAIL; all HARD assertions apply.";
        for (title, scope) in [
            ("Walk checkout", "Verify checkout-payment on /checkout in pages/checkout.vue."),
            ("Walk account", "Verify account-profile on /account in pages/account.vue."),
            ("Walk search", "Verify search-results on /search in pages/search.vue."),
        ] {
            let mut request = child_request(title, epic.id.clone());
            request.description = Some(format!("{scope}\n\n{safety}"));
            let receipt = text(core.cas_task_create(Parameters(request)).await.unwrap());
            assert!(!receipt.contains("SIBLING OVERLAP"), "{title}: {receipt}");
        }
        let mut duplicate = child_request("Inspect payment journey", epic.id.clone());
        duplicate.description = Some(format!(
            "Check checkout-payment on /checkout in pages/checkout.vue for a completed order.\n\n{safety}"
        ));
        let receipt = text(core.cas_task_create(Parameters(duplicate)).await.unwrap());
        assert!(receipt.contains("SIBLING OVERLAP"), "genuine scope overlap: {receipt}");
        assert!(receipt.contains("pages/checkout.vue"), "{receipt}");
        assert!(!receipt.contains("overlapping identifiers: .env"), "{receipt}");

        // Shared scope in just a pair is not epic-wide boilerplate, even
        // when the two briefs also repeat the real safety block.
        let settlement = "Read ledgerStore in src/ledger.ts.\nRepair settlementReader in src/settlement.ts.";
        for (title, scope, should_warn) in [
            ("Inspect settlement storage", "Unique extraction scope.", false),
            ("Repair settlement history", "Unique history scope.", true),
        ] {
            let mut request = child_request(title, epic.id.clone());
            request.description = Some(format!("{scope}\n\n{settlement}\n\n{safety}"));
            let receipt = text(core.cas_task_create(Parameters(request)).await.unwrap());
            assert_eq!(receipt.contains("SIBLING OVERLAP"), should_warn, "{title}: {receipt}");
            if should_warn {
                assert!(receipt.contains("ledgerStore"), "pair-only scope stays visible: {receipt}");
            }
        }
    }

    #[tokio::test]
    async fn generic_identifier_overlap_does_not_warn_cas_b8ad() {
        let mut env = TestEnvGuard::temp_home();
        for key in ["CAS_FACTORY_MODE", "CAS_FACTORY_SESSION", "CAS_AGENT_ROLE", "CAS_AGENT_ID",
            "CAS_AGENT_NAME", "CAS_ROOT", "CAS_CLONE_PATH", "CAS_SESSION_ID"] {
            env.remove(key);
        }
        let temp = TempDir::new().unwrap();
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        core.cas_task_create(Parameters(described_task_request(
            "Publish batch one release notes",
            "Do NOT repeat before/after report. Describe payment chargeback rollout with ledger audit.",
        ))).await.unwrap();
        core.cas_task_create(Parameters(described_task_request(
            "Publish batch two release notes",
            "Do NOT repeat before/after report. Describe search ranking rollout with cursor query.",
        ))).await.expect("NOT and before/after are generic prose, not shared identifiers");
    }

    #[tokio::test]
    async fn generic_only_title_overlap_requires_near_identity_cas_b8ad() {
        let mut env = TestEnvGuard::temp_home();
        for key in ["CAS_FACTORY_MODE", "CAS_FACTORY_SESSION", "CAS_AGENT_ROLE", "CAS_AGENT_ID",
            "CAS_AGENT_NAME", "CAS_ROOT", "CAS_CLONE_PATH", "CAS_SESSION_ID"] {
            env.remove(key);
        }
        let temp = TempDir::new().unwrap();
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        core.cas_task_create(Parameters(plain_task_request("Publish release notes report"))).await.unwrap();
        core.cas_task_create(Parameters(plain_task_request("Publish release notes report before")))
            .await.expect("generic-only title overlap needs a higher threshold");
        let warning = core.cas_task_create(Parameters(plain_task_request("Publish release notes report")))
            .await.expect_err("an exact duplicate title still warns");
    }

    #[tokio::test]
    async fn duplicate_description_warning_flags_the_gh679_pair() {
        let temp = TempDir::new().expect("temporary project");
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        let first_title = "Backend: workspaces are still created container-less on 3 phone-based paths, and 3 divergent \"ensure default container\" seams exist ('ideas' / 'Inbox' / SMS-import)";
        let first_description = "The ensureDefaultProjects function remains divergent at phone-workspace.service.ts:158/687/1031. The 'ideas', 'Inbox', and SMS-import seams all need the same backfill.";
        let second_title = "Backend: wire ensureDefaultProjects into the three phone-based workspace creation paths + unify the three divergent default-container seams";
        let second_description = "Wire ensureDefaultProjects into phone-workspace.service.ts:158/687/1031, unifying the 'ideas', 'Inbox', and SMS-import seams and applying the same backfill.";

        core.cas_task_create(Parameters(described_task_request(
            first_title,
            first_description,
        )))
        .await
        .expect("the original GH #679 task should be created");
        let original_id = core
            .open_task_store()
            .expect("task store")
            .list(None)
            .expect("list tasks")
            .into_iter()
            .find(|task| task.title == first_title)
            .expect("original GH #679 task")
            .id;

        let warning = core
            .cas_task_create(Parameters(described_task_request(
                second_title,
                second_description,
            )))
            .await
            .expect_err("the GH #679 twin must require confirmation");
        assert_eq!(warning.code, ErrorCode::INVALID_PARAMS);
        assert!(warning.message.contains(&original_id), "{}", warning.message);
        for identifier in [
            "ensuredefaultprojects",
            "phone-workspace.service.ts:158",
            "phone-workspace.service.ts:687",
            "phone-workspace.service.ts:1031",
            "ideas",
            "inbox",
            "sms-import",
        ] {
            assert!(
                warning.message.to_ascii_lowercase().contains(identifier),
                "warning must name overlapping identifier {identifier:?}: {}",
                warning.message
            );
        }
    }

    #[tokio::test]
    async fn generic_description_overlap_does_not_warn_for_distinct_tasks() {
        let temp = TempDir::new().expect("temporary project");
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        let pairs = [
            (
                (
                    "Backend: improve workspace creation metrics",
                    "Update backend service behavior and add tests for the workspace workflow.",
                ),
                (
                    "Backend: improve workspace deletion metrics",
                    "Update backend service behavior and add tests for the account workflow.",
                ),
            ),
            (
                (
                    "Add task lifecycle logging",
                    "Review the service changes and update the integration tests for the release.",
                ),
                (
                    "Remove task lifecycle logging",
                    "Review the service changes and update the unit tests for the release.",
                ),
            ),
            (
                (
                    "Handle API timeout errors",
                    "Improve error handling in the client and document the expected behavior.",
                ),
                (
                    "Handle API retry errors",
                    "Improve error handling in the server and document the expected behavior.",
                ),
            ),
        ];

        for ((first_title, first_description), (second_title, second_description)) in pairs {
            core.cas_task_create(Parameters(described_task_request(
                first_title,
                first_description,
            )))
            .await
            .expect("distinct first task should be created");
            core.cas_task_create(Parameters(described_task_request(
                second_title,
                second_description,
            )))
            .await
            .unwrap_or_else(|error| {
                panic!("generic overlap must not warn for distinct task {second_title:?}: {error}")
            });
        }
    }

    #[tokio::test]
    async fn duplicate_title_warning_keeps_short_distinguishing_tokens() {
        let temp = TempDir::new().expect("temp project");
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);

        for (first, second) in [("Task A", "Task B"), ("List task 0", "List task 1")] {
            core.cas_task_create(Parameters(plain_task_request(first)))
                .await
                .unwrap_or_else(|error| panic!("{first:?} should create: {error}"));
            core.cas_task_create(Parameters(plain_task_request(second)))
                .await
                .unwrap_or_else(|error| {
                    panic!(
                        "{second:?} must not trigger a duplicate warning after {first:?}: {error}"
                    )
                });
        }
    }

    fn epic_request(title: &str, description: &str) -> TaskCreateRequest {
        TaskCreateRequest {
            title: title.to_string(),
            description: Some(description.to_string()),
            priority: 2,
            task_type: "epic".to_string(),
            risk: Some("none".to_string()),
            door: None,
            review_dispatch_id: None,
            proof_targets: None,
            supervisor_override: None,
            reason: None,
            labels: None,
            notes: None,
            blocked_by: None,
            design: None,
            acceptance_criteria: None,
            external_ref: None,
            assignee: None,
            demo_statement: None,
            execution_note: None,
            epic: None,
            depth: None,
        }
    }

    fn child_request(title: &str, epic: String) -> TaskCreateRequest {
        TaskCreateRequest {
            title: title.to_string(),
            description: Some("A child planned under the test epic.".to_string()),
            priority: 2,
            task_type: "task".to_string(),
            risk: Some("none".to_string()),
            door: None,
            review_dispatch_id: None,
            proof_targets: None,
            supervisor_override: None,
            reason: None,
            labels: None,
            notes: None,
            blocked_by: None,
            design: None,
            acceptance_criteria: None,
            external_ref: None,
            assignee: None,
            demo_statement: None,
            execution_note: None,
            epic: Some(epic),
            depth: None,
        }
    }

    fn plain_task_request(title: &str) -> TaskCreateRequest {
        TaskCreateRequest {
            title: title.to_string(),
            description: None,
            priority: 2,
            task_type: "task".to_string(),
            risk: Some("none".to_string()),
            door: None,
            review_dispatch_id: None,
            proof_targets: None,
            supervisor_override: None,
            reason: None,
            labels: None,
            notes: None,
            blocked_by: None,
            design: None,
            acceptance_criteria: None,
            external_ref: None,
            assignee: None,
            demo_statement: None,
            execution_note: None,
            epic: None,
            depth: None,
        }
    }

    #[tokio::test]
    async fn create_path_leaves_risk_and_proof_targets_optional_without_an_advisory() {
        let _env = TestEnvGuard::temp_home();
        let temp = TempDir::new().expect("temporary project");
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        for risk in [None, Some("blast-radius")] {
            let mut request = plain_task_request(if risk.is_none() { "Repair gear rotation" } else { "Index document storage" });
            request.risk = risk.map(str::to_owned);
            core.cas_task_create(Parameters(request)).await.unwrap();
        }
        let tasks = core.open_task_store().unwrap().list(None).unwrap();
        assert_eq!(tasks.len(), 2);
        assert!(tasks.iter().all(|task| task.proof_targets.is_empty()));
        assert!(tasks.iter().any(|task| task.risk.is_empty()));
        assert!(tasks.iter().any(|task| task.risk == [cas_types::TaskRisk::BlastRadius]));
        assert!(tasks.iter().all(|task| crate::gates::codes_in(&task.notes).is_empty()));
    }

    #[tokio::test]
    async fn task_mutations_warn_only_when_acceptance_proof_needs_a_later_stage() {
        let mut env = TestEnvGuard::temp_home();
        env.set("CAS_SESSION_ID", "acceptance-proof-timing-test");
        let temp = TempDir::new().unwrap();
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        let store = core.open_task_store().unwrap();
        let delayed = "Before merging, require a one-hour post-deploy measurement of p95 latency.";
        let observable = "Collect p95 latency after deployment to staging. \
                          Measure production latency after deployment as a follow-up.";
        let assert_advisory = |result: CallToolResult, expected| {
            assert_ne!(result.is_error, Some(true));
            let response = text(result);
            assert_eq!(
                crate::gates::codes_in(&response).contains(&"N-108"),
                expected,
                "{response}"
            );
        };

        for (title, initial, replacement, warns_on_create) in [
            ("Measure checkout latency", delayed, observable, true),
            ("Check search performance", observable, delayed, false),
        ] {
            let mut request = plain_task_request(title);
            request.acceptance_criteria = Some(initial.into());
            assert_advisory(
                core.cas_task_create(Parameters(request)).await.unwrap(),
                warns_on_create,
            );
            let id = store.list(None).unwrap().into_iter().find(|task| task.title == title).unwrap().id;

            let request = serde_json::from_value(serde_json::json!({
                "id": id, "acceptance_criteria": replacement,
            })).unwrap();
            assert_advisory(
                core.cas_task_update(Parameters(request)).await.unwrap(),
                !warns_on_create,
            );
            assert_advisory(
                core.cas_task_start(Parameters(IdRequest { id: id.clone() })).await.unwrap(),
                !warns_on_create,
            );

            let saved = store.get(&id).unwrap();
            assert_eq!(saved.acceptance_criteria, replacement);
            assert_eq!(saved.status, TaskStatus::InProgress);
            assert_eq!(crate::gates::codes_in(&saved.notes).contains(&"N-108"), !warns_on_create);
        }
    }


    #[tokio::test]
    async fn platform_risk_without_title_prefix_warns_on_create_and_update_gh_2314() {
        let _env = TestEnvGuard::temp_home();
        let temp = TempDir::new().expect("temporary project");
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        let warning = crate::factory_build_routing::platform_prefix_warning(
            "Repair gear rotation", &[cas_types::TaskRisk::Platform],
        ).expect("an unprefixed platform-risk title warns");
        let create = |title: &str| {
            let mut request = plain_task_request(title);
            request.risk = Some("platform".to_string());
            request
        };
        let bare = text(core.cas_task_create(Parameters(create("Repair gear rotation"))).await.unwrap());
        assert!(bare.contains(&warning), "{bare}");
        let pinned = text(core.cas_task_create(Parameters(create("Linux: swap spindle bearings"))).await.unwrap());
        assert!(!pinned.contains(&warning), "{pinned}");

        let id = core.open_task_store().unwrap().list(None).unwrap().into_iter()
            .find(|task| task.title == "Linux: swap spindle bearings").unwrap().id;
        for (fields, warns) in [
            (serde_json::json!({"title": "Calibrate lens focus"}), true),
            (serde_json::json!({"title": "macOS: swap spindle bearings"}), false),
        ] {
            let mut fields = fields;
            fields["id"] = serde_json::json!(id);
            let request: crate::mcp::tools::types::TaskUpdateRequest = serde_json::from_value(fields).unwrap();
            let updated = text(core.cas_task_update(Parameters(request)).await.unwrap());
            assert_eq!(updated.contains(&warning), warns, "{updated}");
        }
    }

    #[tokio::test]
    async fn standalone_create_targets_main_without_creating_a_train() {
        let _env = TestEnvGuard::temp_home();
        crate::store::known_repos::ensure_host_schema().unwrap();
        let temp = TempDir::new().unwrap();
        let repo = temp.path();
        for args in [vec!["init", "-q", "-b", "main"], vec!["-c", "user.name=Fixture", "-c", "user.email=fixture@example.test", "commit", "--allow-empty", "-qm", "base"], vec!["remote", "add", "origin", "https://github.com/example/target-test.git"]] {
            assert!(crate::bounded_process::Command::new("git").current_dir(repo).args(args).status().unwrap().success());
        }
        let root = crate::store::init_cas_dir(repo).unwrap();
        std::fs::write(root.join("config.toml"), "[factory]\nrelease_train = true\n").unwrap();
        let core = CasCore::with_daemon(root, None, None);
        let response = core.cas_task_create(Parameters(plain_task_request("Repair gear bearings"))).await.unwrap();
        let store = core.open_task_store().unwrap();
        let tasks = store.list(None).unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].deliverables.work_target.as_ref().map(|target| target.target_branch.as_str()), Some("main"), "{response:?}");
        assert!(store.get_parent_epic(&tasks[0].id).unwrap().is_none());
        assert!(tasks.iter().all(|task| task.task_type != TaskType::Epic));
    }

    #[tokio::test]
    async fn standalone_create_in_fresh_git_init_warns_without_blocking() {
        let temp = TempDir::new().expect("temporary project");
        let repo = temp.path();
        assert!(
            crate::bounded_process::Command::new("git")
                .args(["init", "-q", "-b", "main"])
                .current_dir(repo)
                .status()
                .unwrap()
                .success()
        );
        let core = CasCore::with_daemon(repo.to_path_buf(), None, None);
        let receipt = text(
            core.cas_task_create(Parameters(plain_task_request("Fresh project task")))
                .await
                .expect("missing commit and origin must not block task creation"),
        );
        assert!(receipt.contains("WORK TARGET UNRESOLVED"), "{receipt}");
        assert!(receipt.contains("epic_base_branch"), "{receipt}");
        assert!(receipt.contains("target_branch"), "{receipt}");
        let task = core
            .open_task_store()
            .unwrap()
            .list(None)
            .unwrap()
            .pop()
            .expect("task persisted");
        assert!(task.deliverables.work_target.is_none());

        std::fs::create_dir_all(repo.join(".cas")).unwrap();
        std::fs::write(
            repo.join(".cas/config.toml"),
            "[factory]\nepic_base_branch = \"bad..branch\"\n",
        )
        .unwrap();
        assert!(
            crate::bounded_process::Command::new("git")
                .args([
                    "remote",
                    "add",
                    "origin",
                    "https://github.com/example/fresh-project.git",
                ])
                .current_dir(repo)
                .status()
                .unwrap()
                .success()
        );
        let invalid_target_receipt = text(
            core.cas_task_create(Parameters(plain_task_request("Invalid target task")))
                .await
                .expect("invalid configured target must not block task creation"),
        );
        assert!(
            invalid_target_receipt.contains("WORK TARGET UNRESOLVED")
                && invalid_target_receipt.contains("target_branch"),
            "{invalid_target_receipt}"
        );
        let invalid_target_task = core
            .open_task_store()
            .unwrap()
            .list(None)
            .unwrap()
            .into_iter()
            .find(|task| task.title == "Invalid target task")
            .expect("task persisted despite invalid target");
        assert!(invalid_target_task.deliverables.work_target.is_none());
    }

    /// GH #2507: only a factory task that names no mode, in a repository with
    /// no `origin`, leaves the `push_branch` default.
    #[tokio::test]
    async fn remote_less_factory_task_defaults_to_local_merge_gh_2507() {
        use cas_types::DeliveryMode::{LocalMerge, PushBranch};

        let mut env = TestEnvGuard::temp_home();
        for key in ["CAS_FACTORY_SESSION", "CAS_AGENT_ROLE", "CAS_AGENT_ID",
            "CAS_AGENT_NAME", "CAS_ROOT", "CAS_CLONE_PATH", "CAS_SESSION_ID"] {
            env.remove(key);
        }
        env.set("CAS_FACTORY_MODE", "1");
        crate::store::known_repos::ensure_host_schema().unwrap();
        let (_temp, repo) = epic_lane_repo();
        let core = CasCore::with_daemon(epic_lane_cas_root(&repo), None, None);
        let store = core.open_task_store().unwrap();
        let mode_of = |title: &str| {
            store.list(None).unwrap().into_iter()
                .find(|task| task.title == title).expect(title).delivery_mode
        };

        core.cas_task_create(Parameters(plain_task_request("Rotate the signing keys")))
            .await.unwrap();
        assert_eq!(mode_of("Rotate the signing keys"), PushBranch, "origin present");

        epic_lane_git(&repo, &["remote", "remove", "origin"]);
        core.cas_task_create(Parameters(plain_task_request("Render invoices as PDF")))
            .await.unwrap();
        assert_eq!(mode_of("Render invoices as PDF"), LocalMerge, "origin absent");

        core.cas_task_create_with_delivery_mode(
            plain_task_request("Tune search ranking"), None, None, false, Some("push_branch"),
        ).await.unwrap();
        assert_eq!(mode_of("Tune search ranking"), PushBranch, "explicit choice kept");

        env.remove("CAS_FACTORY_MODE");
        core.cas_task_create(Parameters(plain_task_request("Archive stale workspaces")))
            .await.unwrap();
        assert_eq!(mode_of("Archive stale workspaces"), PushBranch, "non-factory unchanged");
    }

    #[tokio::test]
    async fn create_supervisor_assignee_skips_worker_staleness_cas_9197() {
        use cas_types::{Agent, AgentRole};

        let mut env = TestEnvGuard::temp_home();
        for key in ["CAS_FACTORY_SESSION", "CAS_AGENT_ROLE", "CAS_AGENT_ID",
            "CAS_AGENT_NAME", "CAS_ROOT", "CAS_CLONE_PATH", "CAS_SESSION_ID"] {
            env.remove(key);
        }
        env.set("CAS_FACTORY_MODE", "1");
        crate::store::known_repos::ensure_host_schema().unwrap();
        let temp = TempDir::new().unwrap();
        let repo = temp.path();
        let git = |args: &[&str]| {
            let output = crate::bounded_process::Command::new("git")
                .args(args).current_dir(repo).output().unwrap();
            assert!(output.status.success(), "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr));
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "test@example.com"]);
        std::fs::write(repo.join("file"), "base").unwrap();
        git(&["add", "file"]);
        git(&["commit", "-qm", "base"]);
        git(&["checkout", "-qb", "epic/fixture"]);
        std::fs::write(repo.join("file"), "epic advance").unwrap();
        git(&["commit", "-qam", "advance"]);
        git(&["checkout", "-q", "main"]);
        let before = git(&["rev-parse", "HEAD"]);
        let root = crate::store::init_cas_dir(repo).unwrap();
        std::fs::write(root.join("config.toml"),
            "[project]\ncanonical_id=\"github.com/acme/fixture\"\n[factory]\nwarn_stale_assignment=true\nblock_stale_assignment=true\nstale_threshold_commits=1\n").unwrap();
        assert_eq!(crate::mcp::tools::count_unheld_behind(repo, "epic/fixture"), Some(1));
        let core = CasCore::with_daemon(root.clone(), None, None);
        let agents = core.open_agent_store().unwrap();
        let caller = Agent::new_with_role("caller-id".into(), "filing-worker".into(), AgentRole::Worker);
        agents.register(&caller).unwrap();
        core.set_agent_id_for_testing(caller.id);
        // Same checkout and stale target: only the assignee's role differs.
        let tasks = core.open_task_store().unwrap();
        for (role, id, name, title) in [
            (AgentRole::Worker, "worker-id", "stale-worker", "Repair payment reader"),
            (AgentRole::Supervisor, "supervisor-id", "live-supervisor", "Correct invoice totals"),
        ] {
            let mut assignee = Agent::new_with_role(id.into(), name.into(), role);
            assignee.metadata.insert("clone_path".into(), repo.to_string_lossy().into_owned());
            agents.register(&assignee).unwrap();
            // UUID normalization must also survive the supervisor exemption.
            let mut request = plain_task_request(title);
            request.assignee = Some(id.into());
            let result = core.cas_task_create_with_target(
                request, None, Some("epic/fixture"), false,
            ).await;
            if role == AgentRole::Worker {
                let error = result.expect_err("stale worker assignment stays guarded");
                assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
                assert!(tasks.list(None).unwrap().is_empty());
            } else {
                result.expect("supervisor checkout is not a worker lane");
                let saved = tasks.list(None).unwrap();
                assert_eq!(saved.len(), 1);
                assert_eq!(saved[0].assignee.as_deref(), Some(name));
                assert_eq!(saved[0].deliverables.work_target.as_ref().unwrap().target_branch,
                    "epic/fixture");
            }
        }
        assert_eq!(git(&["rev-parse", "HEAD"]), before, "assignment preserves the checkout");
    }

    // pin: queued dispatch preserves the test policy: worker-owned close and
    // the docs-only acceptance-check exception for no-code tasks.
    #[tokio::test]
    async fn gh1123_create_with_live_assignee_queues_dispatch() {
        let temp = TempDir::new().unwrap();
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        let mut worker = cas_types::Agent::new_with_role("worker-id".into(), "assigned-worker".into(), cas_types::AgentRole::Worker);
        worker.factory_session = Some("assignment-session".into());
        worker.metadata.insert("cli".into(), "codex".into());
        core.open_agent_store().unwrap().register(&worker).unwrap();
        let mut request = plain_task_request("Assigned creation dispatch");
        request.assignee = Some(worker.name.clone());
        core.cas_task_create(Parameters(request)).await.unwrap();
        let task = core.open_task_store().unwrap().list(None).unwrap().pop().unwrap();
        let queue = crate::store::open_prompt_queue_store(&core.cas_root).unwrap();
        let rows = queue.peek_for_targets(&[&worker.name], Some("assignment-session"), 10).unwrap();
        assert_eq!(rows.len(), 1, "assigned creation must persist one dispatch without a director tick");
        assert_eq!(rows[0].target, worker.name);
        assert_eq!(rows[0].origin, Some(cas_store::QueueOrigin::Daemon));
        assert!(rows[0].prompt.contains(&format!("action=start id={}", task.id)));
        assert!(rows[0]
            .prompt
            .contains(crate::task_assignment::WORKER_ASSIGNMENT_TEST_POLICY));
        assert!(!rows[0].urgent, "assignment waits for an active tool call to finish");
        // A later director tick shares the producer; it cannot duplicate this dispatch.
        crate::task_assignment::enqueue(&core.cas_root, &task).unwrap();
        assert_eq!(queue.peek_for_targets(&[&worker.name], Some("assignment-session"), 10).unwrap().len(), 1);
        let mut dependent = plain_task_request("Dependent dashboard calibration");
        dependent.assignee = Some(worker.name.clone());
        dependent.blocked_by = Some(task.id.clone());
        let count = core.open_task_store().unwrap().list(None).unwrap().len();
        core.cas_task_create(Parameters(dependent)).await.unwrap_err();
        assert_eq!(core.open_task_store().unwrap().list(None).unwrap().len(), count);
        assert_eq!(queue.peek_for_targets(&[&worker.name], Some("assignment-session"), 10).unwrap().len(), 1);
        let mut config = crate::config::Config::load(&core.cas_root).unwrap();
        let mut orchestration = config.orchestration();
        orchestration.auto_prompt.on_task_assigned = false;
        config.orchestration = Some(orchestration.clone());
        config.save(&core.cas_root).unwrap();
        let mut disabled_worker = cas_types::Agent::new_with_role("disabled-worker-id".into(), "disabled-worker".into(), cas_types::AgentRole::Worker);
        disabled_worker.factory_session = worker.factory_session.clone();
        core.open_agent_store().unwrap().register(&disabled_worker).unwrap();
        let mut disabled = plain_task_request("Disabled dispatch nutrition study");
        disabled.assignee = Some(disabled_worker.id.clone());
        core.cas_task_create(Parameters(disabled)).await.unwrap();
        assert!(queue.peek_for_targets(&[&disabled_worker.name], Some("assignment-session"), 10).unwrap().is_empty());
        orchestration.auto_prompt.on_task_assigned = true;
        config.orchestration = Some(orchestration);
        config.save(&core.cas_root).unwrap();
        let mut next = cas_types::Agent::new_with_role("next-worker-id".into(), "next-worker".into(), cas_types::AgentRole::Worker);
        next.factory_session = worker.factory_session.clone();
        core.open_agent_store().unwrap().register(&next).unwrap();
        let update = serde_json::from_value(serde_json::json!({"id": task.id, "assignee": next.name})).unwrap();
        core.cas_task_update(Parameters(update)).await.unwrap();
        assert_eq!(queue.peek_for_targets(&[&next.name], Some("assignment-session"), 10).unwrap().len(), 1,
            "reassignment must use the same durable producer");
        worker.mark_shutdown();
        core.open_agent_store().unwrap().register(&worker).unwrap();
        let mut retired = plain_task_request("Retired billing workflow");
        retired.assignee = Some(worker.id.clone());
        core.cas_task_create(Parameters(retired)).await.unwrap();
        core.cas_task_create(Parameters(plain_task_request("Unassigned storage cleanup"))).await.unwrap();
        assert_eq!(queue.peek_for_targets(&[&worker.name], Some("assignment-session"), 10).unwrap().len(), 1);

    }

    #[tokio::test]
    async fn create_path_enforces_and_persists_user_facing_demo_statement() {
        let temp = TempDir::new().expect("temporary project");
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        let mut request = plain_task_request("User-facing task gate");
        request.task_type = "feature".to_string();
        request.labels = Some("ui".to_string());

        let error = core
            .cas_task_create(Parameters(request.clone()))
            .await
            .expect_err("user-facing create without demo must be refused");

        assert!(
            core.open_task_store()
                .expect("task store")
                .list(None)
                .expect("list tasks")
                .is_empty(),
            "rejected creation must not leave a task row"
        );

        request.demo_statement = Some("As a reader, I open the page and see the result.".into());
        core.cas_task_create(Parameters(request))
            .await
            .expect("non-empty demo statement should permit creation");
        let task = core
            .open_task_store()
            .expect("task store")
            .list(None)
            .expect("list tasks")
            .pop()
            .expect("created task");
        assert_eq!(
            task.demo_statement,
            "As a reader, I open the page and see the result."
        );
    }

    fn described_task_request(title: &str, description: &str) -> TaskCreateRequest {
        let mut request = plain_task_request(title);
        request.description = Some(description.to_string());
        request.task_type = "bug".to_string();
        request
    }

    fn add_memory(core: &CasCore, id: &str, title: &str, content: &str) {
        let mut entry = Entry::new(id.to_string(), content.to_string());
        entry.title = Some(title.to_string());
        let store = core.open_store().expect("open memory store");
        store.add(&entry).expect("add memory");
        core.open_search_index()
            .expect("open search index")
            .index_entry(&entry)
            .expect("index memory");
    }

    #[tokio::test]
    async fn child_create_inherits_the_live_epic_delivery_lane_cas_edba() {
        use cas_types::WorkTarget;

        let temp = TempDir::new().expect("temporary project");
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        let store = core.open_task_store().expect("task store");
        store.init().expect("initialize task store");

        let mut epic = Task::new("cas-edba-epic".into(), "target epic".into());
        epic.task_type = TaskType::Epic;
        epic.branch = Some("epic/live-target".into());
        epic.deliverables.work_target = Some(WorkTarget {
            repo_selector: "project:cas-edba".into(),
            target_branch: "main".into(),
        });
        store.add(&epic).expect("add epic");

        core.cas_task_create(Parameters(child_request("new child", epic.id.clone())))
            .await
            .expect("create child under epic");
        let child = store
            .list(None)
            .expect("list tasks")
            .into_iter()
            .find(|task| task.title == "new child")
            .expect("created child");
        assert_eq!(
            child
                .deliverables
                .work_target
                .expect("child target")
                .target_branch,
            "epic/live-target",
            "a later close must check the branch the child will merge into"
        );
    }

    #[tokio::test]
    async fn cas_ddbb_create_inherits_only_an_eligible_active_binding() {
        use cas_types::{Agent, AgentRole, ClaimResult, Dependency, DependencyType, WorkTarget};
        let _env = TestEnvGuard::temp_home();
        crate::store::known_repos::ensure_host_schema().expect("isolated host registry");
        const LANE: &str = "epic/burn-down-v57-ships-as-3-72-non-regression-follow-cas-09fb";
        for case in [
            "default",
            "no-lease",
            "expired",
            "blocked",
            "other-agent",
            "explicit-epic",
            "explicit-target",
            "empty-epic",
            "standalone-active",
        ] {
            let (_temp, repo) = epic_lane_repo();
            let root = epic_lane_cas_root(&repo);
            // Trains are opt-in (GH #1613); this case covers riding one.
            std::fs::write(root.join("config.toml"),
                "[project]\ncanonical_id = \"github.com/example/epic-lane\"\n\n[factory]\nrelease_train = true\n").unwrap();
            let core = CasCore::with_daemon(root.clone(), None, None);
            let store = core.open_task_store().unwrap();
            let agents = core.open_agent_store().unwrap();
            agents
                .register(&Agent::new_with_role(
                    "filing-worker".into(),
                    "qa-worker".into(),
                    AgentRole::Worker,
                ))
                .unwrap();
            agents
                .register(&Agent::new("peer-worker".into(), "peer-worker".into()))
                .unwrap();
            core.set_agent_id_for_testing("filing-worker".into());
            let target = super::super::repo_context::declare_work_target(
                &root,
                Some(repo.to_str().unwrap()),
                Some(LANE),
            )
            .unwrap()
            .unwrap();
            let mut epic = Task::new("cas-09fb".into(), "Existing release train".into());
            epic.task_type = TaskType::Epic;
            epic.branch = Some("epic/parent-live-lane".into());
            epic.deliverables.work_target = Some(WorkTarget {
                target_branch: "main".into(),
                ..target.clone()
            });
            store.add(&epic).unwrap();
            let mut alternate = epic.clone();
            alternate.id = "cas-4ca3".into();
            alternate.branch = Some("epic/alternate-release".into());
            store.add(&alternate).unwrap();
            let mut active = Task::new(
                "cas-active-qa".into(),
                "Validate rendering control paths".into(),
            );
            active.status = if case == "blocked" {
                TaskStatus::Blocked
            } else {
                TaskStatus::InProgress
            };
            active.deliverables.work_target = Some(target.clone());
            store.add(&active).unwrap();
            if case != "standalone-active" {
                let mut dep = Dependency::new(
                    active.id.clone(),
                    epic.id.clone(),
                    DependencyType::ParentChild,
                );
                dep.created_by = Some("filing-worker".into());
                store.add_dependency(&dep).unwrap();
            }
            if case != "no-lease" {
                let holder = if case == "other-agent" {
                    "peer-worker"
                } else {
                    "filing-worker"
                };
                assert!(matches!(
                    agents
                        .try_claim(
                            &active.id,
                            holder,
                            if case == "expired" { -3600 } else { 600 },
                            None
                        )
                        .unwrap(),
                    ClaimResult::Success(_)
                ));
            }
            // A held older task's still-live lease must not compete with current work.
            let mut held = Task::new(
                "cas-priority-held".into(),
                "Parked maintenance checkpoint".into(),
            );
            held.status = TaskStatus::Blocked;
            held.deliverables.work_target = Some(WorkTarget {
                target_branch: "epic/held-release".into(),
                ..target.clone()
            });
            store.add(&held).unwrap();
            agents
                .try_claim(&held.id, "filing-worker", 600, None)
                .unwrap();

            let mut request = plain_task_request("Followup discovered during QA");
            request.epic = match case {
                "explicit-epic" => Some(alternate.id.clone()),
                "empty-epic" => Some(String::new()),
                _ => None,
            };
            let explicit_target = case == "explicit-target";
            let response = text(
                core.cas_task_create_with_target(
                    request,
                    explicit_target.then(|| repo.to_str().unwrap()),
                    explicit_target.then_some("release/operator"),
                    false,
                )
                .await
                .unwrap(),
            );
            let child = store
                .list(None)
                .unwrap()
                .into_iter()
                .find(|t| t.title == "Followup discovered during QA")
                .unwrap();
            let parent = store.get_parent_epic(&child.id).unwrap().map(|t| t.id);
            let inherits = matches!(case, "default" | "standalone-active");
            let expected_epic = match case {
                "default" => Some(epic.id.clone()),
                "explicit-epic" => Some(alternate.id.clone()),
                _ => None,
            };
            assert_eq!(parent, expected_epic, "{case}: {response}");
            let expected_branch = match case {
                "default" | "standalone-active" => LANE,
                "explicit-epic" => "epic/alternate-release",
                "explicit-target" => "release/operator",
                _ => "main",
            };
            assert_eq!(
                child
                    .deliverables
                    .work_target
                    .as_ref()
                    .unwrap()
                    .target_branch,
                expected_branch,
                "{case}: {response}"
            );
            if inherits {
                assert_eq!(
                    child.deliverables.work_target.as_ref(),
                    Some(&target),
                    "exact active target, including its repository binding"
                );
                assert!(
                    response.contains("Inherited")
                        && response.contains(&active.id)
                        && response.contains(LANE),
                    "{response}"
                );
                assert!(!response.contains("WORK TARGET DEFAULTED"), "{response}");
                if case == "default" {
                    assert_eq!(
                        response.replace(&child.id, "cas-new").trim(),
                        include_str!(concat!(
                            env!("CARGO_MANIFEST_DIR"),
                            "/../docs/design/cli/task-create-inheritance.capture.txt"
                        ))
                        .trim(),
                        "real create receipt matches the terminal capture"
                    );
                }
            } else {
                assert!(
                    !response.contains("Inherited"),
                    "explicit or ineligible context must not claim inherited binding: {case}: {response}"
                );
            }
        }
    }

    #[tokio::test]
    async fn cas_ddbb_standard_start_keeps_followups_on_its_epic_lane() {
        use cas_types::{Agent, Dependency, DependencyType, WorkTarget};
        let _env = TestEnvGuard::temp_home();
        crate::store::known_repos::ensure_host_schema().expect("isolated host registry");
        let mut failures = Vec::new();
        for case in ["child-and-parent", "epic-only", "new-epic"] {
            let (_temp, repo) = epic_lane_repo();
            let root = epic_lane_cas_root(&repo);
            let core = CasCore::with_daemon(root.clone(), None, None);
            let store = core.open_task_store().unwrap();
            let agents = core.open_agent_store().unwrap();
            agents
                .register(&Agent::new("filing-agent".into(), "qa-agent".into()))
                .unwrap();
            core.set_agent_id_for_testing("filing-agent".into());
            let target = super::super::repo_context::declare_work_target(
                &root,
                Some(repo.to_str().unwrap()),
                Some("epic/current-release"),
            )
            .unwrap()
            .unwrap();
            let mut epic = Task::new("cas-current".into(), "Existing release train".into());
            epic.task_type = TaskType::Epic;
            epic.branch = Some("epic/current-release".into());
            epic.deliverables.work_target = Some(WorkTarget {
                target_branch: "main".into(),
                ..target.clone()
            });
            store.add(&epic).unwrap();
            let start_id = if case == "child-and-parent" {
                let mut child = Task::new("cas-active-qa".into(), "Validate rendering".into());
                child.deliverables.work_target = Some(target.clone());
                store.add(&child).unwrap();
                store
                    .add_dependency(&Dependency::new(
                        child.id.clone(),
                        epic.id.clone(),
                        DependencyType::ParentChild,
                    ))
                    .unwrap();
                child.id
            } else {
                epic.id.clone()
            };
            core.cas_task_start(Parameters(IdRequest {
                id: start_id.clone(),
            }))
            .await
            .expect("real Standard start claims its epic too");
            let leases = agents.list_agent_leases("filing-agent").unwrap();
            assert!(
                leases
                    .iter()
                    .any(|lease| lease.task_id == epic.id && lease.is_valid())
            );
            assert_eq!(leases.len(), if case == "child-and-parent" { 2 } else { 1 });
            let mut request = plain_task_request("Independent diagnostics followup");
            if case == "new-epic" {
                request.task_type = "epic".into();
            }
            let result = core.cas_task_create(Parameters(request)).await;
            let response = match result {
                Ok(response) => text(response),
                Err(error) => {
                    failures.push(format!("{case}: create refused: {error}"));
                    continue;
                }
            };
            let created = store
                .list(None)
                .unwrap()
                .into_iter()
                .find(|task| task.title == "Independent diagnostics followup")
                .unwrap();
            let parent = store
                .get_parent_epic(&created.id)
                .unwrap()
                .map(|task| task.id);
            if case == "new-epic" {
                let lane = created
                    .branch
                    .as_deref()
                    .expect("new epic gets its own lane");
                if parent.is_some()
                    || lane == "epic/current-release"
                    || created
                        .deliverables
                        .work_target
                        .as_ref()
                        .map(|target| target.target_branch.as_str())
                        != Some(lane)
                    || response.contains("Inherited")
                {
                    failures.push(format!("{case}: new epic inherited old binding: {response}; parent={parent:?}; target={:?}", created.deliverables.work_target));
                }
            } else if parent.as_deref() != Some("cas-current")
                || created.deliverables.work_target.as_ref() != Some(&target)
                || !response.contains("Inherited")
                || !response.contains(&start_id)
            {
                failures.push(format!(
                    "{case}: wrong binding: {response}; parent={parent:?}; target={:?}",
                    created.deliverables.work_target
                ));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[tokio::test]
    async fn cas_ddbb_disagreeing_active_bindings_require_an_explicit_binding() {
        use cas_types::{Agent, Dependency, DependencyType};
        let _env = TestEnvGuard::temp_home();
        crate::store::known_repos::ensure_host_schema().expect("isolated host registry");
        for disagreement in ["none", "epic", "target"] {
            let (_temp, repo) = epic_lane_repo();
            let root = epic_lane_cas_root(&repo);
            let core = CasCore::with_daemon(root.clone(), None, None);
            let store = core.open_task_store().unwrap();
            let agents = core.open_agent_store().unwrap();
            agents
                .register(&Agent::new("filing-worker".into(), "qa-worker".into()))
                .unwrap();
            core.set_agent_id_for_testing("filing-worker".into());
            let target = super::super::repo_context::declare_work_target(
                &root,
                Some(repo.to_str().unwrap()),
                Some("epic/release"),
            )
            .unwrap()
            .unwrap();
            for id in ["cas-parent-a", "cas-parent-b"] {
                let mut epic = Task::new(id.into(), id.into());
                epic.task_type = TaskType::Epic;
                epic.deliverables.work_target = Some(target.clone());
                store.add(&epic).unwrap();
            }
            for (index, id) in ["cas-active-a", "cas-active-b"].into_iter().enumerate() {
                let mut task = Task::new(id.into(), id.into());
                task.status = TaskStatus::InProgress;
                let mut bound = target.clone();
                if index == 1 && disagreement == "target" {
                    bound.target_branch = "release/other".into();
                }
                task.deliverables.work_target = Some(bound);
                store.add(&task).unwrap();
                let parent = if index == 1 && disagreement == "epic" {
                    "cas-parent-b"
                } else {
                    "cas-parent-a"
                };
                let mut dep = Dependency::new(id.into(), parent.into(), DependencyType::ParentChild);
                dep.created_by = Some("filing-worker".into());
                store.add_dependency(&dep).unwrap();
                agents.try_claim(id, "filing-worker", 600, None).unwrap();
            }
            let before = store.list(None).unwrap().len();
            let result = core
                .cas_task_create(Parameters(plain_task_request("Diagnose successor binding")))
                .await;
            if disagreement == "none" {
                let response = text(result.unwrap());
                let child = store
                    .list(None)
                    .unwrap()
                    .into_iter()
                    .find(|t| t.title == "Diagnose successor binding")
                    .unwrap();
                assert_eq!(
                    store.get_parent_epic(&child.id).unwrap().unwrap().id,
                    "cas-parent-a",
                    "{response}"
                );
            } else {
                let error =
                    result.expect_err("must not guess a release train for conflicting active work");

                assert_eq!(
                    store.list(None).unwrap().len(),
                    before,
                    "refusal persists no child"
                );
                let mut explicit = plain_task_request("Deliberate standalone diagnostics");
                explicit.epic = Some(String::new());
                core.cas_task_create(Parameters(explicit))
                    .await
                    .expect("explicit standalone choice bypasses ambiguity");
            }
        }
    }

    /// A repo with a commit on `main` and a bare `origin`, for epic-lane
    /// tests. Returns the temp dir (keep it alive) and the repo path.
    fn epic_lane_repo() -> (TempDir, std::path::PathBuf) {
        let temp = TempDir::new().expect("temp project");
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).expect("repo dir");
        let origin = temp.path().join("origin.git");
        epic_lane_git(&repo, &["init", "-q", "-b", "main"]);
        epic_lane_git(&repo, &["config", "user.email", "test@cas.test"]);
        epic_lane_git(&repo, &["config", "user.name", "Cassy Test"]);
        std::fs::write(repo.join("seed.txt"), "seed\n").expect("seed");
        epic_lane_git(&repo, &["add", "seed.txt"]);
        epic_lane_git(&repo, &["commit", "-q", "-m", "seed"]);
        epic_lane_git(
            temp.path(),
            &["init", "-q", "--bare", origin.to_str().expect("utf-8 origin")],
        );
        epic_lane_git(&repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
        epic_lane_git(&repo, &["push", "-q", "-u", "origin", "main"]);
        (temp, repo)
    }

    /// The project's `.cas` inside the repo, so an epic created without a
    /// target finds the repository as its project root, with a project id.
    fn epic_lane_cas_root(repo: &std::path::Path) -> std::path::PathBuf {
        let cas_root = repo.join(".cas");
        std::fs::create_dir_all(&cas_root).expect("cas root");
        // The origin is a local bare repo, which has no normalizable URL, so
        // name the project for the WorkTarget selector.
        std::fs::write(
            cas_root.join("config.toml"),
            "[project]\ncanonical_id = \"github.com/example/epic-lane\"\n",
        )
        .expect("project config");
        cas_root
    }

    fn epic_lane_git(dir: &std::path::Path, args: &[&str]) -> String {
        let output = crate::bounded_process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// GH #1216 (cas-cf8e0): the supervisor pushed `epic/violet-log-hygiene`
    /// and created the epic with it as target_branch. The epic must deliver
    /// there: it is epic.branch, a child inherits it, worktree_merge's
    /// resolution lands on it, and no auto lane is created.
    #[tokio::test]
    async fn epic_create_adopts_an_explicit_epic_target_as_its_lane_gh_1216() {
        let _env = TestEnvGuard::temp_home();
        crate::store::known_repos::ensure_host_schema().expect("initialize isolated host registry");
        let (_temp, repo) = epic_lane_repo();
        // The lane exists on origin only, a commit ahead of main.
        epic_lane_git(&repo, &["checkout", "-q", "-b", "epic/violet-log-hygiene"]);
        std::fs::write(repo.join("lane.txt"), "lane\n").expect("lane change");
        epic_lane_git(&repo, &["add", "lane.txt"]);
        epic_lane_git(&repo, &["commit", "-q", "-m", "lane start"]);
        let lane_tip = epic_lane_git(&repo, &["rev-parse", "HEAD"]);
        epic_lane_git(&repo, &["push", "-q", "origin", "epic/violet-log-hygiene"]);
        epic_lane_git(&repo, &["checkout", "-q", "main"]);
        epic_lane_git(&repo, &["branch", "-q", "-D", "epic/violet-log-hygiene"]);

        let core = CasCore::with_daemon(epic_lane_cas_root(&repo), None, None);
        let created = core
            .cas_task_create_with_target(
                epic_request("Violet burn-down log hygiene", "deliver to the pushed lane"),
                Some(repo.to_str().expect("repo utf8")),
                Some("epic/violet-log-hygiene"),
                false,
            )
            .await
            .expect("create epic");
        let receipt = format!("{created:?}");
        assert!(receipt.contains("Epic lane adopted: epic/violet-log-hygiene"), "{receipt}");
        assert!(!receipt.contains("Epic branch created"), "{receipt}");
        let store = core.open_task_store().expect("task store");
        let epic = store
            .list(None)
            .expect("list tasks")
            .into_iter()
            .find(|task| task.title == "Violet burn-down log hygiene")
            .expect("created epic");
        assert_eq!(epic.branch.as_deref(), Some("epic/violet-log-hygiene"));
        assert_eq!(
            epic.deliverables
                .work_target
                .as_ref()
                .map(|target| target.target_branch.as_str()),
            Some("epic/violet-log-hygiene"),
            "the displayed Target and the lane are the same branch"
        );
        let epic_branches = epic_lane_git(&repo, &["branch", "--list", "epic/*"]);
        assert_eq!(
            epic_branches.trim_start_matches(['*', ' ']),
            "epic/violet-log-hygiene",
            "no auto lane: {epic_branches}"
        );
        assert_eq!(
            epic_lane_git(&repo, &["rev-parse", "epic/violet-log-hygiene"]),
            lane_tip,
            "the local lane starts at the pushed tip"
        );

        core.cas_task_create_with_target(
            child_request("Log hygiene child", epic.id.clone()),
            None,
            None,
            true,
        )
        .await
        .expect("create child");
        let child = store
            .list(None)
            .expect("list tasks")
            .into_iter()
            .find(|task| task.title == "Log hygiene child")
            .expect("created child");
        assert_eq!(
            child
                .deliverables
                .work_target
                .as_ref()
                .map(|target| target.target_branch.as_str()),
            Some("epic/violet-log-hygiene"),
            "the child inherits the adopted lane"
        );
        assert_eq!(
            crate::mcp::tools::core::task::repo_context::inherited_work_target_from_epic(&epic)
                .map(|target| target.target_branch)
                .as_deref(),
            Some("epic/violet-log-hygiene"),
            "spawn and worktree_merge follow epic.branch"
        );
    }

    #[tokio::test]
    async fn removed_epic_worktree_recovers_recorded_delivery_lane_g10() {
        use crate::mcp::CasService;
        use cas_types::{Agent, AgentRole, EpicBranchOrigin, WorkTarget};
        use super::super::repo_context;

        let mut env = TestEnvGuard::temp_home();
        crate::store::known_repos::ensure_host_schema().unwrap();
        let (temp, repo) = epic_lane_repo();
        let root = epic_lane_cas_root(&repo);
        env.set("CAS_ROOT", &root);
        std::fs::write(root.join("config.toml"), concat!(
            "[project]\ncanonical_id = \"github.com/example/epic-lane\"\n",
            "[worktrees]\nenabled = true\n",
            "[verification]\nenabled = false\n",
        )).unwrap();
        std::fs::write(repo.join(".git/info/exclude"), ".cas/\n").unwrap();
        let durable = "epic/recovery-cas-g10";
        epic_lane_git(&repo, &["checkout", "-qb", durable]);
        epic_lane_git(&repo, &["commit", "--allow-empty", "-qm", "delivery lane advanced"]);
        let durable_tip = epic_lane_git(&repo, &["rev-parse", "HEAD"]);
        epic_lane_git(&repo, &["push", "-q", "origin", durable]);
        epic_lane_git(&repo, &["checkout", "-q", "main"]);

        let core = CasCore::with_daemon(root.clone(), None, None);
        let agents = core.open_agent_store().unwrap();
        agents.register(&Agent::new_with_role("sup-id".into(), "supervisor".into(), AgentRole::Supervisor)).unwrap();
        core.set_agent_id_for_testing("sup-id".into());
        let tasks = core.open_task_store().unwrap();
        let mut epic = Task::new("cas-g10".into(), "Worktree recovery epic".into());
        epic.task_type = TaskType::Epic;
        epic.branch = Some(durable.into());
        epic.risk = vec![cas_types::TaskRisk::None];
        let target = WorkTarget {
            repo_selector: "project:github.com/example/epic-lane".into(),
            target_branch: durable.into(),
        };
        epic.deliverables.work_target = Some(target.clone());
        epic.deliverables.epic_branch_origin = Some(EpicBranchOrigin {
            branch: durable.into(), host: "fixture".into(), device_id: None,
        });
        tasks.add(&epic).unwrap();
        core.cas_task_start(Parameters(IdRequest { id: epic.id.clone() })).await.unwrap();
        let mut epic = tasks.get(&epic.id).unwrap();
        let worktrees = core.open_worktree_store().unwrap();
        let mut worktree = worktrees.get(epic.worktree_id.as_deref().unwrap()).unwrap();
        let temporary = "cas/cas-g10";
        assert_eq!(epic.branch.as_deref(), Some(temporary));
        assert!(worktree.path.is_dir());
        assert_eq!(repo_context::resolve_repo_context(&root, &target).unwrap().target_branch, temporary);

        core.cas_task_create_with_target(
            child_request("Inherited worktree child", epic.id.clone()), None, None, true,
        ).await.unwrap();
        let child = tasks.get_subtasks(&epic.id).unwrap().pop().unwrap();
        assert_eq!(child.deliverables.work_target.as_ref().unwrap().target_branch, temporary);
        let mut standalone = Task::new("cas-standalone".into(), "Standalone delivery".into());
        standalone.deliverables.work_target = Some(target.clone());
        standalone.deliverables.work_target_pinned = true;
        tasks.add(&standalone).unwrap();

        core.worktree_manager().unwrap().abandon(&mut worktree, false).unwrap();
        worktrees.update(&worktree).unwrap();
        assert_eq!(tasks.get(&epic.id).unwrap().branch.as_deref(), Some(temporary));
        assert_eq!(repo_context::effective_epic_branch_in_repo(&root, &repo, &epic), Some(durable));

        // An unrelated pin, a surviving ref, or disagreeing provenance must
        // keep their original meaning. Then restore the affected row.
        let pin = WorkTarget { target_branch: "main".into(), ..target.clone() };
        assert_eq!(repo_context::resolve_repo_context(&root, &pin).unwrap().target_branch, "main");
        epic_lane_git(&repo, &["branch", temporary, "main"]);
        assert_eq!(repo_context::resolve_repo_context(&root, &target).unwrap().target_branch, temporary);
        epic_lane_git(&repo, &["branch", "-D", temporary]);
        epic.deliverables.epic_branch_origin.as_mut().unwrap().branch = "epic/other".into();
        tasks.update(&epic).unwrap();
        assert_eq!(repo_context::resolve_repo_context(&root, &target).unwrap().target_branch, temporary);
        epic.deliverables.epic_branch_origin.as_mut().unwrap().branch = durable.into();
        tasks.update(&epic).unwrap();

        for (task, name) in [(&child, "child-worker"), (&standalone, "independent-worker")] {
            let (qa_repo, qa_branch) = crate::qa_batch::task_context(&root, task).unwrap();
            assert_eq!(qa_repo, repo.canonicalize().unwrap());
            assert_eq!(qa_branch, durable);
            let checkout = temp.path().join(name);
            epic_lane_git(&repo, &["worktree", "add", "-qb", &format!("factory/{name}"), checkout.to_str().unwrap(), "main"]);
            let mut worker = Agent::new_with_role(name.into(), name.into(), AgentRole::Worker);
            worker.metadata.insert("clone_path".into(), checkout.to_str().unwrap().into());
            agents.register(&worker).unwrap();
            let worker_core = CasCore::with_daemon(root.clone(), None, None);
            worker_core.set_agent_id_for_testing(worker.id);
            let start = worker_core.cas_task_start(Parameters(IdRequest { id: task.id.clone() })).await.unwrap();
            assert_ne!(start.is_error, Some(true), "{start:?}");
            let start = tasks.get(&task.id).unwrap().deliverables.factory_branch_start.unwrap();
            assert_eq!(start.base_sha, durable_tip);
        }

        let mut child = tasks.get(&child.id).unwrap();
        child.status = TaskStatus::Closed;
        child.deliverables.factory_branch_anchor = Some(durable_tip.clone());
        tasks.update(&child).unwrap();
        let service = CasService::new(core, None);
        let status = service.factory_request(Parameters(serde_json::from_value(serde_json::json!({
            "action": "epic_status", "id": epic.id,
        })).unwrap())).await.unwrap();
        let status = text(status);
        assert!(status.contains(&format!("Parent branch: {durable}")), "{status}");
        assert!(status.contains(&format!("epic_shipping: shipped default={durable}")), "{status}");
        epic_lane_git(&repo, &["push", "-q", "origin", &format!("{durable}:main")]);
        let close = service.task(Parameters(serde_json::from_value(serde_json::json!({
            "action": "close", "id": epic.id, "reason": "Delivery measured against the recorded epic lane",
        })).unwrap())).await.unwrap();
        assert_ne!(close.is_error, Some(true), "{close:?}");
        assert_eq!(tasks.get(&epic.id).unwrap().status, TaskStatus::Closed, "{close:?}");

        epic_lane_git(&repo, &["push", "-q", "origin", "--delete", durable]);
        epic_lane_git(&repo, &["branch", "-D", durable]);
        let git = GitOperations::new(repo);
        let missing = worker_start_target_base(&git, durable).unwrap_err();
        assert!(missing.contains("exists neither locally nor on origin"), "{missing}");
    }

    /// GH #1216: an explicit target outside epic/ (here a staging branch)
    /// stays the epic's base (cas-3afc), and the receipt says plainly where
    /// deliveries land instead.
    #[tokio::test]
    async fn epic_create_names_the_lane_when_an_explicit_target_is_its_base_gh_1216() {
        let _env = TestEnvGuard::temp_home();
        crate::store::known_repos::ensure_host_schema().expect("initialize isolated host registry");
        let (_temp, repo) = epic_lane_repo();
        epic_lane_git(&repo, &["branch", "staging"]);
        epic_lane_git(&repo, &["push", "-q", "origin", "staging"]);
        let core = CasCore::with_daemon(epic_lane_cas_root(&repo), None, None);
        let created = core
            .cas_task_create_with_target(
                epic_request("Staging based epic", "cut a lane from staging"),
                Some(repo.to_str().expect("repo utf8")),
                Some("staging"),
                false,
            )
            .await
            .expect("create epic");
        let receipt = format!("{created:?}");
        let epic = core
            .open_task_store()
            .expect("task store")
            .list(None)
            .expect("list tasks")
            .into_iter()
            .find(|task| task.title == "Staging based epic")
            .expect("created epic");
        let lane = epic.branch.expect("an auto lane is still cut from a base target");
        assert!(lane.starts_with("epic/staging-based-epic-"), "{lane}");
        assert!(receipt.contains("Epic branch created"), "{receipt}");
        assert!(
            receipt.contains(&format!(
                "Deliveries land on {lane}; 'staging' is its base and the epic's PR target"
            )),
            "{receipt}"
        );

        // No explicit target: unchanged, and no base note.
        let created = core
            .cas_task_create(Parameters(epic_request("Implicit epic", "no target")))
            .await
            .expect("create epic");
        let receipt = format!("{created:?}");
        assert!(receipt.contains("Epic branch created: epic/implicit-epic-"), "{receipt}");
        assert!(!receipt.contains("Deliveries land on"), "{receipt}");
    }

    /// cas-3afc (GH #298): an epic's branch must start at the explicitly
    /// declared target, not the repository default branch.
    #[tokio::test]
    async fn epic_create_bases_on_declared_staging_target_cas_3afc() {
        use crate::bounded_process::Command;

        // Work-target declaration writes to the host-scoped registry. Keep
        // that registry private to this test so a populated developer HOME
        // cannot mask the missing-schema failure seen in clean CI runners.
        let _env = TestEnvGuard::temp_home();
        crate::store::known_repos::ensure_host_schema().expect("initialize isolated host registry");
        let temp = TempDir::new().expect("temp project");
        let repo = temp.path();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .args(args)
                .current_dir(repo)
                .output()
                .expect("run git");
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.email", "test@cas.test"]);
        git(&["config", "user.name", "Cassy Test"]);
        git(&[
            "remote",
            "add",
            "origin",
            "https://github.com/example/staging-target.git",
        ]);
        std::fs::write(repo.join("seed.txt"), "seed\n").expect("seed");
        git(&["add", "seed.txt"]);
        git(&["commit", "-q", "-m", "seed"]);
        git(&["checkout", "-q", "-b", "staging"]);
        std::fs::write(repo.join("staging.txt"), "staging-only\n").expect("staging change");
        git(&["add", "staging.txt"]);
        git(&["commit", "-q", "-m", "staging baseline"]);
        let staging_tip = String::from_utf8(
            Command::new("git")
                .args(["rev-parse", "staging"])
                .current_dir(repo)
                .output()
                .expect("resolve staging")
                .stdout,
        )
        .expect("staging sha utf8")
        .trim()
        .to_string();
        git(&["checkout", "-q", "main"]);

        let core = CasCore::with_daemon(repo.to_path_buf(), None, None);
        core.cas_task_create_with_target(
            epic_request("Staging delivery epic", "must begin at staging"),
            Some(repo.to_str().expect("repo utf8")),
            Some("staging"),
            false,
        )
        .await
        .expect("create staging epic");
        let epic = core
            .open_task_store()
            .expect("open task store")
            .list(None)
            .expect("list tasks")
            .into_iter()
            .find(|task| task.title == "Staging delivery epic")
            .expect("created epic");
        let branch = epic.branch.expect("epic branch persisted");
        let branch_tip = String::from_utf8(
            Command::new("git")
                .args(["rev-parse", &branch])
                .current_dir(repo)
                .output()
                .expect("resolve epic branch")
                .stdout,
        )
        .expect("branch sha utf8")
        .trim()
        .to_string();

        assert_eq!(branch_tip, staging_tip, "epic must be cut from staging");
        assert_eq!(
            epic.deliverables
                .work_target
                .as_ref()
                .map(|target| target.target_branch.as_str()),
            Some("staging")
        );
    }

    #[tokio::test]
    async fn epic_create_surfaces_matching_memory_in_its_response() {
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_AGENT_NAME", Some("related-recall-response-test")),
            ("CAS_SESSION_ID", Some("related-recall-response-test")),
        ]);
        let temp = TempDir::new().expect("temp project");
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        add_memory(
            &core,
            "m-recall-memory",
            "Avoid duplicate timeline work",
            "The timeline import plan is already implemented; verify it before creating work.",
        );

        let response = text(
            core.cas_task_create(Parameters(epic_request(
                "Timeline import follow-up",
                "Plan timeline import work for the next release.",
            )))
            .await
            .expect("create epic"),
        );

        let repeated = text(core.cas_task_create_with_target(epic_request(
            "Timeline import follow-up again", "Plan timeline import work for the next release."
        ), None, None, true).await.expect("repeat create"));
        assert!(!repeated.contains("m-recall-memory"), "repeated memory: {repeated}");
        assert!(response.contains("Related prior context:"), "{response}");
        assert!(response.contains("m-recall-memory"), "{response}");
        assert!(
            response.contains("Avoid duplicate timeline work"),
            "{response}"
        );
    }

    /// cas-3e41 (GH #993): a qa-labelled task's create receipt and its
    /// worker's durable start notes carry the standing golden-set memory.
    /// A response in the same session does not repeat the create receipt.
    #[tokio::test]
    async fn qa_task_create_and_start_carry_the_golden_set_memory_cas_3e41() {
        use cas_store::{SqliteStore, Store};
        use cas_types::{Rule, ShareScope};

        let session = "related-recall-response-test";
        let mut env = TestEnvGuard::temp_home();
        env.set("CAS_AGENT_NAME", session);
        env.set("CAS_SESSION_ID", session);
        let temp = TempDir::new().expect("temp project");
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        let store = SqliteStore::open(temp.path()).unwrap();
        store.init().unwrap();

        let team_memory = Entry {
            title: Some("Authorized QA checkout instructions".into()),
            team_id: Some("checkout-team".into()),
            share: Some(ShareScope::Team),
            ..Entry::new("m-team-checkout".into(), "QA checkout flow accepted details.".into())
        };
        let (scope, state) = crate::memory_recall::test_fixtures::authorize_team_memory(
            temp.path(), &store, &team_memory,
        );
        let retained_ids = std::iter::once(team_memory.id.clone())
            .chain((1..30).map(|index| format!("{}{index}", team_memory.id)));
        let retained = retained_ids.map(|id| Entry {
            id,
            title: Some("Retained checkout flow pass".into()),
            content: "QA checkout flow pass walk checkout flow release. Retained team detail.".into(),
            ..team_memory.clone()
        });
        let personal = Entry {
            title: Some("QA golden test data".into()),
            share: Some(ShareScope::Private),
            ..Entry::new(
                "m-golden-set".into(),
                "Every qa pass judges checkout against the golden test data set, never ad-hoc fixtures.".into(),
            )
        };
        let entries: Vec<_> = retained.chain(std::iter::once(personal)).collect();
        for entry in &entries {
            store.add(entry).unwrap();
        }
        let index = core.open_search_index().unwrap();
        index.index_entries_batch(&entries).unwrap();
        let rule = Rule::new("rule-checkout".into(), "Keep screenshots for the checkout flow.".into());
        core.open_rule_store().unwrap().add(&rule).unwrap();
        index.index_rule(&rule).unwrap();

        let authorized = core.related_recall_context("qa checkout flow", None, false).unwrap();
        assert!(authorized.contains("[m-team-checkout]"), "{authorized}");
        assert!(authorized.contains("QA checkout flow accepted details."), "{authorized}");

        store.record_memory_scope_access(&scope, Some(&state), false).unwrap();
        drop(index);
        drop(core);
        drop(store);
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        let mut request = plain_task_request("Checkout flow pass");
        request.labels = Some("qa".to_string());
        request.description = Some("Walk the checkout flow before the release.".to_string());
        let created = text(
            core.cas_task_create(Parameters(request))
                .await
                .expect("create qa task"),
        );
        assert!(created.contains("Related prior context:"), "{created}");
        assert!(created.contains("m-golden-set"), "{created}");
        assert!(created.contains("rule-checkout"), "{created}");

        let task_id = core
            .open_task_store()
            .expect("open task store")
            .list(None)
            .expect("list tasks")
            .into_iter()
            .find(|task| task.title == "Checkout flow pass")
            .expect("created task")
            .id;
        let started = text(
            core.cas_task_start(Parameters(IdRequest { id: task_id.clone() }))
                .await
                .expect("start qa task"),
        );
        assert!(!started.contains("m-golden-set"), "the same session already saw this memory: {started}");
        let saved = core.open_task_store().unwrap().get(&task_id).unwrap();
        assert!(saved.notes.contains("never ad-hoc fixtures."), "complete recalled instructions must be recoverable");
        assert!(saved.notes.contains("rule-checkout"), "{}", saved.notes);
        for context in [&created, &started, &saved.notes] {
            for marker in [
                team_memory.id.as_str(),
                "Retained checkout flow pass",
                "Retained team detail.",
                "Authorized QA checkout instructions",
            ] {
                assert!(!context.contains(marker), "{context}");
            }
        }
        assert!(crate::hooks::operation_lessons::claim_session_item(
            temp.path(), session, &team_memory.id,
        ));
    }

    #[test]
    fn task_recall_query_leads_with_labels_and_drops_filler() {
        let query = task_recall_query(
            "Checkout flow pass",
            &["qa".to_string()],
            "Walk the checkout flow before you see the next release.",
        );
        let terms: Vec<&str> = query.split(' ').collect();
        assert_eq!(terms.first(), Some(&"qa"));
        assert!(terms.contains(&"checkout") && terms.contains(&"release"), "{query}");
        for filler in ["the", "you", "see", "next", "before"] {
            assert!(!terms.contains(&filler), "{filler} in {query}");
        }
    }

    #[tokio::test]
    async fn stakeholder_source_create_names_the_slack_claim_owner_cas_12c1() {
        use crate::coordination::external_work::{CONTRACT_SCHEMA, SqliteRequestJournal};
        use crate::types::{Agent, AgentRole};
        let _env = TestEnvGuard::temp_home();
        let temp = TempDir::new().unwrap();
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        let beta = Agent::new_with_role("reg-supervisor-beta-07".into(), "beta".into(), AgentRole::Supervisor);
        core.open_agent_store().unwrap().register(&beta).unwrap();
        core.set_agent_id_for_testing(beta.id.clone());
        crate::cloud::set_canonical_id_in_config_toml(temp.path(), "github.com/richards-llc/cassy").unwrap();
        let source = "https://richards-llc.slack.com/archives/C08COORD01/p1760616000123456";
        let contract: serde_json::Value = serde_json::from_str(include_str!("../../../../../tests/fixtures/coordination_contract/v1/external_work--claim.json")).unwrap();
        // pin: the coordination v1 fixture names its cross-machine ownership refusal case.
        let mut held = contract["cases"].as_array().unwrap().iter().find(|case| case["name"] == "held by a peer").unwrap()["response"]["payload"].clone();
        let owner = held["receipt"]["visible_owner"]["label"].as_str().unwrap().to_owned();
        held["receipt"]["expires_at"] = serde_json::json!((chrono::Utc::now() + chrono::Duration::minutes(5)).to_rfc3339());
        let journal = SqliteRequestJournal::open(temp.path()).unwrap();
        let request = "00000002-2222-4222-8222-000000000002";
        journal.prepare(request, "claim", &serde_json::json!({
            "schema":CONTRACT_SCHEMA,"project_id":"github.com/richards-llc/cassy",
            "external_ref":source,"actor":{"registration_id":beta.id},
        })).unwrap();
        journal.record_result(request, &held, None).unwrap();
        let tasks = core.open_task_store().unwrap();
        let mut synced = crate::types::Task::new("cas-synced".into(), "Already synchronized task".into());
        synced.external_ref = Some(source.into());
        tasks.add(&synced).unwrap();
        for role in [AgentRole::Standard, AgentRole::Director, AgentRole::Supervisor, AgentRole::Worker] {
            let mut actor = beta.clone();
            actor.role = role;
            core.open_agent_store().unwrap().update(&actor).unwrap();
            for entry in ["create", "assign", "start", "claim", "transfer"] {
                // A supervisor can start epics; ordinary execution remains worker-only.
                synced.task_type = if role == AgentRole::Supervisor && entry == "start" {
                    crate::types::TaskType::Epic
                } else { crate::types::TaskType::Task };
                tasks.update(&synced).unwrap();
                let result = match entry {
                    "create" => {
                        let mut req = described_task_request("Investigate independent scheduler regression", "Fix the failing callback path.");
                        req.external_ref = Some(source.into());
                        core.cas_task_create(Parameters(req)).await
                    }
                    "assign" => core.cas_task_update(Parameters(serde_json::from_value::<crate::mcp::tools::TaskUpdateRequest>(serde_json::json!({"id":synced.id,"assignee":"new-worker"})).unwrap())).await,
                    "start" => core.cas_task_start(Parameters(IdRequest { id: synced.id.clone() })).await,
                    "claim" => core.cas_task_claim(Parameters(crate::mcp::tools::TaskClaimRequest {task_id:synced.id.clone(),duration_secs:600,reason:None})).await,
                    _ => core.cas_task_transfer(Parameters(serde_json::from_value::<crate::mcp::tools::TaskTransferRequest>(serde_json::json!({"task_id":synced.id,"to_agent":"new-worker"})).unwrap())).await,
                };
                let response = result.map(text).unwrap_or_else(|error| error.message.to_string());
                assert!(response.contains(&owner), "{role}/{entry}: {response}");
                // pin: the ownership warning must identify the caller's source.
                assert!(response.contains(source), "{role}/{entry}: {response}");
                assert_eq!(tasks.list(None).unwrap().len(), 1);
                assert_eq!(tasks.get(&synced.id).unwrap().status, crate::types::TaskStatus::Open);
                assert!(tasks.get(&synced.id).unwrap().assignee.is_none());
            }
        }
    }

    /// cas-dd56 item 1: a task whose title names its issue records it as
    /// external_ref; prose mentions only produce a hint.
    #[tokio::test]
    async fn task_create_records_the_title_issue_as_external_ref_cas_dd56() {
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_AGENT_NAME", Some("issue-ref-test")),
            ("CAS_SESSION_ID", Some("issue-ref-test")),
        ]);
        let temp = TempDir::new().expect("temp project");
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        let find = |title: &str| {
            core.open_task_store()
                .expect("open task store")
                .list(None)
                .expect("list tasks")
                .into_iter()
                .find(|task| task.title == title)
                .expect("created task")
        };

        let response = text(
            core.cas_task_create(Parameters(described_task_request(
                "Richards-LLC/cassy#1216: epic create ignores target_branch",
                "Children land on an auto lane.",
            )))
            .await
            .expect("create titled task"),
        );
        assert_eq!(
            find("Richards-LLC/cassy#1216: epic create ignores target_branch")
                .external_ref
                .as_deref(),
            Some("https://github.com/Richards-LLC/cassy/issues/1216")
        );
        assert!(response.contains("external_ref set to https://github.com/Richards-LLC/cassy/issues/1216"), "{response}");

        let diagnosis_title = "Richards-LLC/cassy#2582: Diagnose quiet-gated supervisor directives";
        let response = text(
            core.cas_task_create(Parameters(described_task_request(
                diagnosis_title,
                "Unresolved. Read-only diagnosis before any edit.",
            )))
            .await
            .expect("create diagnosis task"),
        );
        assert_eq!(
            find(diagnosis_title).external_ref.as_deref(),
            Some("https://github.com/Richards-LLC/cassy/issues/2582")
        );
        let hint = |binding| crate::issue_reconcile::ExternalRefHint::Set {
            url: "https://github.com/Richards-LLC/cassy/issues/2582".into(),
            issue: "Richards-LLC/cassy#2582".into(),
            binding,
        };
        assert!(
            response.contains(&crate::issue_reconcile::external_ref_hint_note(&hint(
                crate::issue_reconcile::IssueBinding::Title
            ))),
            "{response}"
        );
        assert!(
            !response.contains(&crate::issue_reconcile::external_ref_hint_note(&hint(
                crate::issue_reconcile::IssueBinding::ClosingKeyword
            ))),
            "{response}"
        );

        let response = text(
            core.cas_task_create(Parameters(described_task_request(
                "Render scheduler caps output frames",
                "Fixes Richards-LLC/cassy#1210.",
            )))
            .await
            .expect("create prose task"),
        );
        assert_eq!(find("Render scheduler caps output frames").external_ref, None);
        assert!(
            response.contains("cites Richards-LLC/cassy#1210 but has no external_ref"),
            "{response}"
        );

        let mut explicit = described_task_request(
            "Richards-LLC/cassy#1171: explicit ref wins",
            "",
        );
        explicit.external_ref = Some("https://example.test/ticket/7".into());
        let response = text(core.cas_task_create(Parameters(explicit)).await.expect("create"));
        assert_eq!(
            find("Richards-LLC/cassy#1171: explicit ref wins").external_ref.as_deref(),
            Some("https://example.test/ticket/7")
        );
        assert!(!response.contains("🔗"), "{response}");
    }

    #[tokio::test]
    async fn epic_create_with_no_prior_match_preserves_legacy_response_shape() {
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_AGENT_NAME", Some("related-recall-response-test")),
            ("CAS_SESSION_ID", Some("related-recall-response-test")),
        ]);
        let temp = TempDir::new().expect("temp project");
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);

        let response = text(
            core.cas_task_create(Parameters(epic_request(
                "Unique no-match epic",
                "This phrase has no prior matching context.",
            )))
            .await
            .expect("create epic"),
        );

        let task = core
            .open_task_store()
            .expect("open task store")
            .list(None)
            .expect("list created task")
            .into_iter()
            .find(|task| task.title == "Unique no-match epic")
            .expect("created epic");
        assert_eq!(
            response,
            format!("Created task: {} - Unique no-match epic (P2)", task.id),
            "no-match receipt must remain byte-identical to the legacy response"
        );
    }

    /// GH #1316: the reworded cas-04f4 plan must see the peer's cas-e88d
    /// before any local task is written, even when the epic is only in Cloud.
    #[tokio::test]
    async fn reworded_epic_warns_before_write_for_cloud_peer_scope_cas_dea7() {
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_FACTORY_MODE", None), ("CAS_FACTORY_SESSION", None),
            ("CAS_SESSION_ID", Some("proud-cheetah-76")),
            ("CAS_AGENT_NAME", Some("proud-cheetah-76")),
        ]);
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        std::fs::write(root.join("config.toml"), "[project]\ncanonical_id = \"gabber-studio\"\n").unwrap();
        let core = CasCore::with_daemon(root.to_path_buf(), None, None);
        let store = core.open_task_store().unwrap();
        store.init().unwrap();
        let server = MockServer::start().await;
        crate::cloud::CloudConfig {
            endpoint: server.uri(), token: Some("fixture-token".into()),
            team_id: Some("team-1".into()), ..Default::default()
        }.save_to_cas_dir(root).unwrap();
        let scope = "Map the live product and retire superseded legacy flows flags and code paths using 38 removal decisions from the live-product map.";
        let title = "EPIC: Legacy out — the current flow is the product; map every legacy flow, flag and code path it superseded, then retire them";
        let mut epic = Task::new("cas-e88d".into(), "EPIC: Live-product cleanup — 10 live problems + removal decisions from the live-product map".into());
        epic.task_type = TaskType::Epic;
        epic.origin_project = Some("gabber-studio".into());
        epic.description = scope.into();
        epic.epic_verification_owner = Some("patient-badger-31".into());
        let mut child = Task::new("cas-open-child".into(), "Retire superseded legacy routes".into());
        child.origin_project = Some("gabber-studio".into());
        let mut closed = child.clone();
        closed.id = "cas-closed-child".into();
        closed.status = TaskStatus::Closed;
        let mut completed = epic.clone();
        completed.id = "cas-completed-plan".into();
        completed.title = title.into();
        completed.status = TaskStatus::Closed;
        let mut foreign = epic.clone();
        foreign.id = "cas-foreign-plan".into();
        foreign.title = title.into();
        foreign.origin_project = Some("another-project".into());
        let tasks: Vec<_> = [epic.clone(), child.clone(), closed.clone(), completed.clone(), foreign.clone()].into_iter().map(|task| {
            let mut raw = serde_json::to_value(task).unwrap();
            raw["project_id"] = serde_json::json!("gabber-studio");
            raw
        }).collect();
        let edges: Vec<_> = [child.id.clone(), closed.id.clone()].into_iter().map(|id| {
            let edge = crate::types::Dependency::new(id, epic.id.clone(), crate::types::DependencyType::ParentChild);
            let mut raw = serde_json::to_value(edge).unwrap();
            raw["project_id"] = serde_json::json!("gabber-studio");
            raw
        }).collect();
        for (collection, rows) in [("tasks", serde_json::json!(tasks)), ("task_dependencies", serde_json::json!(edges))] {
            Mock::given(method("GET")).and(path("/api/teams/team-1/sync/pull"))
                .and(query_param("project_id", "gabber-studio")).and(query_param("types", collection))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({(collection):rows})))
                .expect(1)
                .mount(&server).await;
        }
        let request = epic_request(
            title,
            &format!("The current flow is the product. {scope}"),
        );
        let warning = core.cas_task_create(Parameters(request.clone())).await
            .expect_err("the peer's reworded open epic must warn before writing");
        for required in ["EPIC", "cas-e88d", "patient-badger-31", "cas-open-child", "Retire superseded legacy routes", "confirm_warning=true"] {
            assert!(warning.message.contains(required), "missing {required}: {warning:?}");
        }
        assert!(!warning.message.contains("cas-closed-child"), "{warning:?}");
        assert!(store.list(None).unwrap().is_empty(), "warning must not persist the new epic or pulled inventory");
        // The same check also works offline against the local inventory.
        crate::cloud::CloudConfig::default().save_to_cas_dir(root).unwrap();
        for task in [&epic, &child, &closed, &completed, &foreign] {
            store.add(task).unwrap();
        }
        store.add_dependency(&crate::types::Dependency::new(child.id.clone(), epic.id.clone(), crate::types::DependencyType::ParentChild)).unwrap();
        let local_warning = core.cas_task_create(Parameters(request.clone())).await.unwrap_err();
        assert!(local_warning.message.contains("cas-e88d") && local_warning.message.contains("cas-open-child"), "{local_warning:?}");
        core.cas_task_create_with_target(request, None, None, true).await.unwrap();
        assert_eq!(store.list(None).unwrap().len(), 6, "explicit confirmation permits the intentional epic");
        // Terminal plans and foreign scopes do not block a new plan.
        for mut task in store.list(None).unwrap() {
            if task.id != foreign.id {
                task.status = TaskStatus::Closed;
                store.update(&task).unwrap();
            }
        }
        core.cas_task_create(Parameters(epic_request(title, scope))).await.unwrap();
    }

    #[tokio::test]
    async fn epic_create_preserves_open_feature_duplicate_warning_cas_dea7() {
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_FACTORY_MODE", None), ("CAS_FACTORY_SESSION", None),
        ]);
        let temp = TempDir::new().unwrap();
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        let scope = "Migrate refund readers in payments.service.ts:412 and refunds.controller.ts:88 to read paymentIntentId from the payments table";
        let mut feature = described_task_request("Consolidate paymentIntentId refund readers", scope);
        feature.task_type = "feature".into();
        core.cas_task_create(Parameters(feature)).await.unwrap();
        let warning = core.cas_task_create(Parameters(epic_request(
            "EPIC: unify refund payment lookup", scope,
        ))).await.expect_err("epic creation must still check open features");

        assert_eq!(core.open_task_store().unwrap().list(None).unwrap().len(), 1, "refusal must not create the epic");
    }

    #[tokio::test]
    async fn epic_create_requires_confirmation_when_cloud_inventory_is_unavailable_cas_dea7() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_FACTORY_MODE", None), ("CAS_FACTORY_SESSION", None),
        ]);
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        std::fs::write(root.join("config.toml"), "[project]\ncanonical_id = \"gabber-studio\"\n").unwrap();
        let core = CasCore::with_daemon(root.to_path_buf(), None, None);
        let store = core.open_task_store().unwrap();
        store.init().unwrap();
        let mut local = Task::new("cas-local-search".into(), "Restore the product search index".into());
        local.task_type = TaskType::Epic;
        local.epic_verification_owner = Some("search-supervisor".into());
        store.add(&local).unwrap();
        let server = MockServer::start().await;
        crate::cloud::CloudConfig {
            endpoint: server.uri(), token: Some("fixture-token".into()),
            team_id: Some("team-1".into()), ..Default::default()
        }.save_to_cas_dir(root).unwrap();
        // The refusal reads the inventory once; the confirmed create reads it
        // again to audit its G-148 override (cas-b5cd, dc1d07bac9).
        Mock::given(method("GET")).respond_with(ResponseTemplate::new(503))
            .expect(2).mount(&server).await;
        let request = epic_request("Restore the product search index", "Rebuild missing conversation search documents.");
        let warning = core.cas_task_create(Parameters(request.clone())).await.unwrap_err();
        for required in ["EPIC INVENTORY WARNING", "DUPLICATE EPIC WARNING", "cas-local-search", "search-supervisor", "confirm_warning=true"] {
            assert!(warning.message.contains(required), "missing {required}: {warning:?}");
        }
        assert!(warning.message.contains("http_status=503"), "the failed request's status is reported: {warning:?}");
        assert_eq!(store.list(None).unwrap().len(), 1, "outage and local overlap must both be reported before writing");
        core.cas_task_create_with_target(request, None, None, true).await.unwrap();
        assert_eq!(store.list(None).unwrap().len(), 2);
    }

    /// GH #2560: Cloud's whole project history (172 MB of tasks on cas-src)
    /// outlived the admission deadline. With a completed pull on record, only
    /// the changes since it are requested and merge over the local mirror.
    #[tokio::test]
    async fn epic_create_reads_only_cloud_changes_since_last_pull_gh2560() {
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_FACTORY_MODE", None), ("CAS_FACTORY_SESSION", None),
        ]);
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        std::fs::write(root.join("config.toml"), "[project]\ncanonical_id = \"gabber-studio\"\n").unwrap();
        let core = CasCore::with_daemon(root.to_path_buf(), None, None);
        let store = core.open_task_store().unwrap();
        store.init().unwrap();
        // The peer's child reached this machine with an earlier pull.
        let mut child = Task::new("cas-open-child".into(), "Retire superseded legacy routes".into());
        child.origin_project = Some("gabber-studio".into());
        store.add(&child).unwrap();
        let server = MockServer::start().await;
        crate::cloud::CloudConfig {
            endpoint: server.uri(), token: Some("fixture-token".into()),
            team_id: Some("team-1".into()), ..Default::default()
        }.save_to_cas_dir(root).unwrap();
        let watermark = "2026-12-04T13:50:11.487Z";
        let queue = crate::cloud::SyncQueue::open(root).unwrap();
        queue.init().unwrap();
        queue.set_metadata("last_team_pull_at_team-1_gabber-studio", watermark).unwrap();

        let scope = "Map the live product and retire superseded legacy flows flags and code paths using 38 removal decisions from the live-product map.";
        let mut epic = Task::new("cas-e88d".into(), "EPIC: Live-product cleanup — 10 live problems + removal decisions from the live-product map".into());
        epic.task_type = TaskType::Epic;
        epic.origin_project = Some("gabber-studio".into());
        epic.description = scope.into();
        epic.epic_verification_owner = Some("patient-badger-31".into());
        let edge = crate::types::Dependency::new(child.id.clone(), epic.id.clone(), crate::types::DependencyType::ParentChild);
        for (collection, mut row) in [
            ("tasks", serde_json::to_value(&epic).unwrap()),
            ("task_dependencies", serde_json::to_value(&edge).unwrap()),
        ] {
            row["project_id"] = serde_json::json!("gabber-studio");
            // Requests without the watermark match nothing, so the whole
            // history read the incident hit is a refusal here.
            Mock::given(method("GET")).and(path("/api/teams/team-1/sync/pull"))
                .and(query_param("project_id", "gabber-studio")).and(query_param("types", collection))
                .and(query_param("since", watermark))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({(collection): [row]})))
                .expect(1)
                .mount(&server).await;
        }

        let warning = core.cas_task_create(Parameters(epic_request(
            "EPIC: Legacy out — the current flow is the product; map every legacy flow, flag and code path it superseded, then retire them",
            &format!("The current flow is the product. {scope}"),
        ))).await.expect_err("the peer's changed epic must warn");
        for required in ["cas-e88d", "patient-badger-31", "cas-open-child"] {
            assert!(warning.message.contains(required), "missing {required}: {warning:?}");
        }
        assert_eq!(store.list(None).unwrap().len(), 1, "the delta must not be persisted");
    }

    /// GH #2560: the incident was a missed deadline, not a refusal. The
    /// warning names the deadline so the operator can tell it from an outage.
    #[tokio::test]
    async fn epic_inventory_warning_names_the_missed_deadline_gh2560() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_FACTORY_MODE", None), ("CAS_FACTORY_SESSION", None),
        ]);
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        std::fs::write(root.join("config.toml"), "[project]\ncanonical_id = \"gabber-studio\"\n").unwrap();
        let core = CasCore::with_daemon(root.to_path_buf(), None, None);
        core.open_task_store().unwrap().init().unwrap();
        let server = MockServer::start().await;
        crate::cloud::CloudConfig {
            endpoint: server.uri(), token: Some("fixture-token".into()),
            team_id: Some("team-1".into()), ..Default::default()
        }.save_to_cas_dir(root).unwrap();
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_delay(std::time::Duration::from_secs(3)))
            .mount(&server).await;

        let warning = core.cas_task_create(Parameters(epic_request(
            "Restore the product search index", "Rebuild missing conversation search documents.",
        ))).await.expect_err("an unread inventory must require confirmation");
        assert!(warning.message.contains("timeout=2s"), "the missed deadline is reported: {warning:?}");
    }

    #[tokio::test]
    async fn recent_other_epic_plan_requires_confirmation_before_creating_child() {
        let temp = TempDir::new().expect("temp project");
        let mut env = TestEnvGuard::temp_home();
        env.set("CAS_SESSION_ID", "planning-supervisor-one");
        env.set("CAS_AGENT_NAME", "planning-supervisor-one");
        let first = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        first
            .cas_task_create(Parameters(epic_request(
                "Planning race test epic",
                "Exercise the concurrent-supervisor planning lock.",
            )))
            .await
            .expect("create epic");
        let epic_id = first
            .open_task_store()
            .expect("task store")
            .list(None)
            .expect("list tasks")
            .into_iter()
            .find(|task| task.title == "Planning race test epic")
            .expect("created epic")
            .id;
        first
            .cas_task_create(Parameters(child_request(
                "First supervisor child",
                epic_id.clone(),
            )))
            .await
            .expect("first supervisor plans child");

        // Rebinding this caller's own tasks is not another supervisor's plan.
        for method in ["update", "dep_add"] {
            let store = first.open_task_store().unwrap();
            let id = format!("cas-own-{method}");
            store.add(&Task::new(id.clone(), format!("Existing repair {method}"))).unwrap();
            if method == "update" {
                let update = serde_json::from_value(serde_json::json!({"id": id, "epic": epic_id})).unwrap();
                first.cas_task_update(Parameters(update)).await.unwrap();
            } else {
                first.cas_task_dep_add(Parameters(DependencyRequest { from_id: id, to_id: epic_id.clone(), dep_type: "parent-child".into() })).await.unwrap();
            }
            first.cas_task_create(Parameters(child_request(format!("Own subsequent plan {method}").as_str(), epic_id.clone())))
                .await.expect("the caller's own binding update must not trigger a planning race");
        }

        let store = first.open_task_store().unwrap();
        store.add(&Task::new("cas-anonymous-old".into(), "Historical parent link".into())).unwrap();
        let mut legacy = Dependency::new("cas-anonymous-old".into(), epic_id.clone(), DependencyType::ParentChild);
        legacy.created_by = Some("mcp".into());
        store.add_dependency(&legacy).unwrap();
        first.cas_task_create(Parameters(child_request("Current supervisor followup", epic_id.clone())))
            .await.expect("anonymous historical metadata is not evidence of another planner");

        // A parallel MCP instance resolves the same registered caller.
        let parallel = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        parallel.cas_task_create(Parameters(child_request("Own parallel child", epic_id.clone())))
            .await.expect("the same supervisor's other MCP instance is not a competitor");

        env.set("CAS_SESSION_ID", "planning-supervisor-two");
        env.set("CAS_AGENT_NAME", "planning-supervisor-two");
        let second = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        let warning = second
            .cas_task_create(Parameters(child_request(
                "Second supervisor child",
                epic_id.clone(),
            )))
            .await
            .expect_err("recent competing plan must require confirmation");
        assert!(warning.message.contains("planning-supervisor-one"), "{}", warning.message);

        let mut duplicate_request = child_request("First supervisor child", epic_id.clone());
        duplicate_request.epic = None;
        let duplicate = second
            .cas_task_create(Parameters(duplicate_request))
            .await
            .expect_err("identical open title must require confirmation");

        second
            .cas_task_create_with_target(
                child_request("Intentional second supervisor child", epic_id),
                None,
                None,
                true,
            )
            .await
            .expect("explicit confirmation permits the intentional child");
    }

    #[test]
    fn related_recall_is_bounded_by_result_count_and_character_cap() {
        let _env = TestEnvGuard::with_vars(&[("CAS_SESSION_ID", "bounded-recall")]);
        let temp = TempDir::new().expect("temp project");
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        for index in 0..6 {
            add_memory(
                &core,
                &format!("m-recall-bound-{index}"),
                &format!("Recall bound result {index}"),
                &format!("bounded recall shared keyword {}", "x".repeat(700)),
            );
        }

        add_memory(&core, "m-weak-match", "Incidental keyword", "Keyword belongs to an unrelated outage.");
        assert!(core.related_recall("unrelated bounded").is_none(), "single incidental matches stay quiet");
        let response = core
            .related_recall("bounded recall shared keyword")
            .expect("matching recall");
        assert!(response.len() <= RELATED_RECALL_CHAR_CAP + 32, "{response}");
        assert_eq!(
            response.matches("- Memory [").count(),
            RELATED_RECALL_LIMIT,
            "{response}"
        );
    }
}

#[cfg(test)]
mod preassigned_start_message_order_tests {
    use crate::mcp::server::CasCore;
    use crate::mcp::tools::types::TaskStartRequest;
    use crate::store::AgentStore;
    use crate::types::{Agent, AgentRole, AgentType, Task, TaskStatus};
    use rmcp::handler::server::wrapper::Parameters;
    use tempfile::TempDir;

    fn register_agent(
        store: &dyn AgentStore,
        id: &str,
        name: &str,
        role: AgentRole,
        factory_session: &str,
    ) {
        let mut agent = Agent::new(id.to_string(), name.to_string());
        agent.role = role;
        agent.agent_type = match role {
            AgentRole::Worker => AgentType::Worker,
            _ => AgentType::Primary,
        };
        agent.factory_session = Some(factory_session.to_string());
        store.register(&agent).expect("register agent");
    }

    /// GH #1889: replay the cas-0e54 handoff after the peer supervisor exits.
    /// Follow the emitted coordination target through the real message router.
    #[tokio::test]
    async fn forced_peer_takeover_notice_routes_to_own_supervisor_cas_c2b0() {
        use crate::mcp::tools::service::CasService;
        use crate::test_support::TestEnvGuard;
        use rmcp::model::{ContentBlock, ErrorCode};
        use serde_json::json;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let _env = TestEnvGuard::temp_home();
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        std::fs::write(root.join("config.toml"), "[project]\ncanonical_id = \"cas-src\"\n").unwrap();
        let core = CasCore::with_daemon(root.to_path_buf(), None, None);
        let agents = core.open_agent_store().unwrap();
        register_agent(agents.as_ref(), "replacement", "smooth-shark-58", AgentRole::Worker, "soundwave");
        register_agent(agents.as_ref(), "owner", "local-supervisor", AgentRole::Supervisor, "soundwave");
        core.set_agent_id_for_testing("replacement".into());
        let tasks = core.open_task_store().unwrap();
        let mut task = Task::new("cas-0e54".into(), "Authorized takeover".into());
        task.assignee = Some("smooth-shark-58".into());
        tasks.add(&task).unwrap();
        let server = MockServer::start().await;
        crate::cloud::CloudConfig {
            endpoint: server.uri(), token: Some("fixture-token".into()), ..Default::default()
        }.save_to_cas_dir(root).unwrap();
        let key = crate::cloud::peer_claims::claim_key("cas-src", &task.id);
        Mock::given(method("POST")).and(path(format!("/api/agents/tasks/{key}/claim")))
            .respond_with(ResponseTemplate::new(409).set_body_json(json!({
                "error":"already_claimed", "owner_agent_id":"former-worker",
                "expires_at":chrono::Utc::now() + chrono::Duration::minutes(10),
            }))).mount(&server).await;
        // The peer worker's registration/claim survives its supervisor's exit;
        // its missing owner means it is no longer a routable worker peer.
        Mock::given(method("GET")).and(path("/api/agents"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"agents":[
                {"id":"former-worker", "name":"rapid-bear-57", "agent_type":"worker",
                 "user_id":"account", "status":"active", "last_heartbeat":chrono::Utc::now(),
                 "active_tasks":1, "machine_id":"prowl",
                 "metadata":{"role":"worker", "factory_session":"ended-peer", "canonical_id":"cas-src", "hostname":"prowl"}},
                {"id":"replacement", "name":"smooth-shark-58", "agent_type":"worker",
                 "user_id":"account", "status":"active", "last_heartbeat":chrono::Utc::now(),
                 "active_tasks":0, "machine_id":"soundwave",
                 "metadata":{"role":"worker", "factory_session":"soundwave", "canonical_id":"cas-src", "hostname":"soundwave"}}
            ]}))).mount(&server).await;
        Mock::given(method("GET")).and(path("/api/agents/locks"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status":"success", "locks":[]})))
            .mount(&server).await;

        let refusal = core.cas_task_start_with_options(Parameters(TaskStartRequest {
            id: task.id.clone(), brief: Some(true), force: None,
        })).await.unwrap_err();
        assert_eq!(refusal.code, ErrorCode::INVALID_PARAMS);
        assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::Open);
        assert!(agents.get_lease(&task.id).unwrap().is_none());

        let result = core.cas_task_start_with_options(Parameters(TaskStartRequest {
            id: task.id.clone(), brief: Some(true), force: Some(true),
        })).await.unwrap();
        assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::InProgress);
        assert_eq!(agents.get_lease(&task.id).unwrap().unwrap().agent_id, "replacement");
        let output = result.content.into_iter().filter_map(|item| match item {
            ContentBlock::Text(text) => Some(text.text), _ => None,
        }).collect::<Vec<_>>().join("\n");
        // target= is a machine tool argument; execute it instead of pinning prose.
        let target = output.split_whitespace().find_map(|word| word.strip_prefix("target="))
            .expect("takeover supplies a coordination target");
        #[cfg(feature = "mcp-proxy")]
        let service = CasService::new(core, None);
        #[cfg(not(feature = "mcp-proxy"))]
        let service = CasService::new(core);
        service.coordination(Parameters(serde_json::from_value(json!({
            "action":"message", "target":target, "summary":"takeover", "message":"cas-0e54 takeover completed",
        })).unwrap())).await.expect("the takeover's suggested route must accept the replacement");
        let rows = crate::store::open_prompt_queue_store(root).unwrap().poll_all(10).unwrap();
        let notices = rows.iter().filter(|row| row.summary.as_deref() == Some("takeover"))
            .collect::<Vec<_>>();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].target, "local-supervisor");
        assert_eq!(notices[0].factory_session.as_deref(), Some("soundwave"));
    }

    #[tokio::test]
    async fn queued_spawn_time_supervisor_message_is_surfaced_before_preassigned_start() {
        let temp = TempDir::new().expect("temp project");
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        let task_store = core.open_task_store().expect("task store");
        let agent_store = core.open_agent_store().expect("agent store");
        let prompt_queue =
            crate::store::open_prompt_queue_store(temp.path()).expect("prompt queue");
        let factory_session = "factory-spawn-order";
        let worker_name = "patient-otter-42";
        let supervisor_name = "careful-supervisor-7";

        register_agent(
            agent_store.as_ref(),
            "supervisor-agent",
            supervisor_name,
            AgentRole::Supervisor,
            factory_session,
        );

        let correction_id = prompt_queue
            .enqueue_with_session(
                supervisor_name,
                worker_name,
                "Spawn-time correction: do not touch generated files.",
                factory_session,
            )
            .expect("queue correction before worker registration");

        let mut task = Task::new("cas-spawn-order".into(), "pre-assigned task".into());
        task.assignee = Some(worker_name.into());
        task_store.add(&task).expect("pre-assign task");

        // Registration completes only after the correction is durable. The
        // daemon-generated task brief arrives later and must not itself defer
        // the normal start path.
        register_agent(
            agent_store.as_ref(),
            "worker-agent",
            worker_name,
            AgentRole::Worker,
            factory_session,
        );
        let brief_id = prompt_queue
            .enqueue_with_session(
                "director",
                worker_name,
                "You were spawned for cas-spawn-order; start it now.",
                factory_session,
            )
            .expect("queue task brief after registration");
        core.set_agent_id_for_testing("worker-agent".into());

        let deferred = core
            .cas_task_start_with_options(Parameters(TaskStartRequest {
                id: task.id.clone(),
                brief: Some(true),
                force: None,
            }))
            .await
            .expect_err("the correction must win the race with start");

        assert_eq!(
            task_store.get(&task.id).unwrap().status,
            TaskStatus::Open,
            "the message must be delivered before the start transition"
        );
        assert!(
            agent_store
                .list_agent_leases("worker-agent")
                .unwrap()
                .is_empty(),
            "a deferred start must not claim a lease"
        );
        assert_eq!(
            prompt_queue
                .peek_unseen_for_recipient(worker_name, Some(factory_session), 10)
                .unwrap()
                .iter()
                .map(|row| row.id)
                .collect::<Vec<_>>(),
            vec![brief_id],
            "only the supervisor correction is surfaced; the task brief stays on its normal path"
        );

        core.cas_task_start_with_options(Parameters(TaskStartRequest {
            id: task.id.clone(),
            brief: Some(true),
            force: None,
        }))
        .await
        .expect("the retry starts immediately once corrections are drained");
        assert_eq!(
            task_store.get(&task.id).unwrap().status,
            TaskStatus::InProgress
        );
        // cas-3e412: the supervisor assigned this work; a start is not relayed back.
        assert!(
            prompt_queue
                .peek_unseen_for_recipient(supervisor_name, Some(factory_session), 10)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            crate::store::open_supervisor_queue_store(temp.path())
                .unwrap()
                .pending_count("supervisor-agent")
                .unwrap(),
            0
        );
    }

    /// Communication contract v2, P3.7 (cas-ee68 with cas-6853): an ordinary
    /// broadcast sent before a worker registered never defers its task start.
    /// Standing policy marked sticky is still delivered before the start.
    #[tokio::test]
    async fn ct2_p3_pre_registration_broadcast_never_gates_start() {
        let temp = TempDir::new().expect("temp project");
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        let task_store = core.open_task_store().expect("task store");
        let agent_store = core.open_agent_store().expect("agent store");
        let prompt_queue =
            crate::store::open_prompt_queue_store(temp.path()).expect("prompt queue");
        let factory_session = "factory-p37";
        let supervisor_name = "careful-supervisor-8";
        register_agent(
            agent_store.as_ref(),
            "supervisor-agent",
            supervisor_name,
            AgentRole::Supervisor,
            factory_session,
        );
        let stale = prompt_queue
            .enqueue_with_session(
                supervisor_name,
                "all_workers",
                "Merge the epic before you park.",
                factory_session,
            )
            .expect("old broadcast");
        let policy = prompt_queue
            .enqueue_with_session(
                supervisor_name,
                "all_workers",
                "Standing policy: never merge newer epic tips.",
                factory_session,
            )
            .expect("policy broadcast");
        prompt_queue
            .stamp_broadcast_policy(policy, None, true)
            .expect("mark policy sticky");
        {
            let conn = rusqlite::Connection::open(temp.path().join("cas.db")).expect("db");
            conn.execute(
                "UPDATE prompt_queue SET created_at = ?1 WHERE id IN (?2, ?3)",
                rusqlite::params![
                    (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339(),
                    stale,
                    policy
                ],
            )
            .expect("backdate broadcasts");
        }

        for (agent_id, worker_name, task_id) in [
            ("late-a", "late-worker-a", "cas-p37a"),
            ("late-b", "late-worker-b", "cas-p37b"),
        ] {
            let mut task = Task::new(task_id.into(), "pre-assigned task".into());
            task.assignee = Some(worker_name.into());
            task_store.add(&task).expect("pre-assign task");
            register_agent(
                agent_store.as_ref(),
                agent_id,
                worker_name,
                AgentRole::Worker,
                factory_session,
            );
        }

        core.set_agent_id_for_testing("late-a".into());
        let deferred = core
            .cas_task_start_with_options(Parameters(TaskStartRequest {
                id: "cas-p37a".into(),
                brief: Some(true),
                force: None,
            }))
            .await
            .expect_err("standing policy is delivered before the start");

        core.cas_task_start_with_options(Parameters(TaskStartRequest {
            id: "cas-p37a".into(),
            brief: Some(true),
            force: None,
        }))
        .await
        .expect("the stale broadcast never gates the retry");

        assert_eq!(
            prompt_queue
                .peek_unseen_for_recipient("late-worker-b", Some(factory_session), 10)
                .unwrap()
                .iter()
                .map(|row| row.id)
                .collect::<Vec<_>>(),
            vec![policy],
            "the stale broadcast is not in a late worker's inbox at all"
        );
        assert_eq!(task_store.get("cas-p37a").unwrap().status, TaskStatus::InProgress);
    }
}

/// Regression coverage for the full amendment path in GH #55 / cas-8d47.
///
/// `request_changes` preserves the original assignee by design, but a
/// supervisor may explicitly reassign the now-Open task to a replacement
/// worker. The replacement must be able to start it; this guards against the
/// former AwaitingMerge-only restart gate reappearing after the task has been
/// reopened and reassigned.
#[cfg(test)]
mod amendment_reassignment_tests {
    use crate::mcp::server::CasCore;
    use crate::mcp::tools::types::TaskStartRequest;
    use crate::store::AgentStore;
    use crate::types::{Agent, AgentRole, AgentType, EventEntityType, Task, TaskStatus};
    use cas_store::{
        build_worker_completion_receipt, create_worker_delivery_with_dispatch,
        request_changes_for_parked_delivery, resolve_verification_dispatch_with_conn,
        transition_worker_delivery,
    };
    use cas_types::{WorkerCompletionReceiptInput, WorkerDeliveryState};
    use chrono::Utc;
    use rmcp::handler::server::wrapper::Parameters;
    use rusqlite::Connection;
    use tempfile::TempDir;

    fn register_worker(store: &dyn AgentStore, id: &str, name: &str) {
        let mut agent = Agent::new(id.to_string(), name.to_string());
        agent.role = AgentRole::Worker;
        agent.agent_type = AgentType::Worker;
        store.register(&agent).expect("register worker");
    }

    #[tokio::test]
    async fn merged_amendment_reopens_and_reassigned_worker_can_start() {
        let temp = TempDir::new().expect("temp project");
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        let task_store = core.open_task_store().expect("open task store");
        let agent_store = core.open_agent_store().expect("open agent store");
        task_store.init().expect("init task store");
        agent_store.init().expect("init agent store");
        register_worker(agent_store.as_ref(), "original-agent", "original-worker");
        register_worker(
            agent_store.as_ref(),
            "replacement-agent",
            "replacement-worker",
        );

        let mut task = Task::new("cas-amendment".into(), "amend merged work".into());
        task.status = TaskStatus::AwaitingMerge;
        task.assignee = Some("original-worker".into());
        task.deliverables.factory_branch_anchor = Some("a".repeat(40));
        task_store.add(&task).expect("parked task");

        let receipt = build_worker_completion_receipt(
            &WorkerCompletionReceiptInput {
                task_id: task.id.clone(),
                worker_agent_id: "original-agent".into(),
                repo_selector: "repo".into(),
                source_branch: "factory/original-worker".into(),
                commit_sha: "a".repeat(40),
                merge_base_sha: "b".repeat(40),
                target_branch: "main".into(),
                target_sha: "c".repeat(40),
                proof_reference: "cargo test --lib".into(),
                scope_summary: "amendment regression".into(),
                artifact_path: None,
            },
            "original-worker",
            Utc::now(),
        );
        let (delivery, dispatch) = create_worker_delivery_with_dispatch(
            temp.path(),
            &receipt,
            WorkerDeliveryState::AwaitingMerge,
            "original-agent",
            "supervisor-agent",
            Utc::now() + chrono::Duration::minutes(10),
        )
        .expect("create parked delivery");
        let conn = Connection::open(temp.path().join("cas.db")).expect("open verification db");
        resolve_verification_dispatch_with_conn(
            &conn,
            &dispatch.id,
            "supervisor-agent",
            None,
            true,
        )
        .expect("resolve review dispatch");
        drop(conn);
        transition_worker_delivery(
            temp.path(),
            &delivery.id,
            &[WorkerDeliveryState::AwaitingMerge],
            WorkerDeliveryState::Merged,
            "supervisor-agent",
            Some("supervisor-agent"),
            None,
            Some(&"d".repeat(40)),
            None,
        )
        .expect("record completed merge");

        let outcome = request_changes_for_parked_delivery(
            temp.path(),
            &task.id,
            "supervisor-agent",
            "Amendment required after merge: restore the trailing summary row.",
        )
        .expect("merged amendment has a sanctioned exit");
        assert_eq!(outcome.boundary, cas_store::RequestChangesBoundary::Merged);

        // Model the supervisor's explicit reassignment after the audited
        // reopen, then prove the replacement worker reaches InProgress via
        // the real MCP start handler rather than a forced status update.
        let mut reopened = task_store.get(&task.id).expect("reopened task");
        assert_eq!(reopened.status, TaskStatus::Open);
        assert_eq!(reopened.assignee.as_deref(), Some("original-worker"));
        assert!(reopened.notes.contains("Decision: changes requested"));
        let audit_events = crate::store::open_event_store(temp.path())
            .expect("open event store")
            .list_for_entity(EventEntityType::Task, &task.id, 10)
            .expect("list task audit events");
        assert!(
            audit_events
                .iter()
                .any(|event| event.summary.contains("Decision: changes requested")),
            "the amendment reopen must leave a task audit event"
        );
        reopened.assignee = Some("replacement-worker".into());
        task_store
            .update(&reopened)
            .expect("reassign reopened task");

        core.set_agent_id_for_testing("replacement-agent".into());
        core.cas_task_start_with_options(Parameters(TaskStartRequest {
            id: task.id.clone(),
            brief: None,
            force: None,
        }))
        .await
        .expect("replacement worker starts amended task");

        let started = task_store.get(&task.id).expect("started task");
        assert_eq!(started.status, TaskStatus::InProgress);
        assert_eq!(started.assignee.as_deref(), Some("replacement-worker"));
    }
}
