//! Which tasks belong to the project a Cassy root represents.

/// Return the canonical identity of the project represented by a Cassy root.
pub fn current_project_id(cas_root: &std::path::Path) -> Option<String> {
    crate::cloud::resolve_canonical_id(cas_root)
}

pub fn task_belongs_to_project(task: &cas_types::Task, project_id: Option<&str>) -> bool {
    project_id.is_some_and(|project_id| task.origin_project.as_deref() == Some(project_id))
}

/// The current project as board reads see it (cas-11ba): its identity plus
/// the tasks accepted into it from cross-project proposals, loaded once per
/// read so a listing needs no per-task query.
pub struct ProjectScope {
    project_id: Option<String>,
    accepted: std::collections::HashSet<String>,
}

impl ProjectScope {
    pub fn current(cas_root: &std::path::Path) -> Self {
        let project_id = current_project_id(cas_root);
        let project = project_id.as_deref().and_then(crate::cloud::canonical_project_id);
        let accepted = match project {
            Some(project) => cas_store::accepted_proposal_targets(cas_root)
                .unwrap_or_default()
                .into_iter()
                .filter(|(_, target)| {
                    crate::cloud::canonical_project_id(target).is_some_and(|target| target == project)
                })
                .map(|(task_id, _)| task_id)
                .collect(),
            None => Default::default(),
        };
        Self { project_id, accepted }
    }

    pub fn project_id(&self) -> Option<&str> {
        self.project_id.as_deref()
    }

    /// Task board reads retain legacy rows that have no origin attribution.
    /// Rows with an origin are local when that origin matches the current
    /// project, or when the task is a proposal accepted into it.
    pub fn shows(&self, task: &cas_types::Task) -> bool {
        task.origin_project.is_none()
            || task_belongs_to_project(task, self.project_id.as_deref())
            || self.accepted.contains(&task.id)
    }
}

#[cfg(test)]
mod origin_project_tests {
    use super::task_belongs_to_project;
    use cas_types::Task;

    #[test]
    fn ownership_filter_accepts_only_exact_current_project() {
        let mut local = Task::new("local".to_string(), "Local".to_string());
        local.origin_project = Some("acme/accounting".to_string());
        assert!(task_belongs_to_project(&local, Some("acme/accounting")));

        local.origin_project = Some("acme/other".to_string());
        assert!(!task_belongs_to_project(&local, Some("acme/accounting")));

        local.origin_project = None;
        assert!(!task_belongs_to_project(&local, Some("acme/accounting")));
        assert!(!task_belongs_to_project(&local, None));
    }
}
