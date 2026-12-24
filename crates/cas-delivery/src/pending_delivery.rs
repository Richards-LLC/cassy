use std::path::{Path, PathBuf};
use std::time::Duration;

use cas_store::TaskStore;
use cas_types::Task;

use crate::bounded_process::{Command, Deadline, run_command};
use crate::git_evidence::{git_commit_is_ancestor, git_merge_base, is_safe_git_refname};

pub trait DeliveryHooks {
    fn has_open_pull(
        &self,
        repo: &Path,
        branch: &str,
        matches: &dyn Fn(&str, &str) -> bool,
    ) -> bool;
}

fn delivery_target(root: &Path, task: &Task, epic: Option<Task>) -> Option<(PathBuf, String)> {
    if let Some(target) = cas_landing::close_target::effective_close_work_target(task, epic.as_ref()) {
        let context = cas_repo_facts::repo_context::resolve_repo_context(root, &target).ok()?;
        return Some((context.repo_root, context.target_branch));
    }
    let repo = cas_landing::close_target::resolve_close_gate_repo_root(root).ok()?;
    let target = cas_landing::close_target::resolve_close_parent_branch(
        None,
        epic.and_then(|epic| epic.branch),
        None,
        &repo,
    )
    .ok()?;
    Some((repo, target))
}

/// Verified unmerged delivery identity for a task: the branch and exact commit
/// SHA confirmed by [`pending_delivery`] (either an existing anchor or a
/// start-only branch tip matched by an open PR).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDelivery<'task> {
    pub branch: &'task str,
    pub tip: String,
}

impl<'task> PendingDelivery<'task> {
    /// Record this verified delivery on `task` via [`cas_types::TaskDeliverables::record_park`]
    /// without replacing an existing anchor or weakening ordinary verification gates.
    pub fn record_on(&self, task: &mut Task) {
        if task.deliverables.factory_branch_anchor.is_none()
            || task.deliverables.parked_branch.is_none()
        {
            task.deliverables.record_park(
                Some(self.branch),
                Some(&self.tip),
                task.assignee.as_deref(),
            );
        }
    }
}

pub fn pending_delivery<'task>(
    cas_root: &Path,
    tasks: &dyn TaskStore,
    task: &'task Task,
) -> Option<PendingDelivery<'task>> {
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
            .then_some(PendingDelivery { branch, tip });
    };
    if anchor.len() != 40 || !anchor.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    // A park at the branch's own start base holds no delivery for this task.
    if task
        .deliverables
        .factory_branch_start
        .as_ref()
        .is_some_and(|start| start.base_sha == anchor)
    {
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
    let (repo, target) = delivery_target(cas_root, task, epic)?;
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
        return Some(PendingDelivery {
            branch,
            tip: anchor.to_string(),
        });
    }

    crate::host::try_host()
        .is_some_and(|host| {
            host.has_open_pull(&repo, branch, &|head_branch, head| {
                head_branch == branch && (head == anchor || (unmerged && on_delivery(head)))
            })
        })
        .then_some(PendingDelivery {
            branch,
            tip: anchor.to_string(),
        })
}

pub fn pending_branch<'task>(
    cas_root: &Path,
    tasks: &dyn TaskStore,
    task: &'task Task,
) -> Option<&'task str> {
    pending_delivery(cas_root, tasks, task).map(|delivery| delivery.branch)
}
