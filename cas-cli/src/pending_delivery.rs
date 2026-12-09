use std::path::Path;
use crate::bounded_process::Command;
use std::time::Duration;

use cas_store::TaskStore;
use cas_types::Task;

use crate::bounded_process::{Deadline, run_command};
use crate::git_evidence::{git_commit_is_ancestor, git_merge_base, is_safe_git_refname};
use crate::mcp::tools::core::task::{lifecycle::close_ops, repo_context};
use crate::ui::factory::daemon::runtime::ci_watch::{CiTransport, GhCiTransport};

pub(crate) fn pending_branch<'task>(
    cas_root: &Path,
    tasks: &dyn TaskStore,
    task: &'task Task,
) -> Option<&'task str> {
    if task.is_terminal() {
        return None;
    }
    let Some(anchor) = task.deliverables.factory_branch_anchor.as_deref() else {
        // Start-only row: its own branch counts only while an open or queued PR
        // from the CI watcher's last poll carries exactly that tip.
        let (branch, tip) = crate::factory_delivery_wake::start_only_tip(cas_root, task)?;
        return crate::cloud::peers_detail::local_open_prs(cas_root)
            .iter()
            .any(|pr| pr.state == "OPEN" && pr.branch == branch && pr.head_sha == tip)
            .then_some(branch);
    };
    if anchor.len() != 40 || !anchor.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let branch = task
        .deliverables
        .parked_branch
        .as_deref()
        .or_else(|| {
            task.deliverables
                .factory_branch_start
                .as_ref()
                .map(|start| start.branch.as_str())
        })
        .or(task.branch.as_deref())?;
    let branch = branch.strip_prefix("origin/").unwrap_or(branch);
    if !is_safe_git_refname(branch) {
        return None;
    }
    let epic = tasks.get_parent_epic(&task.id).ok()?;
    let (repo, target) =
        if let Some(target) = close_ops::effective_close_work_target(task, epic.as_ref()) {
            let context = repo_context::resolve_repo_context(cas_root, &target).ok()?;
            (context.repo_root, context.target_branch)
        } else {
            let repo = close_ops::resolve_close_gate_repo_root(cas_root).ok()?;
            let target = close_ops::resolve_close_parent_branch(
                None,
                epic.and_then(|epic| epic.branch),
                None,
                &repo,
            )
            .ok()?;
            (repo, target)
        };
    if branch == target {
        return None;
    }

    let source_ref = format!("refs/heads/{branch}");
    let target_ref = format!("refs/heads/{target}");
    let timeout = Duration::from_secs(2);
    let mut git = Command::new("git");
    git.current_dir(&repo)
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "ls-remote",
            "--heads",
            "--refs",
            "origin",
            &source_ref,
            &target_ref,
        ]);
    let on_delivery = |tip: &str| tip == anchor || git_commit_is_ancestor(&repo, anchor, tip);
    let origin = run_command(&mut git, Deadline::after(timeout), timeout)
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok());
    let origin_tip = |reference: &str| {
        origin
            .as_deref()?
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .find_map(|(sha, name)| (name == reference).then_some(sha))
    };
    let target_base = origin_tip(&target_ref).and_then(|tip| git_merge_base(&repo, anchor, tip));
    let unmerged = target_base.as_deref().is_some_and(|base| base != anchor);
    if unmerged && origin_tip(&source_ref).is_some_and(on_delivery) {
        return Some(branch);
    }

    let github = GhCiTransport::from_project(&repo).ok()?;
    let pulls = github.merge_queue_pull_requests().ok()?;
    let matching_pr = |head_branch: &str, head: &str| {
        head_branch == branch && (head == anchor || (unmerged && on_delivery(head)))
    };
    if pulls
        .iter()
        .any(|pull| matching_pr(&pull.head_branch, &pull.head_sha))
    {
        return Some(branch);
    }
    if pulls.len() == 100
        && github.delivery_pull_requests(branch).is_ok_and(|pulls| {
            pulls
                .iter()
                .any(|pull| pull.state == "OPEN" && matching_pr(&pull.head_branch, &pull.head_sha))
        })
    {
        return Some(branch);
    }
    None
}
