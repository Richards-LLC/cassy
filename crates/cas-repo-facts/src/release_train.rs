//! Which epics and branches are release trains (B9).

use cas_types::{Task, TaskType};

pub const RELEASE_TRAIN_LABEL: &str = "release-train";
pub const RELEASE_TRAIN_BRANCH_PREFIX: &str = "epic/release-train-";

/// Whether a git branch name belongs to a release train.
///
/// Used directly by GitHub Actions run filters (`estimates.rs`, `ci_watch.rs`)
/// where only `head_branch` exists (GitHub workflow runs carry no Cassy task
/// labels), and by [`is_release_train`] for task rows.
pub fn is_release_train_branch(branch: &str) -> bool {
    branch.starts_with(RELEASE_TRAIN_BRANCH_PREFIX)
}

pub fn is_release_train(task: &Task) -> bool {
    task.task_type == TaskType::Epic
        && (task.labels.iter().any(|label| label == RELEASE_TRAIN_LABEL)
            || task
                .effective_epic_branch()
                .is_some_and(is_release_train_branch))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_train_matches_label_or_branch_prefix_and_rejects_ordinary_epics() {
        let mut by_label = Task::new("cas-rt1".into(), "Train by label".into());
        by_label.task_type = TaskType::Epic;
        by_label.labels.push(RELEASE_TRAIN_LABEL.into());
        assert!(is_release_train(&by_label));

        let mut by_branch = Task::new("cas-rt2".into(), "Train by branch".into());
        by_branch.task_type = TaskType::Epic;
        by_branch.branch = Some(format!("{RELEASE_TRAIN_BRANCH_PREFIX}2026-06-01"));
        assert!(is_release_train(&by_branch));
        assert!(is_release_train_branch(by_branch.branch.as_deref().unwrap()));

        let mut ordinary_epic = Task::new("cas-ep1".into(), "Ordinary epic".into());
        ordinary_epic.task_type = TaskType::Epic;
        ordinary_epic.branch = Some("epic/cas-ep1".into());
        assert!(!is_release_train(&ordinary_epic));
        assert!(!is_release_train_branch("epic/cas-ep1"));

        let mut non_epic = Task::new("cas-t1".into(), "Task with train label".into());
        non_epic.task_type = TaskType::Task;
        non_epic.labels.push(RELEASE_TRAIN_LABEL.into());
        assert!(!is_release_train(&non_epic));
    }
}
