//! Which epics are release trains.

use cas_types::{Task, TaskType};

pub const RELEASE_TRAIN_LABEL: &str = "release-train";

pub fn is_release_train(task: &Task) -> bool {
    task.task_type == TaskType::Epic
        && (task.labels.iter().any(|label| label == RELEASE_TRAIN_LABEL)
            || task
                .effective_epic_branch()
                .is_some_and(|branch| branch.starts_with("epic/release-train-")))
}
