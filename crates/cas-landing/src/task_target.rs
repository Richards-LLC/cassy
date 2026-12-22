//! The branch and checkout a task's work targets: the repository's default
//! branch, the epic lane a ref stands for and the target a child inherits.

use std::path::{Path, PathBuf};

use cas_repo_facts::repo_context::{
    canonical, current_epic_work_target, default_child_work_target_from_epic, git_output,
    selector_for_repo,
};
use cas_types::WorkTarget;

/// Resolve the actual checkout root and shared Git common directory for a
/// caller that supplied a local project root.
///
/// [`git_layout`] deliberately collapses linked worktrees to the primary
/// checkout so host-repository discovery and binding identity remain stable.
/// That is wrong for local config lookup: an ignored `.cas/` directory may
/// exist only in the linked checkout. Keep the checkout root here so its
/// project selector is checked before falling back to the host registry.
pub fn git_checkout_layout(path: &Path) -> Result<(PathBuf, PathBuf), String> {
    let checkout_root = canonical(PathBuf::from(git_output(
        path,
        &["rev-parse", "--show-toplevel"],
    )?));
    let common_raw = PathBuf::from(git_output(path, &["rev-parse", "--git-common-dir"])?);
    let common_dir = canonical(if common_raw.is_absolute() {
        common_raw
    } else {
        path.join(common_raw)
    });
    Ok((checkout_root, common_dir))
}

pub fn resolve_default_branch(repo_root: &Path) -> Result<String, String> {
    crate::worktree::GitOperations::new(repo_root.to_path_buf()).default_branch().map_err(|error| error.to_string())
}

/// Resolve an explicit sync ref only within this repository's task scope.
pub fn effective_epic_ref(cas_root: &Path, branch: &str) -> String {
    let Ok((repo, _)) = git_checkout_layout(cas_root) else {
        return branch.into();
    };
    let Ok(repo_selector) = selector_for_repo(&repo) else {
        return branch.into();
    };
    current_epic_work_target(
        cas_root,
        &repo,
        &WorkTarget {
            repo_selector,
            target_branch: branch.into(),
        },
        None,
    )
}

pub fn effective_task_work_target(
    task: &cas_types::Task,
    epic: Option<&cas_types::Task>,
) -> Option<WorkTarget> {
    epic.filter(|_| task.task_type != cas_types::TaskType::Epic)
        .and_then(|epic| default_child_work_target_from_epic(task, epic))
        .or_else(|| task.deliverables.work_target.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bounded_process::Command;

    fn git(repo: &Path, args: &[&str]) {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .status()
                .unwrap()
                .success()
        );
    }

    #[test]
    fn default_branch_master_survives_detached_head() {
        let dir = tempfile::TempDir::new().unwrap();
        git(dir.path(), &["init", "-q", "-b", "master"]);
        std::fs::write(dir.path().join("a"), "a").unwrap();
        git(dir.path(), &["add", "a"]);
        git(
            dir.path(),
            &[
                "-c",
                "user.name=Cassy",
                "-c",
                "user.email=cas@example.com",
                "commit",
                "-q",
                "-m",
                "base",
            ],
        );
        git(dir.path(), &["checkout", "-q", "--detach"]);
        assert_eq!(resolve_default_branch(dir.path()).unwrap(), "master");
    }
}
