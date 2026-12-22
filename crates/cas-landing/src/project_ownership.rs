//! Whether a task is this project's own work: it began here, or it is a
//! proposal accepted here.

use cas_repo_facts::project_scope::task_belongs_to_project;

/// cas-3556: an accepted cross-project proposal belongs to the project that
/// accepted it, while `origin_project` keeps naming the proposer. Only the
/// local acceptance record, written by the accept path and the sync pull of a
/// server-attested proposal, says so; free-text notes never do.
pub fn task_accepted_into_project(
    task: &cas_types::Task,
    cas_root: &std::path::Path,
    project_id: Option<&str>,
) -> bool {
    let Some(project) = project_id.and_then(crate::cloud::canonical_project_id) else {
        return false;
    };
    cas_store::accepted_proposal_target(cas_root, &task.id)
        .ok()
        .flatten()
        .and_then(|target| crate::cloud::canonical_project_id(&target))
        .is_some_and(|target| target == project)
}

/// Whether `task` is this project's own work for an ownership check such as
/// the QA batch: its origin is this project, or it is a proposal accepted here.
pub fn task_owned_by_project(
    task: &cas_types::Task,
    cas_root: &std::path::Path,
    project_id: Option<&str>,
) -> bool {
    task_belongs_to_project(task, project_id) || task_accepted_into_project(task, cas_root, project_id)
}
