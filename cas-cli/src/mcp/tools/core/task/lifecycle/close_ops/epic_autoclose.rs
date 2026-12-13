//! cas-7f60 (GH #1232): a finished epic closes without manual steps.
//!
//! The 2026-10-16 cleanup of 16 epics needed a manual owner transfer per
//! epic, hand-supplied receipts, and seven stranded-branch override
//! narratives for child branches whose content was already on the default
//! branch. This module holds the decisions that remove those steps:
//!
//! * [`dead_owner_adoption`]: a live registered supervisor adopts an epic
//!   whose `epic_verification_owner` is a registered agent that is gone:
//!   shut down, or its harness process dead. Heartbeat age is never evidence.
//! * [`landed_on_default_branch`]: a child branch the epic-branch gate calls
//!   stranded is not stranded when the default branch already carries its
//!   content, measured by ancestry (`rev-list --count`) or patch-equivalence
//!   (`git cherry`).

use std::path::Path;

use chrono::{DateTime, Utc};

/// A merged same-repository PR ties the live epic tip to its exact landing
/// commit. Git proves publication on the intended target and full-tree parity.
pub(super) fn published_squash_receipt(
    repo: &Path,
    source: &str,
    target: &str,
    requested_receipt: Option<&str>,
) -> Option<String> {
    use crate::bounded_process::{Command, Deadline, run_command};
    use crate::git_evidence::{BoundedFetch, fetch_parent_branch_result};
    use super::{delivery_git, git_commit_is_ancestor, resolve_branch_sha, squash_preserves_tree};
    use std::time::Duration;

    let timeout = Duration::from_secs(3);
    let slug = crate::github_repo::origin_slug(repo, timeout).ok()??;
    let mut command = Command::new(crate::github_repo::gh_binary());
    command.current_dir(repo).env("GH_HOST", "github.com").args([
        "pr", "list", "--repo", &slug, "--state", "merged", "--head", source, "--base", target,
        "--json", "state,headRefName,headRefOid,baseRefName,mergeCommit,isCrossRepository",
    ]);
    let output = run_command(&mut command, Deadline::after(timeout), timeout).ok()?;
    if !output.status.success() {
        return None;
    }
    let pulls: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).ok()?;
    if pulls.is_empty() {
        return None;
    }
    let local_tip = resolve_branch_sha(repo, &format!("refs/heads/{source}"));
    let git = crate::worktree::GitOperations::new(repo.to_path_buf());
    let source_tip = git.origin_branch_tip(source, timeout).ok()?.or_else(|| local_tip.clone())?;
    if delivery_git::commit(repo, &source_tip).is_none()
        && fetch_parent_branch_result(repo, source) != BoundedFetch::Succeeded
    {
        return None;
    }
    if local_tip.is_some_and(|tip| !git_commit_is_ancestor(repo, &tip, &source_tip))
        || fetch_parent_branch_result(repo, target) != BoundedFetch::Succeeded
    {
        return None;
    }
    let target_tip = resolve_branch_sha(repo, &format!("refs/remotes/origin/{target}"))?;
    pulls.iter().find_map(|pr| {
        let landing = pr["mergeCommit"]["oid"].as_str()?;
        (pr["state"] == "MERGED"
            && pr["isCrossRepository"] == false
            && pr["headRefName"] == source
            && pr["headRefOid"] == source_tip.as_str()
            && pr["baseRefName"] == target
            && delivery_git::oid(landing)
            && landing != source_tip
            && requested_receipt.is_none_or(|receipt| landing.eq_ignore_ascii_case(receipt))
            && git_commit_is_ancestor(repo, landing, &target_tip)
            && squash_preserves_tree(repo, &source_tip, landing))
            .then(|| landing.to_owned())
    })
}

fn age(secs: i64) -> String {
    match secs {
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86_400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86_400),
    }
}

/// What the owner's harness process says about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OwnerProcess {
    /// The registered process (pid + starttime) is running, or a live
    /// process carries the agent's name.
    Alive,
    /// The registered process is gone and no live process carries its name.
    Dead,
    /// No process is recorded for the agent, so nothing can be proven.
    Unknown,
}

/// The daemon's own liveness gate (cas-2749/cas-ea46/cas-3e56): the
/// registered pid + starttime, then a scan for a live process by name.
pub(crate) fn owner_process(agent: &cas_types::Agent) -> OwnerProcess {
    use crate::mcp::daemon::{LivenessOutcome, evaluate_liveness, pid_alive, pid_matches_fingerprint};
    match evaluate_liveness(agent, pid_alive, pid_matches_fingerprint) {
        LivenessOutcome::NoPidRecorded => OwnerProcess::Unknown,
        LivenessOutcome::Alive { .. } => OwnerProcess::Alive,
        LivenessOutcome::Dead { .. } => {
            let by_name = crate::cli::factory::wedged::find_worker_pid(
                &crate::cli::factory::wedged::RealProcessTable,
                &agent.name,
            );
            if by_name.is_some() {
                OwnerProcess::Alive
            } else {
                OwnerProcess::Dead
            }
        }
    }
}

/// Why `owner` may be adopted, or `None` when it must not be.
///
/// The owner is matched against every registered agent by id, name or
/// factory session. Adoption needs positive evidence that every matching
/// agent is gone: it shut down, or its harness process is dead by the
/// daemon's liveness gate (`process`). Heartbeat age alone is never
/// evidence: the daemon refreshes an idle supervisor's heartbeat every 30s,
/// and a stalled daemon must not cost a live supervisor its epic. An owner
/// no registered agent matches is unknown (it may be a supervisor on
/// another machine) and is never adopted.
pub(crate) fn dead_owner_adoption(
    owner: &str,
    agents: &[cas_types::Agent],
    now: DateTime<Utc>,
    process: impl Fn(&cas_types::Agent) -> OwnerProcess,
) -> Option<String> {
    let owner = owner.trim();
    if owner.is_empty() {
        return None;
    }
    let matching: Vec<&cas_types::Agent> = agents
        .iter()
        .filter(|agent| {
            agent.id.trim() == owner
                || agent.name.trim() == owner
                || agent
                    .factory_session
                    .as_deref()
                    .is_some_and(|session| session.trim() == owner)
        })
        .collect();
    if matching.is_empty() {
        return None;
    }
    let mut evidence = Vec::new();
    for agent in matching {
        let silent = age((now - agent.last_heartbeat).num_seconds().max(0));
        let gone = if agent.status == cas_types::AgentStatus::Shutdown {
            "shut down".to_string()
        } else if process(agent) == OwnerProcess::Dead {
            format!("{} with its harness process gone", agent.status)
        } else {
            return None;
        };
        evidence.push(format!(
            "`{}` ({}) is {gone}, last heartbeat {silent} ago",
            agent.name, agent.id
        ));
    }
    Some(evidence.join("; "))
}

/// The default branch ref to measure against: `origin/<default>` when it
/// exists (what shipped), else the local default branch.
pub(crate) fn default_branch_ref(repo: &Path) -> Option<String> {
    let branch = crate::mcp::tools::core::task::repo_context::resolve_default_branch(repo).ok()?;
    let remote = format!("origin/{branch}");
    if resolves(repo, &remote) {
        Some(remote)
    } else if resolves(repo, &branch) {
        Some(branch)
    } else {
        None
    }
}

fn resolves(repo: &Path, reference: &str) -> bool {
    git(repo, &["rev-parse", "--verify", "--quiet", &format!("{reference}^{{commit}}")]).is_ok()
}

fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let output = crate::bounded_process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .map_err(|error| format!("git {}: {error}", args.join(" ")))?;
    if !output.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// The default branch name to measure an epic against when its branch
/// `epic_branch` resolves neither locally nor as `origin/<epic_branch>`, or
/// `None` while the branch exists (or no default branch resolves).
pub(crate) fn gone_epic_target(repo: &Path, epic_branch: &str) -> Option<String> {
    let epic_branch = epic_branch.trim();
    if epic_branch.is_empty()
        || resolves(repo, epic_branch)
        || resolves(repo, &format!("origin/{epic_branch}"))
    {
        return None;
    }
    let default =
        crate::mcp::tools::core::task::repo_context::resolve_default_branch(repo).ok()?;
    (default != epic_branch && default_branch_ref(repo).is_some()).then_some(default)
}

/// Whether `children` give the epic-close gate something to prove on the
/// default branch when the epic branch is gone: at least one child, every
/// child terminal, at least one recorded delivery anchor, and no child with
/// a code delivery the gate cannot measure (no anchor). Without that, a
/// gone branch stays fail-closed (cas-04c6): absence is never evidence.
pub(crate) fn children_prove_delivery(children: &[cas_types::Task]) -> bool {
    let anchored = |child: &cas_types::Task| {
        child.deliverables.factory_branch_anchor.is_some()
            || !child.deliverables.historical_factory_branch_anchors.is_empty()
    };
    !children.is_empty()
        && children.iter().all(cas_types::Task::is_terminal)
        && children.iter().any(anchored)
        && children
            .iter()
            .all(|child| !super::has_recorded_code_delivery(child) || anchored(child))
}

/// Select a published proof commit for an epic whose origin branch is gone.
/// A local remainder is stale only if origin's default contains it. The
/// chosen commit must carry every recorded child anchor, even when the
/// caller supplies an older receipt for the review boundary.
pub(super) fn published_retired_epic_target(
    repo: &Path,
    epic_branch: &str,
    receipt: Option<&str>,
    children: &[cas_types::Task],
) -> Option<(String, String)> {
    use super::{fetch_parent_branch_best_effort, git_commit_is_ancestor, git_stdout_lines,
        resolve_branch_sha, resolve_close_gate_default_branch, resolve_task_commit_receipt_sha};

    if !children_prove_delivery(children) {
        return None;
    }
    let default = resolve_close_gate_default_branch(repo).ok()?;
    let remote_epic = format!("refs/remotes/origin/{epic_branch}");
    if default == epic_branch || resolves(repo, &remote_epic) {
        return None;
    }
    fetch_parent_branch_best_effort(repo, epic_branch);
    if resolves(repo, &remote_epic) {
        return None;
    }
    fetch_parent_branch_best_effort(repo, &default);
    let default_tip = resolve_branch_sha(repo, &format!("refs/remotes/origin/{default}^{{commit}}"))?;
    if let Some(local_tip) = resolve_branch_sha(repo, &format!("refs/heads/{epic_branch}^{{commit}}"))
        && !git_commit_is_ancestor(repo, &local_tip, &default_tip)
    {
        return None;
    }
    let proof = match receipt {
        Some(receipt) => resolve_task_commit_receipt_sha(repo, receipt).ok()?,
        None => default_tip.clone(),
    };
    if !git_commit_is_ancestor(repo, &proof, &default_tip) {
        return None;
    }
    let exclude = format!("^{proof}");
    let mut args = vec!["rev-list", "--max-count=1", &exclude];
    for child in children {
        for anchor in child.deliverables.factory_branch_anchor.iter()
            .chain(&child.deliverables.historical_factory_branch_anchors)
        {
            if !matches!(anchor.len(), 40 | 64) || !anchor.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return None;
            }
            args.push(anchor);
        }
    }
    args.push("--");
    git_stdout_lines(repo, &args).ok()?.is_empty().then_some((default, proof))
}

/// `children` with every work target naming the gone `epic_branch` pointed
/// at `default_branch`, so each child's delivery is proven there.
pub(crate) fn retarget_children(
    children: &[cas_types::Task],
    epic_branch: &str,
    default_branch: &str,
) -> Vec<cas_types::Task> {
    children
        .iter()
        .cloned()
        .map(|mut child| {
            if let Some(target) = child.deliverables.work_target.as_mut()
                && target.target_branch.trim() == epic_branch.trim()
            {
                target.target_branch = default_branch.to_string();
            }
            child
        })
        .collect()
}

/// How a child's commit-ish relates to the default branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DefaultBranchContainment {
    /// Every commit is an ancestor of the default branch.
    Ancestor,
    /// Commits remain by ancestry, but `git cherry` finds each patch applied.
    PatchEquivalent { commits: usize },
    /// At least one patch is not on the default branch.
    Unlanded { patches: usize },
}

/// Measure `commit_ish` against `default_ref`. `Err` when Git cannot tell;
/// callers treat that as "still stranded".
pub(crate) fn landed_on_default_branch(
    repo: &Path,
    default_ref: &str,
    commit_ish: &str,
) -> Result<DefaultBranchContainment, String> {
    let range = format!("{default_ref}..{commit_ish}");
    let ahead: usize = git(repo, &["rev-list", "--count", &range])?
        .parse()
        .map_err(|error| format!("rev-list --count {range}: {error}"))?;
    if ahead == 0 {
        return Ok(DefaultBranchContainment::Ancestor);
    }
    let cherry = git(repo, &["cherry", default_ref, commit_ish])?;
    let unlanded = cherry.lines().filter(|line| line.starts_with('+')).count();
    if unlanded == 0 {
        Ok(DefaultBranchContainment::PatchEquivalent { commits: ahead })
    } else {
        Ok(DefaultBranchContainment::Unlanded { patches: unlanded })
    }
}

/// Decision notes for the rows the epic-branch gate would block whose every
/// measured ref is already on the default branch, keyed by child task id.
///
/// Only plain ancestry rows qualify: a row with dropped paths, a content
/// check error or an unresolved ref keeps blocking. When the parent already
/// is the default branch there is nothing new to measure.
pub(super) fn landed_on_default_notes(
    rows: &[super::EpicChildBranchStatus],
    parent_branch: &str,
    repo: &Path,
) -> std::collections::BTreeMap<String, String> {
    let mut notes = std::collections::BTreeMap::new();
    let candidates: Vec<_> = rows
        .iter()
        .filter(|row| {
            row.unmerged_count > 0
                && row.dropped_paths.is_empty()
                && row.content_check_error.is_none()
                && !row.refs_unresolved
        })
        .collect();
    if candidates.is_empty() {
        return notes;
    }
    let Some(default_ref) = default_branch_ref(repo) else {
        return notes;
    };
    if default_ref == parent_branch || default_ref == format!("origin/{parent_branch}") {
        return notes;
    }
    for row in candidates {
        // Every ref the gate read, plus the recorded delivery anchor: a live
        // lane can be fully merged while the task's own anchor still holds a
        // work commit that never landed anywhere.
        let Some(mut refs) = row
            .checked_ref_reads
            .iter()
            .map(|read| read.read_ref())
            .collect::<Option<Vec<&str>>>()
            .filter(|refs| !refs.is_empty())
        else {
            continue;
        };
        if let Some(anchor) = row.recorded_anchor.as_deref()
            && !refs.contains(&anchor)
        {
            refs.push(anchor);
        }
        let verdicts: Option<Vec<String>> = refs
            .iter()
            .map(|reference| match landed_on_default_branch(repo, &default_ref, reference) {
                Ok(DefaultBranchContainment::Ancestor) => {
                    Some(format!("`{reference}` has 0 commits off `{default_ref}`"))
                }
                Ok(DefaultBranchContainment::PatchEquivalent { commits }) => Some(format!(
                    "`{reference}` has {commits} commit(s) off `{default_ref}` by ancestry and \
                     every patch applied there (git cherry)"
                )),
                Ok(DefaultBranchContainment::Unlanded { .. }) | Err(_) => None,
            })
            .collect();
        if let Some(verdicts) = verdicts {
            notes.insert(
                row.task_id.clone(),
                format!(
                    "decision: child task `{task}` carries {count} commit(s) not on \
                     `{parent_branch}`, but `{default_ref}` already carries its content: \
                     {verdicts}. Not stranded (cas-7f60).",
                    task = row.task_id,
                    count = row.unmerged_count,
                    verdicts = verdicts.join("; "),
                ),
            );
        }
    }
    notes
}

#[cfg(test)]
#[path = "epic_autoclose_tests.rs"]
mod tests;
